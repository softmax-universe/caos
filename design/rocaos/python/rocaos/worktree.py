"""Workspace <-> working directory: ``sync_from_dir`` and ``materialize_to_dir``.

A stat cache in ``<dir>/.rocaos-sync/python-index.json`` spares unchanged files from being read
again. As in Git, a cached entry is only trusted if the file's timestamps were already in the
past of the filesystem clock when the file was examined.
"""

from __future__ import annotations

import contextlib
import hashlib
import json
import os
import secrets
import stat
import tempfile
import time
from dataclasses import dataclass
from typing import TYPE_CHECKING

from ._ffi import (
    RocaosCorruptionError,
    RocaosError,
    RocaosInvalidArgError,
    RocaosNotFoundError,
)
from ._gitobj import header, tree_entries
from ._ignore import Rules, ignored

if TYPE_CHECKING:
    from .store import Workspace

_STATE_DIR = ".rocaos-sync"
_INDEX = "python-index.json"
_RESERVED = (".git", _STATE_DIR)
_GITLINK = "160000"
_SYMLINK = "120000"

type Leaves = dict[str, tuple[str, str]]
"""Path to ``(mode, oid)``."""


@dataclass(frozen=True, slots=True)
class SyncResult:
    added: int
    modified: int
    deleted: int
    unchanged: int
    hashed: int
    """Files whose content had to be read and hashed."""


@dataclass(frozen=True, slots=True)
class MaterializeResult:
    written: int
    deleted: int
    unchanged: int
    hashed: int


# ---------------------------------------------------------------------------
# Trees
# ---------------------------------------------------------------------------


def _peel(store, oid: str):
    obj = store.get_object(oid)
    while obj.kind != "tree":
        if obj.kind == "commit":
            obj = store.get_object(header(obj.data, b"tree"))
        elif obj.kind == "tag":
            obj = store.get_object(header(obj.data, b"object"))
        else:
            raise RocaosInvalidArgError(f"{oid} does not name a tree")
    return obj


