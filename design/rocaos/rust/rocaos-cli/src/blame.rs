//! Line by line attribution of a file without a checkout, as `git blame` does it; see
//! `docs/GIT_BLAME_AND_FILE_HISTORY.md`.
//!
//! Lines start out on the asked for commit and move to a parent for as long as that parent has
//! them. Only the trees along the path are read. There is no rename or copy detection.

use std::{
    cmp::Reverse,
    collections::{BinaryHeap, HashMap},
    fmt::Write as _,
    rc::Rc,
};

use crate::{
    diff,
    inspect::{self, iso8601, quote_path, Commit, PathSpine},
    json::quote,
    object::{Kind, Oid},
    repo::Objects,
    Error, Result,
};

/// The lines asked for, counted from 1.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Range {
    pub start: Option<usize>,
    pub end: Option<usize>,
}

fn number(text: &str) -> Result<usize> {
    let n = text.parse().ok().filter(|&n| n > 0);
    n.ok_or_else(|| Error::usage(format!("not a line number: {text:?}")))
}

impl Range {
    pub fn new(start: Option<&str>, end: Option<&str>) -> Result<Range> {
        let bound = |v: Option<&str>| v.filter(|v| !v.is_empty()).map(number).transpose();
        Ok(Range { start: bound(start)?, end: bound(end)? })
    }

    /// `<start>,<end>` of `-L`: either side may be left out, and `<end>` may be `+<count>`.
    pub fn parse(text: &str) -> Result<Range> {
        let (start, end) = text.split_once(',').unwrap_or((text, ""));
        let mut range = Range::new(Some(start), None)?;
        range.end = match end.strip_prefix('+') {
            Some(count) => Some(range.start.unwrap_or(1).saturating_add(number(count)? - 1)),
            None => Range::new(None, Some(end))?.end,
        };
        Ok(range)
    }

    /// The first and last line of a file of `total` lines, as indexes `from..to`. As in Git,
    /// bounds in the wrong order are swapped and an end past the file is cut.
    fn within(self, total: usize) -> Result<std::ops::Range<usize>> {
        let (mut start, mut end) = (self.start.unwrap_or(1), self.end.unwrap_or(total));
        if self.start.is_some() && self.end.is_some() && end < start {
            (start, end) = (end, start);
        }
        if (self.start.is_some() || self.end.is_some()) && (start > total || end == 0) {
            return Err(Error::usage(format!("the file has only {total} lines")));
        }
        Ok(start - 1..end.min(total))
    }
}

/// A commit that lines are attributed to.
#[derive(Debug)]
pub struct Origin {
    pub commit: Commit,
    /// The first parent that has the file: the version this commit changed.
    pub previous: Option<Oid>,
    /// No parent is there to look at: a root commit, or one at the horizon.
    pub boundary: bool,
    /// The commit horizon pruned a parent, so lines may be older than this commit.
    pub shallow: bool,
}

#[derive(Debug)]
pub struct Line {
    /// In the file that was asked for, from 1.
    pub number: usize,
    /// In the file as the commit has it, from 1.
    pub original: usize,
    pub commit: Oid,
    /// Where in the `previous` version the change was made, from 1.
    pub previous_line: Option<usize>,
    /// With its line end, if it has one.
    pub content: Vec<u8>,
}

#[derive(Debug)]
pub struct Blame {
    /// The commit that was asked about.
    pub head: Oid,
    pub path: Vec<u8>,
    /// Lines of the whole file, also those outside of the range.
    pub total: usize,
    pub lines: Vec<Line>,
    pub origins: HashMap<Oid, Origin>,
}

/// A commit that still has lines to hand on or to keep.
struct Suspect {
    commit: Commit,
    blob: Oid,
    data: Rc<Vec<u8>>,
    /// `(index in the asked for file, index in this version)`.
    lines: Vec<(usize, usize)>,
}

/// The blob of a file or symlink.
fn file_at(
    objects: &impl Objects,
    spine: &mut PathSpine,
    tree: Oid,
) -> Result<Option<(u32, Oid)>> {
    let entry = spine.entry(objects, tree)?;
    Ok(entry.filter(|(mode, _)| matches!(mode & 0o170000, 0o100000 | 0o120000)))
}

fn read_blob(objects: &impl Objects, oid: Oid) -> Result<Rc<Vec<u8>>> {
    match objects.get(&oid)? {
        (Kind::Blob, body) => Ok(Rc::new(body)),
        _ => Err(Error::corruption(format!("{oid} is not a blob"))),
    }
}

fn split(data: &[u8]) -> impl Iterator<Item = &[u8]> {
    data.split_inclusive(|&b| b == b'\n')
}

/// Where in the old file each new line that is not kept was put in: after the last kept line
/// before it.
fn anchors(map: &[Option<usize>], old_lines: usize) -> Vec<Option<usize>> {
    let mut after = 0;
    map.iter()
        .map(|kept| {
            let at = kept.unwrap_or(after);
            after = kept.map_or(after, |k| k + 1);
            (old_lines > 0).then(|| at.min(old_lines - 1) + 1)
        })
        .collect()
}

