//! `/ui/tree` and `/ui/blob`: the files of a ref, commit or workspace.

use std::{collections::HashMap, fmt::Write as _, sync::Arc};

use rocaos_cli::{
    archive,
    inspect::{self, read_tree, Node, Overlay},
    object::{Kind, Oid},
    repo::{Objects, Snapshot},
    Error, Result,
};

use super::{
    super::{inspect::resolve, inspect::workspaces, View},
    encode, escape, secured, show, Daemon, Query, Response,
};

/// Larger files are not shown in a page, only offered raw.
pub(super) const MAX_VIEW: usize = 2 << 20;
pub(super) const MAX_LINES: usize = 50_000;
const MAX_README: usize = 256 << 10;

/// The files that are looked at: a root tree (none in an empty workspace) and what holds it.
struct Source {
    view: Arc<View>,
    trees: HashMap<Oid, Vec<u8>>,
    root: Option<Oid>,
    /// `ref=..` or `workspace=..`, encoded.
    at: String,
    name: String,
}

impl Source {
    fn open(d: &Daemon, q: &Query) -> Result<Source> {
        let mut trees = HashMap::new();
        let (view, root, at, name) = match (q.get("ref"), q.get("workspace")) {
            (Some(_), Some(_)) => return Err(Error::usage("only one of ref and workspace")),
            (None, Some(id)) => {
                let (mut read, view) = workspaces(d, &[Some(id)])?;
                let root = match read.pop().flatten() {
                    Some(workspace) => workspace.root(&mut trees)?,
                    None => None,
                };
                (view, root, format!("workspace={}", encode(id)), format!("workspace {id}"))
            }
            (name, None) => {
                let name = name.unwrap_or("HEAD");
                let view = d.view()?;
                let root = archive::root_tree(&view.snapshot, resolve(&view, name)?)?;
                (view, Some(root), format!("ref={}", encode(name)), name.to_string())
            }
        };
        Ok(Source { view, trees, root, at, name })
    }

    fn objects(&self) -> Overlay<'_, Snapshot> {
        Overlay { objects: &self.view.snapshot, trees: self.trees.clone() }
    }

    /// The entry at `path`; `None` for the root.
    fn find(&self, objects: &impl Objects, path: &[u8]) -> Result<Option<Node>> {
        let missing = || {
            Error::not_found(format!("path not found: {}", String::from_utf8_lossy(path)))
        };
        let mut found: Option<Node> = None;
        for part in path.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
            let tree = match &found {
                None => self.root.ok_or_else(missing)?,
                Some(node) if node.is_dir() => node.oid,
                Some(_) => return Err(missing()),
            };
            found = read_tree(objects, &tree)?.into_iter().find(|n| n.name == part);
            if found.is_none() {
                return Err(missing());
            }
        }
        Ok(found)
    }

    /// The ref or workspace and the path, each part a link to its directory.
    fn breadcrumbs(&self, path: &[u8]) -> String {
        let at = &self.at;
        let mut out = format!("<h2><a href=\"/ui/tree?{at}\">{}</a>", escape(&self.name));
        let mut so_far = Vec::new();
        for part in path.split(|&b| b == b'/').filter(|p| !p.is_empty()) {
            if !so_far.is_empty() {
                so_far.push(b'/');
            }
            so_far.extend_from_slice(part);
            let _ = write!(
                out,
                " / <a href=\"/ui/tree?{at}&amp;path={}\">{}</a>",
                encode(&so_far),
                show(part)
            );
        }
        let _ = write!(out, "</h2><p><a href=\"/ui/search?{at}\">Search</a>");
        if at.starts_with("ref=") {
            let _ = write!(out, " · <a href=\"/ui/log?{at}\">History</a>");
        }
        out.push_str("</p>");
        out
    }
}

fn size(bytes: u64) -> String {
    match bytes {
        0..1024 => format!("{bytes} B"),
        1024..1_048_576 => format!("{:.1} KiB", bytes as f64 / 1024.0),
        _ => format!("{:.1} MiB", bytes as f64 / 1_048_576.0),
    }
}

pub(super) fn is_binary(data: &[u8]) -> bool {
    data.contains(&0)
}

