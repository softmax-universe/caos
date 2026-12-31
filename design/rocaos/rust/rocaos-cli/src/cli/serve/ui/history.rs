//! `/ui/log` and `/ui/diff`: commits and what they changed.

use std::{collections::HashMap, fmt::Write as _};

use rocaos_cli::{
    archive,
    diff::{self, FileDiff},
    inspect::{self, Commit, Overlay},
    object::Oid,
    repo::Objects,
    Error, Result, EXIT_NOT_FOUND,
};

use super::{
    super::{inspect::resolve, inspect::workspaces},
    encode, escape, show, Daemon, Query, Response,
};

const LOG_LIMIT: usize = 50;
const MAX_LOG: usize = 1000;
/// Files of one diff page that get a patch, and bytes of one patch that are shown.
const MAX_FILES: usize = 300;
const MAX_PATCH: usize = 256 << 10;
const BOUNDARY: &str = "<span class=badge>shallow boundary</span>";

/// Seconds since the epoch at `zone` (`+hhmm`) as ISO 8601.
fn iso8601(seconds: i64, zone: &str) -> String {
    let digits = zone.get(1..).filter(|z| z.len() == 4 && z.bytes().all(|b| b.is_ascii_digit()));
    let minutes: i64 = digits.map_or(0, |z| {
        let z: i64 = z.parse().unwrap_or(0);
        z / 100 * 60 + z % 100
    });
    let (sign, minutes) = if zone.starts_with('-') { ('-', minutes) } else { ('+', minutes) };
    let offset = if sign == '-' { -minutes } else { minutes };
    // Outside of about ±30,000 years the time is nonsense; do not overflow on it.
    let local = seconds.clamp(-1_000_000_000_000, 1_000_000_000_000) + offset * 60;
    let (days, time) = (local.div_euclid(86_400), local.rem_euclid(86_400));
    // Howard Hinnant's `civil_from_days`.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02}T{:02}:{:02}:{:02}{sign}{:02}:{:02}",
        time / 3600,
        time / 60 % 60,
        time % 60,
        minutes / 60,
        minutes % 60
    )
}

/// The name and the time of an `author` line, `Name <email> <seconds> <zone>`.
fn signature(line: &str) -> (&str, String) {
    let mut parts = line.rsplitn(3, ' ');
    let (zone, seconds, who) = (parts.next(), parts.next(), parts.next());
    match (who, seconds.and_then(|s| s.parse().ok()), zone) {
        (Some(who), Some(seconds), Some(zone)) => (who, iso8601(seconds, zone)),
        _ => (line, String::new()),
    }
}

fn describe(out: &mut String, commit: &Commit) {
    let oid = commit.oid.to_string();
    let (author, time) = signature(&commit.author);
    let _ = write!(
        out,
        "<p><a class=mono href=\"/ui/diff?commit={oid}\" title=\"{oid}\">{}</a> \
         <span class=mono>{oid}</span> · <a href=\"/ui/tree?ref={oid}\">files</a><br>\
         {} · <time>{time}</time>{}</p><pre class=box>{}</pre>",
        &oid[..12],
        escape(author),
        if commit.shallow { format!(" {BOUNDARY}") } else { String::new() },
        show(&commit.message),
    );
}

pub fn log(d: &Daemon, q: &Query) -> Result<Response> {
    let limit = q.get("limit").map_or(Ok(LOG_LIMIT), |v| {
        v.parse().map_err(|_| Error::usage(format!("invalid limit {v:?}")))
    })?;
    let limit = limit.min(MAX_LOG);
    let name = q.get("ref").unwrap_or("HEAD");
    let view = d.view()?;
    let start = resolve(&view, name)?;
    // One more than shown tells whether there is more.
    let mut commits = inspect::log(&view.snapshot, start, limit + 1)?;
    let more = commits.len() > limit;
    commits.truncate(limit);
    let mut out = format!("<h1>History of {}</h1>", escape(name));
    for commit in &commits {
        describe(&mut out, commit);
    }
    if more && limit < MAX_LOG {
        let _ = write!(
            out,
            "<p><a href=\"/ui/log?ref={}&amp;limit={}\">More</a></p>",
            encode(name),
            (limit * 2).clamp(1, MAX_LOG)
        );
    } else if commits.iter().any(|c| c.shallow) {
        out.push_str("<p>History stops where the commit horizon pruned parents.</p>");
    }
    Ok(super::page(200, "History", &out))
}

/// One patch, a line per element, coloured by what it is.
fn patch(out: &mut String, patch: &[u8]) {
    let mut shown = &patch[..patch.len().min(MAX_PATCH)];
    if shown.len() < patch.len() {
        let end = shown.iter().rposition(|&b| b == b'\n').map_or(0, |at| at + 1);
        shown = &shown[..end];
    }
    out.push_str("<div class=\"patch mono\">");
    let mut in_hunk = false;
    for line in shown.split_inclusive(|&b| b == b'\n') {
        let line = line.strip_suffix(b"\n").unwrap_or(line);
        if line.starts_with(b"diff --git ") {
            in_hunk = false;
        }
        let class = if line.starts_with(b"@@") {
            in_hunk = true;
            "hunk"
        } else if !in_hunk {
            "meta"
        } else {
            match line.first() {
                Some(b'+') => "add",
                Some(b'-') => "del",
                _ => "ctx",
            }
        };
        let _ = write!(out, "<span class={class}>{}</span>", show(line));
    }
    out.push_str("</div>");
    if shown.len() < patch.len() {
        out.push_str("<p>The rest of this patch is too large to show.</p>");
    }
}

