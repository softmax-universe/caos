//! `Repo::apply_atomic`.

use std::collections::{HashMap, HashSet};

use super::{
    atomic::{Committed, Incoming, RefUpdate, Rejected},
    check_ref_name, stage::Plan, Host, Objects, Repo, CATALOG_REF,
};
use crate::{
    object::{Algo, Kind, Oid},
    pack,
};

type Listed = Vec<(Oid, Kind, Vec<u8>)>;

impl<H: Host> Repo<H> {
    /// The incoming objects by namespace, each once, with the pack they came in.
    fn incoming<'a>(
        &self,
        incoming: Incoming<'a>,
    ) -> std::result::Result<(Algo, Option<&'a [u8]>, Listed), Rejected> {
        Ok(match incoming {
            Incoming::None => (Algo::Sha1, None, Vec::new()),
            Incoming::Objects(algo, objects) => (algo, None, objects),
            Incoming::Pack(algo, data) => {
                let mut read = pack::read(algo, data, |id| self.get(id).ok())?;
                let mut seen = HashSet::new();
                let objects = read.order.iter().filter(|&&oid| seen.insert(oid)).map(|oid| {
                    let (kind, body) = read.objects.remove(oid).expect("listed once");
                    (*oid, kind, body)
                });
                (algo, Some(data), objects.collect())
            }
        })
    }
}

impl<H: Host> Repo<H> {
    /// Stores `incoming` and applies every ref update and `heads` (recorded `HEAD` branches) as
    /// one atomic WAL commit: everything, or nothing. `push` applies the rules of a Git push: a
    /// branch points to a commit and no ref name is a directory of another. Too much for one write batch is refused, never split.
    pub fn apply_atomic(
        &mut self,
        incoming: Incoming<'_>,
        updates: &[RefUpdate],
        heads: &[(Algo, String)],
        push: bool,
    ) -> std::result::Result<Committed, Rejected> {
        let (algo, pack, objects) = self.incoming(incoming)?;
        let staged: HashMap<Oid, Kind> = objects.iter().map(|o| (o.0, o.1)).collect();
        let mut catalogs = self.catalogs.clone();
        let pins = self.plan_tags(algo, &objects, &staged, &mut catalogs)?;
        let (changes, replaced) = self.plan_refs(updates, &staged, &mut catalogs, push)?;
        for (algo, head) in heads {
            check_ref_name(head)?;
            catalogs[*algo as usize].head = Some(head.clone());
        }
        let mut rewrites = Vec::new();
        for algo in Algo::ALL {
            let body = catalogs[algo as usize].encode();
            if body != self.catalogs[algo as usize].encode() {
                rewrites.push((algo, body, self.raw_ref(algo, CATALOG_REF)?));
            }
        }
        let plan = Plan { algo, pack, objects, rewrites, pins, changes };
        let warning = self.commit_plan(&plan)?;
        self.catalogs = catalogs;
        self.post_commit = warning.is_some();
        self.drop_unused_pins(replaced);
        let done = Committed { warning };
        Ok(done)
    }
}
