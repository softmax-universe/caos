"""``Store``, ``Reader`` and ``Workspace``: the Pythonic API over ``librocaos.so``.

Thread safety: the C engine has a single writer, so every ``Store`` call (including all
``Workspace`` calls) is serialized by a per-store lock and a ``Store`` may be shared between
threads. ``Reader`` reads take no lock and run in parallel, with the GIL released.
"""

from __future__ import annotations

import contextlib
import ctypes
import os
import threading
from collections.abc import Iterable, Iterator
from dataclasses import dataclass
from enum import IntEnum

from . import _ffi, gitrepo, worktree
from ._ffi import RocaosCorruptionError, RocaosError, RocaosInvalidArgError
from ._local import LocalQueries, SnapshotRefs

_HEX_LEN = {"sha1": 40, "sha256": 64}
_KINDS = ("blob", "tree", "commit")

type StrPath = str | bytes | os.PathLike[str] | os.PathLike[bytes]


class HeadStatus(IntEnum):
    """Result of ``head_object``. Only ``MISSING`` is false."""

    MISSING = 0
    LIVE = 1
    TOMBSTONED = 2


@dataclass(frozen=True, slots=True)
class GitObject:
    oid: str
    kind: str
    """``"blob"``, ``"tree"`` or ``"commit"``."""
    raw: bytes
    """The canonical ``<type> <size>\\0<content>`` serialization."""

    @property
    def data(self) -> bytes:
        """The content without the Git header."""
        return self.raw[self.raw.index(0) + 1 :]


@dataclass(frozen=True, slots=True)
class PackIngestInfo:
    object_count: int
    """Entries of the ingested pack."""
    tag_count: int
    """Annotated tags among them, stored as blobs."""


@dataclass(frozen=True, slots=True)
class CompactionStats:
    segments_evaluated: int
    segments_compacted: int
    records_evacuated: int
    bytes_copied_forward: int
    bytes_reclaimed_on_disk: int


@dataclass(frozen=True, slots=True)
class RecoveryInfo:
    had_truncation: bool
    used_index_snapshot: bool
    snapshot_fallback_used: bool
    active_seg_id: int
    active_segment_count: int
    wal_records_replayed: int


@dataclass(frozen=True, slots=True)
class CommitHorizon:
    depth: int
    """Parent edges kept behind branch tips; 0 is unlimited."""
    shallow: bool
    """True if a horizon was ever set, so parents may be missing."""


@dataclass(frozen=True, slots=True)
class ReconcileResult:
    added: int
    removed: int


@dataclass(frozen=True, slots=True)
class ScrubFinding:
    segment_id: int
    offset: int
    oid_hex: str | None
    failure_kind: str


@dataclass(frozen=True, slots=True)
class ScrubReport:
    segments_checked: int
    ridx_checked: int
    records_verified: int
    cells_verified: int
    findings: tuple[ScrubFinding, ...]

    @property
    def is_clean(self) -> bool:
        return not self.findings


@dataclass(frozen=True, slots=True)
class BackupStats:
    files_linked: int
    files_copied: int
    bytes_linked: int
    bytes_copied: int
    active_segment_id: int
    active_segment_bytes: int
    cells_count: int


# ---------------------------------------------------------------------------
# Argument conversion. ctypes would silently cut strings at NUL and wrap integers.
# ---------------------------------------------------------------------------


@dataclass(frozen=True, slots=True)
class RefEntry:
    name: str
    algo: str
    target: str


@dataclass(frozen=True, slots=True)
class DoctorSegment:
    id: int
    bytes: int
    live_bytes: int
    tombstoned_bytes: int
    dead_bytes: int
    cold: bool


@dataclass(frozen=True, slots=True)
class DoctorReport:
    """:meth:`Reader.doctor`: health and space use as of the reader's open."""

    healthy: bool
    live_objects: int
    tombstoned_objects: int
    reclaimed_objects: int
    cold_tier_objects: int
    wal_segments: int
    wal_tail_frames: int
    wal_bytes: int
    cells_bytes: int
    cells_allocated_bytes: int
    cells_reclaimable_bytes: int
    commit_horizon: int
    would_tombstone: int
    tombstoned_unreachable: int
    segments_compactable: int
    reclaimable_bytes: int
    index_snapshot: bool
    shallow: bool
    segments: tuple[DoctorSegment, ...]
    scrub: ScrubReport | None
    errors: tuple[str, ...]


def _cstr(value: str | bytes, what: str) -> bytes:
    if isinstance(value, str):
        value = value.encode("utf-8", "surrogateescape")
    elif not isinstance(value, bytes):
        raise TypeError(f"{what} must be str or bytes, not {type(value).__name__}")
    if b"\0" in value:
        raise RocaosInvalidArgError(f"{what} contains a NUL byte")
    return value


def _buffer(data: bytes | bytearray | memoryview) -> bytes:
    return data if type(data) is bytes else memoryview(data).tobytes()


