//! Staging and committing the write batch of an atomic update.

use rocaos::RocaosError;

use super::{
    atomic::{cas, committed, post, too_large, Rejected},
    over_batch_limit,
    plan::Change,
    Host, Repo, CATALOG_REF,
};
use crate::object::{self, Algo, Kind, Oid};

/// What one batch holds.
pub(super) struct Plan<'a> {
    pub algo: Algo,
    pub pack: Option<&'a [u8]>,
    pub objects: Vec<(Oid, Kind, Vec<u8>)>,
    /// Changed catalogs: namespace, body and the blob it replaces.
    pub rewrites: Vec<(Algo, Vec<u8>, Option<Oid>)>,
    pub pins: Vec<(String, Oid)>,
    pub changes: Vec<Change<'a>>,
}

impl<H: Host> Repo<H> {
    /// One atomic WAL commit; `Ok` holds the warning of a failure after it. The pack goes to the
    /// engine as it is; that cannot follow a tag id to one stored earlier, and then the objects
    /// are staged one by one.
    pub(super) fn commit_plan(
        &mut self,
        plan: &Plan<'_>,
    ) -> std::result::Result<Option<String>, Rejected> {
        let refused = |e: RocaosError| -> Rejected {
            match over_batch_limit(&e) {
                true => too_large().into(),
                false => e.into(),
            }
        };
        let mut pack = plan.pack;
        loop {
            #[cfg(feature = "fault-injection")]
            if let Some(point) = std::env::var("ROCAOS_TEST_INJECT_FAULT")
                .ok()
                .and_then(|v| v.parse::<i32>().ok())
            {
                self.host.store().inject_fault(point)?;
            }
            let mut batch = self.host.store_mut().begin_batch()?;
            let staging = match pack {
                Some(data) => match plan.algo {
                    Algo::Sha1 => batch.ingest_pack_sha1(data).map(drop),
                    Algo::Sha256 => batch.ingest_pack_sha256(data).map(drop),
                },
                None => {
                    plan.objects.iter().try_for_each(|o| post(&mut batch, plan.algo, o.1, &o.2))
                }
            };
            match staging {
                Ok(()) => {}
                Err(RocaosError::Closure(_)) if pack.is_some() => {
                    pack = None;
                    continue; // dropping the batch aborts it
                }
                Err(e) => return Err(refused(e)),
            }
            for (algo, body, old) in &plan.rewrites {
                post(&mut batch, *algo, Kind::Blob, body)?;
                let blob = object::hash(*algo, Kind::Blob, body);
                cas(&mut batch, CATALOG_REF, blob, Some(*old))?;
            }
            for (name, target) in &plan.pins {
                cas(&mut batch, name, *target, None)?;
            }
            for &(name, new, old) in &plan.changes {
                match (new, old) {
                    (Some(new), old) => cas(&mut batch, name, new, Some(old))?,
                    (None, Some(Oid::Sha1(old))) => batch.delete_ref(name, Some(&old))?,
                    (None, Some(Oid::Sha256(old))) => batch.delete_ref(name, Some(&old))?,
                    (None, None) => {}
                }
            }
            return committed(batch.commit()).map_err(refused);
        }
    }
}
