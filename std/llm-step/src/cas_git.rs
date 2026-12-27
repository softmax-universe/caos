//! The store a session runs on: objects through `caos cat-object` and
//! `caos put-object`, refs through the server's ref API (`CasStore`), and a
//! git repository only where git is the answer: a merge, and ancestry across
//! more history than a bounded walk of the session's spine will cover.
//!
//! Nothing here creates a repository up front. The one a merge needs is built
//! the first time something asks for it and kept for the rest of the step.

use std::cell::{RefCell, RefMut};

use session_protocol::v3::reconcile::MergeOutcome;
use session_protocol::v3::tree::{CommitInfo, TreeEntry};
use session_protocol::v3::{
    CasStore, CodeOps, GitStore, Mode, ObjectStore, Oid, RefUpdate, Signature, StoreError,
};

use crate::progress::{scratch_git_store, RefStore};

/// How many commits of the session's spine to walk before asking git. A
/// request's head is a few commits behind the ref's tip.
const SPINE_BUDGET: usize = 256;

pub struct CasGit {
    cas: CasStore,
    git: RefCell<Option<GitStore>>,
}

impl Default for CasGit {
    fn default() -> Self {
        CasGit::new()
    }
}

impl CasGit {
    pub fn new() -> CasGit {
        CasGit {
            cas: CasStore::new(),
            git: RefCell::new(None),
        }
    }

    /// Several refs moved in one transaction: all of them or none.
    pub fn ref_set(&self, updates: &[RefUpdate]) -> Result<(), String> {
        self.cas.ref_set(updates)
    }

    /// Is `ancestor` on the session's spine below `descendant`? A bounded walk
    /// of first parents answers it; when the walk runs out of budget git does,
    /// the way it does for any other ancestry question.
    pub fn on_spine(&self, ancestor: &Oid, descendant: &Oid) -> Result<bool, String> {
        if ancestor == descendant {
            return Ok(true);
        }
        match self
            .cas
            .on_spine_within(ancestor, descendant, SPINE_BUDGET)
            .map_err(String::from)?
        {
            Some(answer) => Ok(answer),
            None => CodeOps::is_ancestor(self, ancestor, descendant),
        }
    }

    fn git_in(slot: &RefCell<Option<GitStore>>) -> Result<RefMut<'_, GitStore>, String> {
        let mut slot = slot.borrow_mut();
        if slot.is_none() {
            *slot = Some(scratch_git_store()?);
        }
        Ok(RefMut::map(slot, |store| {
            store.as_mut().expect("the store was just built")
        }))
    }
}

impl ObjectStore for CasGit {
    fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, StoreError> {
        self.cas.read_blob(oid)
    }

    fn read_tree(&self, oid: &Oid) -> Result<Vec<TreeEntry>, StoreError> {
        self.cas.read_tree(oid)
    }

    fn read_commit(&self, oid: &Oid) -> Result<CommitInfo, StoreError> {
        self.cas.read_commit(oid)
    }

    fn write_blob(&mut self, bytes: &[u8]) -> Result<Oid, StoreError> {
        self.cas.write_blob(bytes)
    }

    fn write_tree(&mut self, entries: &[TreeEntry]) -> Result<Oid, StoreError> {
        self.cas.write_tree(entries)
    }

    fn write_commit(&mut self, commit: &CommitInfo) -> Result<Oid, StoreError> {
        self.cas.write_commit(commit)
    }
}

impl RefStore for CasGit {
    fn fetch_ref_value(&mut self, refname: &str) -> Result<Option<Oid>, String> {
        self.cas.ref_get(refname)
    }

    fn push_ref_value(
        &mut self,
        refname: &str,
        expected: Option<&Oid>,
        new: Option<&Oid>,
    ) -> Result<(), String> {
        self.cas.ref_set(&[RefUpdate {
            refname: refname.to_string(),
            expected: expected.cloned(),
            new: new.cloned(),
        }])
    }

    fn defer_writes(&mut self) {
        self.cas.defer_writes();
    }

    fn publish_deferred(&mut self, heads: &[Oid]) -> Result<(), String> {
        self.cas.publish_deferred(heads)
    }
}

impl CodeOps for CasGit {
    /// Ancestry as git answers it. A code commit's history has merges that a
    /// first-parent walk would miss; only the session's own spine
    /// ([`CasGit::on_spine`]) is walked that way.
    fn is_ancestor(&self, ancestor: &Oid, descendant: &Oid) -> Result<bool, String> {
        if ancestor == descendant {
            return Ok(true);
        }
        let git = Self::git_in(&self.git)?;
        CodeOps::is_ancestor(&*git, ancestor, descendant)
    }

    fn tree_of(&self, commit: &Oid) -> Result<Oid, String> {
        self.cas
            .read_commit(commit)
            .map(|commit| commit.tree)
            .map_err(String::from)
    }

