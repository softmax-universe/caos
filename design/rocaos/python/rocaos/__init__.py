"""RoCAOS for Python 3.12+: a standard-library-only SDK over ``librocaos.so``."""

from ._ffi import (
    RocaosCasConflictError,
    RocaosCorruptionError,
    RocaosError,
    RocaosInvalidArgError,
    RocaosIoError,
    RocaosLockedError,
    RocaosMissingDepError,
    RocaosNotFoundError,
)
from .gitrepo import GitExportResult, GitImportResult
from .remote import RemoteClient, RocaosRemoteError
from .store import (
    BackupStats,
    CommitHorizon,
    CompactionStats,
    GitObject,
    HeadStatus,
    Reader,
    ReconcileResult,
    RecoveryInfo,
    ScrubFinding,
    ScrubReport,
    Store,
    Workspace,
    scrub_dir,
)
from .worktree import MaterializeResult, SyncResult

__all__ = [
    "BackupStats",
    "CommitHorizon",
    "CompactionStats",
    "GitExportResult",
    "GitImportResult",
    "GitObject",
    "HeadStatus",
    "MaterializeResult",
    "Reader",
    "ReconcileResult",
    "RecoveryInfo",
    "RemoteClient",
    "RocaosCasConflictError",
    "RocaosCorruptionError",
    "RocaosError",
    "RocaosInvalidArgError",
    "RocaosIoError",
    "RocaosLockedError",
    "RocaosMissingDepError",
    "RocaosNotFoundError",
    "RocaosRemoteError",
    "ScrubFinding",
    "ScrubReport",
    "Store",
    "SyncResult",
    "Workspace",
    "scrub_dir",
]
