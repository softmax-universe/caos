//! `GET /log`, `/blame`, `/tree` and `/diff`. Everything is read from a published snapshot without the
//! writer lock; only a live workspace is read from the writer, briefly.

use std::{collections::HashMap, sync::Arc};

use rocaos::HeadStatus;
use rocaos_cli::{
    archive, blame as attribution, diff as treediff,
    inspect::{self, Overlay, Workspace},
    object::{Algo, Oid},
    Error, Result,
};

use super::{field, form, http::Response, Daemon, View};

/// Commits of `/log` without a `limit`.
const LOG_LIMIT: usize = 100;

pub(super) fn parameters(query: &str, known: &[&str]) -> Result<Vec<(String, String)>> {
    let fields = form(query)?;
    if let Some((key, _)) = fields.iter().find(|(k, _)| !known.contains(&k.as_str())) {
        return Err(Error::usage(format!("unknown parameter {key:?}")));
    }
    Ok(fields)
}

pub(super) fn flag(fields: &[(String, String)], key: &str) -> Result<bool> {
    match field(fields, key) {
        None | Some("0") => Ok(false),
        Some("1") => Ok(true),
        Some(v) => Err(Error::usage(format!("{key} is 0 or 1, not {v:?}"))),
    }
}

/// As `archive::resolve`, from the published refs.
pub(super) fn resolve(view: &View, name: &str) -> Result<Oid> {
    let refs = |algo| match algo {
        Algo::Sha1 => (&view.refs, &view.head),
        Algo::Sha256 => (&view.refs256, &view.head256),
    };
    archive::resolve_with(
        name,
        None,
        |algo| Ok(refs(algo).1.clone()),
        |algo, full| Ok(refs(algo).0.iter().find(|(n, _)| n == full).map(|(_, oid)| *oid)),
    )
}

pub fn log(d: &Daemon, query: &str) -> Result<Response> {
    let fields = parameters(query, &["ref", "limit"])?;
    let limit = field(&fields, "limit").map_or(Ok(LOG_LIMIT), |v| {
        v.parse().map_err(|_| Error::usage(format!("invalid limit {v:?}")))
    })?;
    let view = d.view()?;
    let start = resolve(&view, field(&fields, "ref").unwrap_or("HEAD"))?;
    let commits = inspect::log(&view.snapshot, start, limit)?;
    Ok(Response::json(inspect::log_json(&commits)))
}

pub fn blame(d: &Daemon, query: &str) -> Result<Response> {
    let fields = parameters(query, &["path", "ref", "start", "end"])?;
    let path = field(&fields, "path").filter(|p| !p.is_empty());
    let path = path.ok_or_else(|| Error::usage("path is required"))?;
    let range = attribution::Range::new(field(&fields, "start"), field(&fields, "end"))?;
    let view = d.view()?;
    let start = resolve(&view, field(&fields, "ref").unwrap_or("HEAD"))?;
    let blame = attribution::blame(&view.snapshot, start, path.as_bytes(), range)?;
    Ok(Response::json(blame.json()))
}

/// Reads workspaces under the writer lock and returns a view that has their objects. A new
/// view is published only if the current one lacks some (unsealed UDP writes, for one).
pub(super) fn workspaces(d: &Daemon, ids: &[Option<&str>]) -> Result<(Vec<Option<Workspace>>, Arc<View>)> {
    if ids.iter().all(Option::is_none) {
        return Ok((ids.iter().map(|_| None).collect(), d.view()?));
    }
    let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
    let read = ids
        .iter()
        .map(|id| id.map(|id| inspect::workspace(&repo, id, None)).transpose())
        .collect::<Result<Vec<_>>>()?;
    let mut view = d.view()?;
    for oid in read.iter().flatten().flat_map(Workspace::needs) {
        if view.snapshot.head(&oid)? != HeadStatus::Live {
            repo.flush()?;
            view = Daemon::capture(&repo)?;
            *d.current.write().map_err(|_| Error::io("snapshot lock"))? = view.clone();
            break;
        }
    }
    Ok((read, view))
}

pub fn tree(d: &Daemon, query: &str) -> Result<Response> {
    let fields = parameters(query, &["ref", "workspace", "path", "recursive"])?;
    let name = field(&fields, "ref");
    let id = field(&fields, "workspace");
    if name.is_some() && id.is_some() {
        return Err(Error::usage("only one of ref and workspace"));
    }
    let recursive = flag(&fields, "recursive")?;
    let subpath = field(&fields, "path").unwrap_or("");
    let (mut read, view) = workspaces(d, &[id])?;
    let mut trees = HashMap::new();
    let root = match read.pop().flatten() {
        Some(workspace) => workspace.root(&mut trees)?,
        None => {
            let oid = resolve(&view, name.unwrap_or("HEAD"))?;
            Some(archive::root_tree(&view.snapshot, oid)?)
        }
    };
    let objects = Overlay { objects: &view.snapshot, trees };
    let entries = match root {
        Some(tree) => inspect::ls_tree(&objects, tree, subpath, recursive)?,
        None if subpath.is_empty() => Vec::new(),
        None => return Err(Error::not_found(format!("path not found: {subpath}"))),
    };
    Ok(Response::json(inspect::ls_tree_json(&entries)))
}

pub fn diff(d: &Daemon, query: &str) -> Result<Response> {
    let known = ["base", "head", "base_workspace", "head_workspace", "path", "stat", "format"];
    let fields = parameters(query, &known)?;
    let stat = flag(&fields, "stat")?;
    let as_json = match field(&fields, "format") {
        None | Some("patch") => false,
        Some("json") => true,
        Some(v) => return Err(Error::usage(format!("format is patch or json, not {v:?}"))),
    };
    let side = |name: &str, workspace: &str| {
        match (field(&fields, name), field(&fields, workspace)) {
            (Some(name), None) => Ok((Some(name), None)),
            (None, Some(id)) => Ok((None, Some(id))),
            _ => Err(Error::usage(format!("exactly one of {name} and {workspace} is required"))),
        }
    };
    let sides = [side("base", "base_workspace")?, side("head", "head_workspace")?];
    let (read, view) = workspaces(d, &[sides[0].1, sides[1].1])?;
    let mut trees = HashMap::new();
    let mut roots = [None, None];
    for ((root, (name, _)), workspace) in roots.iter_mut().zip(sides).zip(&read) {
        *root = match (name, workspace) {
            (Some(name), _) => {
                Some(archive::root_tree(&view.snapshot, resolve(&view, name)?)?)
            }
            (None, Some(workspace)) => workspace.root(&mut trees)?,
            (None, None) => None,
        };
    }
    let [base, head] = roots;
    let objects = Overlay { objects: &view.snapshot, trees };
    let prefix = field(&fields, "path").unwrap_or("");
    let changes = treediff::changes(&objects, base, head, prefix)?;
    let files = treediff::files(&objects, changes)?;
    Ok(if as_json {
        Response::json(treediff::json(base, head, &files, !stat))
    } else if stat {
        Response::new(200, "text/plain; charset=utf-8", treediff::stat(&files))
    } else {
        Response::new(200, "text/x-diff; charset=utf-8", treediff::patch(&files))
    })
}
