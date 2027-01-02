//! Code search over the objects of a tree, with no checkout: every distinct blob is read and
//! scanned once, however many paths name it; see `docs/GIT_GREP_AND_SEARCH.md`.

use std::{
    collections::HashMap,
    ops::ControlFlow,
    rc::Rc,
    time::Instant,
    vec::IntoIter,
};

use crate::{
    inspect::{read_tree, Node, MAX_DEPTH},
    json::quote,
    object::{Kind, Oid},
    regex::{Matcher, TimedOut},
    repo::Objects,
    Error, Result,
};

/// A NUL byte within this many first bytes makes a blob binary.
const BINARY_PROBE: usize = 8 << 10;

pub struct Options {
    pub matcher: Matcher,
    /// Search binary blobs too.
    pub text: bool,
    /// Lines shown before and after a match.
    pub context: usize,
    /// Matching lines of one file at most.
    pub max_count: Option<usize>,
    /// Only the file or directory with this path, without a trailing `/`; empty for everything.
    pub prefix: Vec<u8>,
    pub deadline: Option<Instant>,
}

impl Options {
    pub fn new(matcher: Matcher) -> Options {
        Options {
            matcher,
            text: false,
            context: 0,
            max_count: None,
            prefix: Vec::new(),
            deadline: None,
        }
    }
}

/// `./a/b/` as `a/b`.
pub fn path_prefix(mut prefix: &[u8]) -> Vec<u8> {
    prefix = prefix.strip_prefix(b"./").unwrap_or(prefix);
    while let Some(rest) = prefix.strip_prefix(b"/") {
        prefix = rest;
    }
    while let Some(rest) = prefix.strip_suffix(b"/") {
        prefix = rest;
    }
    if prefix == b"." { Vec::new() } else { prefix.to_vec() }
}

/// A matching line, or one of its context.
pub struct Line {
    pub number: u64,
    pub matched: bool,
    /// Without the `\n`.
    pub text: Vec<u8>,
}

/// The lines of one content to show, in order.
fn scan(options: &Options, data: &[u8]) -> std::result::Result<Vec<Line>, TimedOut> {
    if !options.text && data[..data.len().min(BINARY_PROBE)].contains(&0) {
        return Ok(Vec::new());
    }
    let lines: Vec<&[u8]> = data
        .split_inclusive(|&b| b == b'\n')
        .map(|l| l.strip_suffix(b"\n").unwrap_or(l))
        .collect();
    let max = options.max_count.unwrap_or(usize::MAX);
    let mut hits = Vec::new();
    for (i, line) in lines.iter().enumerate() {
        if hits.len() >= max {
            break;
        }
        if options.matcher.matches_by(line, options.deadline)? {
            hits.push(i);
        }
    }
    let mut out = Vec::new();
    let mut done = 0;
    for &hit in &hits {
        let to = hit.saturating_add(options.context).min(lines.len() - 1);
        for i in hit.saturating_sub(options.context).max(done)..=to {
            let matched = hits.binary_search(&i).is_ok();
            out.push(Line { number: i as u64 + 1, matched, text: lines[i].to_vec() });
            done = i + 1;
        }
    }
    Ok(out)
}

#[derive(Debug, Default)]
pub struct Summary {
    /// Distinct blobs read.
    pub blobs_scanned: u64,
    /// Files with a match that were handed to the visitor.
    pub files_matched: u64,
    /// The deadline passed before everything was searched.
    pub timed_out: bool,
}

/// A directory being walked.
struct Frame {
    tree: Oid,
    /// Its path with a trailing `/`, empty for the root.
    path: Vec<u8>,
    rest: IntoIter<Node>,
    /// Matching files seen before it.
    before: u64,
    /// Levels of directories walked below it.
    height: usize,
}

/// Whether `path` is the prefix or below it.
fn under(path: &[u8], prefix: &[u8]) -> bool {
    prefix.is_empty()
        || path.strip_prefix(prefix).is_some_and(|r| r.is_empty() || r.starts_with(b"/"))
}