def _int(value: int, what: str, bits: int = 32) -> int:
    if not -(1 << (bits - 1)) <= value < 1 << (bits - 1):
        raise RocaosInvalidArgError(f"{what} is out of range")
    return value


def _check_algo(algo: str) -> str:
    if algo not in _HEX_LEN:
        raise RocaosInvalidArgError(f"algo must be 'sha1' or 'sha256', not {algo!r}")
    return algo


def _algo_of(oid: str) -> str:
    for algo, length in _HEX_LEN.items():
        if len(oid) == length:
            return algo
    raise RocaosInvalidArgError(f"object id must be 40 or 64 hex characters, not {len(oid)}")


def _oid(oid: str, algo: str) -> bytes:
    if len(oid) != _HEX_LEN[algo]:
        raise RocaosInvalidArgError(f"{algo} object id must be {_HEX_LEN[algo]} hex characters")
    return _cstr(oid, "object id")


def _hex_out() -> ctypes.Array[ctypes.c_char]:
    return ctypes.create_string_buffer(65)


def _take_buffer(lib: ctypes.CDLL, function, *args, extra=()) -> tuple[int, bytes]:
    """Calls ``function(*args, &buf, &len, *extra)``, copies the result and always frees it."""
    buf = ctypes.c_void_p()
    length = ctypes.c_size_t()
    try:
        rc = function(*args, ctypes.byref(buf), ctypes.byref(length), *extra)
        data = ctypes.string_at(buf, length.value) if rc >= 0 and buf else b""
        return rc, data
    finally:
        if buf:
            lib.rocaos_free_buffer(buf)


def _scrub_report(raw: _ffi.ScrubReportStruct) -> ScrubReport:
    """Copies a C scrub report, which the caller still owns."""
    items: list[ScrubFinding] = []
    if raw.findings and raw.finding_count:
        for i in range(raw.finding_count):
            entry = raw.findings[i]
            oid = entry.oid_hex.decode("utf-8", "replace")
            items.append(
                ScrubFinding(
                    segment_id=entry.seg_id,
                    offset=entry.offset,
                    oid_hex=oid or None,
                    failure_kind=entry.failure_kind.decode("utf-8", "replace"),
                )
            )
    return ScrubReport(
        segments_checked=raw.segments_checked,
        ridx_checked=raw.ridx_checked,
        records_verified=raw.records_verified,
        cells_verified=raw.cells_verified,
        findings=tuple(items),
    )


def _run_scrub(lib: ctypes.CDLL, fn_name: str, arg: object) -> tuple[int, ScrubReport]:
    raw = _ffi.ScrubReportStruct()
    try:
        rc = getattr(lib, fn_name)(arg, ctypes.byref(raw))
        report = _scrub_report(raw)
    finally:
        lib.rocaos_scrub_report_free(ctypes.byref(raw))
    if rc < 0 and (not report.findings or rc != RocaosCorruptionError.code):
        raise _ffi.error_for(rc, lib.rocaos_last_error(), fn_name)
    return rc, report


def scrub_dir(path: StrPath) -> ScrubReport:
    """Read-only online scrub of a store directory without taking a writer lock or mutating disk."""
    directory = _cstr(os.fsencode(path), "path")
    lib = _ffi.load()
    _, report = _run_scrub(lib, "rocaos_scrub_dir", directory)
    return report


# ---------------------------------------------------------------------------
# Store
# ---------------------------------------------------------------------------