/// Attributes each line of `path`, as `start` has it, to the commit that brought it in.
pub fn blame(objects: &impl Objects, start: Oid, path: &[u8], range: Range) -> Result<Blame> {
    let mut spine = PathSpine::new(path)?;
    let commit = inspect::peel_to_commit(objects, start)?;
    let head = commit.oid;
    let shown = String::from_utf8_lossy(path);
    let (_, blob) = spine
        .entry(objects, commit.tree)?
        .ok_or_else(|| Error::not_found(format!("path not found: {shown}")))?;
    if file_at(objects, &mut spine, commit.tree)?.is_none() {
        return Err(Error::usage(format!("{shown} is not a file")));
    }
    let data = read_blob(objects, blob)?;
    let contents: Vec<&[u8]> = split(&data).collect();
    let total = contents.len();
    let asked = range.within(total)?;
    let first = asked.start;
    let mut found: Vec<Option<Line>> = asked.clone().map(|_| None).collect();
    let mut origins = HashMap::new();

    // The newest commit first, so that a commit has all of its lines when it is looked at.
    // (With skewed clocks it may come up again, with the lines that arrived late.)
    let mut queue = BinaryHeap::new();
    let mut pending = HashMap::new();
    // Queued commits in the order they were found, which breaks ties of their times.
    let mut order = vec![head];
    if !asked.is_empty() {
        queue.push((commit.timestamp, Reverse(0)));
        let lines = asked.map(|i| (i, i)).collect();
        pending.insert(head, Suspect { commit, blob, data: data.clone(), lines });
    }
    while let Some((_, Reverse(at))) = queue.pop() {
        let oid = order[at];
        let Some(Suspect { commit, blob, data, mut lines }) = pending.remove(&oid) else {
            continue;
        };
        let mut shallow = false;
        // The parents that have the file.
        let mut parents = Vec::new();
        let mut present = 0;
        for &parent in &commit.parents {
            let Some(parent) = inspect::parent_commit(objects, parent)? else {
                shallow = true;
                continue;
            };
            present += 1;
            if let Some((_, theirs)) = file_at(objects, &mut spine, parent.tree)? {
                parents.push((parent, theirs));
            }
        }
        let mut hand_on = |parent: Commit,
                           theirs: Oid,
                           data: &Rc<Vec<u8>>,
                           lines: Vec<(usize, usize)>| {
            if lines.is_empty() {
                return;
            }
            let entry = pending.entry(parent.oid).or_insert_with(|| {
                queue.push((parent.timestamp, Reverse(order.len())));
                order.push(parent.oid);
                Suspect { commit: parent, blob: theirs, data: data.clone(), lines: Vec::new() }
            });
            entry.lines.extend(lines);
        };
        // A parent with the very same file takes everything.
        if let Some(at) = parents.iter().position(|(_, theirs)| *theirs == blob) {
            let (parent, theirs) = parents.swap_remove(at);
            hand_on(parent, theirs, &data, lines);
            continue;
        }
        let mut previous = None;
        let mut anchor = Vec::new();
        for (parent, theirs) in parents {
            if lines.is_empty() {
                break;
            }
            let old = read_blob(objects, theirs)?;
            let map = diff::line_map(&old, &data);
            if previous.is_none() {
                previous = Some(parent.oid);
                anchor = anchors(&map, split(&old).count());
            }
            let mut passed = Vec::new();
            lines.retain(|&(line, here)| match map[here] {
                Some(there) => {
                    passed.push((line, there));
                    false
                }
                None => true,
            });
            hand_on(parent, theirs, &old, passed);
        }
        if lines.is_empty() {
            continue;
        }
        for (line, here) in lines {
            found[line - first] = Some(Line {
                number: line + 1,
                original: here + 1,
                commit: oid,
                previous_line: anchor.get(here).copied().flatten(),
                content: contents[line].to_vec(),
            });
        }
        let boundary = present == 0;
        origins
            .entry(oid)
            .or_insert(Origin { commit, previous, boundary, shallow });
    }
    let lines: Option<Vec<Line>> = found.into_iter().collect();
    let lines = lines.ok_or_else(|| Error::corruption("cyclic commit history"))?;
    Ok(Blame { head, path: spine.path(), total, lines, origins })
}

/// The parts of an `author` or `committer` line: name, `<email>`, seconds and zone.
pub fn signature(line: &str) -> (&str, &str, i64, &str) {
    let mut parts = line.rsplitn(3, ' ');
    let zone = parts.next().unwrap_or("");
    let seconds = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
    let who = parts.next().unwrap_or("");
    match who.rfind('<') {
        Some(at) => (who[..at].trim_end(), &who[at..], seconds, zone),
        None => (who, "<>", seconds, zone),
    }
}

/// The first line of the message, as `git blame` shows it.
fn summary(commit: &Commit) -> String {
    let message = String::from_utf8_lossy(&commit.message);
    let first = message.lines().find(|l| !l.trim().is_empty());
    first.map_or_else(|| format!("({})", commit.oid), str::to_string)
}

