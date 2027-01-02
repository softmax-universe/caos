//! Safe wrapper over `librocaos`, mirroring `caosd`'s object-store semantics.
//!
//! [`Store`] is the writer: it is `Send + Sync` and serializes every call on an internal mutex.
//! [`Reader`] is an immutable snapshot that any number of threads read without that mutex, also
//! while the writer appends, collects garbage and compacts.
//!
//! ```no_run
//! # use rocaos::{ObjectKind, ObjectRead, ObjectStore, Sha1Oid, Store};
//! let store = Store::open("/var/lib/objects")?;
//! let id: Sha1Oid = store.post(ObjectKind::Blob, b"hello\n")?;
//! let reader = store.reader()?;
//! assert_eq!(reader.get(&id)?.body(), b"hello\n");
//! # Ok::<(), rocaos::RocaosError>(())
//! ```

mod id;
mod store;
mod types;

pub use id::ObjectId;
pub use store::{create_git_delta, scrub_dir, ObjectRead, ObjectStore, OpenOptions, Reader, Store, WriteBatch};
pub use types::*;
