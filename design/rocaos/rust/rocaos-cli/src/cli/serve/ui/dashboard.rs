//! `/`: how to clone, what there is, and what the store takes on disk.

use std::{fmt::Write as _, fs};

use rocaos_cli::{repo::Usage, Error, Result};

use super::{encode, escape, Daemon, Response};

/// Refs of one kind and workspaces listed at most.
const LIMIT: usize = 500;

fn refs_table(out: &mut String, title: &str, prefix: &str, refs: &[&(String, String)]) {
    let named: Vec<_> = refs.iter().filter(|(n, _)| n.starts_with(prefix)).collect();
    let _ = write!(out, "<h2>{title} ({})</h2>", named.len());
    if named.is_empty() {
        out.push_str("<p>None.</p>");
        return;
    }
    out.push_str("<table>");
    for (name, oid) in named.iter().take(LIMIT) {
        let short = &name[prefix.len()..];
        // A name in both namespaces resolves to SHA-1, so SHA-256 refs are linked by id.
        let at = encode(if oid.len() == 64 { oid } else { name });
        let _ = write!(
            out,
            "<tr><td><a href=\"/ui/tree?ref={at}\">{}</a></td><td class=mono>{}</td>\
             <td><a href=\"/ui/log?ref={at}\">log</a></td>\
             <td><a href=\"/archive?ref={at}&amp;format=tar.gz&amp;prefix={}/\">.tar.gz</a></td></tr>",
            escape(short),
            &oid[..12],
            // A safe directory name whatever the ref is called.
            short.replace(|c: char| !c.is_ascii_alphanumeric() && c != '-' && c != '_', "-"),
        );
    }
    out.push_str("</table>");
    if named.len() > LIMIT {
        let _ = write!(out, "<p>Only the first {LIMIT} are shown.</p>");
    }
}

/// The `Host` header, if it looks like one; it goes into the commands to copy.
fn host_of(header: Option<&str>) -> &str {
    header
        .filter(|h| {
            !h.is_empty()
                && h.bytes().all(|b| b.is_ascii_alphanumeric() || b".-:[]_".contains(&b))
        })
        .unwrap_or("HOST:PORT")
}

pub fn page(d: &Daemon, host: Option<&str>) -> Result<Response> {
    let view = d.view()?;
    let refs: Vec<(String, String)> = (view.refs.iter().chain(&view.refs256))
        .map(|(n, oid)| (n.clone(), oid.to_string()))
        .collect();
    let refs: Vec<&(String, String)> = refs.iter().collect();

    // Workspaces and file sizes are the writer's: read them briefly under its lock.
    let (workspaces, total, usage, ridx) = {
        let repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
        let ids = repo.workspaces()?;
        let mut workspaces: Vec<(String, String)> = ids
            .iter()
            .filter_map(|id| {
                let step = repo.store().workspace_step_id(id).ok()?;
                Some((id.clone(), step.to_string()))
            })
            .collect();
        let total = workspaces.len();
        workspaces.truncate(LIMIT);
        let usage = Usage::of(repo.dir())?;
        let mut ridx = 0;
        for entry in fs::read_dir(repo.dir())? {
            ridx += u64::from(entry?.path().extension().is_some_and(|e| e == "ridx"));
        }
        (workspaces, total, usage, ridx)
    };

    let host = host_of(host);
    let auth = if d.admin.authenticated() { " --bearer-token-file token" } else { "" };
    let mut out = format!(
        "<h1>Repository</h1><pre class=box>git clone http://{host}/ repo\n\
         rocaos sync pull work http://{host} --handle WORKSPACE{auth}</pre>"
    );
    if d.admin.authenticated() {
        out.push_str("<p>Git asks for a password: give it the bearer token.</p>");
    }
    out.push_str(
        "<p><a href=\"/ui/tree?ref=HEAD\">Files of HEAD</a> · \
         <a href=\"/ui/log?ref=HEAD\">History of HEAD</a></p>",
    );
    refs_table(&mut out, "Branches", "refs/heads/", &refs);
    refs_table(&mut out, "Tags", "refs/tags/", &refs);

    let _ = write!(out, "<h2>Workspaces ({total})</h2>");
    if workspaces.is_empty() {
        out.push_str("<p>None.</p>");
    } else {
        out.push_str(
            "<table><tr><th>Workspace</th><th>LtHash1024 (16,384-bit) step digest</th>\
             <th></th><th></th></tr>",
        );
        for (id, step) in &workspaces {
            let at = encode(id);
            let _ = write!(
                out,
                "<tr><td><a href=\"/ui/tree?workspace={at}\">{}</a></td><td class=mono>{}</td>\
                 <td><a href=\"/ui/diff?base=HEAD&amp;head_workspace={at}\">diff from HEAD</a></td>\
                 <td><a href=\"/archive?workspace={at}&amp;format=tar.gz\">.tar.gz</a></td></tr>",
                escape(id),
                &step[..16],
            );
        }
        out.push_str("</table>");
    }

    out.push_str("<h2>Store</h2><table>");
    for (name, value) in [
        ("slab segments", usage.segments),
        (".ridx indexes", ridx),
        ("physical bytes", usage.physical),
        ("apparent bytes", usage.apparent),
        ("inodes", usage.inodes),
    ] {
        let _ = write!(out, "<tr><th>{name}</th><td>{value}</td></tr>");
    }
    out.push_str("</table>");
    Ok(super::page(200, "Repository", &out))
}
