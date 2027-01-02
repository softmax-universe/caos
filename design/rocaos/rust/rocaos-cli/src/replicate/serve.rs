//! Answering replication requests against a store.

use std::collections::{BTreeSet, HashMap, HashSet};

use rocaos::{create_git_delta, HeadStatus, RocaosError, Sha1Oid};

use super::proto::{encode_items, encode_oids, Item, Leaf, Request, State, Update};
use crate::{
    object::{self, Algo, Kind, Oid},
    pack,
    repo::{check_ref_name, Host, Incoming, Objects, RefUpdate, Repo, Snapshot},
    sync::tree::check_path,
    Error, Result, EXIT_CLOSURE, EXIT_CONFLICT, EXIT_NOT_FOUND,
};

/// Object bytes after which a fetched pack is closed.
const PACK_BYTES: usize = 32 << 20;

/// Objects that also answer whether an id is live.
pub trait Holder: Objects {
    fn has(&self, oid: &Oid) -> Result<bool>;
}

impl<H: Host> Holder for Repo<H> {
    fn has(&self, oid: &Oid) -> Result<bool> {
        self.contains(oid)
    }
}

impl Holder for Snapshot {
    fn has(&self, oid: &Oid) -> Result<bool> {
        Ok(self.head(oid)? == HeadStatus::Live)
    }
}

/// The references of `oid` a walk may follow: a shallow store may lack commit parents.
fn links(store: &impl Holder, oid: &Oid) -> Result<(Kind, Vec<Oid>, Vec<Oid>)> {
    let (kind, body) = store.get(oid)?;
    let mut links = object::references(oid.algo(), kind, &body)?;
    let mut parents = Vec::new();
    if kind == Kind::Commit {
        for parent in links.split_off(links.len().min(1)) {
            if !store.shallow() || store.has(&parent)? {
                parents.push(parent);
            }
        }
    }
    Ok((kind, links, parents))
}

