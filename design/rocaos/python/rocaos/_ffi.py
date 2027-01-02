"""``ctypes`` binding of ``include/rocaos.h``: library discovery, prototypes and errors.

``ctypes.CDLL`` releases the GIL for the duration of every foreign call, so native reads and
hashing run in parallel with other Python threads. Nothing here serializes calls; the
thread-safety rules of the C ABI are enforced by :mod:`rocaos.store`.
"""

from __future__ import annotations

import ctypes
import hashlib
import os
import shutil
import subprocess
import tempfile
import threading
from ctypes import (
    POINTER,
    c_char,
    c_char_p,
    c_double,
    c_int32,
    c_int64,
    c_size_t,
    c_uint32,
    c_uint64,
    c_void_p,
)
from pathlib import Path

# ---------------------------------------------------------------------------
# Errors
# ---------------------------------------------------------------------------


class RocaosError(Exception):
    """Base class of all RoCAOS errors. ``code`` is the ``ROCAOS_ERR_*`` value, or ``None``
    for errors that do not come from the C library."""

    code: int | None = None


class RocaosInvalidArgError(RocaosError, ValueError):
    """``ROCAOS_ERR_INVALID_ARG`` (-1)."""

    code = -1


class RocaosNotFoundError(RocaosError):
    """``ROCAOS_ERR_NOT_FOUND`` (-2)."""

    code = -2


class RocaosMissingDepError(RocaosError):
    """``ROCAOS_ERR_CLOSURE`` (-3): a referenced object is missing."""

    code = -3


class RocaosCasConflictError(RocaosError):
    """``ROCAOS_ERR_CAS_CONFLICT`` (-4): ref or merge conflict, or too few IBLT buckets."""

    code = -4


class RocaosIoError(RocaosError):
    """``ROCAOS_ERR_IO`` (-5)."""

    code = -5


class RocaosCorruptionError(RocaosError):
    """``ROCAOS_ERR_CORRUPTION`` (-6): stored bytes or a sketch failed verification."""

    code = -6


class RocaosLockedError(RocaosError):
    """``ROCAOS_ERR_LOCKED`` (-7): another writer holds the store."""

    code = -7


class RocaosPostCommitError(RocaosError):
    """``ROCAOS_ERR_POST_COMMIT`` (-8): the write batch IS durably committed, but the
    maintenance after the commit failed."""

    code = -8


class RocaosPoisonedError(RocaosError):
    """``ROCAOS_ERR_POISONED`` (-9): the write batch IS durably committed, but the store handle
    is unusable. Close it and reopen the store."""

    code = -9


_ERRORS: dict[int, type[RocaosError]] = {
    cls.code: cls
    for cls in (
        RocaosInvalidArgError,
        RocaosNotFoundError,
        RocaosMissingDepError,
        RocaosCasConflictError,
        RocaosIoError,
        RocaosCorruptionError,
        RocaosLockedError,
        RocaosPostCommitError,
        RocaosPoisonedError,
    )
}


def error_for(code: int, message: bytes | None, function: str) -> RocaosError:
    """The exception for a negative return ``code``, carrying the library's own message."""
    text = (message or b"").decode("utf-8", "replace")
    exc = _ERRORS.get(code, RocaosError)(text or f"{function} failed with code {code}")
    exc.code = code
    return exc


# ---------------------------------------------------------------------------
# C structures
# ---------------------------------------------------------------------------


class CompactionStatsStruct(ctypes.Structure):
    _fields_ = [
        ("segments_evaluated", c_int32),
        ("segments_compacted", c_int32),
        ("records_evacuated", c_int32),
        ("bytes_copied_forward", c_int64),
        ("bytes_reclaimed_on_disk", c_int64),
    ]


class RecoveryInfoStruct(ctypes.Structure):
    _fields_ = [
        ("had_truncation", c_int32),
        ("used_index_snapshot", c_int32),
        ("snapshot_fallback_used", c_int32),
        ("active_seg_id", c_uint32),
        ("active_segment_count", c_int32),
        ("wal_records_replayed", c_int32),
    ]


class PackIngestInfoStruct(ctypes.Structure):
    _fields_ = [("object_count", c_int32), ("tag_count", c_int32)]