class Store(LocalQueries):
    """A writable RoCAOS store directory. Create it with :meth:`open`.

    One writer per directory: a second :meth:`open`, in any process, raises
    :class:`~rocaos.RocaosLockedError`. A forked child cannot use its parent's ``Store``.
    """

    def __init__(self, lib: ctypes.CDLL, handle: int) -> None:
        self._lib = lib
        self._handle: int | None = handle
        self._pid = os.getpid()
        self._lock = threading.RLock()
        self._saw_corruption = False
        self._in_batch = False

    @classmethod
    def open(
        cls,
        path: StrPath,
        *,
        max_segment_bytes: int = 0,
        max_wal_segment_bytes: int = 0,
        grace_epochs: int = 2,
        sync_every_commit: bool = True,
    ) -> Store:
        """Opens or creates the store at ``path``. A size of 0 means the library default."""
        directory = _cstr(os.fsencode(path), "path")
        segment = _int(max_segment_bytes, "max_segment_bytes", 64)
        wal = _int(max_wal_segment_bytes, "max_wal_segment_bytes", 64)
        grace = _int(grace_epochs, "grace_epochs")
        lib = _ffi.load()
        handle = ctypes.c_void_p()
        rc = lib.rocaos_open(directory, grace, segment, int(sync_every_commit), ctypes.byref(handle))
        if rc < 0:
            raise _ffi.error_for(rc, lib.rocaos_last_error(), "rocaos_open")
        store = cls(lib, handle.value)
        if wal:
            try:
                store._call("rocaos_set_max_wal_segment_bytes", wal)
            except BaseException:
                store.close(write_snapshot=False)
                raise
        return store

    @property
    def closed(self) -> bool:
        return self._handle is None

    def close(self, *, write_snapshot: bool = True) -> None:
        """Flushes and releases the store; safe to call twice.

        No ``index.snap`` is written if this handle has reported corruption, so that damaged
        files stay as they were found. Open readers stay usable.
        """
        with self._lock:
            handle, self._handle = self._handle, None
            if handle is None or os.getpid() != self._pid:
                return
            snapshot = write_snapshot and not self._saw_corruption
            rc = self._lib.rocaos_close(handle, int(snapshot))
            if rc < 0:
                raise _ffi.error_for(rc, self._lib.rocaos_last_error(), "rocaos_close")

    def __enter__(self) -> Store:
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.close()

    def __del__(self) -> None:
        if getattr(self, "_handle", None) is not None:
            with contextlib.suppress(Exception):
                self.close(write_snapshot=False)

    # -- queries (LocalQueries) ----------------------------------------------

    @contextlib.contextmanager
    def _queries(self) -> Iterator[Store]:
        with self._lock:  # no write or GC while a query runs
            self._live_handle()
            yield self

    def _workspace_tree(self, store: Store, workspace: Workspace | str) -> str:
        """Publishes the workspace's tree objects (no ref), as ``rocaos archive`` does."""
        if isinstance(workspace, Workspace):
            if workspace._store is not self:
                raise RocaosInvalidArgError("workspaces belong to different stores")
            return workspace.checkpoint()
        try:
            return self.workspace(workspace).checkpoint()
        except RocaosInvalidArgError:  # not in the SHA-1 namespace
            return self.workspace(workspace, algo="sha256").checkpoint()

    # -- call plumbing -------------------------------------------------------

    def _live_handle(self) -> int:
        """The store handle. The caller holds ``self._lock``."""
        if self._handle is None:
            raise RocaosInvalidArgError("store is closed")
        if os.getpid() != self._pid:
            raise RocaosError("a forked child cannot use its parent's Store")
        return self._handle

    def _raise(self, rc: int, name: str) -> None:
        if rc == RocaosCorruptionError.code and name != "rocaos_workspace_iblt_reconcile":
            self._saw_corruption = True
        raise _ffi.error_for(rc, self._lib.rocaos_last_error(), name)

    def _call(self, name: str, *args: object) -> int:
        with self._lock:
            rc = getattr(self._lib, name)(self._live_handle(), *args)
            if rc < 0:
                self._raise(rc, name)
            return rc

    def _call_buffer(self, name: str, *args: object, extra: tuple = ()) -> bytes:
        with self._lock:
            function = getattr(self._lib, name)
            rc, data = _take_buffer(self._lib, function, self._live_handle(), *args, extra=extra)
            if rc < 0:
                self._raise(rc, name)
            return data

    # -- Git objects and refs ------------------------------------------------

    def post_object(self, raw: bytes | bytearray | memoryview, *, algo: str = "sha1") -> str:
        """Stores a serialized ``<type> <size>\\0<content>`` object and returns its hex id."""
        data = _buffer(raw)
        out = _hex_out()
        self._call(f"rocaos_post_object_{_check_algo(algo)}", data, len(data), out)
        return out.value.decode("ascii")

    def post_blob(self, data: bytes | bytearray | memoryview, *, algo: str = "sha1") -> str:
        body = _buffer(data)
        return self.post_object(b"blob %d\0" % len(body) + body, algo=algo)

    # -- write batches and packs ---------------------------------------------

    @contextlib.contextmanager
    def write_batch(self) -> Iterator[Store]:
        """An atomic batch of object posts and ref updates: one atomic WAL commit. The yielded
        batch is this store. Inside ``with``, :meth:`post_object` and
        :meth:`post_blob` only stage: ids are returned, but nothing can read or name the objects
        before the batch is committed. A clean exit commits them all at once and durably, also
        with ``sync_every_commit=False``; an exception aborts. 
        :meth:`cas_ref_sha1`, :meth:`delete_ref_sha1` (and ``_sha256``) and
        :meth:`ingest_pack_sha1` stage too; every other write, :meth:`cas_ref`,
        :meth:`delete_ref` and :meth:`ingest_pack` included, keeps its immediate meaning.
        :class:`RocaosPostCommitError` and :class:`RocaosPoisonedError` from the commit mean that
        the batch is stored (after the latter, close and reopen the store).

        The block holds the store lock, so other threads' ``Store`` calls wait for its end.
        Batches do not nest.
        """
        with self._lock:
            self._call("rocaos_begin_batch")
            self._in_batch = True
            try:
                yield self
            except BaseException:
                self._in_batch = False
                if self._handle is not None:  # close() has dropped the batch already
                    with contextlib.suppress(Exception):  # keep the caller's exception
                        self._call("rocaos_abort_batch")
                raise
            self._in_batch = False
            self._call("rocaos_commit_batch")  # ends the batch also when it fails

    def ingest_pack(
        self, pack: bytes | bytearray | memoryview, *, algo: str = "sha1"
    ) -> PackIngestInfo:
        """Stores every object of a Git Pack v2 stream (also a thin one) in one atomic, durable
        batch of its own, or nothing (but :class:`RocaosPostCommitError` and
        :class:`RocaosPoisonedError` mean that it is stored). No ref is moved, so set refs before the next GC. Annotated
        tags are stored as blobs: their tag ids do not resolve (:meth:`import_git_repo` keeps
        them). Refused inside :meth:`write_batch`."""
        name = f"rocaos_ingest_pack_{_check_algo(algo)}"
        data = _buffer(pack)
        info = _ffi.PackIngestInfoStruct()
        self._call(name, data, len(data), ctypes.byref(info))
        return PackIngestInfo(info.object_count, info.tag_count)

    def _batch_cas(self, algo: str, name: str, target: str, expected_old: str | None) -> None:
        old = None if expected_old is None else _cstr(expected_old, "expected_old")
        if old:
            old = _oid(expected_old, algo)
        ref = _cstr(name, "ref name")
        self._call(f"rocaos_batch_cas_ref_{algo}", ref, _oid(target, algo), old)

    def cas_ref_sha1(self, name: str, target: str, expected_old: str | None = None) -> None:
        """Stages a compare-and-swap in the open :meth:`write_batch`, reading ``expected_old``
        as :meth:`cas_ref` does. It is compared at commit; a stale one rejects the whole batch,
        objects included. Refused outside a batch."""
        self._batch_cas("sha1", name, target, expected_old)

    def cas_ref_sha256(self, name: str, target: str, expected_old: str | None = None) -> None:
        self._batch_cas("sha256", name, target, expected_old)

    def _batch_delete(self, algo: str, name: str, expected_old: str | None) -> None:
        old = None if expected_old is None else _oid(expected_old, algo)
        self._call(f"rocaos_batch_delete_ref_{algo}", _cstr(name, "ref name"), old)

    def delete_ref_sha1(self, name: str, expected_old: str | None = None) -> None:
        """Stages a ref deletion in the open :meth:`write_batch`."""
        self._batch_delete("sha1", name, expected_old)

    def delete_ref_sha256(self, name: str, expected_old: str | None = None) -> None:
        self._batch_delete("sha256", name, expected_old)

    def _ingest_pack_here(
        self, pack: bytes | bytearray | memoryview, algo: str
    ) -> PackIngestInfo:
        """Stages the pack in this thread's open batch; else a batch of its own."""
        with self._lock:  # a batch holds the lock, so the flag is this thread's
            if not self._in_batch:
                return self.ingest_pack(pack, algo=algo)
            data = _buffer(pack)
            info = _ffi.PackIngestInfoStruct()
            name = f"rocaos_batch_ingest_pack_{algo}"
            self._call(name, data, len(data), ctypes.byref(info))
            return PackIngestInfo(info.object_count, info.tag_count)

    def ingest_pack_sha1(self, pack: bytes | bytearray | memoryview) -> PackIngestInfo:
        """:meth:`ingest_pack`; inside :meth:`write_batch` it stages in that batch instead."""
        return self._ingest_pack_here(pack, "sha1")

    def ingest_pack_sha256(self, pack: bytes | bytearray | memoryview) -> PackIngestInfo:
        return self._ingest_pack_here(pack, "sha256")

    def head_object(self, oid: str, *, count_touch: bool = False) -> HeadStatus:
        algo = _algo_of(oid)
        rc = self._call(f"rocaos_head_object_{algo}", _oid(oid, algo), int(count_touch))
        return HeadStatus(rc)

    def get_object(self, oid: str) -> GitObject:
        """Reads and hash-verifies an object."""
        algo = _algo_of(oid)
        kind = ctypes.c_int32()
        raw = self._call_buffer(
            f"rocaos_get_object_{algo}", _oid(oid, algo), extra=(ctypes.byref(kind),)
        )
        return GitObject(oid, _KINDS[kind.value], raw)

    def cas_ref(self, name: str, target: str, expected_old: str | None = None) -> None:
        """Compare-and-swap. ``expected_old``: ``None`` sets unconditionally, ``""`` (or all
        zeros) only creates, otherwise the ref's current id."""
        algo = _algo_of(target)
        old = None if expected_old is None else _cstr(expected_old, "expected_old")
        if old:
            old = _oid(expected_old, algo)
        self._call(f"rocaos_cas_ref_{algo}", _cstr(name, "ref name"), _oid(target, algo), old)

    def get_ref(self, name: str, *, algo: str = "sha1") -> str:
        out = _hex_out()
        self._call(f"rocaos_get_ref_{_check_algo(algo)}", _cstr(name, "ref name"), out)
        return out.value.decode("ascii")

    def delete_ref(self, name: str, expected_old: str | None = None, *, algo: str = "sha1") -> None:
        _check_algo(algo)
        old = None if expected_old is None else _oid(expected_old, algo)
        self._call(f"rocaos_delete_ref_{algo}", _cstr(name, "ref name"), old)

    def checkpoint_tree(
        self, leaves: Iterable[tuple[str, str, str]], *, algo: str = "sha1"
    ) -> str:
        """Publishes a Git tree from ``(path, mode, oid)`` leaves and returns its root id."""
        _check_algo(algo)
        items = [
            _ffi.TreeLeafStruct(_cstr(path, "path"), _cstr(mode, "mode"), _oid(oid, algo))
            for path, mode, oid in leaves
        ]
        array = (_ffi.TreeLeafStruct * len(items))(*items)
        out = _hex_out()
        self._call("rocaos_checkpoint_tree", int(algo == "sha1"), array, len(items), out)
        return out.value.decode("ascii")

    def export_pack_v2(self, roots: Iterable[str]) -> bytes:
        """A Git ``.pack`` v2 of everything reachable from ``roots`` (all of one hash)."""
        if isinstance(roots, str):
            raise TypeError("roots must be an iterable of object ids, not a str")
        roots = list(roots)
        if not roots:
            raise RocaosInvalidArgError("export_pack_v2 needs at least one root")
        algo = _algo_of(roots[0])
        array = (ctypes.c_char_p * len(roots))(*(_oid(oid, algo) for oid in roots))
        return self._call_buffer("rocaos_export_pack_v2", int(algo == "sha1"), array, len(roots))

    # -- durability, GC and maintenance --------------------------------------

    def sync(self) -> None:
        self._call("rocaos_sync")

    def write_index_snapshot(self) -> None:
        self._call("rocaos_write_snapshot")

    def advance_epoch(self) -> None:
        self._call("rocaos_advance_epoch")

    def gc_stage1(self) -> int:
        """Tombstones unreachable objects and returns how many."""
        count = ctypes.c_int32()
        self._call("rocaos_gc_stage1", ctypes.byref(count))
        return count.value

    def gc_stage2(self) -> int:
        """Reclaims tombstones past the grace window and returns how many."""
        count = ctypes.c_int32()
        self._call("rocaos_gc_stage2", ctypes.byref(count))
        return count.value

    def compact_segments(self, max_live_ratio: float = 0.5) -> CompactionStats:
        out = _ffi.CompactionStatsStruct()
        self._call("rocaos_compact_segments", max_live_ratio, ctypes.byref(out))
        return CompactionStats(*(getattr(out, field) for field, _ in out._fields_))

    def set_commit_horizon(self, max_parent_depth: int) -> None:
        """Bounds branch history kept by GC; 0 or less means unlimited. Persisted."""
        self._call("rocaos_set_commit_horizon", _int(max_parent_depth, "max_parent_depth"))

    def get_commit_horizon(self) -> CommitHorizon:
        depth, shallow = ctypes.c_int32(), ctypes.c_int32()
        self._call("rocaos_get_commit_horizon", ctypes.byref(depth), ctypes.byref(shallow))
        return CommitHorizon(depth.value, bool(shallow.value))

    def recovery_info(self) -> RecoveryInfo:
        out = _ffi.RecoveryInfoStruct()
        self._call("rocaos_get_recovery_info", ctypes.byref(out))
        return RecoveryInfo(
            bool(out.had_truncation),
            bool(out.used_index_snapshot),
            bool(out.snapshot_fallback_used),
            out.active_seg_id,
            out.active_segment_count,
            out.wal_records_replayed,
        )

    def hot_backup(self, dst_dir: StrPath) -> BackupStats:
        """Writes ``index.snap`` and clones a point-in-time hot backup into ``dst_dir``."""
        dst = _cstr(os.fsencode(dst_dir), "dst_dir")
        out = _ffi.BackupStatsStruct()
        self._call("rocaos_hot_backup", dst, ctypes.byref(out))
        return BackupStats(
            files_linked=out.files_linked,
            files_copied=out.files_copied,
            bytes_linked=out.bytes_linked,
            bytes_copied=out.bytes_copied,
            active_segment_id=out.active_seg_id,
            active_segment_bytes=out.active_seg_bytes,
            cells_count=out.cells_count,
        )

    # -- Git repositories and Git-style refs ------------------------------------

    def import_git_repo(self, git_dir: StrPath) -> gitrepo.GitImportResult:
        """Stores everything reachable from ``refs/*`` of a Git repository (bare, working tree
        or ``.git``) and sets the same refs. Shallow repositories are refused."""
        return gitrepo.import_git_repo(self, git_dir)

    def export_git_repo(
        self, dest_bare_dir: StrPath, *, algo: str | None = None, verify: bool = True
    ) -> gitrepo.GitExportResult:
        """Writes a new bare repository of the refs in the ref catalog (see :meth:`set_git_ref`),
        checked with ``git index-pack --strict`` and, with ``verify``, ``git fsck --full``."""
        if algo is not None:
            _check_algo(algo)
        return gitrepo.export_git_repo(self, dest_bare_dir, algo=algo, verify=verify)

    def git_refs(self, *, algo: str = "sha1") -> dict[str, str]:
        """The refs of the ref catalog, which the ``rocaos`` CLI shares."""
        return gitrepo.git_refs(self, algo=_check_algo(algo))

    def set_git_ref(self, name: str, oid: str, expected_old: str | None = None) -> None:
        """:meth:`cas_ref`, and records ``name`` in the ref catalog so that it is listed and
        exported."""
        gitrepo.set_git_ref(self, name, oid, expected_old)

    def subtree(self, oid: str, path: str) -> str:
        """The id of the directory ``path`` below a tree, commit or tag, for example the tree
        under a mount prefix of a checkpoint."""
        return worktree.subtree(self, oid, path)

    # -- readers and workspaces ----------------------------------------------

    def reader(self) -> Reader:
        """A snapshot of the store as it is now, readable from any number of threads."""
        with self._lock:
            handle = ctypes.c_void_p()
            self._call("rocaos_reader_open", ctypes.byref(handle))
            reader = Reader(self, handle.value)
            try:
                reader._refs = SnapshotRefs(self)
            except RocaosError as error:  # a damaged store must still get a reader, to scrub it
                reader._refs = error
            return reader

    def workspace(self, name: str, *, algo: str = "sha1") -> Workspace:
        """A handle on the workspace ``name``. Nothing is written until :meth:`Workspace.create`.
        ``algo`` must be the workspace's hash namespace."""
        return Workspace(self, name, _check_algo(algo))


