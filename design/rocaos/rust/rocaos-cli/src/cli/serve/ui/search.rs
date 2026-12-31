//! `/ui/search`: matching lines of a ref, commit or workspace.

use std::fmt::Write as _;

use rocaos_cli::Result;

use super::{super::search, encode, escape, show, Daemon, Query, Response};

fn form(q: &Query) -> String {
    let value = |key| escape(q.get(key).unwrap_or(""));
    let checked = |key| if q.get(key) == Some("1") { " checked" } else { "" };
    let at = if q.get("workspace").is_some() { "workspace" } else { "ref" };
    format!(
        "<form method=\"GET\" action=\"/ui/search\"><p>\
         <label>Pattern <input name=q value=\"{}\" required></label> \
         <label>{at} <input name={at} value=\"{}\"></label> \
         <label>Path <input name=path value=\"{}\"></label> \
         <label><input type=checkbox name=i value=1{}> Ignore case</label> \
         <label><input type=checkbox name=fixed value=1{}> Fixed string</label> \
         <button>Search</button></p></form>",
        value("q"),
        value(at),
        show(&q.1),
        checked("i"),
        checked("fixed"),
    )
}

pub fn page(d: &Daemon, q: &Query) -> Result<Response> {
    let mut out = format!("<h1>Search</h1>{}", form(q));
    let Some(pattern) = q.get("q") else { return Ok(super::page(200, "Search", &out)) };
    let found = search::run(
        d,
        &search::Query {
            pattern,
            name: q.get("ref"),
            workspace: q.get("workspace"),
            prefix: &q.1,
            ignore_case: q.get("i") == Some("1"),
            fixed: q.get("fixed") == Some("1"),
            limit: search::limit(q.get("limit"))?,
        },
    )?;
    let at = match q.get("workspace") {
        Some(id) => format!("workspace={}", encode(id)),
        None => format!("ref={}", encode(q.get("ref").unwrap_or("HEAD"))),
    };
    let count = found.hits.len();
    let _ = write!(out, "<p>{count} matching line{}", if count == 1 { "" } else { "s" });
    if found.truncated {
        out.push_str(" <span class=badge>truncated: narrow the search</span>");
    }
    out.push_str("</p>");

    let mut file: Option<&[u8]> = None;
    for hit in &found.hits {
        let link = format!("/ui/blob?{at}&amp;path={}", encode(&hit.path));
        if file != Some(&hit.path) {
            if file.is_some() {
                out.push_str("</table>");
            }
            let _ = write!(out, "<h3><a href=\"{link}\">{}</a></h3><table class=code>", show(&hit.path));
            file = Some(&hit.path);
        }
        let n = hit.number;
        let _ = write!(out, "<tr><td><a class=mono href=\"{link}#L{n}\">{n}</a></td><td><pre>");
        let text = hit.text();
        let mut done = 0;
        for (start, end) in hit.marks(&found.options.matcher, found.deadline) {
            // Never split a character: a byte pattern may match part of one.
            let start = boundary(text, start, false).max(done);
            let end = boundary(text, end, true).max(start);
            if end > start {
                out.push_str(&show(&text[done..start]));
                let _ = write!(out, "<mark>{}</mark>", show(&text[start..end]));
                done = end;
            }
        }
        out.push_str(&show(&text[done..]));
        out.push_str("</pre></td></tr>");
    }
    if file.is_some() {
        out.push_str("</table>");
    }
    Ok(super::page(200, "Search", &out))
}

/// `at` moved off the inside of a UTF-8 sequence.
fn boundary(text: &[u8], mut at: usize, up: bool) -> usize {
    while at > 0 && at < text.len() && text[at] & 0xc0 == 0x80 {
        if up {
            at += 1;
        } else {
            at -= 1;
        }
    }
    at
}
