pub mod apply;
pub mod canonical;
#[cfg(any(test, feature = "cas"))]
pub mod cas_store;
pub mod events;
#[cfg(any(test, feature = "memory-store"))]
pub mod fixtures;
#[cfg(feature = "git-cli")]
pub mod git_store;
pub mod ids;
pub mod kinds;
pub mod legacy;
pub mod oid;
pub mod paths;
pub mod publication;
pub mod reconcile;
pub mod records;
pub mod refs;
pub mod tasks;
pub mod tree;
pub use tasks::{TaskRecord, TaskStatus};
pub mod source_trees;
pub mod validate;
pub mod view;

#[cfg(feature = "cas")]
pub use cas_store::CasStore;
#[cfg(feature = "git-cli")]
pub use git_store::GitStore;
pub use kinds::Kind;
pub use oid::Oid;
pub use reconcile::{reconcile, CodeOps};
pub use records::*;
pub use refs::{Membership, RefUpdate};
#[cfg(any(test, feature = "memory-store"))]
pub use tree::MemoryStore;
pub use tree::{
    CommitInfo, Mode, ObjectStore, Signature, Snapshot, StoreError, TreeBuilder, TreeEntry,
};
pub use validate::{validate_commit, validate_spine, Validated};

#[cfg(test)]
mod content_tests;
#[cfg(test)]
mod scaling_tests;