# ---------------------------------------------------------------------------
# Reader
# ---------------------------------------------------------------------------


class Reader(LocalQueries):
    """Lock-free snapshot reader from :meth:`Store.reader`.

    It sees the objects that existed when it was opened, also while the writer appends and
    collects garbage, and after the store is closed. It holds one file descriptor per slab
    segment and pins unlinked segments' disk blocks, so close it.
    """

    def __init__(self, store: Store, handle: int) -> None:
        self._store = store
        self._lib = store._lib
        self._handle: int | None = handle
        self._pid = os.getpid()
        self._idle = threading.Condition()
        self._active = 0

    @property
    def closed(self) -> bool:
        return self._handle is None

    @contextlib.contextmanager
    def _queries(self) -> Iterator[Store]:
        """Names resolve in the store as it is now; objects are read without its lock."""
        if self.closed:
            raise RocaosInvalidArgError("reader is closed")
        if isinstance(self._refs, RocaosError):
            raise self._refs.with_traceback(None)
        yield self._refs

    def _workspace_tree(self, store: Store, workspace: Workspace | str) -> str:
        raise RocaosInvalidArgError(
            "a Reader cannot see a live workspace; query it through the Store"
        )

    @contextlib.contextmanager
    def _borrow(self) -> Iterator[int]:
        """Keeps the native reader alive for one call without serializing calls."""
        with self._idle:
            handle = self._handle
            if handle is None:
                raise RocaosInvalidArgError("reader is closed")
            if os.getpid() != self._pid:
                raise RocaosError("a forked child cannot use its parent's Reader")
            self._active += 1
        try:
            yield handle
        finally:
            with self._idle:
                self._active -= 1
                if not self._active:
                    self._idle.notify_all()

    def close(self) -> None:
        """Waits for reads in flight, then releases the snapshot. Safe to call twice."""
        with self._idle:
            handle, self._handle = self._handle, None
            if handle is None or os.getpid() != self._pid:
                return
            self._idle.wait_for(lambda: not self._active)
        self._lib.rocaos_reader_close(handle)

    def __enter__(self) -> Reader:
        return self

    def __exit__(self, *exc_info: object) -> None:
        self.close()

    def __del__(self) -> None:
        if getattr(self, "_handle", None) is not None:
            with contextlib.suppress(Exception):
                self.close()

    def _raise(self, rc: int, handle: int, name: str) -> None:
        if rc == RocaosCorruptionError.code:
            self._store._saw_corruption = True
        raise _ffi.error_for(rc, self._lib.rocaos_reader_last_error(handle), name)

    def head_object(self, oid: str) -> HeadStatus:
        algo = _algo_of(oid)
        name = f"rocaos_reader_head_object_{algo}"
        argument = _oid(oid, algo)
        with self._borrow() as handle:
            rc = getattr(self._lib, name)(handle, argument)
            if rc < 0:
                self._raise(rc, handle, name)
        return HeadStatus(rc)

    def get_object(self, oid: str) -> GitObject:
        algo = _algo_of(oid)
        name = f"rocaos_reader_get_object_{algo}"
        argument = _oid(oid, algo)
        kind = ctypes.c_int32()
        with self._borrow() as handle:
            rc, raw = _take_buffer(
                self._lib, getattr(self._lib, name), handle, argument, extra=(ctypes.byref(kind),)
            )
            if rc < 0:
                self._raise(rc, handle, name)
        return GitObject(oid, _KINDS[kind.value], raw)

    def _get_ref(self, algo: str, name: str) -> str:
        function = f"rocaos_reader_get_ref_{algo}"
        ref = _cstr(name, "ref name")
        out = _hex_out()
        with self._borrow() as handle:
            rc = getattr(self._lib, function)(handle, ref, out)
            if rc < 0:
                self._raise(rc, handle, function)
        return out.value.decode("ascii")

    def get_ref(self, name: str, *, algo: str = "sha1") -> str:
        """The engine ref as it was at open, consistent with the objects this reader sees."""
        return self._get_ref(_check_algo(algo), name)

    def get_ref_sha1(self, name: str) -> str:
        return self._get_ref("sha1", name)

    def get_ref_sha256(self, name: str) -> str:
        return self._get_ref("sha256", name)

    def list_refs(self) -> tuple[RefEntry, ...]:
        """Every ref as it was at open: SHA-1 first, each namespace sorted by name."""
        raw = _ffi.RefListStruct()
        with self._borrow() as handle:
            try:
                rc = self._lib.rocaos_reader_list_refs(handle, ctypes.byref(raw))
                if rc < 0:
                    self._raise(rc, handle, "rocaos_reader_list_refs")
                return tuple(
                    RefEntry(
                        name=entry.name.decode("utf-8", "surrogateescape"),
                        algo="sha1" if entry.is_sha1 else "sha256",
                        target=entry.target_hex.decode("ascii"),
                    )
                    for entry in (raw.refs[i] for i in range(raw.count))
                )
            finally:
                self._lib.rocaos_ref_list_free(ctypes.byref(raw))

    def doctor(self, *, full_scrub: bool = True) -> DoctorReport:
        """Space use, a GC and compaction dry run and, with ``full_scrub``, a scrub of this
        snapshot. Takes no lock and writes nothing, so the writer goes on. Damage is reported
        in ``healthy``, not raised."""
        raw = _ffi.DoctorReportStruct()
        with self._borrow() as handle:
            try:
                rc = self._lib.rocaos_reader_doctor(handle, int(full_scrub), ctypes.byref(raw))
                if rc < 0 and rc != RocaosCorruptionError.code:
                    message = self._lib.rocaos_last_error()
                    raise _ffi.error_for(rc, message, "rocaos_reader_doctor")
                segments = (raw.segments[i] for i in range(raw.segment_count))
                report = DoctorReport(
                    healthy=bool(raw.healthy),
                    index_snapshot=bool(raw.index_snapshot),
                    shallow=bool(raw.shallow),
                    segments=tuple(
                        DoctorSegment(
                            id=s.seg_id,
                            bytes=s.bytes,
                            live_bytes=s.live_bytes,
                            tombstoned_bytes=s.tombstoned_bytes,
                            dead_bytes=s.dead_bytes,
                            cold=bool(s.cold),
                        )
                        for s in segments
                    ),
                    scrub=_scrub_report(raw.scrub) if raw.scrubbed else None,
                    errors=tuple(
                        raw.errors[i].decode("utf-8", "replace") for i in range(raw.error_count)
                    ),
                    **{name: getattr(raw, name) for name in _ffi.DOCTOR_COUNTS},
                )
            finally:
                self._lib.rocaos_doctor_report_free(ctypes.byref(raw))
        if rc == RocaosCorruptionError.code:
            self._store._saw_corruption = True
        return report

    def apply_touches(self) -> None:
        """Records this reader's traffic for GC retention. A writer call: it takes the store
        lock, and the store has to be open."""
        with self._borrow() as handle:
            self._store._call("rocaos_reader_apply_touches", handle)

    def scrub(self) -> ScrubReport:
        """Lock-free ``pread`` scrub of every record, ``.ridx`` and cell in this snapshot."""
        with self._borrow() as handle:
            rc, report = _run_scrub(self._lib, "rocaos_reader_scrub", handle)
        if rc == RocaosCorruptionError.code or not report.is_clean:
            self._store._saw_corruption = True
        return report