class TreeLeafStruct(ctypes.Structure):
    _fields_ = [("path", c_char_p), ("mode", c_char_p), ("oid_hex", c_char_p)]


class ScrubFindingStruct(ctypes.Structure):
    _fields_ = [
        ("seg_id", c_uint32),
        ("reserved", c_uint32),
        ("offset", c_uint64),
        ("oid_hex", c_char * 72),
        ("failure_kind", c_char * 32),
    ]


class ScrubReportStruct(ctypes.Structure):
    _fields_ = [
        ("segments_checked", c_uint64),
        ("ridx_checked", c_uint64),
        ("records_verified", c_uint64),
        ("cells_verified", c_uint64),
        ("finding_count", c_uint64),
        ("findings", POINTER(ScrubFindingStruct)),
    ]


class RefStruct(ctypes.Structure):
    _fields_ = [("name", c_char_p), ("target_hex", ctypes.c_char * 65), ("is_sha1", c_int32)]


class RefListStruct(ctypes.Structure):
    _fields_ = [("count", ctypes.c_uint64), ("refs", POINTER(RefStruct))]


class DoctorSegmentStruct(ctypes.Structure):
    _fields_ = [("seg_id", ctypes.c_uint32), ("cold", c_int32)] + [
        (name, ctypes.c_uint64)
        for name in ("bytes", "live_bytes", "tombstoned_bytes", "dead_bytes")
    ]


DOCTOR_COUNTS = (
    "live_objects", "tombstoned_objects", "reclaimed_objects", "cold_tier_objects",
    "wal_segments", "wal_tail_frames", "wal_bytes", "cells_bytes", "cells_allocated_bytes",
    "cells_reclaimable_bytes", "commit_horizon", "would_tombstone", "tombstoned_unreachable",
    "segments_compactable", "reclaimable_bytes",
)


class DoctorReportStruct(ctypes.Structure):
    _fields_ = (
        [(name, ctypes.c_uint64) for name in DOCTOR_COUNTS]
        + [(name, c_int32) for name in ("index_snapshot", "shallow", "scrubbed", "healthy")]
        + [
            ("segment_count", ctypes.c_uint64),
            ("segments", POINTER(DoctorSegmentStruct)),
            ("scrub", ScrubReportStruct),
            ("error_count", ctypes.c_uint64),
            ("errors", POINTER(c_char_p)),
        ]
    )


class BackupStatsStruct(ctypes.Structure):
    _fields_ = [
        ("files_linked", c_uint32),
        ("files_copied", c_uint32),
        ("bytes_linked", c_uint64),
        ("bytes_copied", c_uint64),
        ("active_seg_id", c_uint32),
        ("reserved", c_uint32),
        ("active_seg_bytes", c_uint64),
        ("cells_count", c_uint64),
    ]


# ---------------------------------------------------------------------------
# Prototypes
# ---------------------------------------------------------------------------

_H = c_void_p  # rocaos_store_t* / rocaos_reader_t*
_S = c_char_p  # const char* and const uint8_t* inputs, and caller-owned char[] outputs
_OUT_BUF = POINTER(c_void_p)  # uint8_t**
_OUT_LEN = POINTER(c_size_t)
_OUT_I32 = POINTER(c_int32)


