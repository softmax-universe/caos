//! `/ui/blame`: each hunk of a file with the commit that brought it in.

use std::fmt::Write as _;

use rocaos_cli::{
    archive,
    blame::{self, signature, Range},
    inspect::{iso8601, PathSpine},
    object::Kind,
    repo::Objects,
    Error, Result,
};

use super::{
    super::inspect::resolve,
    browse::{is_binary, MAX_LINES, MAX_VIEW},
    encode, escape, show, Daemon, Query, Response,
};

pub fn page(d: &Daemon, q: &Query) -> Result<Response> {
    if q.get("workspace").is_some() {
        return Err(Error::usage("a workspace has no history to blame: use ref"));
    }
    let name = q.get("ref").unwrap_or("HEAD");
    let range = Range::new(q.get("start"), q.get("end"))?;
    let view = d.view()?;
    let objects = &view.snapshot;
    let start = resolve(&view, name)?;
    let (at, path) = (encode(name), encode(&q.1));
    let title = format!("Blame of {}", String::from_utf8_lossy(&q.1));
    let mut out = format!(
        "<h2>Blame of {} at {}</h2><p><a href=\"/ui/blob?ref={at}&amp;path={path}\">File</a></p>",
        show(&q.1),
        escape(name)
    );

    // Large and binary files are not worth attributing: check before the history is walked.
    let tree = archive::root_tree(objects, start)?;
    if let Some((mode, oid)) = PathSpine::new(&q.1)?.entry(objects, tree)? {
        if matches!(mode & 0o170000, 0o100000 | 0o120000) {
            if let (Kind::Blob, body) = objects.get(&oid)? {
                let lines = body.split_inclusive(|&b| b == b'\n').count();
                let refusal = if is_binary(&body) {
                    Some("Binary file, not shown.")
                } else if body.len() > MAX_VIEW || lines > MAX_LINES {
                    Some("Too large to show.")
                } else {
                    None
                };
                if let Some(refusal) = refusal {
                    let _ = write!(out, "<p>{refusal}</p>");
                    return Ok(super::page(200, &title, &out));
                }
            }
        }
    }

    let blame = blame::blame(objects, start, &q.1, range)?;
    out.push_str(
        "<table class=code><tr><th>Line</th><th>Commit</th><th>Author</th><th>Before</th>\
         <th></th></tr>",
    );
    for hunk in blame.hunks() {
        for (i, line) in hunk.iter().enumerate() {
            let n = line.number;
            let _ = write!(
                out,
                "<tr id=\"L{n}\"><td><a class=mono href=\"#L{n}\">{n}</a></td>"
            );
            if i == 0 {
                let origin = &blame.origins[&line.commit];
                let oid = line.commit.to_string();
                let (author, _, time, zone) = signature(&origin.commit.author);
                let badge = if origin.shallow {
                    " <span class=badge>horizon: may be older</span>"
                } else {
                    ""
                };
                let rows = hunk.len();
                let date = iso8601(time, zone);
                let _ = write!(
                    out,
                    "<td rowspan={rows}><a class=mono href=\"/ui/diff?oid={oid}\" \
                     title=\"{oid}\">{}</a>{badge}</td><td rowspan={rows}>{} \
                     <time>{}</time></td><td rowspan={rows}>",
                    &oid[..12],
                    escape(author),
                    date.split_once('T').map_or(date.as_str(), |(day, _)| day),
                );
                if let (Some(previous), Some(at)) = (origin.previous, line.previous_line) {
                    let _ = write!(
                        out,
                        "<a href=\"/ui/blob?ref={previous}&amp;path={path}#L{at}\">previous</a>"
                    );
                }
                out.push_str("</td>");
            }
            let content = line.content.strip_suffix(b"\n").unwrap_or(&line.content);
            let _ = write!(out, "<td><pre>{}</pre></td></tr>", show(content));
        }
    }
    out.push_str("</table>");
    if blame.lines.is_empty() {
        out.push_str("<p>Empty.</p>");
    }
    Ok(super::page(200, &title, &out))
}