# ---------------------------------------------------------------------------
# Workspace
# ---------------------------------------------------------------------------


class Workspace:
    """A named ``LtHash1024`` workspace: a mutable set of Git paths with mounted sub-workspaces.

    Methods that take another workspace accept a ``Workspace`` or its name.
    """

    def __init__(self, store: Store, name: str, algo: str) -> None:
        self._store = store
        self._id = _cstr(name, "workspace name")
        self.name = name
        self.algo = algo

    def __repr__(self) -> str:
        return f"Workspace({self.name!r}, algo={self.algo!r})"

    def _other(self, workspace: Workspace | str) -> bytes:
        if not isinstance(workspace, Workspace):
            return _cstr(workspace, "workspace name")
        if workspace._store is not self._store:
            raise RocaosInvalidArgError("workspaces belong to different stores")
        return workspace._id

    def create(self) -> Workspace:
        """Creates the workspace if it does not exist yet."""
        self._store._call("rocaos_workspace_create", self._id, int(self.algo == "sha1"))
        return self

    def put_bytes(
        self, path: str, data: bytes | bytearray | memoryview, mode: str = "100644"
    ) -> str:
        """Stores ``data`` as a blob, puts it at ``path`` and returns the blob id."""
        with self._store._lock:  # no GC between the two calls
            oid = self._store.post_blob(data, algo=self.algo)
            self.put_oid(path, oid, mode)
        return oid

    def put_oid(self, path: str, oid: str, mode: str = "100644") -> None:
        """Puts an existing object at ``path``. A ``160000`` gitlink may name an absent commit."""
        self._store._call(
            "rocaos_workspace_put_leaf",
            self._id,
            _cstr(path, "path"),
            _cstr(mode, "mode"),
            _oid(oid, self.algo),
        )

    def delete(self, path: str) -> None:
        self._store._call("rocaos_workspace_delete_leaf", self._id, _cstr(path, "path"))

    def step_id(self) -> str:
        """The 64-hex ``LtHash1024`` commitment to the current content."""
        out = _hex_out()
        self._store._call("rocaos_workspace_step_id", self._id, out)
        return out.value.decode("ascii")

    def clone_from(self, source: Workspace | str) -> Workspace:
        """Makes this workspace a copy of ``source``, replacing its content."""
        src = self._other(source)
        self._store._call("rocaos_workspace_merge_3way", src, src, src, self._id, _hex_out())
        return self

    def mount(self, prefix: str, child: Workspace | str) -> Workspace:
        """Mounts a snapshot of ``child`` at ``prefix``, in time independent of its size.
        Later changes to ``child`` are not seen until it is mounted again."""
        self._store._call(
            "rocaos_workspace_mount", self._id, _cstr(prefix, "prefix"), self._other(child)
        )
        return self

    def unmount(self, prefix: str) -> None:
        self._store._call("rocaos_workspace_unmount", self._id, _cstr(prefix, "prefix"))

    def move_mount(self, old_prefix: str, new_prefix: str) -> None:
        self._store._call(
            "rocaos_workspace_move_mount",
            self._id,
            _cstr(old_prefix, "old_prefix"),
            _cstr(new_prefix, "new_prefix"),
        )

    def merge_3way(
        self, base: Workspace | str, ours: Workspace | str, theirs: Workspace | str
    ) -> str:
        """Writes the merge of ``base -> ours`` and ``base -> theirs`` into this workspace and
        returns its step id. Raises ``RocaosCasConflictError`` on colliding edits."""
        out = _hex_out()
        self._store._call(
            "rocaos_workspace_merge_3way",
            self._other(base),
            self._other(ours),
            self._other(theirs),
            self._id,
            out,
        )
        return out.value.decode("ascii")

    def checkpoint(self) -> str:
        """Publishes the content, mounts included, as a Git tree and returns its id.
        Pin it (or a commit of it) with :meth:`Store.cas_ref` to keep it across GC."""
        out = _hex_out()
        self._store._call(
            "rocaos_workspace_checkpoint_tree", int(self.algo == "sha1"), self._id, out
        )
        return out.value.decode("ascii")

    def iblt_encode(self, buckets: int = 64) -> bytes:
        """A Rateless IBLT sketch of this workspace, to send to a peer."""
        if buckets < 1:
            raise RocaosInvalidArgError("buckets must be at least 1")
        return self._store._call_buffer(
            "rocaos_workspace_iblt_encode", self._id, _int(buckets, "buckets")
        )

    def iblt_reconcile(
        self, sketch: bytes | bytearray | memoryview, *, apply: bool = True
    ) -> ReconcileResult:
        """Finds, and with ``apply`` makes, the changes that turn this workspace into the one
        ``sketch`` was encoded from. ``RocaosCasConflictError``: ask for more buckets."""
        data = _buffer(sketch)
        added, removed = ctypes.c_int32(), ctypes.c_int32()
        self._store._call(
            "rocaos_workspace_iblt_reconcile",
            self._id,
            data,
            len(data),
            int(apply),
            ctypes.byref(added),
            ctypes.byref(removed),
        )
        return ReconcileResult(added.value, removed.value)

    # -- trees and working directories -----------------------------------------

    def leaves(self) -> dict[str, tuple[str, str]]:
        """Path to ``(mode, oid)`` of the content, mounts included. Publishes a checkpoint."""
        with self._store._lock:
            return worktree.tree_leaves(self._store, self.checkpoint())

    def load_tree(self, oid: str) -> int:
        """Replaces the content with that of a tree, commit or tag and returns the file count.
        Takes time linear in the size of both; mount the result to branch it in O(1)."""
        return worktree.load_tree(self, oid)

    def sync_from_dir(self, path: StrPath, *, ignore_git: bool = True) -> worktree.SyncResult:
        """Makes the content that of the directory ``path``. With ``ignore_git``, untracked
        files matched by ``.gitignore`` are left out. ``.git`` is never read."""
        return worktree.sync_from_dir(self, path, ignore_git=ignore_git)

    def materialize_to_dir(
        self, path: StrPath, *, delete_extra: bool = False
    ) -> worktree.MaterializeResult:
        """Checks the content out into ``path``, replacing each changed file atomically. With
        ``delete_extra``, also removes what the workspace does not have (ignored files stay)."""
        return worktree.materialize_to_dir(self, path, delete_extra=delete_extra)


# Descriptive alias; Reader remains source compatible.
SnapshotReader = Reader