def _prototypes() -> dict[str, tuple[object, list[object]]]:
    i32 = c_int32
    table: dict[str, tuple[object, list[object]]] = {
        "rocaos_open": (i32, [_S, i32, c_int64, i32, POINTER(c_void_p)]),
        "rocaos_set_max_wal_segment_bytes": (i32, [_H, c_int64]),
        "rocaos_close": (i32, [_H, i32]),
        "rocaos_sync": (i32, [_H]),
        "rocaos_begin_batch": (i32, [_H]),
        "rocaos_commit_batch": (i32, [_H]),
        "rocaos_abort_batch": (i32, [_H]),
        "rocaos_write_snapshot": (i32, [_H]),
        "rocaos_free_buffer": (None, [c_void_p]),
        "rocaos_checkpoint_tree": (i32, [_H, i32, POINTER(TreeLeafStruct), c_size_t, _S]),
        "rocaos_set_commit_horizon": (i32, [_H, i32]),
        "rocaos_get_commit_horizon": (i32, [_H, _OUT_I32, _OUT_I32]),
        "rocaos_advance_epoch": (i32, [_H]),
        "rocaos_gc_stage1": (i32, [_H, _OUT_I32]),
        "rocaos_gc_stage2": (i32, [_H, _OUT_I32]),
        "rocaos_compact_segments": (i32, [_H, c_double, POINTER(CompactionStatsStruct)]),
        "rocaos_get_recovery_info": (i32, [_H, POINTER(RecoveryInfoStruct)]),
        "rocaos_last_error": (c_char_p, []),
        "rocaos_reader_open": (i32, [_H, POINTER(c_void_p)]),
        "rocaos_reader_close": (None, [_H]),
        "rocaos_reader_last_error": (c_char_p, [_H]),
        "rocaos_reader_apply_touches": (i32, [_H, _H]),
        "rocaos_reader_scrub": (i32, [_H, POINTER(ScrubReportStruct)]),
        "rocaos_scrub_dir": (i32, [_S, POINTER(ScrubReportStruct)]),
        "rocaos_reader_list_refs": (i32, [_H, POINTER(RefListStruct)]),
        "rocaos_ref_list_free": (None, [POINTER(RefListStruct)]),
        "rocaos_reader_doctor": (i32, [_H, i32, POINTER(DoctorReportStruct)]),
        "rocaos_doctor_report_free": (None, [POINTER(DoctorReportStruct)]),
        "rocaos_scrub_report_free": (None, [POINTER(ScrubReportStruct)]),
        "rocaos_hot_backup": (i32, [_H, _S, POINTER(BackupStatsStruct)]),
        "rocaos_workspace_create": (i32, [_H, _S, i32]),
        "rocaos_workspace_put_leaf": (i32, [_H, _S, _S, _S, _S]),
        "rocaos_workspace_delete_leaf": (i32, [_H, _S, _S]),
        "rocaos_workspace_mount": (i32, [_H, _S, _S, _S]),
        "rocaos_workspace_unmount": (i32, [_H, _S, _S]),
        "rocaos_workspace_move_mount": (i32, [_H, _S, _S, _S]),
        "rocaos_workspace_step_id": (i32, [_H, _S, _S]),
        "rocaos_workspace_merge_3way": (i32, [_H, _S, _S, _S, _S, _S]),
        "rocaos_workspace_checkpoint_tree": (i32, [_H, i32, _S, _S]),
        "rocaos_workspace_iblt_encode": (i32, [_H, _S, c_size_t, _OUT_BUF, _OUT_LEN]),
        "rocaos_workspace_iblt_reconcile": (i32, [_H, _S, _S, c_size_t, i32, _OUT_I32, _OUT_I32]),
        "rocaos_export_pack_v2": (i32, [_H, i32, POINTER(c_char_p), c_size_t, _OUT_BUF, _OUT_LEN]),
    }
    for algo in ("sha1", "sha256"):
        table |= {
            f"rocaos_post_object_{algo}": (i32, [_H, _S, c_size_t, _S]),
            f"rocaos_ingest_pack_{algo}": (i32, [_H, _S, c_size_t, POINTER(PackIngestInfoStruct)]),
            f"rocaos_head_object_{algo}": (i32, [_H, _S, i32]),
            f"rocaos_get_object_{algo}": (i32, [_H, _S, _OUT_BUF, _OUT_LEN, _OUT_I32]),
            f"rocaos_cas_ref_{algo}": (i32, [_H, _S, _S, _S]),
            f"rocaos_delete_ref_{algo}": (i32, [_H, _S, _S]),
            f"rocaos_get_ref_{algo}": (i32, [_H, _S, _S]),
            f"rocaos_batch_cas_ref_{algo}": (i32, [_H, _S, _S, _S]),
            f"rocaos_batch_delete_ref_{algo}": (i32, [_H, _S, _S]),
            f"rocaos_batch_ingest_pack_{algo}": (
                i32, [_H, _S, c_size_t, POINTER(PackIngestInfoStruct)]
            ),
            f"rocaos_reader_get_ref_{algo}": (i32, [_H, _S, _S]),
            f"rocaos_reader_head_object_{algo}": (i32, [_H, _S]),
            f"rocaos_reader_get_object_{algo}": (i32, [_H, _S, _OUT_BUF, _OUT_LEN, _OUT_I32]),
        }
    return table


