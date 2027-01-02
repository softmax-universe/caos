//! `rocaos grep`: code search over a commit, tree or workspace without a checkout.

use std::{collections::HashMap, ops::ControlFlow};

use rocaos_cli::{
    archive, grep,
    inspect::{self, Overlay},
    regex::Matcher,
    repo::Repo,
    Error, Result, EXIT_NOT_FOUND,
};

use super::{emit, line, path, Args};

const USAGE: &str = "usage: rocaos grep <store> <pattern> [<ref_or_oid>|--workspace <ws>] \
                     [<path_prefix>]";

pub fn run(args: &Args) -> Result<()> {
    args.allow(&[
        "--workspace",
        "-i",
        "--ignore-case",
        "-F",
        "--fixed-strings",
        "-n",
        "--line-number",
        "-C",
        "--context",
        "-a",
        "--text",
        "--max-count",
        "--json",
    ])?;
    let usage = || Error::usage(USAGE);
    let workspaces = args.values("--workspace");
    let mut rest = args.positional.iter().skip(1).map(String::as_str);
    let dir = rest.next().ok_or_else(usage)?;
    let pattern = rest.next().ok_or_else(usage)?;
    let name = match workspaces.len() {
        0 => Some(rest.next().unwrap_or("HEAD")),
        1 => None,
        _ => return Err(usage()),
    };
    let prefix = rest.next().unwrap_or("");
    if rest.next().is_some() {
        return Err(usage());
    }

    let fixed = args.has("-F") || args.has("--fixed-strings");
    let ignore_case = args.has("-i") || args.has("--ignore-case");
    let mut options = grep::Options::new(Matcher::new(pattern, fixed, ignore_case)?);
    options.text = args.has("-a") || args.has("--text");
    let context = match args.value::<usize>("-C")? {
        Some(n) => Some(n),
        None => args.value::<usize>("--context")?,
    };
    options.context = context.unwrap_or(0);
    options.max_count = args.value("--max-count")?;
    options.prefix = grep::path_prefix(prefix.as_bytes());

    let repo = Repo::open(path(dir))?;
    let (oid, workspace) = match name {
        Some(name) => (Some(archive::resolve(&repo, name, args.algo_flag())?), None),
        None => (None, Some(inspect::workspace(&repo, &workspaces[0], args.algo_flag())?)),
    };
    // The snapshot pins the objects; other processes need not wait while they are searched.
    let snapshot = repo.snapshot()?;
    repo.close(false)?;
    let mut trees = HashMap::new();
    let root = match (oid, workspace) {
        (Some(oid), _) => Some(archive::root_tree(&snapshot, oid)?),
        (_, Some(workspace)) => workspace.root(&mut trees)?,
        _ => None,
    };
    let objects = Overlay { objects: &snapshot, trees };

    let json = args.has("--json");
    let numbers = args.has("-n") || args.has("--line-number");
    let mut found = Vec::new();
    let mut summary = grep::Summary::default();
    if let Some(root) = root {
        let mut written = false;
        summary = grep::search(&objects, root, &options, |path, oid, lines| {
            if json {
                let context = options.context;
                found.extend(
                    grep::matches(path, oid, lines, context)
                        .map(|m| grep::match_json(&m, context > 0)),
                );
            } else {
                let mut out = Vec::new();
                grep::text(&mut out, path, lines, numbers, options.context, written);
                written = true;
                emit(&out)?;
            }
            Ok(ControlFlow::Continue(()))
        })?;
    }
    if json {
        line(grep::json(&found, false, &summary))?;
    }
    if summary.files_matched == 0 {
        return Err(Error::new(EXIT_NOT_FOUND, ""));
    }
    Ok(())
}
