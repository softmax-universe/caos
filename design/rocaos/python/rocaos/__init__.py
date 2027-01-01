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
from ._query import CommitEntry, GrepMatch, TreeEntry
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
    SnapshotReader,
    Workspace,
    scrub_dir,
)
from .worktree import MaterializeResult, SyncResult

__all__ = [
    "BackupStats",
    "CommitEntry",
    "CommitHorizon",
    "CompactionStats",
    "GitExportResult",
    "GitImportResult",
    "GitObject",
    "GrepMatch",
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
    "SnapshotReader",
    "SyncResult",
    "TreeEntry",
    "Workspace",
    "scrub_dir",
]
