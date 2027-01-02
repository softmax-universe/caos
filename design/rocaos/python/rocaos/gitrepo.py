"""Whole Git repositories into and out of a store, and Git-style refs on a ``Store``.

The C ABI cannot list refs, so names are kept in the same ref catalog as the ``rocaos`` CLI and
``git-remote-rocaos`` use: a blob pinned by ``refs/rocaos/catalog`` (one per hash namespace) with
``HEAD <name>``, ``R <name>`` and ``T <tag id> <blob id>`` lines. The engine has no tag type, so
an annotated tag is kept as a blob, pinned together with its target.
"""

from __future__ import annotations

import hashlib
import os
import re
import shutil
import struct
import subprocess
import tempfile
import zlib
from dataclasses import dataclass, field
from typing import TYPE_CHECKING

from ._ffi import (
    RocaosCorruptionError,
    RocaosError,
    RocaosInvalidArgError,
    RocaosMissingDepError,
    RocaosNotFoundError,
)
from ._gitobj import header, headers, tree_entries

if TYPE_CHECKING:
    from .store import Store

_CATALOG = "refs/rocaos/catalog"
_ALGOS = ("sha1", "sha256")
_HEX_LEN = {"sha1": 40, "sha256": 64}
_PACK_TYPES = {"commit": 1, "tree": 2, "blob": 3, "tag": 4}


@dataclass(frozen=True, slots=True)
class GitImportResult:
    algo: str
    refs: dict[str, str]
    head: str | None
    objects: int
    objects_stored: int
    skipped_refs: tuple[str, ...]


@dataclass(frozen=True, slots=True)
class GitExportResult:
    algo: str
    refs: dict[str, str]
    head: str | None
    objects: int
    shallow: tuple[str, ...]
    """Commits whose parents are not exported."""


# ---------------------------------------------------------------------------
# Ref catalog
# ---------------------------------------------------------------------------


@dataclass
class _Catalog:
    head: str | None = None
    names: set[str] = field(default_factory=set)
    tags: dict[str, str] = field(default_factory=dict)

    @classmethod
    def load(cls, store: Store, algo: str) -> _Catalog:
        catalog = cls()
        try:
            oid = store.get_ref(_CATALOG, algo=algo)
        except RocaosNotFoundError:
            return catalog
        for line in store.get_object(oid).data.decode("utf-8", "replace").splitlines():
            match line.split(" "):
                case ["HEAD", name]:
                    catalog.head = name
                case ["R", name]:
                    catalog.names.add(name)
                case ["T", tag, blob]:
                    catalog.tags[tag] = blob
                case _:
                    raise RocaosCorruptionError("bad ref catalog line")
        return catalog

    def save(self, store: Store, algo: str) -> None:
        lines = [f"HEAD {self.head}"] if self.head else []
        lines += [f"R {name}" for name in sorted(self.names)]
        lines += [f"T {tag} {blob}" for tag, blob in sorted(self.tags.items())]
        oid = store.post_blob("".join(f"{line}\n" for line in lines).encode(), algo=algo)
        store.sync()  # what the catalog names has to be durable before the catalog
        store.cas_ref(_CATALOG, oid)
        store.sync()

    def refs(self, store: Store, algo: str) -> dict[str, str]:
        tag_of_blob = {blob: tag for tag, blob in self.tags.items()}
        out = {}
        for name in sorted(self.names):
            try:
                oid = store.get_ref(name, algo=algo)
            except RocaosNotFoundError:
                continue  # a name without a ref is ignored
            out[name] = tag_of_blob.get(oid, oid)
        return out


def _valid_ref_name(name: str) -> bool:
    return not (
        not name.startswith("refs/")
        or name.startswith("refs/rocaos/")
        or len(name.encode("utf-8", "surrogateescape")) > 1000
        or name.endswith(("/", ".", ".lock"))
        or any(s in name for s in ("..", "//", "@{"))
        or any(p.startswith(".") or p.endswith(".lock") for p in name.split("/"))
        or re.search(r"[\x00-\x20\x7f~^:?*\[\\]", name)
        or not name.isprintable()
    )


