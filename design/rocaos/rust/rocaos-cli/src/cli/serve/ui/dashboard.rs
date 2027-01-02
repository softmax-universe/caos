//! `/`: how to clone, what there is, and what the store takes on disk.

use std::{fmt::Write as _, fs};

use rocaos_cli::{doctor, repo::Usage, Error, Result};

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

/// `Reader::doctor` of the current view without a scrub, so no lock is held, and the verdict of
/// the last `GET /admin/doctor`, which did scrub.
fn health(out: &mut String, d: &Daemon) -> Result<()> {
    let report = doctor::examine(d.view()?.snapshot.reader(), false)?;
    let o = &report.objects;
    let mut rows = vec![
        ("last scrub", d.admin.scrub_status().to_string()),
        (
            "commit horizon",
            match report.commit_horizon {
                0 => "unlimited".into(),
                n => n.to_string(),
            },
        ),
        ("index check", if report.healthy() { "ok" } else { "DAMAGED" }.to_string()),
        ("live objects", o.live.to_string()),
        ("tombstoned objects", o.tombstoned.to_string()),
        ("cold-tier objects", o.cold_tier.to_string()),
        ("segment utilization", format!("{:.1}%", 100.0 * report.segment_utilization())),
        ("dead bytes", report.dead_bytes().to_string()),
        ("reclaimable by compaction", report.gc.reclaimable_bytes.to_string()),
        ("WAL frames to replay", report.wal.tail_frames.to_string()),
    ];
    let last = d.admin.last_doctor();
    if let Some((timestamp, full)) = &last {
        rows.extend([
            ("doctor", if full.healthy() { "ok" } else { "DAMAGED" }.to_string()),
            ("doctor run at (Unix time)", timestamp.to_string()),
        ]);
    }
    out.push_str("<h2>Health</h2><table>");
    for (name, value) in rows {
        let _ = write!(out, "<tr><th>{name}</th><td>{}</td></tr>", escape(&value));
    }
    out.push_str("</table>");
    if last.is_none() {
        out.push_str("<p>For a full report with a scrub, request <code>GET /admin/doctor</code>.</p>");
    }
    Ok(())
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
    // The admin figures are behind the token, as `/admin/*` is.
    if d.admin.authenticated() {
        health(&mut out, d)?;
    }
    Ok(super::page(200, "Repository", &out))
}