/// Ids reachable from `wants`, less the history of `haves` and the trees where it is met.
/// Dependencies come before their dependents.
fn plan(store: &impl Holder, wants: &[Oid], haves: &[Oid]) -> Result<Vec<Item>> {
    // The commits and tags the other side has.
    let mut known = HashSet::new();
    let mut trees = Vec::new();
    let mut stack = Vec::new();
    for have in haves {
        if store.has(have)? {
            stack.push(*have);
        }
    }
    let tips: HashSet<Oid> = stack.iter().copied().collect();
    while let Some(oid) = stack.pop() {
        if !known.insert(oid) {
            continue;
        }
        let (kind, links, parents) = links(store, &oid)?;
        match kind {
            Kind::Commit => {
                if tips.contains(&oid) {
                    trees.extend(links);
                }
                stack.extend(parents);
            }
            Kind::Tag => stack.extend(links),
            Kind::Tree | Kind::Blob => trees.push(oid),
        }
    }
    // Their trees: what the new history most likely shares.
    let mut had = HashSet::new();
    while let Some(oid) = trees.pop() {
        if had.insert(oid) {
            trees.extend(links(store, &oid)?.1);
        }
    }

    enum Step {
        Visit(Oid),
        Emit(Oid),
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut stack: Vec<Step> = wants.iter().map(|&o| Step::Visit(o)).collect();
    while let Some(step) = stack.pop() {
        match step {
            Step::Emit(oid) => out.push(oid),
            Step::Visit(oid) => {
                if known.contains(&oid) || had.contains(&oid) || !seen.insert(oid) {
                    continue;
                }
                let (_, links, parents) = links(store, &oid)?;
                stack.push(Step::Emit(oid));
                stack.extend(links.into_iter().chain(parents).map(Step::Visit));
            }
        }
    }
    with_bases(store, out, &had)
}

/// Pairs each new tree entry with the one at the same path in the first parent's tree, if the
/// destination will have that one first.
fn with_bases(store: &impl Holder, out: Vec<Oid>, had: &HashSet<Oid>) -> Result<Vec<Item>> {
    let new: HashSet<Oid> = out.iter().copied().collect();
    let mut older = HashMap::new();
    for oid in &out {
        let (kind, links, parents) = links(store, oid)?;
        if let (Kind::Commit, Some(parent)) = (kind, parents.first()) {
            let old = self::links(store, parent)?.1;
            let mut pairs: Vec<(Oid, Oid)> = links.into_iter().zip(old).collect();
            while let Some((tree, old)) = pairs.pop() {
                if tree == old || !new.contains(&tree) || older.insert(tree, old).is_some() {
                    continue;
                }
                let ((kind, body), (old_kind, old_body)) = (store.get(&tree)?, store.get(&old)?);
                if kind == Kind::Tree && old_kind == Kind::Tree {
                    let before: HashMap<&[u8], Oid> = object::tree_entries(old.algo(), &old_body)?
                        .into_iter()
                        .filter(|e| e.mode != "160000")
                        .map(|e| (e.name, e.oid))
                        .collect();
                    for e in object::tree_entries(tree.algo(), &body)? {
                        pairs.extend(before.get(e.name).map(|&old| (e.oid, old)));
                    }
                }
            }
        }
    }
    let mut sent = HashSet::new();
    Ok(out
        .into_iter()
        .map(|oid| {
            let base = older.get(&oid).copied().filter(|b| had.contains(b) || sent.contains(b));
            sent.insert(oid);
            Item { oid, base }
        })
        .collect())
}

/// A pack of as many of `items` as fit, after the number of them.
fn fetch(store: &impl Holder, items: &[Item]) -> Result<Vec<u8>> {
    let Some(algo) = items.first().map(|i| i.oid.algo()) else {
        return Err(Error::usage("nothing to fetch"));
    };
    let mut writer = pack::Writer::new();
    let mut size = 0;
    for Item { oid, base } in items {
        if oid.algo() != algo {
            return Err(Error::usage("one pack holds one object format"));
        }
        let (kind, body) = store.get(oid)?;
        let delta = match base.filter(|base| base.algo() == algo) {
            Some(base) => {
                let (base_kind, old) = store.get(&base)?;
                let delta = (base_kind == kind).then(|| create_git_delta(&old, &body));
                delta.transpose()?.filter(|d| d.len() < body.len() / 2).map(|d| (base, d))
            }
            None => None,
        };
        match delta {
            Some((base, delta)) => writer.add_ref_delta(&base, &delta),
            None => writer.add(kind, &body),
        }
        size += body.len();
        if size >= PACK_BYTES {
            break;
        }
    }
    let mut out = writer.count().to_be_bytes().to_vec();
    out.extend(writer.finish(algo));
    Ok(out)
}

/// The requests that only read objects; `None` for the others.
pub fn read(store: &impl Holder, request: &Request) -> Option<Result<Vec<u8>>> {
    Some(match request {
        Request::Plan { wants, haves } => plan(store, wants, haves).map(|i| encode_items(&i)),
        Request::Missing { oids } => oids
            .iter()
            .filter_map(|o| match store.has(o) {
                Ok(true) => None,
                Ok(false) => Some(Ok(*o)),
                Err(e) => Some(Err(e)),
            })
            .collect::<Result<Vec<_>>>()
            .map(|o| encode_oids(&o)),
        Request::Fetch { items } => fetch(store, items),
        _ => return None,
    })
}

fn state<H: Host>(repo: &mut Repo<H>, workspaces: bool, extra: &[String]) -> Result<State> {
    let mut state = State::default();
    for algo in Algo::ALL {
        state.refs.extend(repo.refs(algo)?);
        if let Some(head) = repo.head_ref(algo)? {
            state.heads.push((algo, head));
        }
    }
    if !workspaces {
        return Ok(state);
    }
    let mut names: BTreeSet<String> = repo.workspaces()?;
    names.extend(extra.iter().cloned());
    for name in names {
        match repo.store().workspace_step_id(&name) {
            Ok(_) => {}
            Err(RocaosError::NotFound) => continue,
            Err(e) => return Err(e.into()),
        }
        // Creating an existing workspace changes nothing and tells its namespace.
        let sha1 = match repo.store().create_workspace::<Sha1Oid>(&name) {
            Ok(()) => true,
            Err(RocaosError::InvalidArgument(_)) => false,
            Err(e) => return Err(e.into()),
        };
        state.workspaces.push((name, sha1));
    }
    Ok(state)
}

fn import<H: Host>(repo: &mut Repo<H>, algo: Algo, data: &[u8]) -> Result<()> {
    repo.ingest_pack(algo, data).map_err(|e| match e.code {
        EXIT_CLOSURE => Error::new(
            EXIT_CLOSURE,
            format!(
                "{e} (an object is neither in the pack nor in the destination: history the \
                 source's commit horizon pruned cannot be seeded, start the replica from \
                 rocaos backup)"
            ),
        ),
        _ => e,
    })
}

/// Checks every change against the refs as they are, then makes them all. The caller is the
/// store's only writer, so nothing comes between.
fn update<H: Host>(
    repo: &mut Repo<H>,
    updates: &[Update],
    heads: &[(Algo, String)],
) -> Result<()> {
    let conflict = |m: String| Error::new(EXIT_CONFLICT, m);
    for algo in Algo::ALL {
        let mut names: BTreeSet<String> = repo.refs(algo)?.into_iter().map(|r| r.0).collect();
        let of_algo = |u: &&Update| u.new.or(u.old).is_some_and(|o| o.algo() == algo);
        for u in updates.iter().filter(of_algo) {
            check_ref_name(&u.name)?;
            if repo.get_ref(algo, &u.name)? != u.old {
                return Err(conflict(format!("compare-and-swap conflict on {}", u.name)));
            }
            match u.new {
                Some(new) if new.algo() != algo => {
                    return Err(Error::usage("a ref keeps its object format"))
                }
                Some(new) if !repo.contains(&new)? => {
                    return Err(Error::new(EXIT_CLOSURE, format!("{}: {new} is missing", u.name)))
                }
                Some(_) => names.insert(u.name.clone()),
                None => names.remove(&u.name),
            };
        }
        for name in &names {
            let mut at = name.as_str();
            while let Some((parent, _)) = at.rsplit_once('/') {
                if names.contains(parent) {
                    return Err(conflict(format!(
                        "directory/file conflict between {parent} and {name} \
                         (--delete-missing-refs removes refs the source no longer has)"
                    )));
                }
                at = parent;
            }
        }
    }
    // Every ref and HEAD in one write batch.
    let changes: Vec<RefUpdate> = updates
        .iter()
        .filter_map(|u| {
            let algo = u.new.or(u.old)?.algo();
            let (name, new) = (u.name.clone(), u.new);
            Some(RefUpdate { algo, name, new, expect: Some(u.old) })
        })
        .collect();
    match repo.apply_atomic(Incoming::None, &changes, heads, false) {
        Ok(_) => return Ok(()),
        Err(refused) if refused.is_too_large() => {}
        Err(refused) => return Err(refused.error),
    }
    // More refs than one batch holds.
    repo.deferred(|repo| {
        // Deletions first: a ref may turn into a directory.
        for u in updates.iter().filter(|u| u.new.is_none()) {
            if let Some(old) = u.old {
                repo.delete_ref(old.algo(), &u.name, Some(old))?;
            }
        }
        for u in updates {
            if let Some(new) = u.new {
                repo.set_ref(&u.name, new, Some(u.old))?;
            }
        }
        for (algo, head) in heads {
            repo.set_head(*algo, head)?;
        }
        Ok(())
    })
}

fn workspace<H: Host>(
    repo: &mut Repo<H>,
    handle: &str,
    deletes: &[String],
    puts: &[Leaf],
) -> Result<()> {
    repo.store().create_workspace::<Sha1Oid>(handle)?;
    repo.register_workspaces([handle])?;
    // Deletions first: a file may turn into a directory.
    for path in deletes {
        match repo.store().workspace_delete_leaf(handle, path) {
            Ok(()) | Err(RocaosError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
    }
    for leaf in puts {
        check_path(&leaf.path)?;
        let Oid::Sha1(oid) = leaf.oid else {
            return Err(Error::usage("workspaces replicate in SHA-1"));
        };
        repo.store().workspace_put_leaf(handle, &leaf.path, &leaf.mode, &oid)?;
    }
    Ok(())
}

/// Answers one request. Whoever calls it has checked that the peer may make it.
pub fn handle<H: Host>(repo: &mut Repo<H>, request: &Request) -> Result<Vec<u8>> {
    if let Some(answer) = read(repo, request) {
        return answer.map_err(|e| {
            if e.code == EXIT_NOT_FOUND {
                Error::not_found(format!("{e} (changed since it was listed)"))
            } else {
                e
            }
        });
    }
    match request {
        Request::State { workspaces, extra } => {
            return Ok(state(repo, *workspaces, extra)?.encode())
        }
        Request::Store { algo, pack } => import(repo, *algo, pack)?,
        // Durable when it returns; no flush may turn that into a refusal.
        Request::Update { updates, heads } => {
            return update(repo, updates, heads).map(|()| Vec::new())
        }
        Request::Workspace { handle, deletes, puts } => workspace(repo, handle, deletes, puts)?,
        Request::Plan { .. } | Request::Missing { .. } | Request::Fetch { .. } => {}
    }
    repo.flush()?;
    Ok(Vec::new())
}
