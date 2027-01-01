use std::{fmt, str::FromStr};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum ObjectKind {
    Blob,
    Tree,
    Commit,
}

impl ObjectKind {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Blob => "blob",
            Self::Tree => "tree",
            Self::Commit => "commit",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HeadStatus {
    Live,
    /// Unreachable but still recoverable within the grace window (`410 Gone`).
    Tombstoned,
    Missing,
}

#[derive(Debug, PartialEq, Eq)]
pub enum RocaosError {
    InvalidArgument(String),
    NotFound,
    /// A referenced object is absent (`P2`).
    Closure(String),
    CasConflict,
    Io(String),
    /// Stored bytes are damaged.
    Corruption(String),
    /// Another writer holds the store's `rocaos.lock`.
    Locked(String),
    /// A write batch IS durably committed, but the maintenance after the commit failed.
    PostCommit(String),
    /// A write batch IS durably committed, but the handle is unusable: drop it and reopen.
    Poisoned(String),
}

impl fmt::Display for RocaosError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidArgument(m) => write!(f, "invalid argument: {m}"),
            Self::NotFound => f.write_str("not found"),
            Self::Closure(m) => write!(f, "closure violation: {m}"),
            Self::CasConflict => f.write_str("compare-and-swap conflict"),
            Self::Io(m) => write!(f, "I/O error: {m}"),
            Self::Corruption(m) => write!(f, "corruption: {m}"),
            Self::Locked(m) => write!(f, "store locked: {m}"),
            Self::PostCommit(m) => write!(f, "committed, maintenance failed: {m}"),
            Self::Poisoned(m) => write!(f, "store handle poisoned: {m}"),
        }
    }
}

impl std::error::Error for RocaosError {}

pub type Result<T> = std::result::Result<T, RocaosError>;

macro_rules! oid {
    ($(#[$doc:meta])* $name:ident, $len:expr) => {
        $(#[$doc])*
        #[derive(Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord)]
        pub struct $name(pub [u8; $len]);

        impl fmt::Display for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                self.0.iter().try_for_each(|b| write!(f, "{b:02x}"))
            }
        }

        impl fmt::Debug for $name {
            fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
                write!(f, "{}({self})", stringify!($name))
            }
        }

        impl FromStr for $name {
            type Err = RocaosError;

            fn from_str(s: &str) -> Result<Self> {
                let bad = || RocaosError::InvalidArgument(format!("not a {}-hex id: {s:?}", 2 * $len));
                if s.len() != 2 * $len || !s.bytes().all(|b| b.is_ascii_hexdigit()) {
                    return Err(bad());
                }
                let mut id = [0u8; $len];
                for (i, byte) in id.iter_mut().enumerate() {
                    *byte = u8::from_str_radix(&s[2 * i..2 * i + 2], 16).map_err(|_| bad())?;
                }
                Ok(Self(id))
            }
        }
    };
}

oid!(
    /// Git SHA-1 object id (40 hex). Computed without collision detection.
    Sha1Oid,
    20
);
oid!(
    /// Git SHA-256 object id (64 hex).
    Sha256Oid,
    32
);

/// A verified object: its kind and canonical `<type> <size>\0<content>` bytes.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Object {
    pub kind: ObjectKind,
    pub(crate) raw: Vec<u8>,
}

impl Object {
    pub fn raw(&self) -> &[u8] {
        &self.raw
    }

    /// The content without the Git header.
    pub fn body(&self) -> &[u8] {
        let start = self.raw.iter().position(|&b| b == 0).map_or(0, |i| i + 1);
        &self.raw[start..]
    }
}

/// Precondition of a ref update (`P8`).
#[derive(Clone, Copy, Debug)]
pub enum Expect<I> {
    Any,
    Absent,
    Current(I),
}