    fn merge(&mut self, base: &Oid, ours: &Oid, theirs: &Oid) -> Result<MergeOutcome, String> {
        let outcome = {
            let mut git = Self::git_in(&self.git)?;
            CodeOps::merge(&mut *git, base, ours, theirs)?
        };
        if let MergeOutcome::Merged { tree } = &outcome {
            // git made the merged tree in its own repository. A commit of it
            // can only be written once the server holds it.
            let mut known = Vec::new();
            for commit in [base, ours, theirs] {
                known.push(self.tree_of(commit)?);
            }
            let git = Self::git_in(&self.git)?;
            publish_new(&*git, &mut self.cas, tree, &known)?;
        }
        Ok(outcome)
    }

    fn commit(
        &mut self,
        tree: &Oid,
        parents: &[Oid],
        message: &str,
        signature: &Signature,
    ) -> Result<Oid, String> {
        self.cas
            .write_commit(&CommitInfo {
                tree: tree.clone(),
                parents: parents.to_vec(),
                author: signature.clone(),
                committer: signature.clone(),
                extra_headers: Vec::new(),
                message: message.as_bytes().to_vec(),
            })
            .map_err(String::from)
    }

    fn implementation(&self) -> String {
        Self::git_in(&self.git)
            .map(|git| git.implementation())
            .unwrap_or_else(|_| "git-merge-tree/unknown".to_string())
    }
}

/// Copy `tree` from `source` to `target`, without what `target` already has:
/// `known` are trees of `target` at the same place, such as the two sides of a
/// merge and their base, so only entries that none of them has are written,
/// and the walk costs the depth of the change.
fn publish_new(
    source: &dyn ObjectStore,
    target: &mut dyn ObjectStore,
    tree: &Oid,
    known: &[Oid],
) -> Result<(), String> {
    if known.contains(tree) {
        return Ok(());
    }
    let entries = source.read_tree(tree).map_err(String::from)?;
    let mut siblings: Vec<TreeEntry> = Vec::new();
    for known in known {
        siblings.extend(target.read_tree(known).map_err(String::from)?);
    }
    for entry in &entries {
        let same: Vec<&TreeEntry> = siblings
            .iter()
            .filter(|sibling| sibling.name == entry.name)
            .collect();
        if same
            .iter()
            .any(|sibling| sibling.oid == entry.oid && sibling.mode == entry.mode)
        {
            continue;
        }
        match entry.mode {
            // A gitlink names a commit that is no part of this tree's objects.
            Mode::Commit => {}
            Mode::Tree => {
                let below: Vec<Oid> = same
                    .iter()
                    .filter(|sibling| sibling.mode == Mode::Tree)
                    .map(|sibling| sibling.oid.clone())
                    .collect();
                publish_new(source, target, &entry.oid, &below)?;
            }
            _ => {
                let bytes = source.read_blob(&entry.oid).map_err(String::from)?;
                let stored = target.write_blob(&bytes).map_err(String::from)?;
                if stored != entry.oid {
                    return Err(format!(
                        "the server stored blob {} as {stored}",
                        entry.oid
                    ));
                }
            }
        }
    }
    let stored = target.write_tree(&entries).map_err(String::from)?;
    if stored != *tree {
        return Err(format!("the server stored tree {tree} as {stored}"));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use session_protocol::v3::MemoryStore;

    use super::*;

    fn entry(name: &str, mode: Mode, oid: &Oid) -> TreeEntry {
        TreeEntry {
            name: name.to_string(),
            mode,
            oid: oid.clone(),
        }
    }

    /// `{a, d/{x}}` with `x` holding `x_contents`.
    fn tree(store: &mut MemoryStore, x_contents: &[u8]) -> Oid {
        let a = store.write_blob(b"a").unwrap();
        let x = store.write_blob(x_contents).unwrap();
        let d = store.write_tree(&[entry("x", Mode::Blob, &x)]).unwrap();
        store
            .write_tree(&[entry("a", Mode::Blob, &a), entry("d", Mode::Tree, &d)])
            .unwrap()
    }

    #[test]
    fn only_what_the_target_lacks_is_written() {
        let mut source = MemoryStore::new();
        let mut target = MemoryStore::new();
        let old = tree(&mut target, b"old");
        let new = tree(&mut source, b"new");

        publish_new(&source, &mut target, &new, &[old.clone()]).unwrap();

        let root = target.read_tree(&new).unwrap();
        let d = root.iter().find(|entry| entry.name == "d").unwrap();
        let x = &target.read_tree(&d.oid).unwrap()[0];
        assert_eq!(target.read_blob(&x.oid).unwrap(), b"new");
    }

    #[test]
    fn a_tree_the_target_has_is_not_read_from_the_source() {
        let source = MemoryStore::new();
        let mut target = MemoryStore::new();
        let held = tree(&mut target, b"held");

        publish_new(&source, &mut target, &held, &[held.clone()]).unwrap();
    }
}
