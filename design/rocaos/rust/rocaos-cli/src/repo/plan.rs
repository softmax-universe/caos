//! What an atomic update will record: tag pins, ref names and engine ref changes.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::{
    atomic::{RefUpdate, Rejected},
    Catalog, Host, Repo, PEEL_PIN, TAG_PIN,
};
use crate::{
    object::{self, Algo, Kind, Oid},
    Error, Result, EXIT_CLOSURE, EXIT_CONFLICT,
};

/// `(name, new stored id, old stored id)`.
pub(super) type Change<'a> = (&'a str, Option<Oid>, Option<Oid>);

impl<H: Host> Repo<H> {
    /// Records the incoming tags in `catalogs`; returns the pins of them and of what they tag.
    pub(super) fn plan_tags(
        &self,
        algo: Algo,
        objects: &[(Oid, Kind, Vec<u8>)],
        staged: &HashMap<Oid, Kind>,
        catalogs: &mut [Catalog; 2],
    ) -> Result<Vec<(String, Oid)>> {
        let tags = || objects.iter().filter(|o| o.1 == Kind::Tag);
        for (tag, _, body) in tags() {
            let blob = object::hash(algo, Kind::Blob, body);
            catalogs[algo as usize].tags.insert(tag.to_string(), blob);
        }
        let mut pins = Vec::new();
        for (tag, _, body) in tags() {
            let target = object::references(algo, Kind::Tag, body)?[0];
            if !staged.contains_key(&target) && !self.contains(&target)? {
                let what = format!("tag {tag} names missing object {target}");
                return Err(Error::new(EXIT_CLOSURE, what));
            }
            let known = &catalogs[algo as usize].tags;
            let peeled = known.get(&target.to_string()).copied().unwrap_or(target);
            pins.push((format!("{TAG_PIN}{tag}"), known[&tag.to_string()]));
            pins.push((format!("{PEEL_PIN}{tag}"), peeled));
        }
        Ok(pins)
    }

    /// Checks every ref update and records the names in `catalogs`; returns the changes of the
    /// engine's refs and the values that are replaced.
    pub(super) fn plan_refs<'a>(
        &self,
        updates: &'a [RefUpdate],
        staged: &HashMap<Oid, Kind>,
        catalogs: &mut [Catalog; 2],
        push: bool,
    ) -> std::result::Result<(Vec<Change<'a>>, Vec<Oid>), Rejected> {
        let mut changes = Vec::new();
        let mut replaced = Vec::new();
        let mut seen = HashSet::new();
        // The ref names as they will be.
        let mut names: [Option<BTreeSet<String>>; 2] = [None, None];
        for u in updates {
            let refuse = |error| Rejected { name: Some(u.name.clone()), error };
            let old = self.check_update(u, staged, push).map_err(refuse)?;
            if !seen.insert((u.algo as u8, u.name.as_str())) {
                return Err(refuse(Error::usage("a ref is updated twice")));
            }
            let slot = &mut names[u.algo as usize];
            if slot.is_none() {
                *slot = Some(self.refs(u.algo)?.into_iter().map(|r| r.0).collect());
            }
            let names = slot.as_mut().expect("just filled");
            let stored_old = old.map(|o| self.stored_id(&o));
            let catalog = &mut catalogs[u.algo as usize];
            match u.new {
                Some(new) => {
                    names.insert(u.name.clone());
                    catalog.names.insert(u.name.clone());
                    let stored = catalog.tags.get(&new.to_string()).copied().unwrap_or(new);
                    changes.push((u.name.as_str(), Some(stored), stored_old));
                }
                None if old.is_some() => {
                    names.remove(&u.name);
                    catalog.names.remove(&u.name);
                    changes.push((u.name.as_str(), None, stored_old));
                }
                None => {}
            }
            if let Some(old) = old.filter(|&old| Some(old) != u.new) {
                replaced.push(old);
            }
        }
        let clashes = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('/'));
        for u in updates.iter().filter(|u| push && u.new.is_some()) {
            let mut all = names[u.algo as usize].iter().flatten();
            if let Some(other) = all.find(|n| clashes(n, &u.name) || clashes(&u.name, n)) {
                let what = format!("directory/file conflict between {} and {other}", u.name);
                let error = Error::new(EXIT_CONFLICT, what);
                return Err(Rejected { name: Some(u.name.clone()), error });
            }
        }
        Ok((changes, replaced))
    }
}