/// One leaf of `Store::checkpoint_tree`.
#[derive(Clone, Debug)]
pub struct TreeLeaf<'a, I> {
    pub path: &'a str,
    /// `100644`, `100755`, `120000` or `160000`.
    pub mode: &'a str,
    pub oid: I,
}

/// What `Store::ingest_pack_sha1` / `ingest_pack_sha256` stored.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PackIngest {
    /// Entries of the pack.
    pub object_count: u32,
    /// Annotated tags among them; their bodies are stored as blobs.
    pub tag_count: u32,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CompactionStats {
    pub segments_evaluated: u32,
    pub segments_compacted: u32,
    pub records_evacuated: u32,
    pub bytes_copied_forward: i64,
    pub bytes_reclaimed_on_disk: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct RecoveryInfo {
    pub had_truncation: bool,
    pub used_index_snapshot: bool,
    pub snapshot_fallback_used: bool,
    pub active_segment_id: u32,
    pub active_segment_count: u32,
    pub wal_records_replayed: u32,
}

/// Verified symmetric-difference counts from 1-RTT Rateless IBLT workspace reconciliation.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReconcileOutcome {
    pub added_count: u32,
    pub removed_count: u32,
}

/// One damaged location found by a scrub.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubFinding {
    /// Pack segment; `0` for `cells.slab` and `index.snap`; the WAL number for `wal_frame`.
    pub segment_id: u32,
    pub offset: u64,
    /// The object concerned, when there is one.
    pub oid_hex: Option<String>,
    pub failure_kind: String,
}

/// Target of a ref listed by `Reader::list_refs`; the two namespaces are independent.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RefTarget {
    Sha1(crate::Sha1Oid),
    Sha256(crate::Sha256Oid),
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefEntry {
    pub name: String,
    pub target: RefTarget,
}

/// One pack segment of a `DoctorReport`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DoctorSegment {
    pub id: u32,
    pub bytes: u64,
    pub live_bytes: u64,
    pub tombstoned_bytes: u64,
    /// Records of reclaimed objects and superseded copies.
    pub dead_bytes: u64,
    /// Whether it has a sealed `.ridx` index.
    pub cold: bool,
}

/// `Reader::doctor`: health and space use as of the reader's open. Object counts are of objects
/// with a pack record.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DoctorReport {
    pub healthy: bool,
    pub live_objects: u64,
    pub tombstoned_objects: u64,
    pub reclaimed_objects: u64,
    pub cold_tier_objects: u64,
    pub segments: Vec<DoctorSegment>,
    pub wal_segments: u64,
    pub wal_tail_frames: u64,
    pub wal_bytes: u64,
    pub index_snapshot: bool,
    pub cells_bytes: u64,
    pub cells_allocated_bytes: u64,
    pub cells_reclaimable_bytes: u64,
    /// `0` is unlimited.
    pub commit_horizon: u64,
    pub shallow: bool,
    /// Live objects GC stage 1 would tombstone.
    pub would_tombstone: u64,
    /// Tombstoned ones that stage 2 reclaims once their grace is over.
    pub tombstoned_unreachable: u64,
    pub segments_compactable: u64,
    pub reclaimable_bytes: u64,
    /// `None` without a full scrub.
    pub scrub: Option<ScrubReport>,
    /// Why part of the report is missing, or a broken reference.
    pub errors: Vec<String>,
}

/// Result of a scrub; damage is reported here, not as an error.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ScrubReport {
    pub segments_checked: u64,
    pub ridx_checked: u64,
    pub records_verified: u64,
    pub cells_verified: u64,
    pub findings: Vec<ScrubFinding>,
}

impl ScrubReport {
    pub fn is_clean(&self) -> bool {
        self.findings.is_empty()
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BackupStats {
    pub files_linked: u32,
    pub files_copied: u32,
    pub bytes_linked: u64,
    pub bytes_copied: u64,
    pub active_segment_id: u32,
    pub active_segment_bytes: u64,
    pub cells_count: u64,
}