impl Blame {
    /// Runs of lines from one commit that are also next to each other there.
    pub fn hunks(&self) -> impl Iterator<Item = &[Line]> {
        self.lines.chunk_by(|a, b| a.commit == b.commit && a.original + 1 == b.original)
    }

    /// As `git blame --porcelain`, with a `shallow` header at the commit horizon.
    pub fn porcelain(&self) -> Vec<u8> {
        let mut out = Vec::new();
        let mut shown = std::collections::HashSet::new();
        for hunk in self.hunks() {
            for (i, line) in hunk.iter().enumerate() {
                let mut head = format!("{} {} {}", line.commit, line.original, line.number);
                if i == 0 {
                    let _ = write!(head, " {}", hunk.len());
                }
                head.push('\n');
                let origin = &self.origins[&line.commit];
                let new = i == 0 && shown.insert(line.commit);
                if new {
                    let c = &origin.commit;
                    for (who, text) in [("author", &c.author), ("committer", &c.committer)] {
                        let (name, mail, time, zone) = signature(text);
                        let _ = writeln!(
                            head,
                            "{who} {name}\n{who}-mail {mail}\n{who}-time {time}\n{who}-tz {zone}"
                        );
                    }
                    let _ = writeln!(head, "summary {}", summary(c));
                    if origin.boundary || origin.shallow {
                        head.push_str("boundary\n");
                    }
                    if origin.shallow {
                        head.push_str("shallow\n");
                    }
                }
                out.extend(head.bytes());
                if new {
                    let path = quote_path("", &self.path);
                    if let Some(previous) = origin.previous {
                        out.extend(format!("previous {previous} ").bytes());
                        out.extend(&path);
                        out.push(b'\n');
                    }
                    out.extend(b"filename ");
                    out.extend(&path);
                    out.push(b'\n');
                }
                out.push(b'\t');
                out.extend(&line.content);
                if !line.content.ends_with(b"\n") {
                    out.push(b'\n');
                }
            }
        }
        out
    }

    /// One line each: `^` marks a root commit, `~` the commit horizon.
    pub fn text(&self) -> Vec<u8> {
        let names: HashMap<Oid, String> = self
            .origins
            .iter()
            .map(|(oid, o)| (*oid, signature(&o.commit.author).0.to_string()))
            .collect();
        let width = names.values().map(|n| n.chars().count()).max().unwrap_or(0);
        let digits = self.total.to_string().len();
        let mut out = Vec::new();
        for line in &self.lines {
            let origin = &self.origins[&line.commit];
            let id = line.commit.to_string();
            let id = match (origin.shallow, origin.boundary) {
                (true, _) => format!("~{}", &id[..8]),
                (false, true) => format!("^{}", &id[..8]),
                (false, false) => id[..9].to_string(),
            };
            let (_, _, time, zone) = signature(&origin.commit.author);
            let (name, date, number) = (&names[&line.commit], iso8601(time, zone), line.number);
            out.extend(format!("{id} ({name:<width$} {date} {number:>digits$}) ").bytes());
            out.extend(&line.content);
            if !line.content.ends_with(b"\n") {
                out.push(b'\n');
            }
        }
        out
    }

    /// The hunks with their lines, and the commits they name. Bytes that are not UTF-8 are
    /// replaced.
    pub fn json(&self) -> String {
        let id = |oid: Option<Oid>| oid.map_or("null".into(), |o| format!("\"{o}\""));
        let lossy = |bytes: &[u8]| quote(&String::from_utf8_lossy(bytes));
        let hunks: Vec<String> = self
            .hunks()
            .map(|hunk| {
                let first = &hunk[0];
                let lines: Vec<String> = hunk
                    .iter()
                    .map(|l| lossy(l.content.strip_suffix(b"\n").unwrap_or(&l.content)))
                    .collect();
                format!(
                    "{{\"start\":{},\"end\":{},\"original_start\":{},\"commit\":\"{}\",\
                     \"previous_line\":{},\"lines\":[{}]}}",
                    first.number,
                    first.number + hunk.len() - 1,
                    first.original,
                    first.commit,
                    first.previous_line.map_or("null".into(), |n| n.to_string()),
                    lines.join(","),
                )
            })
            .collect();
        // In the order of their first line.
        let mut seen = std::collections::HashSet::new();
        let commits: Vec<String> = self
            .lines
            .iter()
            .filter(|l| seen.insert(l.commit))
            .map(|l| {
                let origin = &self.origins[&l.commit];
                let c = &origin.commit;
                format!(
                    "\"{}\":{{\"author\":{},\"committer\":{},\"timestamp\":{},\"summary\":{},\
                     \"previous\":{},\"boundary\":{},\"shallow\":{}}}",
                    l.commit,
                    quote(&c.author),
                    quote(&c.committer),
                    c.timestamp,
                    quote(&summary(c)),
                    id(origin.previous),
                    origin.boundary || origin.shallow,
                    origin.shallow,
                )
            })
            .collect();
        format!(
            "{{\"commit\":\"{}\",\"path\":{},\"total_lines\":{},\"hunks\":[{}],\
             \"commits\":{{{}}}}}",
            self.head,
            lossy(&self.path),
            self.total,
            hunks.join(","),
            commits.join(","),
        )
    }
}
