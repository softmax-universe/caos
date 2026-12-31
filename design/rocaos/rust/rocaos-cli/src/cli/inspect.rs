//! `rocaos log`, `ls-tree` and `diff`: history, listings and patches without a checkout.

use std::collections::HashMap;

use rocaos_cli::{
    archive, diff,
    inspect::{self, Overlay, Workspace},
    repo::{Repo, Snapshot},
    Error, Result,
};

use super::{emit, line, path, Args};

/// Pins the objects for reading; other processes need not wait while they are read.
fn release(repo: Repo) -> Result<Snapshot> {
    let snapshot = repo.snapshot()?;
    repo.close(false)?;
    Ok(snapshot)
}

pub fn log(args: &Args) -> Result<()> {
    args.allow(&["-n", "--json"])?;
    let (dir, name) = match &args.positional[1..] {
        [dir] => (dir, "HEAD"),
        [dir, name] => (dir, name.as_str()),
        _ => return Err(Error::usage("usage: rocaos log <store> [<ref_or_oid>] [-n <limit>]")),
    };
    let limit = args.value::<usize>("-n")?.unwrap_or(usize::MAX);
    let repo = Repo::open(path(dir))?;
    let start = archive::resolve(&repo, name, args.algo_flag())?;
    let commits = inspect::log(&release(repo)?, start, limit)?;
    if args.has("--json") {
        line(inspect::log_json(&commits))
    } else {
        emit(inspect::log_text(&commits).as_bytes())
    }
}

pub fn ls_tree(args: &Args) -> Result<()> {
    args.allow(&["--workspace", "-r", "--json"])?;
    let workspaces = args.values("--workspace");
    let usage = || {
        Error::usage("usage: rocaos ls-tree <store> <ref_or_oid|--workspace <ws>> [<subpath>]")
    };
    let mut rest = args.positional.iter().skip(1).map(String::as_str);
    let dir = rest.next().ok_or_else(usage)?;
    let name = match workspaces.len() {
        0 => Some(rest.next().ok_or_else(usage)?),
        1 => None,
        _ => return Err(usage()),
    };
    let subpath = rest.next().unwrap_or("");
    if rest.next().is_some() {
        return Err(usage());
    }
    let repo = Repo::open(path(dir))?;
    let (oid, workspace) = match name {
        Some(name) => (Some(archive::resolve(&repo, name, args.algo_flag())?), None),
        None => (None, Some(inspect::workspace(&repo, &workspaces[0], args.algo_flag())?)),
    };
    let snapshot = release(repo)?;
    let mut trees = HashMap::new();
    let tree = match (oid, workspace) {
        (Some(oid), _) => Some(archive::root_tree(&snapshot, oid)?),
        (_, Some(workspace)) => workspace.root(&mut trees)?,
        _ => None,
    };
    let objects = Overlay { objects: &snapshot, trees };
    let entries = match tree {
        Some(tree) => inspect::ls_tree(&objects, tree, subpath, args.has("-r"))?,
        // A workspace without files.
        None if subpath.is_empty() => Vec::new(),
        None => return Err(Error::not_found(format!("path not found: {subpath}"))),
    };
    if args.has("--json") {
        line(inspect::ls_tree_json(&entries))
    } else {
        emit(&inspect::ls_tree_text(&entries))
    }
}

pub fn diff(args: &Args) -> Result<()> {
    args.allow(&["--base-workspace", "--head-workspace", "--stat", "--json"])?;
    let usage = || {
        Error::usage(
            "usage: rocaos diff <store> <base|--base-workspace <ws>> <head|--head-workspace <ws>> \
             [--stat] [--json] [<path_prefix>]",
        )
    };
    let mut rest = args.positional.iter().skip(1).map(String::as_str);
    let dir = rest.next().ok_or_else(usage)?;
    // Each side is a ref (`false`) or a workspace (`true`).
    let mut side = |flag| match args.values(flag).as_slice() {
        [] => rest.next().map(|name| (false, name.to_string())).ok_or_else(usage),
        [id] => Ok((true, id.clone())),
        _ => Err(usage()),
    };
    let sides = [side("--base-workspace")?, side("--head-workspace")?];
    let prefix = rest.next().unwrap_or("");
    if rest.next().is_some() {
        return Err(usage());
    }

    let repo = Repo::open(path(dir))?;
    let mut read = Vec::new();
    for (is_workspace, name) in &sides {
        read.push(if *is_workspace {
            Ok(inspect::workspace(&repo, name, args.algo_flag())?)
        } else {
            Err(archive::resolve(&repo, name, args.algo_flag())?)
        });
    }
    let snapshot = release(repo)?;
    let mut trees = HashMap::new();
    let mut root = |side: &std::result::Result<Workspace, _>| match side {
        Ok(workspace) => workspace.root(&mut trees),
        Err(oid) => archive::root_tree(&snapshot, *oid).map(Some),
    };
    let (base, head) = (root(&read[0])?, root(&read[1])?);
    let objects = Overlay { objects: &snapshot, trees };
    let files = diff::files(&objects, diff::changes(&objects, base, head, prefix)?)?;
    let stat = args.has("--stat");
    if args.has("--json") {
        line(diff::json(base, head, &files, !stat))
    } else if stat {
        emit(&diff::stat(&files))
    } else {
        emit(&diff::patch(&files))
    }
}