def _check_ref_name(name: str) -> None:
    if not _valid_ref_name(name):
        raise RocaosInvalidArgError(f"invalid ref name {name!r} (expected refs/...)")


def git_refs(store: Store, *, algo: str = "sha1") -> dict[str, str]:
    with store._lock:
        return _Catalog.load(store, algo).refs(store, algo)


def set_git_ref(store: Store, name: str, oid: str, expected_old: str | None = None) -> None:
    _check_ref_name(name)
    algo = next((a for a, n in _HEX_LEN.items() if len(oid) == n), None)
    if algo is None:
        raise RocaosInvalidArgError("object id must be 40 or 64 hex characters")
    with store._lock:
        catalog = _Catalog.load(store, algo)
        if name not in catalog.names:
            catalog.names.add(name)
            catalog.save(store, algo)
        if expected_old and expected_old.strip("0"):
            expected_old = catalog.tags.get(expected_old, expected_old)
        store.cas_ref(name, catalog.tags.get(oid, oid), expected_old)


# ---------------------------------------------------------------------------
# Running git
# ---------------------------------------------------------------------------


def _git_env() -> dict[str, str]:
    env = dict(os.environ)
    for name in ("GIT_DIR", "GIT_WORK_TREE", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"):
        env.pop(name, None)
    env["GIT_NO_REPLACE_OBJECTS"] = "1"
    return env


def _git_program() -> str:
    if os.path.isfile("/usr/bin/git"):
        return "/usr/bin/git"
    program = shutil.which("git")
    if not program:
        raise RocaosError("git is not installed")
    return program


def _git(directory: str, *args: str, data: bytes = b"", check: bool = True, stdout=subprocess.PIPE):
    command = [_git_program(), "-C", directory, *args]
    done = subprocess.run(
        command, input=data, stdout=stdout, stderr=subprocess.PIPE, env=_git_env(), check=False
    )
    if check and done.returncode != 0:
        message = done.stderr.decode("utf-8", "replace").strip()
        raise RocaosError(f"git {' '.join(args)} failed: {message}")
    return done


def _text(directory: str, *args: str) -> str:
    return os.fsdecode(_git(directory, *args).stdout).strip()


# ---------------------------------------------------------------------------
# Import
# ---------------------------------------------------------------------------


class _Objects:
    """``git cat-file --batch``."""

    def __init__(self, directory: str) -> None:
        self.process = subprocess.Popen(
            [_git_program(), "-C", directory, "cat-file", "--batch"],
            stdin=subprocess.PIPE,
            stdout=subprocess.PIPE,
            env=_git_env(),
        )

    def __enter__(self) -> _Objects:
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.process.stdin.close()
        self.process.stdout.close()
        self.process.wait()

    def get(self, oid: str) -> tuple[str, bytes]:
        self.process.stdin.write(oid.encode() + b"\n")
        self.process.stdin.flush()
        reply = self.process.stdout.readline().split()
        if len(reply) != 3:
            raise RocaosMissingDepError(f"object {oid} is not in the repository")
        size = int(reply[2])
        body = self.process.stdout.read(size + 1)
        if len(body) != size + 1:
            raise RocaosError("git cat-file ended early")
        return reply[1].decode(), body[:-1]


def _dependencies(kind: str, body: bytes, algo: str) -> list[str]:
    """What an object requires. Gitlinks name commits of other repositories."""
    if kind == "tree":
        entries = tree_entries(body, _HEX_LEN[algo] // 2)
        return [oid for mode, _, oid in entries if mode != "160000"]
    if kind == "commit":
        return [header(body, b"tree"), *headers(body, b"parent")]
    if kind == "tag":
        return [header(body, b"object")]
    return []


# One pack is held in memory whole, so larger imports post their objects one by one.
_MAX_BATCH_BYTES = 512 << 20


def _ingest_missing(
    store: Store, scratch: str, algo: str, catalog: _Catalog
) -> tuple[int, int | None]:
    """Ingests, as one pack, the objects of ``scratch`` that are not live in ``store``, and pins
    the annotated tags among them. Returns the objects of ``scratch`` and how many were new, or
    ``None`` for the latter, with nothing stored, if they do not fit one write batch."""
    listed = _git(scratch, "cat-file", "--batch-all-objects", "--batch-check").stdout
    entries = [line.decode().split() for line in listed.splitlines()]
    missing = [
        (oid, kind, int(size))
        for oid, kind, size in entries
        if store.head_object(catalog.tags.get(oid, oid)) != 1
    ]
    if not missing:
        return len(entries), 0
    if sum(size for _, _, size in missing) > _MAX_BATCH_BYTES:
        return len(entries), None
    names = "".join(f"{oid}\n" for oid, _, _ in missing).encode()
    pack = _git(
        scratch, "pack-objects", "--stdout", "--delta-base-offset", "-q", data=names
    ).stdout
    try:
        getattr(store, f"ingest_pack_{algo}")(pack)
    except RocaosInvalidArgError:  # over an engine batch limit; one by one reports anything else
        return len(entries), None

    tags = {oid for oid, kind, _ in missing if kind == "tag"}
    if tags:
        with _Objects(scratch) as objects:
            pending = sorted(tags)
            while pending:
                oid = pending[-1]
                if oid not in tags:
                    pending.pop()
                    continue
                body = objects.get(oid)[1]
                target = header(body, b"object")
                if target in tags:  # a tag of a tag: the inner one first
                    pending.append(target)
                    continue
                _pin_tag(store, oid, body, algo, catalog)
                tags.remove(pending.pop())
    return len(entries), len(missing)


def _pin_tag(store: Store, oid: str, body: bytes, algo: str, catalog: _Catalog) -> None:
    """Keeps the annotated tag ``oid`` as a blob, pinned together with its target."""
    target = header(body, b"object")
    blob = store.post_blob(body, algo=algo)
    store.cas_ref(f"refs/rocaos/tag/{oid}", blob)
    store.cas_ref(f"refs/rocaos/peel/{oid}", catalog.tags.get(target, target))
    catalog.tags[oid] = blob


def _import_objects(
    store: Store, source: _Objects, roots: list[str], algo: str, catalog: _Catalog
) -> int:
    """Stores the closure of ``roots``, dependencies first; returns how many were new."""
    stored = 0
    done: set[str] = set()
    stack: list[tuple[str, tuple[str, bytes] | None]] = [(oid, None) for oid in roots]
    while stack:
        oid, found = stack.pop()
        if oid in done:
            continue
        if found is None:
            if store.head_object(catalog.tags.get(oid, oid)) == 1:  # live, so is its closure
                done.add(oid)
                continue
            found = source.get(oid)
            stack.append((oid, found))
            stack.extend((dep, None) for dep in _dependencies(*found, algo) if dep not in done)
            continue
        kind, body = found
        raw = b"%s %d\0" % (kind.encode(), len(body)) + body
        if hashlib.new(algo, raw).hexdigest() != oid:
            raise RocaosCorruptionError(f"object {oid} does not match its id")
        if kind == "tag":
            _pin_tag(store, oid, body, algo, catalog)
        else:
            got = store.post_object(raw, algo=algo)
            if got != oid:
                raise RocaosCorruptionError(f"stored {oid} as {got}")
        done.add(oid)
        stored += 1
    return stored


def import_git_repo(store: Store, git_dir: str | os.PathLike[str]) -> GitImportResult:
    if store._in_batch:
        raise RocaosInvalidArgError("import_git_repo cannot run inside a write batch")
    source = os.fsdecode(git_dir)
    if not os.path.isdir(source):
        raise RocaosNotFoundError(f"not a directory: {source}")
    algo = _text(source, "rev-parse", "--show-object-format")
    if algo not in _ALGOS:
        raise RocaosInvalidArgError(f"unknown object format {algo!r}")
    if _text(source, "rev-parse", "--is-shallow-repository") == "true":
        raise RocaosMissingDepError(
            "shallow repositories cannot be imported: the store requires the parents of a new commit"
        )
    listed = _text(source, "for-each-ref", "--format=%(objectname) %(refname)")
    refs, skipped = {}, []
    for line in listed.splitlines():
        oid, name = line.split(" ", 1)
        if _valid_ref_name(name):
            refs[name] = oid
        else:
            skipped.append(name)
    symbolic = _git(source, "symbolic-ref", "-q", "HEAD", check=False)
    head = os.fsdecode(symbolic.stdout).strip() or None

    roots = list(dict.fromkeys(refs.values()))
    with tempfile.TemporaryDirectory(prefix="rocaos_import_") as scratch:
        # One verified pack of everything reachable, read through a scratch repository.
        _git(scratch, "init", "-q", "--bare", f"--object-format={algo}")
        with tempfile.TemporaryFile(dir=scratch) as pack:
            _git(
                source, "pack-objects", "--revs", "--stdout", "--delta-base-offset", "-q",
                data="".join(f"{oid}\n" for oid in roots).encode(), stdout=pack,
            )
            if roots:
                pack.seek(0)
                command = [_git_program(), "-C", scratch, "index-pack", "--strict", "--stdin"]
                done = subprocess.run(
                    command, stdin=pack, capture_output=True, env=_git_env(), check=False
                )
                if done.returncode != 0:
                    message = done.stderr.decode("utf-8", "replace").strip()
                    raise RocaosCorruptionError(f"git index-pack --strict failed: {message}")
        with store._lock:
            catalog = _Catalog.load(store, algo)
            total, stored = _ingest_missing(store, scratch, algo, catalog)
            if stored is None:
                with _Objects(scratch) as objects:
                    stored = _import_objects(store, objects, roots, algo, catalog)
            catalog.names.update(refs)
            if head in refs:
                catalog.head = head
            catalog.save(store, algo)
            for name, oid in refs.items():
                store.cas_ref(name, catalog.tags.get(oid, oid))
            store.sync()
    return GitImportResult(
        algo=algo,
        refs=refs,
        head=head if head in refs else None,
        objects=total,
        objects_stored=stored,
        skipped_refs=tuple(skipped),
    )


# ---------------------------------------------------------------------------
# Export
# ---------------------------------------------------------------------------


class _PackWriter:
    """A pack v2 without deltas, spooled to a file."""

    def __init__(self, file, algo: str) -> None:
        self.file = file
        self.algo = algo
        self.count = 0
        file.write(b"PACK" + struct.pack(">II", 2, 0))

    def add(self, kind: str, body: bytes) -> None:
        size = len(body)
        byte = (_PACK_TYPES[kind] << 4) | (size & 15)
        size >>= 4
        head = bytearray()
        while size:
            head.append(byte | 0x80)
            byte = size & 0x7F
            size >>= 7
        head.append(byte)
        self.file.write(head)
        self.file.write(zlib.compress(body))
        self.count += 1

    def finish(self) -> None:
        self.file.seek(8)
        self.file.write(struct.pack(">I", self.count))
        self.file.seek(0)
        digest = hashlib.new(self.algo)
        while chunk := self.file.read(1 << 20):
            digest.update(chunk)
        self.file.write(digest.digest())
        self.file.seek(0)


def _export_objects(
    store: Store, roots: list[str], algo: str, catalog: _Catalog, pack: _PackWriter
) -> set[str]:
    """Writes the closure of ``roots`` into ``pack``; returns the shallow boundary commits."""
    shallow = store.get_commit_horizon().shallow
    seen: set[str] = set()
    pruned: set[str] = set()
    boundary: set[str] = set()
    # (object, the commit it is a parent of)
    stack: list[tuple[str, str | None]] = [(oid, None) for oid in roots]
    while stack:
        oid, child = stack.pop()
        if oid in pruned and child:
            boundary.add(child)
            continue
        if oid in seen and oid not in pruned:
            continue
        seen.add(oid)
        try:
            if blob := catalog.tags.get(oid):
                kind, body = "tag", store.get_object(blob).data
            else:
                found = store.get_object(oid)
                kind, body = found.kind, found.data
        except RocaosNotFoundError:
            if shallow and child:
                pruned.add(oid)
                boundary.add(child)
                continue
            raise RocaosCorruptionError(f"referenced object {oid} is missing") from None
        parents = headers(body, b"parent") if kind == "commit" else []
        stack.extend(
            (dep, oid if dep in parents else None) for dep in _dependencies(kind, body, algo)
        )
        pack.add(kind, body)
    return boundary


def export_git_repo(
    store: Store, dest_bare_dir: str | os.PathLike[str], *, algo: str | None = None,
    verify: bool = True,
) -> GitExportResult:
    dest = os.fsdecode(dest_bare_dir)
    if os.path.lexists(dest) and (not os.path.isdir(dest) or os.listdir(dest)):
        raise RocaosInvalidArgError(f"{dest} exists and is not an empty directory")
    with store._lock:
        candidates = (algo,) if algo else _ALGOS
        catalogs = {a: _Catalog.load(store, a) for a in candidates}
        refs_of = {a: c.refs(store, a) for a, c in catalogs.items()}
        present = [a for a in candidates if refs_of[a]]
        if len(present) > 1:
            raise RocaosInvalidArgError("the store has refs of both formats; pass algo=")
        algo = present[0] if present else candidates[0]
        catalog, refs = catalogs[algo], refs_of[algo]
        branches = [n for n in refs if n.startswith("refs/heads/")]
        preferred = [catalog.head, "refs/heads/main", "refs/heads/master", *branches]
        head = next((n for n in preferred if n in branches), None)

        os.makedirs(dest, exist_ok=True)
        _git(dest, "init", "-q", "--bare", f"--object-format={algo}")
        with tempfile.TemporaryFile() as file:
            pack = _PackWriter(file, algo)
            roots = list(dict.fromkeys(refs.values()))
            boundary = sorted(_export_objects(store, roots, algo, catalog, pack))
            if boundary:
                with open(os.path.join(dest, "shallow"), "w", encoding="ascii") as out:
                    out.write("".join(f"{oid}\n" for oid in boundary))
            if pack.count:
                pack.finish()
                command = [_git_program(), "-C", dest, "index-pack", "--strict", "--stdin"]
                done = subprocess.run(
                    command, stdin=file, capture_output=True, env=_git_env(), check=False
                )
                if done.returncode != 0:
                    message = done.stderr.decode("utf-8", "replace").strip()
                    raise RocaosCorruptionError(f"git index-pack --strict failed: {message}")
    updates = "".join(f"create {name} {oid}\n" for name, oid in refs.items())
    _git(dest, "update-ref", "--stdin", data=updates.encode("utf-8", "surrogateescape"))
    if head:
        _git(dest, "symbolic-ref", "HEAD", head)
    if verify:
        _git(dest, "fsck", "--full")
        listed = _text(dest, "for-each-ref", "--format=%(objectname) %(refname)")
        got = {name: oid for oid, name in (line.split(" ", 1) for line in listed.splitlines())}
        if got != refs:
            raise RocaosCorruptionError("the exported refs differ from the store's")
    return GitExportResult(algo, refs, head, pack.count, tuple(boundary))