# ---------------------------------------------------------------------------
# Library discovery
# ---------------------------------------------------------------------------

_LIB_NAME = "librocaos.so"
_PACKAGE_DIR = Path(__file__).resolve().parent
_NIM_FLAGS = (
    "--app:lib",
    "--mm:atomicArc",
    "--threads:on",
    "-d:useMalloc",
    "-d:release",
    "--parallelBuild:2",
)


def _repo_root() -> Path | None:
    root = _PACKAGE_DIR.parent.parent
    return root if (root / "src" / "rocaos_c_api.nim").is_file() else None


def _cache_dir() -> Path:
    base = os.environ.get("XDG_CACHE_HOME")
    return (Path(base) if base else Path.home() / ".cache") / "rocaos"


def _build_from_checkout(root: Path) -> Path:
    """Builds ``librocaos.so`` once per distinct source tree and returns the cached path."""
    digest = hashlib.sha256(" ".join(_NIM_FLAGS).encode())
    sources = sorted((root / "src").glob("rocaos_*"))
    for path in [*sources, root / "include" / "rocaos.h"]:
        if path.is_file():
            digest.update(path.name.encode() + b"\0")
            digest.update(hashlib.sha256(path.read_bytes()).digest())
    target_dir = _cache_dir() / digest.hexdigest()[:16]
    target = target_dir / _LIB_NAME
    if target.is_file():
        return target

    nim = os.environ.get("NIM") or shutil.which("nim")
    if not nim:
        raise RocaosError(
            f"{_LIB_NAME} is not built and no `nim` compiler was found; "
            "install Nim 2.2 or set ROCAOS_LIB_PATH"
        )
    target_dir.mkdir(parents=True, exist_ok=True)
    # Build aside and rename, so concurrent processes never load a half-written library.
    with tempfile.TemporaryDirectory(dir=target_dir) as work:
        output = Path(work) / _LIB_NAME
        command = [
            nim,
            "c",
            *_NIM_FLAGS,
            "--hints:off",
            f"--nimcache:{Path(work) / 'nimcache'}",
            f"-o:{output}",
            "src/rocaos_c_api.nim",
        ]
        try:
            done = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
        except OSError as exc:
            raise RocaosError(f"cannot run the Nim compiler {nim!r}: {exc}") from exc
        if done.returncode != 0:
            raise RocaosError(f"nim failed to build {_LIB_NAME}:\n{done.stdout}{done.stderr}")
        os.replace(output, target)
    return target


def find_library() -> Path:
    """``$ROCAOS_LIB_PATH``, else the copy bundled in the package, else a build of the checkout."""
    explicit = os.environ.get("ROCAOS_LIB_PATH")
    if explicit:
        path = Path(explicit).resolve()
        if not path.is_file():
            raise RocaosError(f"ROCAOS_LIB_PATH is not a file: {explicit}")
        return path
    bundled = _PACKAGE_DIR / _LIB_NAME
    if bundled.is_file():
        return bundled
    root = _repo_root()
    if root is None:
        raise RocaosError(f"cannot find {_LIB_NAME}; set ROCAOS_LIB_PATH")
    return _build_from_checkout(root)


_load_lock = threading.Lock()
_library: ctypes.CDLL | None = None


def load() -> ctypes.CDLL:
    """The process-wide library handle, loaded and typed on first use."""
    global _library
    with _load_lock:
        if _library is None:
            path = find_library()
            try:
                lib = ctypes.CDLL(str(path))
                for name, (restype, argtypes) in _prototypes().items():
                    function = getattr(lib, name)
                    function.restype = restype
                    function.argtypes = argtypes
            except (OSError, AttributeError) as exc:
                raise RocaosError(f"cannot load {path}: {exc}") from exc
            _library = lib
        return _library
