//! `GET /grep`, and the bounded search that it shares with `/ui/search`. Objects are read from
//! a published snapshot without the writer lock; only a live workspace is read from the writer,
//! briefly.

use std::{
    collections::HashMap,
    ops::ControlFlow,
    time::{Duration, Instant},
};

use rocaos_cli::{
    archive, grep,
    inspect::Overlay,
    json::quote,
    object::Oid,
    regex::Matcher,
    Error, Result,
};

use super::{
    field, form,
    http::Response,
    inspect::{flag, parameters, resolve, workspaces},
    Daemon,
};

const LIMIT: usize = 200;
const MAX_LIMIT: usize = 2000;
/// Time one request may search; what it has by then is answered as truncated.
const BUDGET: Duration = Duration::from_secs(10);
/// Bytes of one line that are answered, and how many of them come before the first match.
const MAX_LINE: usize = 1000;
const LEAD: usize = 100;

pub struct Query<'a> {
    pub pattern: &'a str,
    pub name: Option<&'a str>,
    pub workspace: Option<&'a str>,
    pub prefix: &'a [u8],
    pub ignore_case: bool,
    pub fixed: bool,
    pub limit: usize,
}

/// A matching line, cut to [`MAX_LINE`] bytes around its first match.
pub struct Hit {
    pub path: Vec<u8>,
    pub oid: Oid,
    pub number: u64,
    pub line: Vec<u8>,
    /// Where `text` starts and ends in `line`.
    from: usize,
    to: usize,
}

impl Hit {
    pub fn text(&self) -> &[u8] {
        &self.line[self.from..self.to]
    }

    pub fn cut(&self) -> bool {
        self.from > 0 || self.to < self.line.len()
    }

    /// The parts of `text` that match, at most 100 of them.
    pub fn marks(&self, matcher: &Matcher, deadline: Instant) -> Vec<(usize, usize)> {
        let mut marks = Vec::new();
        let mut at = self.from;
        while at < self.to && marks.len() < 100 {
            let Ok(Some((start, end))) = matcher.find_by(&self.line, at, Some(deadline)) else {
                break;
            };
            if start >= self.to {
                break;
            }
            if end > start {
                marks.push((start - self.from, end.min(self.to) - self.from));
            }
            at = end.max(start + 1);
        }
        marks
    }
}

pub struct Found {
    pub hits: Vec<Hit>,
    pub truncated: bool,
    pub options: grep::Options,
    pub deadline: Instant,
    pub summary: grep::Summary,
}

fn window(matcher: &Matcher, line: &[u8], deadline: Instant) -> (usize, usize) {
    if line.len() <= MAX_LINE {
        return (0, line.len());
    }
    let first = matcher.find_by(line, 0, Some(deadline)).ok().flatten().map_or(0, |m| m.0);
    let mut from = first.saturating_sub(LEAD).min(line.len() - MAX_LINE);
    let mut to = from + MAX_LINE;
    // Do not split a UTF-8 sequence.
    let inside = |at: usize| at < line.len() && line[at] & 0xc0 == 0x80;
    for _ in 0..3 {
        from += usize::from(inside(from));
        to -= usize::from(inside(to));
    }
    (from, to)
}

pub fn run(d: &Daemon, query: &Query) -> Result<Found> {
    if query.name.is_some() && query.workspace.is_some() {
        return Err(Error::usage("only one of ref and workspace"));
    }
    if query.pattern.is_empty() {
        return Err(Error::usage("q is required"));
    }
    let matcher = Matcher::new(query.pattern, query.fixed, query.ignore_case)?;
    let limit = query.limit.min(MAX_LIMIT);
    let mut options = grep::Options::new(matcher);
    options.prefix = grep::path_prefix(query.prefix);
    // One more than shown tells whether there are more.
    options.max_count = Some(limit + 1);
    let deadline = Instant::now() + BUDGET;
    options.deadline = Some(deadline);

    let (mut read, view) = workspaces(d, &[query.workspace])?;
    let mut trees = HashMap::new();
    let root = match read.pop().flatten() {
        Some(workspace) => workspace.root(&mut trees)?,
        None => {
            let oid = resolve(&view, query.name.unwrap_or("HEAD"))?;
            Some(archive::root_tree(&view.snapshot, oid)?)
        }
    };
    let objects = Overlay { objects: &view.snapshot, trees };
    let mut hits = Vec::new();
    let mut truncated = false;
    let mut summary = grep::Summary::default();
    if let Some(root) = root {
        summary = grep::search(&objects, root, &options, |path, oid, lines| {
            for line in lines.iter().filter(|l| l.matched) {
                if hits.len() == limit {
                    truncated = true;
                    return Ok(ControlFlow::Break(()));
                }
                let (from, to) = window(&options.matcher, &line.text, deadline);
                hits.push(Hit {
                    path: path.to_vec(),
                    oid,
                    number: line.number,
                    line: line.text.clone(),
                    from,
                    to,
                });
            }
            Ok(ControlFlow::Continue(()))
        })?;
    }
    truncated |= summary.timed_out;
    Ok(Found { hits, truncated, options, deadline, summary })
}

pub fn limit(value: Option<&str>) -> Result<usize> {
    value.map_or(Ok(LIMIT), |v| v.parse().map_err(|_| Error::usage(format!("invalid limit {v:?}"))))
}

pub fn handle(d: &Daemon, query: &str) -> Result<Response> {
    let known = ["q", "ref", "workspace", "path", "i", "fixed", "limit"];
    parameters(query, &known)?;
    let fields = form(query)?;
    let found = run(
        d,
        &Query {
            pattern: field(&fields, "q").unwrap_or(""),
            name: field(&fields, "ref"),
            workspace: field(&fields, "workspace"),
            prefix: field(&fields, "path").unwrap_or("").as_bytes(),
            ignore_case: flag(&fields, "i")?,
            fixed: flag(&fields, "fixed")?,
            limit: limit(field(&fields, "limit"))?,
        },
    )?;
    let string = |bytes: &[u8]| quote(&String::from_utf8_lossy(bytes));
    let matches: Vec<String> = found
        .hits
        .iter()
        .map(|h| {
            let cut = if h.cut() { ",\"text_truncated\":true" } else { "" };
            format!(
                "{{\"path\":{},\"line\":{},\"oid\":\"{}\",\"text\":{}{cut}}}",
                string(&h.path),
                h.number,
                h.oid,
                string(h.text()),
            )
        })
        .collect();
    Ok(Response::json(grep::json(&matches, found.truncated, &found.summary)))
}