pub fn tree(d: &Daemon, q: &Query) -> Result<Response> {
    let source = Source::open(d, q)?;
    let objects = source.objects();
    let parts: Vec<&[u8]> = q.1.split(|&b| b == b'/').filter(|p| !p.is_empty()).collect();
    let path = parts.join(&b'/');
    let dir = match source.find(&objects, &path)? {
        None => source.root,
        Some(node) if node.is_dir() => Some(node.oid),
        Some(node) if node.is_gitlink() => {
            return Err(Error::usage(format!("{} is a gitlink, not a directory", node.oid)))
        }
        Some(_) => {
            return Ok(super::redirect(&format!(
                "/ui/blob?{}&path={}",
                source.at,
                encode(&path)
            )))
        }
    };
    // Listing below the tree found by bytes also serves names that are not UTF-8.
    let entries = match dir {
        Some(dir) => inspect::ls_tree(&objects, dir, "", false)?,
        None => Vec::new(),
    };
    let at = &source.at;
    let mut out = source.breadcrumbs(&path);
    out.push_str("<table><tr><th>Mode</th><th>Kind</th><th>Object</th><th>Size</th><th>Name</th></tr>");
    for e in &entries {
        let node = &e.node;
        let full = if path.is_empty() {
            e.path.clone()
        } else {
            [path.as_slice(), b"/", &e.path].concat()
        };
        let page = if node.is_dir() { "tree" } else { "blob" };
        let link = format!("/ui/{page}?{at}&amp;path={}", encode(&full));
        let short = &node.oid.to_string()[..12];
        let _ = write!(out, "<tr><td class=mono>{:06o}</td><td>{}</td>", node.mode, node.kind());
        if node.is_gitlink() {
            // A commit of another repository: there is nothing to open here.
            let _ = write!(
                out,
                "<td class=mono>{}</td><td>-</td><td>{} <span class=badge>gitlink</span></td></tr>",
                node.oid,
                show(&e.path)
            );
            continue;
        }
        let _ = write!(
            out,
            "<td class=mono><a href=\"{link}\" title=\"{}\">{short}</a></td><td>{}</td>\
             <td><a href=\"{link}\">{}{}</a></td></tr>",
            node.oid,
            e.size.map_or("-".into(), size),
            show(&e.path),
            if node.is_dir() { "/" } else { "" },
        );
    }
    out.push_str("</table>");
    if entries.is_empty() {
        out.push_str("<p>Empty.</p>");
    }
    let readme = [&b"README.md"[..], b"README"].iter().find_map(|name| {
        entries.iter().find(|e| {
            e.path == *name
                && e.node.mode & 0o170000 == 0o100000
                && e.size.is_some_and(|s| s <= MAX_README as u64)
        })
    });
    if let Some(e) = readme {
        let (_, body) = objects.get(&e.node.oid)?;
        if !is_binary(&body) {
            let _ = write!(out, "<h3>{}</h3><pre class=box>{}</pre>", show(&e.path), show(&body));
        }
    }
    Ok(super::page(200, &source.name, &out))
}

/// The file itself. It is never served as anything a browser runs.
fn raw(name: &[u8], body: Vec<u8>) -> Response {
    let text = !is_binary(&body) && std::str::from_utf8(&body).is_ok();
    let file: String = String::from_utf8_lossy(name)
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() || "._-".contains(c) { c } else { '_' })
        .collect();
    let (kind, disposition) = if text {
        ("text/plain; charset=utf-8", "inline")
    } else {
        ("application/octet-stream", "attachment")
    };
    let mut response = secured(Response::new(200, kind, body));
    response
        .headers
        .push(("Content-Disposition", format!("{disposition}; filename=\"{file}\"")));
    response
}

pub fn blob(d: &Daemon, q: &Query) -> Result<Response> {
    let source = Source::open(d, q)?;
    let objects = source.objects();
    let path = &q.1;
    let node = source.find(&objects, path)?.filter(|n| !n.is_dir() && !n.is_gitlink());
    let node = node.ok_or_else(|| Error::usage("path does not name a file"))?;
    let (kind, body) = objects.get(&node.oid)?;
    if kind != Kind::Blob {
        return Err(Error::corruption(format!("{} is not a blob", node.oid)));
    }
    if q.get("raw") == Some("1") {
        return Ok(raw(&node.name, body));
    }
    let link = format!("/ui/blob?{}&amp;path={}&amp;raw=1", source.at, encode(path));
    let mut out = source.breadcrumbs(path);
    let _ = write!(
        out,
        "<p><span class=mono>{}</span> · {} ({} bytes) · mode {:06o}{} · <a href=\"{link}\">Raw</a></p>",
        node.oid,
        size(body.len() as u64),
        body.len(),
        node.mode,
        if node.mode & 0o170000 == 0o120000 { " (symlink to)" } else { "" },
    );
    // Only commits have a history to attribute lines to.
    if source.at.starts_with("ref=") && !is_binary(&body) {
        let _ = write!(
            out,
            "<p><a href=\"/ui/blame?{}&amp;path={}\">Blame</a></p>",
            source.at,
            encode(path)
        );
    }
    let lines = body.split_inclusive(|&b| b == b'\n').count();
    if is_binary(&body) {
        let _ = write!(out, "<p>Binary file, not shown. <a href=\"{link}\">Download</a></p>");
    } else if body.len() > MAX_VIEW || lines > MAX_LINES {
        let _ = write!(out, "<p>Too large to show. <a href=\"{link}\">Open raw</a></p>");
    } else {
        out.push_str("<table class=code>");
        for (i, line) in body.split_inclusive(|&b| b == b'\n').enumerate() {
            let line = line.strip_suffix(b"\n").unwrap_or(line);
            let n = i + 1;
            let _ = write!(
                out,
                "<tr id=\"L{n}\"><td><a class=mono href=\"#L{n}\">{n}</a></td>\
                 <td><pre>{}</pre></td></tr>",
                show(line)
            );
        }
        out.push_str("</table>");
    }
    Ok(super::page(200, &String::from_utf8_lossy(&node.name), &out))
}