/// Searches the files below `root` in the bytewise order of their paths and hands each one with
/// matches to `visit`. Symlinks and gitlinks are passed over.
pub fn search(
    objects: &impl Objects,
    root: Oid,
    options: &Options,
    mut visit: impl FnMut(&[u8], Oid, &[Line]) -> Result<ControlFlow<()>>,
) -> Result<Summary> {
    let mut summary = Summary::default();
    let mut trees: HashMap<Oid, Vec<Node>> = HashMap::new();
    let mut blobs: HashMap<Oid, Rc<Vec<Line>>> = HashMap::new();
    // Trees searched as a whole without a match: not walked again, wherever they are mounted.
    // Each keeps its height: where it is mounted so deep that a walk would pass `MAX_DEPTH`, it
    // is walked again and refused, as without the cache.
    let mut barren: HashMap<Oid, usize> = HashMap::new();
    let mut entries = |tree: Oid| -> Result<IntoIter<Node>> {
        Ok(match trees.get(&tree) {
            Some(nodes) => nodes.clone(),
            None => {
                let nodes = read_tree(objects, &tree)?;
                trees.insert(tree, nodes.clone());
                nodes
            }
        }
        .into_iter())
    };
    let mut stack = vec![Frame {
        tree: root,
        path: Vec::new(),
        rest: entries(root)?,
        before: 0,
        height: 0,
    }];
    while let Some(frame) = stack.last_mut() {
        if options.deadline.is_some_and(|d| Instant::now() >= d) {
            summary.timed_out = true;
            break;
        }
        let Some(node) = frame.rest.next() else {
            // Only a tree that the prefix does not cut has been searched as a whole.
            let dir = &frame.path[..frame.path.len().saturating_sub(1)];
            let whole = under(dir, &options.prefix);
            if whole && frame.before == summary.files_matched {
                barren.insert(frame.tree, frame.height);
            }
            let height = frame.height;
            stack.pop();
            if let Some(parent) = stack.last_mut() {
                parent.height = parent.height.max(height + 1);
            }
            continue;
        };
        let path = [frame.path.as_slice(), &node.name].concat();
        let inside = under(&path, &options.prefix);
        if node.is_dir() {
            let below = [path.as_slice(), b"/"].concat();
            let above = options.prefix.starts_with(&below);
            if !(inside || above) {
                continue;
            }
            let cached = barren.get(&node.oid).filter(|&&h| inside && stack.len() + h <= MAX_DEPTH);
            if let Some(&height) = cached {
                if let Some(parent) = stack.last_mut() {
                    parent.height = parent.height.max(height + 1);
                }
                continue;
            }
            if stack.len() > MAX_DEPTH {
                return Err(Error::usage("tree is nested too deeply"));
            }
            let rest = entries(node.oid)?;
            let before = summary.files_matched;
            stack.push(Frame { tree: node.oid, path: below, rest, before, height: 0 });
            continue;
        }
        if !inside || node.mode & 0o170000 != 0o100000 {
            continue;
        }
        let lines = match blobs.get(&node.oid) {
            Some(lines) => lines.clone(),
            None => {
                let (kind, body) = objects.get(&node.oid)?;
                if kind != Kind::Blob {
                    return Err(Error::corruption(format!("{} is not a blob", node.oid)));
                }
                summary.blobs_scanned += 1;
                let Ok(lines) = scan(options, &body) else {
                    summary.timed_out = true;
                    break;
                };
                let lines = Rc::new(lines);
                blobs.insert(node.oid, lines.clone());
                lines
            }
        };
        if !lines.is_empty() {
            summary.files_matched += 1;
            if visit(&path, node.oid, &lines)?.is_break() {
                break;
            }
        }
    }
    Ok(summary)
}

// ---- output ----

/// Appends the lines of one file as `git grep` prints them. `after` says whether another file
/// was written before, which with context is set apart by `--`.
pub fn text(
    out: &mut Vec<u8>,
    path: &[u8],
    lines: &[Line],
    numbers: bool,
    context: usize,
    after: bool,
) {
    let path = crate::inspect::quote_path("", path);
    let mut last = None;
    for line in lines {
        let gap = match last {
            None => after,
            Some(n) => line.number > n + 1,
        };
        if gap && context > 0 {
            out.extend_from_slice(b"--\n");
        }
        last = Some(line.number);
        let mark = if line.matched { b':' } else { b'-' };
        out.extend_from_slice(&path);
        out.push(mark);
        if numbers {
            out.extend(line.number.to_string().bytes());
            out.push(mark);
        }
        out.extend_from_slice(&line.text);
        out.push(b'\n');
    }
}

/// A matching line of one file, with its context.
pub struct Found<'a> {
    pub path: &'a [u8],
    pub oid: Oid,
    pub number: u64,
    pub text: &'a [u8],
    /// Only with context.
    pub before: &'a [Line],
    pub after: &'a [Line],
}

/// The matching lines among `lines`, each with the up to `context` lines around it.
pub fn matches<'a>(
    path: &'a [u8],
    oid: Oid,
    lines: &'a [Line],
    context: usize,
) -> impl Iterator<Item = Found<'a>> {
    let near = move |a: u64, b: u64| a.abs_diff(b) <= context as u64;
    lines.iter().enumerate().filter(|(_, l)| l.matched).map(move |(i, line)| {
        let start = lines[..i].iter().rposition(|l| !near(l.number, line.number));
        let end = lines[i + 1..].iter().position(|l| !near(l.number, line.number));
        Found {
            path,
            oid,
            number: line.number,
            text: &line.text,
            before: &lines[start.map_or(0, |s| s + 1)..i],
            after: &lines[i + 1..end.map_or(lines.len(), |e| i + 1 + e)],
        }
    })
}

/// One element of the `matches` array.
pub fn match_json(found: &Found, context: bool) -> String {
    let string = |bytes: &[u8]| quote(&String::from_utf8_lossy(bytes));
    let around = |lines: &[Line]| {
        let items: Vec<String> = lines
            .iter()
            .map(|l| format!("{{\"line\":{},\"text\":{}}}", l.number, string(&l.text)))
            .collect();
        format!("[{}]", items.join(","))
    };
    let context = if context {
        format!(",\"before\":{},\"after\":{}", around(found.before), around(found.after))
    } else {
        String::new()
    };
    format!(
        "{{\"path\":{},\"line\":{},\"oid\":\"{}\",\"text\":{}{context}}}",
        string(found.path),
        found.number,
        found.oid,
        string(found.text),
    )
}

pub fn json(matches: &[String], truncated: bool, summary: &Summary) -> String {
    format!(
        "{{\"matches\":[{}],\"truncated\":{truncated},\"blobs_scanned\":{}}}",
        matches.join(","),
        summary.blobs_scanned
    )
}
