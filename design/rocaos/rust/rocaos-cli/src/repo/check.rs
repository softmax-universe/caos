//! The checks of one ref of an atomic update.

use std::collections::HashMap;

use super::{atomic::RefUpdate, check_ref_name, Host, Objects, Repo};
use crate::{
    object::{Kind, Oid},
    Error, Result, EXIT_CLOSURE, EXIT_CONFLICT,
};

impl<H: Host> Repo<H> {
    /// The ref's present value, if `update` may be applied to it.
    pub(super) fn check_update(
        &self,
        update: &RefUpdate,
        staged: &HashMap<Oid, Kind>,
        push: bool,
    ) -> Result<Option<Oid>> {
        let RefUpdate { algo, name, new, expect } = update;
        check_ref_name(name)?;
        let old = self.get_ref(*algo, name)?;
        if expect.is_some_and(|e| e != old) {
            return Err(Error::new(EXIT_CONFLICT, format!("compare-and-swap conflict on {name}")));
        }
        let Some(new) = *new else { return Ok(old) };
        if new.algo() != *algo {
            return Err(Error::usage("a ref keeps its object format"));
        }
        let staged = staged.get(&new).copied();
        if staged.is_none() && !self.contains(&new)? {
            let what = format!("{name}: target {new} is not in the store");
            return Err(Error::new(EXIT_CLOSURE, what));
        }
        if push && name.starts_with("refs/heads/") {
            let kind = match staged {
                Some(kind) => kind,
                None => self.get(&new)?.0,
            };
            if kind != Kind::Commit {
                return Err(Error::usage("a branch has to point to a commit"));
            }
        }
        Ok(old)
    }
}

impl<H: Host> Repo<H> {
    /// Unpins tags nothing names any more: housekeeping after an update, never a failure of it.
    pub(super) fn drop_unused_pins(&mut self, replaced: Vec<Oid>) {
        let released =
            self.deferred(|repo| replaced.into_iter().try_for_each(|old| repo.release_tag(old)));
        if let Err(e) = released {
            eprintln!("rocaos: warning: the update is stored, but old tag pins were kept: {e}");
        }
    }
}