def subtree(store, oid: str, path: str) -> str:
    tree = _peel(store, oid)
    for part in path.split("/"):
        entries = tree_entries(tree.data, len(tree.oid) // 2)
        found = [o for mode, name, o in entries if mode == "40000" and name == os.fsencode(part)]
        if not found:
            raise RocaosNotFoundError(f"no directory {path!r} in {oid}")
        tree = store.get_object(found[0])
    return tree.oid


def tree_leaves(store, oid: str) -> Leaves:
    """Every file, symlink and gitlink below a tree, commit or tag."""
    obj = _peel(store, oid)
    leaves: Leaves = {}
    stack = [("", obj)]
    while stack:
        prefix, tree = stack.pop()
        for mode, name, child in tree_entries(tree.data, len(tree.oid) // 2):
            path = prefix + os.fsdecode(name)
            if mode == "40000":
                stack.append((path + "/", store.get_object(child)))
            else:
                leaves[path] = (mode, child)
    return leaves


def _parents(path: str):
    """``a``, ``a/b`` for ``a/b/c``."""
    at = path.find("/")
    while at >= 0:
        yield path[:at]
        at = path.find("/", at + 1)


def _apply(workspace: Workspace, current: Leaves, removals: list[str], upserts: Leaves) -> None:
    """Turns ``current`` (the workspace's content, updated in place) into the wanted content.
    A mount that has to change is first replaced by the same files as direct entries."""

    def flatten(path: str) -> bool:
        for prefix in [*_parents(path), path]:
            try:
                workspace.unmount(prefix)
            except (RocaosNotFoundError, RocaosInvalidArgError):
                continue
            below = prefix + "/"
            for name, (mode, oid) in current.items():
                if name.startswith(below):
                    workspace.put_oid(name, oid, mode)
            return True
        return False

    for path in removals:
        try:
            workspace.delete(path)
        except RocaosNotFoundError:
            if not flatten(path):
                raise
            workspace.delete(path)
        del current[path]
    for path, (mode, oid) in upserts.items():
        try:
            workspace.put_oid(path, oid, mode)
        except RocaosInvalidArgError:
            if not flatten(path):
                raise
            workspace.put_oid(path, oid, mode)
        current[path] = (mode, oid)


def load_tree(workspace: Workspace, oid: str) -> int:
    """Makes the workspace's content that of a tree, commit or tag; returns the file count."""
    store = workspace._store
    with store._lock:
        wanted = tree_leaves(store, oid)
        current = tree_leaves(store, workspace.checkpoint())
        removals = [p for p in current if p not in wanted]
        upserts = {p: v for p, v in wanted.items() if current.get(p) != v}
        _apply(workspace, current, removals, upserts)
    return len(wanted)


# ---------------------------------------------------------------------------
# Stat cache
# ---------------------------------------------------------------------------


def _key(st: os.stat_result) -> list[int]:
    return [st.st_size, st.st_mtime_ns, st.st_ctime_ns, st.st_ino, st.st_dev]


class _Index:
    def __init__(self, root: str, algo: str) -> None:
        self.directory = os.path.join(root, _STATE_DIR)
        self.algo = algo
        try:
            os.mkdir(self.directory)
        except FileExistsError:
            if not stat.S_ISDIR(os.lstat(self.directory).st_mode):
                raise RocaosInvalidArgError(f"{self.directory} is not a directory") from None
        self.old: dict[str, list] = {}
        with contextlib.suppress(OSError, ValueError, KeyError, TypeError, AttributeError):
            with open(os.path.join(self.directory, _INDEX), encoding="utf-8") as file:
                saved = json.load(file)
            if saved["algo"] == algo:
                self.old = dict(saved["files"])
        self.new: dict[str, list] = {}
        self.now = self._tick()

    def _clock(self) -> int:
        """The filesystem's current timestamp."""
        fd, path = tempfile.mkstemp(dir=self.directory)
        try:
            return os.fstat(fd).st_mtime_ns
        finally:
            os.close(fd)
            os.unlink(path)

    def _tick(self) -> int:
        """Waits (briefly) for the filesystem clock to advance, so that files changed before
        this call can be told from files changed after it."""
        first = now = self._clock()
        deadline = time.monotonic() + 0.05
        while now <= first and time.monotonic() < deadline:
            time.sleep(0.001)
            now = self._clock()
        return now

    def refresh(self) -> None:
        self.now = self._tick()

    def lookup(self, path: str, st: os.stat_result) -> tuple[str, str] | None:
        """``(mode, oid)`` if the file is known to be unchanged."""
        entry = self.old.get(path)
        if isinstance(entry, list) and len(entry) == 3 and entry[2] == _key(st):
            return entry[0], entry[1]
        return None

    def record(self, path: str, st: os.stat_result, mode: str, oid: str) -> None:
        if max(st.st_mtime_ns, st.st_ctime_ns) < self.now:
            self.new[path] = [mode, oid, _key(st)]
        else:
            self.new[path] = [mode, oid, None]  # tracked, but to be hashed again

    def save(self) -> None:
        fd, path = tempfile.mkstemp(dir=self.directory)
        with open(fd, "w", encoding="utf-8") as file:
            json.dump({"algo": self.algo, "files": self.new}, file)
        os.replace(path, os.path.join(self.directory, _INDEX))


def _disk_mode(st: os.stat_result) -> str:
    if stat.S_ISLNK(st.st_mode):
        return _SYMLINK
    return "100755" if st.st_mode & stat.S_IXUSR else "100644"


def _read(path: str, st: os.stat_result) -> bytes:
    if stat.S_ISLNK(st.st_mode):
        return os.fsencode(os.readlink(path))
    with open(os.open(path, os.O_RDONLY | os.O_NOFOLLOW), "rb") as file:
        return file.read()


def _scandir(path: str) -> list[os.DirEntry[str]]:
    with os.scandir(path) as entries:
        return sorted(entries, key=lambda e: e.name)


def _is_file(entry: os.DirEntry[str]) -> bool:
    return entry.is_symlink() or entry.is_file(follow_symlinks=False)


# ---------------------------------------------------------------------------
# Directory -> workspace
# ---------------------------------------------------------------------------


def sync_from_dir(
    workspace: Workspace, path: str | os.PathLike[str], *, ignore_git: bool = True
) -> SyncResult:
    store = workspace._store
    root = os.fsdecode(path)
    if not os.path.isdir(root):
        raise RocaosNotFoundError(f"not a directory: {root}")
    with store._lock:
        current = tree_leaves(store, workspace.checkpoint())
        index = _Index(root, workspace.algo)
        tracked_dirs = {parent for name in current for parent in _parents(name)}
        wanted: Leaves = {}
        hashed = 0

        def add_file(name: str, full: str) -> None:
            nonlocal hashed
            st = os.lstat(full)
            mode = _disk_mode(st)
            cached = index.lookup(name, st)
            oid = cached[1] if cached else None
            # A cached id may be of an object this store has never seen.
            if oid and current.get(name, ("", ""))[1] != oid and not store.head_object(oid) == 1:
                oid = None
            if oid is None:
                oid = store.post_blob(_read(full, st), algo=workspace.algo)
                hashed += 1
            wanted[name] = (mode, oid)
            index.record(name, st, mode, oid)

        def walk(directory: str, prefix: str, rules: list[Rules], excluded: bool) -> None:
            entries = _scandir(directory)
            if ignore_git:
                for entry in entries:
                    if entry.name == ".gitignore" and entry.is_file(follow_symlinks=False):
                        with open(entry.path, "rb") as file:
                            rules = [*rules, Rules(prefix, file.read())]
            for entry in entries:
                if entry.name.lower() in _RESERVED:
                    continue
                name = prefix + entry.name
                is_dir = entry.is_dir(follow_symlinks=False)
                if is_dir and current.get(name, ("", ""))[0] == _GITLINK:
                    wanted[name] = current[name]
                    continue
                # Nothing below an ignored directory can be re-included.
                skip = excluded or ignored(rules, name, is_dir)
                if is_dir:
                    if not skip or name in tracked_dirs:
                        walk(entry.path, name + "/", rules, skip)
                elif _is_file(entry) and (not skip or name in current):
                    add_file(name, entry.path)

        walk(root, "", [], False)
        removals = [p for p in current if p not in wanted]
        upserts = {p: v for p, v in wanted.items() if current.get(p) != v}
        added = sum(p not in current for p in upserts)
        result = SyncResult(
            added=added,
            modified=len(upserts) - added,
            deleted=len(removals),
            unchanged=len(wanted) - len(upserts),
            hashed=hashed,
        )
        _apply(workspace, current, removals, upserts)
        index.save()
    return result


# ---------------------------------------------------------------------------
# Workspace -> directory
# ---------------------------------------------------------------------------


def _check_paths(leaves: Leaves) -> None:
    """Refuses, before anything is written, names that could leave the directory or damage
    Git's or our own metadata."""
    directories = set()
    for path, (mode, _) in leaves.items():
        for part in path.split("/"):
            if part in ("", ".", "..") or "\0" in part or part.lower() in _RESERVED:
                raise RocaosInvalidArgError(f"refusing to check out the path {path!r}")
        if mode not in ("100644", "100755", _SYMLINK, _GITLINK):
            raise RocaosInvalidArgError(f"unsupported mode {mode} of {path!r}")
        directories.update(_parents(path))
    for path in directories & leaves.keys():
        raise RocaosCorruptionError(f"{path!r} is both a file and a directory")


def _write_atomic(full: str, mode: str, data: bytes) -> None:
    directory = os.path.dirname(full)
    temporary = os.path.join(directory, f".rocaos-tmp-{secrets.token_hex(8)}")
    try:
        if mode == _SYMLINK:
            os.symlink(os.fsdecode(data), temporary)
        else:
            fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o600)
            with open(fd, "wb") as file:
                file.write(data)
                os.fchmod(fd, 0o755 if mode == "100755" else 0o644)
        os.replace(temporary, full)
    finally:
        with contextlib.suppress(FileNotFoundError):
            os.unlink(temporary)


class _Checkout:
    def __init__(self, workspace: Workspace, root: str, delete_extra: bool) -> None:
        self.store = workspace._store
        self.algo = workspace.algo
        self.root = root
        self.delete_extra = delete_extra
        self.leaves = tree_leaves(self.store, workspace.checkpoint())
        _check_paths(self.leaves)
        self.directories = {parent for name in self.leaves for parent in _parents(name)}
        os.makedirs(root, exist_ok=True)
        self.index = _Index(root, self.algo)
        self.deleted = self.unchanged = self.hashed = 0
        self.written: list[str] = []

    def full(self, name: str) -> str:
        return os.path.join(self.root, *name.split("/"))

    def rules_for(self, directory: str, prefix: str) -> Rules | None:
        """The ``.gitignore`` of a directory as it will be, else as it is."""
        leaf = self.leaves.get(prefix + ".gitignore")
        if leaf and leaf[0] in ("100644", "100755"):
            return Rules(prefix, self.store.get_object(leaf[1]).data)
        path = os.path.join(directory, ".gitignore")
        if not leaf and os.path.isfile(path) and not os.path.islink(path):
            with open(path, "rb") as file:
                return Rules(prefix, file.read())
        return None

    def clean(self, directory: str, prefix: str, rules: list[Rules], excluded: bool) -> None:
        """Deletes what the workspace does not have. Ignored files are kept unless an earlier
        sync tracked them, and nested repositories are left alone."""
        if own := self.rules_for(directory, prefix):
            rules = [*rules, own]
        for entry in _scandir(directory):
            if entry.name.lower() in _RESERVED:
                continue
            name = prefix + entry.name
            is_dir = entry.is_dir(follow_symlinks=False)
            leaf = self.leaves.get(name)
            if leaf and (leaf[0] == _GITLINK or not is_dir):
                continue
            skip = excluded or ignored(rules, name, is_dir)
            if is_dir:
                wanted = name in self.directories
                if not wanted:
                    if os.path.lexists(os.path.join(entry.path, ".git")):
                        continue
                    if skip and not any(p.startswith(name + "/") for p in self.index.old):
                        continue
                self.clean(entry.path, name + "/", rules, skip)
                if not wanted:
                    with contextlib.suppress(OSError):
                        os.rmdir(entry.path)
            elif not skip or name in self.index.old:
                os.unlink(entry.path)
                self.deleted += 1

    def remove_obstacle(self, name: str, st: os.stat_result) -> None:
        """A non-directory where a directory has to be."""
        cached = self.index.lookup(name, st)
        if not (self.delete_extra or cached):
            raise RocaosError(f"{self.full(name)} is in the way; use delete_extra=True")
        os.unlink(self.full(name))
        self.deleted += 1

    def make_directory(self, name: str) -> None:
        for part in [*_parents(name), name]:
            full = self.full(part)
            try:
                st = os.lstat(full)
            except FileNotFoundError:
                os.mkdir(full)
                continue
            if not stat.S_ISDIR(st.st_mode):  # never write through a symlink
                self.remove_obstacle(part, st)
                os.mkdir(full)

    def checkout(self, name: str, mode: str, oid: str) -> None:
        if mode == _GITLINK:
            self.make_directory(name)
            self.index.new.pop(name, None)
            return
        if "/" in name:
            self.make_directory(name.rsplit("/", 1)[0])
        full = self.full(name)
        try:
            st = os.lstat(full)
        except FileNotFoundError:
            st = None
        if st and stat.S_ISDIR(st.st_mode):
            try:
                os.rmdir(full)
            except OSError:
                raise RocaosError(f"{full} is a directory with other files in it") from None
        elif st and (stat.S_ISREG(st.st_mode) or stat.S_ISLNK(st.st_mode)):
            if self.matches(name, full, st, mode, oid):
                self.index.record(name, st, mode, oid)
                self.unchanged += 1
                return
        _write_atomic(full, mode, self.store.get_object(oid).data)
        self.written.append(name)

    def matches(self, name: str, full: str, st: os.stat_result, mode: str, oid: str) -> bool:
        if cached := self.index.lookup(name, st):
            return cached == (mode, oid)
        if _disk_mode(st) != mode:
            return False
        if mode != _SYMLINK and stat.S_IMODE(st.st_mode) not in (0o644, 0o755):
            return False
        data = _read(full, st)
        self.hashed += 1
        return hashlib.new(self.algo, b"blob %d\0" % len(data) + data).hexdigest() == oid

    def run(self) -> MaterializeResult:
        if self.delete_extra:
            self.clean(self.root, "", [], False)
        for name, (mode, oid) in sorted(self.leaves.items()):
            self.checkout(name, mode, oid)
        self.index.refresh()
        for name in self.written:
            mode, oid = self.leaves[name]
            self.index.record(name, os.lstat(self.full(name)), mode, oid)
        self.index.save()
        return MaterializeResult(len(self.written), self.deleted, self.unchanged, self.hashed)


def materialize_to_dir(
    workspace: Workspace, path: str | os.PathLike[str], *, delete_extra: bool = False
) -> MaterializeResult:
    with workspace._store._lock:
        return _Checkout(workspace, os.fsdecode(path), delete_extra).run()
