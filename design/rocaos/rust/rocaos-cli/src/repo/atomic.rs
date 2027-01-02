//! All-or-nothing pushes: objects, tag records, the ref catalog and every ref update in one
//! engine write batch (`docs/FAST_PACK_PUSH_AND_DOCTOR.md`).

use rocaos::{Expect, ObjectKind, RocaosError, Sha1Oid, Sha256Oid, WriteBatch};

use crate::{
    object::{Algo, Kind, Oid},
    Error, Result,
};

/// One ref change of an atomic update.
#[derive(Clone, Debug)]
pub struct RefUpdate {
    pub algo: Algo,
    pub name: String,
    /// `None` deletes; deleting an absent ref changes nothing.
    pub new: Option<Oid>,
    /// `None` is unconditional, `Some(None)` requires that the ref does not exist.
    pub expect: Option<Option<Oid>>,
}

/// The objects an atomic update brings along.
pub enum Incoming<'a> {
    None,
    /// A Git Pack v2 stream, thin or not.
    Pack(Algo, &'a [u8]),
    /// Objects the store lacks, of one namespace.
    Objects(Algo, Vec<(Oid, Kind, Vec<u8>)>),
}

/// Nothing was changed.
#[derive(Debug)]
pub struct Rejected {
    /// The ref that cannot be updated; `None` if the objects or the whole update failed.
    pub name: Option<String>,
    pub error: Error,
}

impl<E: Into<Error>> From<E> for Rejected {
    fn from(e: E) -> Self {
        Rejected { name: None, error: e.into() }
    }
}

impl Rejected {
    /// Refused only because it does not fit into one write batch.
    pub fn is_too_large(&self) -> bool {
        self.name.is_none() && self.error.message == too_large().message
    }
}

/// The update is durably committed.
#[derive(Debug, Default)]
pub struct Committed {
    /// Maintenance that failed after the commit ([`RocaosError::PostCommit`] or
    /// [`RocaosError::Poisoned`]). It does not undo anything.
    pub warning: Option<String>,
}

/// A batch commit's outcome: `Ok` means committed, with the warning if maintenance failed.
pub fn committed(result: rocaos::Result<()>) -> rocaos::Result<Option<String>> {
    match result {
        Ok(()) => Ok(None),
        Err(e @ (RocaosError::PostCommit(_) | RocaosError::Poisoned(_))) => {
            eprintln!("rocaos: warning: {e}");
            Ok(Some(e.to_string()))
        }
        Err(e) => Err(e),
    }
}

pub(super) fn post(batch: &mut WriteBatch<'_>, algo: Algo, kind: Kind, body: &[u8]) -> rocaos::Result<()> {
    let kind = match kind {
        Kind::Commit => ObjectKind::Commit,
        Kind::Tree => ObjectKind::Tree,
        Kind::Blob | Kind::Tag => ObjectKind::Blob,
    };
    match algo {
        Algo::Sha1 => drop(batch.post::<Sha1Oid>(kind, body)?),
        Algo::Sha256 => drop(batch.post::<Sha256Oid>(kind, body)?),
    }
    Ok(())
}

pub(super) fn cas(batch: &mut WriteBatch<'_>, name: &str, new: Oid, old: Option<Option<Oid>>) -> Result<()> {
    macro_rules! typed_cas {
        ($new:expr, $variant:path) => {{
            let expect = match old {
                None => Expect::Any,
                Some(None) => Expect::Absent,
                Some(Some($variant(id))) => Expect::Current(id),
                Some(Some(_)) => return Err(Error::usage("a ref keeps its object format")),
            };
            batch.cas_ref(name, &$new, expect)?
        }};
    }
    match new {
        Oid::Sha1(id) => typed_cas!(id, Oid::Sha1),
        Oid::Sha256(id) => typed_cas!(id, Oid::Sha256),
    }
    Ok(())
}

pub(super) fn too_large() -> Error {
    Error::usage("too large for one atomic write batch; push it in parts without --atomic")
}
