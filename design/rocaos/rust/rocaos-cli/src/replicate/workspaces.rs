//! Mirroring `LtHash1024` workspaces from their 128-bucket `RIB1` sketches.

use std::collections::{BTreeSet, HashMap, HashSet};

use super::{
    proto::{Item, Leaf, Request, State},
    replicate_objects, transfer, Endpoint, Report,
};
use crate::{
    object::Oid,
    sync::{
        iblt,
        rpc::{self, Source},
        tree::{Entry, Manifest},
    },
    Error, Result, EXIT_CONFLICT,
};

const GITLINK: &str = "160000";

struct Changes {
    deletes: Vec<String>,
    puts: Vec<Leaf>,
    /// The destination's content of changed paths, as delta bases.
    old: HashMap<String, Oid>,
}

fn leaf(path: String, entry: Entry) -> Leaf {
    Leaf { path, mode: entry.mode, oid: entry.oid }
}

fn sketch(end: &Endpoint, handle: &str) -> Result<Vec<u8>> {
    end.sync(&rpc::Request::Sketch { handle: handle.into() })
}

fn manifest(end: &Endpoint, handle: &str) -> Result<Manifest> {
    let source = Source { is_ref: false, name: handle.into() };
    rpc::decode_manifest(&end.sync(&rpc::Request::Manifest { source })?)
}

/// The changes that turn `ours` into `theirs`, from the two sketches alone. `None` if they differ
/// by more than a sketch holds, or in mounts.
fn peel(theirs: &[u8], ours: &[u8]) -> Option<Changes> {
    let (theirs, ours) = iblt::difference(theirs, ours)?;
    let puts = theirs
        .iter()
        .map(|raw| rpc::decode_sync_entry(raw).map(|(path, entry)| leaf(path, entry)))
        .collect::<Option<Vec<_>>>()?;
    let kept: HashSet<&str> = puts.iter().map(|l| l.path.as_str()).collect();
    let mut deletes = Vec::new();
    let mut old = HashMap::new();
    for raw in ours {
        let (path, entry) = rpc::decode_sync_entry(&raw)?;
        if entry.mode != GITLINK {
            old.insert(path.clone(), entry.oid);
        }
        if !kept.contains(path.as_str()) {
            deletes.push(path);
        }
    }
    Some(Changes { deletes, puts, old })
}

fn compare(theirs: Manifest, ours: &Manifest) -> Changes {
    Changes {
        old: ours
            .iter()
            .filter(|(_, e)| e.mode != GITLINK)
            .map(|(p, e)| (p.clone(), e.oid))
            .collect(),
        deletes: ours.keys().filter(|p| !theirs.contains_key(*p)).cloned().collect(),
        puts: theirs
            .into_iter()
            .filter(|(p, e)| ours.get(p) != Some(e))
            .map(|(p, e)| leaf(p, e))
            .collect(),
    }
}

/// Copies the objects the leaves name, then changes the workspace.
fn apply(
    src: &Endpoint,
    dst: &Endpoint,
    handle: &str,
    changes: Changes,
    report: &mut Report,
) -> Result<()> {
    let mut seen = BTreeSet::new();
    let blobs = changes
        .puts
        .iter()
        .filter(|l| l.mode != GITLINK && seen.insert(l.oid.to_string()))
        .map(|l| Item { oid: l.oid, base: changes.old.get(&l.path).copied() })
        .collect();
    transfer(src, dst, blobs, report)?;
    // A gitlink's commit is another repository's and need not be in the source.
    for link in changes.puts.iter().filter(|l| l.mode == GITLINK) {
        let link: Oid = link.oid;
        if src.missing(vec![link])?.is_empty() {
            replicate_objects(src, dst, vec![link], Vec::new(), report)?;
        }
    }
    report.workspace_leaves += (changes.puts.len() + changes.deletes.len()) as u64;
    dst.call(&Request::Workspace {
        handle: handle.into(),
        deletes: changes.deletes,
        puts: changes.puts,
    })?;
    Ok(())
}

/// Brings one workspace of the destination up to the source's; whether it had to change.
fn one(
    src: &Endpoint,
    dst: &Endpoint,
    handle: &str,
    exists: bool,
    report: &mut Report,
) -> Result<bool> {
    let theirs = sketch(src, handle)?;
    if theirs.is_empty() {
        return Ok(false);
    }
    let wanted = iblt::step_id(&theirs).ok_or_else(|| Error::corruption("bad sketch"))?;
    let ours = if exists { sketch(dst, handle)? } else { Vec::new() };
    if iblt::step_id(&ours) == Some(wanted) {
        return Ok(false);
    }
    let diverged =
        || Error::new(EXIT_CONFLICT, format!("workspace {handle} differs after replication"));
    let base = if exists { ours } else { iblt::encode(&[], rpc::BUCKETS) };
    if let Some(changes) = peel(&theirs, &base) {
        apply(src, dst, handle, changes, report)?;
        if iblt::step_id(&sketch(dst, handle)?) != Some(wanted) {
            return Err(diverged());
        }
        return Ok(true);
    }
    // Too different for one sketch, or the source has mounts (mirrored as plain files).
    let theirs = manifest(src, handle)?;
    let ours = if exists { manifest(dst, handle)? } else { Manifest::new() };
    if exists && theirs == ours {
        return Ok(false);
    }
    let expected = theirs.clone();
    apply(src, dst, handle, compare(theirs, &ours), report)?;
    if manifest(dst, handle)? != expected {
        return Err(diverged());
    }
    Ok(true)
}

/// Mirrors every SHA-1 workspace of the source.
pub fn mirror(
    src: &Endpoint,
    dst: &Endpoint,
    theirs: &State,
    ours: &State,
    named: &[String],
    report: &mut Report,
) -> Result<()> {
    for name in named {
        if !theirs.workspaces.iter().any(|(n, _)| n == name) {
            return Err(Error::not_found(format!("workspace {name} not found in the source")));
        }
    }
    for (name, sha1) in &theirs.workspaces {
        let there = ours.workspaces.iter().find(|(n, _)| n == name);
        if !sha1 {
            report.workspaces_skipped += 1;
            continue;
        }
        if there.is_some_and(|(_, sha1)| !sha1) {
            return Err(Error::new(
                EXIT_CONFLICT,
                format!("workspace {name} is SHA-256 in the destination"),
            ));
        }
        if one(src, dst, name, there.is_some(), report)? {
            report.workspaces_updated += 1;
        }
    }
    Ok(())
}