/// The summary bar, the list of changed files and their patches.
fn render(out: &mut String, files: &[FileDiff], changed: usize) {
    let (added, removed) = files
        .iter()
        .fold((0, 0), |(a, r), f| (a + f.insertions, r + f.deletions));
    let plural = if changed == 1 { "" } else { "s" };
    let _ = write!(
        out,
        "<p><strong>{changed} file{plural} changed</strong> · <span class=plus>+{added}</span> \
         <span class=bad>-{removed}</span></p>"
    );
    if changed > files.len() {
        let _ = write!(
            out,
            "<p>Only the first {} files are shown and counted in lines.</p>",
            files.len()
        );
    }
    out.push_str("<table>");
    for (i, f) in files.iter().enumerate() {
        let counts = if f.binary {
            "binary".to_string()
        } else {
            format!(
                "<span class=plus>+{}</span> <span class=bad>-{}</span>",
                f.insertions, f.deletions
            )
        };
        let _ = write!(
            out,
            "<tr><td>{}</td><td><a href=\"#f{i}\">{}</a></td><td>{counts}</td></tr>",
            f.change.status.name(),
            show(&f.change.path),
        );
    }
    out.push_str("</table>");
    for (i, f) in files.iter().enumerate() {
        let _ = write!(out, "<h3 id=\"f{i}\">{}</h3>", show(&f.change.path));
        patch(out, &f.patch);
    }
}

/// The commit, its first parent's tree and its own. A root commit, and one whose parent the
/// horizon pruned, is compared with the empty tree.
fn of_commit(objects: &impl Objects, oid: Oid) -> Result<(Commit, Option<Oid>, bool)> {
    let commit = inspect::log(objects, oid, 1)?.pop();
    let mut commit = commit.ok_or_else(|| Error::not_found("no commit"))?;
    let Some(&parent) = commit.parents.first() else { return Ok((commit, None, false)) };
    match archive::root_tree(objects, parent) {
        Ok(tree) => Ok((commit, Some(tree), false)),
        Err(e) if e.code == EXIT_NOT_FOUND && objects.shallow() => {
            commit.shallow = true;
            Ok((commit, None, true))
        }
        Err(e) => Err(e),
    }
}

pub fn diff(d: &Daemon, q: &Query) -> Result<Response> {
    let mut out = String::new();
    let mut trees = HashMap::new();
    let (view, base, head) = if let Some(name) = q.get("commit") {
        if ["base", "head", "base_workspace", "head_workspace"].iter().any(|k| q.get(k).is_some()) {
            return Err(Error::usage("commit goes without base and head"));
        }
        let view = d.view()?;
        let (commit, base, pruned) = of_commit(&view.snapshot, resolve(&view, name)?)?;
        out.push_str("<h1>Commit</h1>");
        describe(&mut out, &commit);
        for parent in &commit.parents {
            let _ = write!(out, "<p class=mono>parent {parent}</p>");
        }
        if pruned {
            out.push_str(
                "<p>The first parent was pruned by the commit horizon: every file is shown as \
                 added.</p>",
            );
        }
        let head = Some(commit.tree);
        (view, base, head)
    } else {
        let side = |name: &str, workspace: &str| match (q.get(name), q.get(workspace)) {
            (Some(name), None) => Ok((Some(name), None)),
            (None, Some(id)) => Ok((None, Some(id))),
            _ => Err(Error::usage(format!("exactly one of {name} and {workspace} is required"))),
        };
        let sides = [side("base", "base_workspace")?, side("head", "head_workspace")?];
        let (read, view) = workspaces(d, &[sides[0].1, sides[1].1])?;
        let mut roots = [None, None];
        let mut names = [String::new(), String::new()];
        for (i, ((name, id), workspace)) in sides.iter().zip(&read).enumerate() {
            names[i] = name.map_or_else(
                || format!("workspace {}", id.unwrap_or_default()),
                str::to_string,
            );
            roots[i] = match (name, workspace) {
                (Some(name), _) => {
                    Some(archive::root_tree(&view.snapshot, resolve(&view, name)?)?)
                }
                (None, Some(workspace)) => workspace.root(&mut trees)?,
                (None, None) => None,
            };
        }
        let _ = write!(out, "<h1>{} → {}</h1>", escape(&names[0]), escape(&names[1]));
        (view, roots[0], roots[1])
    };
    let objects = Overlay { objects: &view.snapshot, trees };
    let prefix = std::str::from_utf8(&q.1).map_err(|_| Error::usage("path is not UTF-8"))?;
    let mut changes = diff::changes(&objects, base, head, prefix)?;
    let changed = changes.len();
    changes.truncate(MAX_FILES);
    let files = diff::files(&objects, changes)?;
    render(&mut out, &files, changed);
    Ok(super::page(200, "Diff", &out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn times_are_iso_8601_in_the_authors_zone() {
        assert_eq!(iso8601(0, "+0000"), "1970-01-01T00:00:00+00:00");
        assert_eq!(iso8601(1_700_000_000, "+0100"), "2023-11-14T23:13:20+01:00");
        assert_eq!(iso8601(951_782_400, "-0330"), "2000-02-28T20:30:00-03:30");
        assert_eq!(signature("a b <c@d> 0 +0000"), ("a b <c@d>", iso8601(0, "+0000")));
    }
}
