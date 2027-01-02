//! Structural tree diffs that never read identical subtrees, and unified patches as
//! `git diff` writes them.

use std::{cmp::Ordering, collections::HashMap, fmt::Write as _};

use crate::{
    inspect::{quote_path, read_tree, Node, MAX_DEPTH},
    json::quote,
    object::{Kind, Oid},
    repo::Objects,
    Error, Result,
};

/// Above this many edits a region is shown as replaced as a whole.
const MAX_EDITS: isize = 4096;

/// The furthest reaching middle point of a shortest edit of `a` into `b` (Myers, linear
/// space): `(x, y)` with both halves smaller than the whole. `None` above `MAX_EDITS`.
fn middle(a: &[u32], b: &[u32]) -> Option<(usize, usize)> {
    let (n, m) = (a.len() as isize, b.len() as isize);
    let delta = n - m;
    let max = ((n + m + 1) / 2).min(MAX_EDITS);
    let off = max + 1;
    let mut fwd = vec![0isize; 2 * off as usize + 1];
    let mut bwd = fwd.clone();
    for d in 0..=max {
        let mut k = -d;
        while k <= d {
            let i = (k + off) as usize;
            let mut x = if k == -d || (k != d && fwd[i - 1] < fwd[i + 1]) {
                fwd[i + 1]
            } else {
                fwd[i - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[x as usize] == b[y as usize] {
                x += 1;
                y += 1;
            }
            fwd[i] = x;
            // The backward diagonal `c` is the forward diagonal `delta - c`.
            let c = delta - k;
            if delta % 2 != 0 && c.abs() < d && x + bwd[(c + off) as usize] >= n && y <= m && x <= n
            {
                return Some((x as usize, y as usize));
            }
            k += 2;
        }
        let mut k = -d;
        while k <= d {
            let i = (k + off) as usize;
            let mut x = if k == -d || (k != d && bwd[i - 1] < bwd[i + 1]) {
                bwd[i + 1]
            } else {
                bwd[i - 1] + 1
            };
            let mut y = x - k;
            while x < n && y < m && a[(n - 1 - x) as usize] == b[(m - 1 - y) as usize] {
                x += 1;
                y += 1;
            }
            bwd[i] = x;
            let c = delta - k;
            if delta % 2 == 0 && c.abs() <= d && x + fwd[(c + off) as usize] >= n && y <= m && x <= n
            {
                return Some(((n - x) as usize, (m - y) as usize));
            }
            k += 2;
        }
    }
    None
}

/// Marks the lines of `a` that are deleted and of `b` that are inserted.
fn compare(a: &[u32], b: &[u32], ca: &mut [bool], cb: &mut [bool]) {
    let head = a.iter().zip(b).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[head..], &b[head..]);
    let tail = a.iter().rev().zip(b.iter().rev()).take_while(|(x, y)| x == y).count();
    let (a, b) = (&a[..a.len() - tail], &b[..b.len() - tail]);
    let ca = &mut ca[head..head + a.len()];
    let cb = &mut cb[head..head + b.len()];
    let split = if a.is_empty() || b.is_empty() { None } else { middle(a, b) };
    match split.filter(|&(x, y)| (x, y) != (0, 0) && (x, y) != (a.len(), b.len())) {
        Some((x, y)) => {
            let (ca1, ca2) = ca.split_at_mut(x);
            let (cb1, cb2) = cb.split_at_mut(y);
            compare(&a[..x], &b[..y], ca1, cb1);
            compare(&a[x..], &b[y..], ca2, cb2);
        }
        None => {
            ca.fill(true);
            cb.fill(true);
        }
    }
}

/// A run of changed lines, possibly empty, between two unchanged ones.
#[derive(Clone, Copy)]
struct Group {
    start: usize,
    end: usize,
}

impl Group {
    fn first(changed: &[bool]) -> Group {
        let end = changed.iter().take_while(|&&c| c).count();
        Group { start: 0, end }
    }

    fn next(&mut self, changed: &[bool]) -> bool {
        if self.end == changed.len() {
            return false;
        }
        self.start = self.end + 1;
        self.end = self.start + changed[self.start..].iter().take_while(|&&c| c).count();
        true
    }

    fn previous(&mut self, changed: &[bool]) -> bool {
        if self.start == 0 {
            return false;
        }
        self.end = self.start - 1;
        self.start = self.end - changed[..self.end].iter().rev().take_while(|&&c| c).count();
        true
    }

    fn slide_up(&mut self, lines: &[u32], changed: &mut [bool]) -> bool {
        if self.start == 0 || lines[self.start - 1] != lines[self.end - 1] {
            return false;
        }
        self.start -= 1;
        self.end -= 1;
        changed[self.start] = true;
        changed[self.end] = false;
        while self.start > 0 && changed[self.start - 1] {
            self.start -= 1;
        }
        true
    }

    fn slide_down(&mut self, lines: &[u32], changed: &mut [bool]) -> bool {
        if self.end == lines.len() || lines[self.start] != lines[self.end] {
            return false;
        }
        changed[self.start] = false;
        changed[self.end] = true;
        self.start += 1;
        self.end += 1;
        while self.end < changed.len() && changed[self.end] {
            self.end += 1;
        }
        true
    }
}

/// Moves ambiguous changes to where Git puts them (`xdl_change_compact`, without the indent
/// heuristic): as far down as they go, unless that leaves a change of the other side behind.
fn compact(lines: &[u32], changed: &mut [bool], other: &[bool]) {
    let mut g = Group::first(changed);
    let mut o = Group::first(other);
    loop {
        if g.end != g.start {
            let (mut size, mut matching);
            loop {
                size = g.end - g.start;
                while g.slide_up(lines, changed) {
                    o.previous(other);
                }
                matching = (o.end > o.start).then_some(g.end);
                while g.slide_down(lines, changed) {
                    o.next(other);
                    if o.end > o.start {
                        matching = Some(g.end);
                    }
                }
                // Sliding may have merged groups: then start over with the larger one.
                if size == g.end - g.start {
                    break;
                }
            }
            if matching.is_some_and(|m| m != g.end) {
                while o.end == o.start && g.slide_up(lines, changed) {
                    o.previous(other);
                }
            }
        }
        if !g.next(changed) {
            break;
        }
        o.next(other);
    }
}

/// Lines with their ends; the last one may have none.
fn lines(data: &[u8]) -> Vec<&[u8]> {
    data.split_inclusive(|&b| b == b'\n').collect()
}

/// For each line of `new`, the index of the line of `old` that it keeps, as [`unified`] pairs
/// them; `None` for inserted lines.
pub fn line_map(old: &[u8], new: &[u8]) -> Vec<Option<usize>> {
    let (a, b) = (lines(old), lines(new));
    let (ca, cb) = changed(&a, &b);
    let mut kept = ca.iter().enumerate().filter(|(_, &c)| !c).map(|(i, _)| i);
    cb.iter().map(|&c| if c { None } else { kept.next() }).collect()
}

/// Which lines of `a` are deleted and which of `b` are inserted.
fn changed(a: &[&[u8]], b: &[&[u8]]) -> (Vec<bool>, Vec<bool>) {
    let mut ids: HashMap<&[u8], u32> = HashMap::new();
    let mut intern = |line| {
        let next = ids.len() as u32;
        *ids.entry(line).or_insert(next)
    };
    let ia: Vec<u32> = a.iter().map(|&l| intern(l)).collect();
    let ib: Vec<u32> = b.iter().map(|&l| intern(l)).collect();
    let (mut ca, mut cb) = (vec![false; a.len()], vec![false; b.len()]);
    compare(&ia, &ib, &mut ca, &mut cb);
    compact(&ia, &mut ca, &cb);
    compact(&ib, &mut cb, &ca);
    (ca, cb)
}

/// The unified diff of two texts, with the numbers of inserted and deleted lines.
pub struct TextDiff {
    pub hunks: Vec<u8>,
    pub insertions: u64,
    pub deletions: u64,
}

fn range(start: usize, len: usize) -> String {
    match len {
        0 => format!("{start},0"),
        1 => format!("{}", start + 1),
        _ => format!("{},{len}", start + 1),
    }
}

pub fn unified(old: &[u8], new: &[u8]) -> TextDiff {
    const CONTEXT: usize = 3;
    let (a, b) = (lines(old), lines(new));
    let (ca, cb) = changed(&a, &b);

    // Changed regions as `(old start, old end, new start, new end)`.
    let mut changes: Vec<[usize; 4]> = Vec::new();
    let (mut i, mut j) = (0, 0);
    while i < a.len() || j < b.len() {
        if ca.get(i) != Some(&true) && cb.get(j) != Some(&true) {
            i += 1;
            j += 1;
            continue;
        }
        let (si, sj) = (i, j);
        while ca.get(i) == Some(&true) {
            i += 1;
        }
        while cb.get(j) == Some(&true) {
            j += 1;
        }
        changes.push([si, i, sj, j]);
    }

    let mut out = TextDiff { hunks: Vec::new(), insertions: 0, deletions: 0 };
    let put = |out: &mut Vec<u8>, mark: u8, line: &[u8]| {
        out.push(mark);
        out.extend_from_slice(line);
        if !line.ends_with(b"\n") {
            out.extend_from_slice(b"\n\\ No newline at end of file\n");
        }
    };
    let mut at = 0;
    while at < changes.len() {
        let mut end = at + 1;
        while end < changes.len() && changes[end][0] - changes[end - 1][1] <= 2 * CONTEXT {
            end += 1;
        }
        let (first, last) = (changes[at], changes[end - 1]);
        let before = first[0].min(CONTEXT);
        let after = (a.len() - last[1]).min(CONTEXT);
        let (i0, i1) = (first[0] - before, last[1] + after);
        let (j0, j1) = (first[2] - before, last[3] + after);
        let header = format!("@@ -{} +{} @@\n", range(i0, i1 - i0), range(j0, j1 - j0));
        out.hunks.extend(header.bytes());
        let mut i = i0;
        for &[si, ei, sj, ej] in &changes[at..end] {
            a[i..si].iter().for_each(|l| put(&mut out.hunks, b' ', l));
            a[si..ei].iter().for_each(|l| put(&mut out.hunks, b'-', l));
            b[sj..ej].iter().for_each(|l| put(&mut out.hunks, b'+', l));
            out.deletions += (ei - si) as u64;
            out.insertions += (ej - sj) as u64;
            i = ei;
        }
        a[i..i1].iter().for_each(|l| put(&mut out.hunks, b' ', l));
        at = end;
    }
    out
}

// ---- trees ----

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Status {
    Added,
    Modified,
    Deleted,
    ModeChanged,
}

impl Status {
    pub fn name(self) -> &'static str {
        match self {
            Status::Added => "added",
            Status::Modified => "modified",
            Status::Deleted => "deleted",
            Status::ModeChanged => "mode_changed",
        }
    }
}

/// One changed file, symlink or gitlink.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: Vec<u8>,
    pub status: Status,
    /// Mode and object id.
    pub old: Option<(u32, Oid)>,
    pub new: Option<(u32, Oid)>,
}

struct Walk<'a, O: Objects> {
    objects: &'a O,
    /// A path without a trailing `/`; empty for everything.
    filter: Vec<u8>,
    changes: Vec<Change>,
}

impl<O: Objects> Walk<'_, O> {
    /// Whether `path` is at or under the filter, or (a directory) above it.
    fn wanted(&self, path: &[u8], dir: bool) -> bool {
        let under = |path: &[u8], root: &[u8]| {
            path.strip_prefix(root).is_some_and(|r| r.is_empty() || r.starts_with(b"/"))
        };
        self.filter.is_empty()
            || under(path, &self.filter)
            || (dir && under(&self.filter, path))
    }

    fn trees(
        &mut self,
        old: Option<Oid>,
        new: Option<Oid>,
        prefix: &[u8],
        depth: usize,
    ) -> Result<()> {
        // Equal ids mean equal content all the way down: nothing is read.
        if old == new {
            return Ok(());
        }
        if depth > MAX_DEPTH {
            return Err(Error::usage("tree is nested too deeply"));
        }
        let read = |tree: Option<Oid>| match tree {
            Some(tree) => read_tree(self.objects, &tree),
            None => Ok(Vec::new()),
        };
        let mut a = read(old)?.into_iter().peekable();
        let mut b = read(new)?.into_iter().peekable();
        loop {
            let order = match (a.peek(), b.peek()) {
                (Some(x), Some(y)) => x.sort_key().cmp(y.sort_key()),
                (Some(_), None) => Ordering::Less,
                (None, Some(_)) => Ordering::Greater,
                (None, None) => return Ok(()),
            };
            let x = if order != Ordering::Greater { a.next() } else { None };
            let y = if order != Ordering::Less { b.next() } else { None };
            self.entry(x, y, prefix, depth)?;
        }
    }

    /// One name, which is a directory on both sides or on neither.
    fn entry(
        &mut self,
        old: Option<Node>,
        new: Option<Node>,
        prefix: &[u8],
        depth: usize,
    ) -> Result<()> {
        let Some(node) = old.as_ref().or(new.as_ref()) else { return Ok(()) };
        let dir = node.is_dir();
        let path = [prefix, &node.name].concat();
        if !self.wanted(&path, dir) {
            return Ok(());
        }
        if dir {
            let below = [path.as_slice(), b"/"].concat();
            return self.trees(old.map(|n| n.oid), new.map(|n| n.oid), &below, depth + 1);
        }
        let old = old.map(|n| (n.mode, n.oid));
        let new = new.map(|n| (n.mode, n.oid));
        let status = match (old, new) {
            (None, _) => Status::Added,
            (_, None) => Status::Deleted,
            (Some(a), Some(b)) if a == b => return Ok(()),
            (Some(a), Some(b)) if a.1 == b.1 && a.0 & 0o170000 == b.0 & 0o170000 => {
                Status::ModeChanged
            }
            _ => Status::Modified,
        };
        self.changes.push(Change { path, status, old, new });
        Ok(())
    }
}

/// The changed paths from `old` to `new` (`None` is the empty tree), in Git's order.
pub fn changes(
    objects: &impl Objects,
    old: Option<Oid>,
    new: Option<Oid>,
    path_prefix: &str,
) -> Result<Vec<Change>> {
    if old.zip(new).is_some_and(|(a, b)| a.algo() != b.algo()) {
        return Err(Error::usage("the two sides are in different hash namespaces"));
    }
    let filter = path_prefix.trim_end_matches('/').as_bytes().to_vec();
    let mut walk = Walk { objects, filter, changes: Vec::new() };
    walk.trees(old, new, b"", 0)?;
    Ok(walk.changes)
}

// ---- patches ----

/// A change with its text difference.
pub struct FileDiff {
    pub change: Change,
    pub binary: bool,
    /// Sizes of the two contents.
    pub sizes: (u64, u64),
    pub insertions: u64,
    pub deletions: u64,
    pub patch: Vec<u8>,
}

/// What `git diff` shows as the content of an entry.
fn content(objects: &impl Objects, side: Option<(u32, Oid)>) -> Result<Vec<u8>> {
    let Some((mode, oid)) = side else { return Ok(Vec::new()) };
    if mode & 0o170000 == 0o160000 {
        return Ok(format!("Subproject commit {oid}\n").into_bytes());
    }
    match objects.get(&oid)? {
        (Kind::Blob, body) => Ok(body),
        _ => Err(Error::corruption(format!("{oid} is not a blob"))),
    }
}

/// As Git: a NUL byte near the start makes a file binary.
fn is_binary(data: &[u8]) -> bool {
    data[..data.len().min(8000)].contains(&0)
}

fn short(side: Option<(u32, Oid)>) -> String {
    side.map_or_else(|| "0000000".into(), |(_, oid)| oid.to_string()[..7].into())
}

/// One `diff --git` section.
fn section(
    objects: &impl Objects,
    path: &[u8],
    old: Option<(u32, Oid)>,
    new: Option<(u32, Oid)>,
    file: &mut FileDiff,
) -> Result<()> {
    let out = &mut file.patch;
    let (a, b) = (quote_path("a/", path), quote_path("b/", path));
    out.extend_from_slice(b"diff --git ");
    out.extend_from_slice(&a);
    out.push(b' ');
    out.extend_from_slice(&b);
    out.push(b'\n');
    let mut head = String::new();
    match (old, new) {
        (None, Some((mode, _))) => {
            let _ = writeln!(head, "new file mode {mode:06o}");
        }
        (Some((mode, _)), None) => {
            let _ = writeln!(head, "deleted file mode {mode:06o}");
        }
        (Some((x, _)), Some((y, _))) if x != y => {
            let _ = writeln!(head, "old mode {x:06o}\nnew mode {y:06o}");
        }
        _ => {}
    }
    let same = old.zip(new).is_some_and(|(x, y)| x.1 == y.1);
    if !same {
        let mode = match (old, new) {
            (Some((x, _)), Some((y, _))) if x == y => format!(" {x:06o}"),
            _ => String::new(),
        };
        let _ = writeln!(head, "index {}..{}{mode}", short(old), short(new));
    }
    out.extend(head.bytes());
    if same {
        return Ok(());
    }
    let (before, after) = (content(objects, old)?, content(objects, new)?);
    file.sizes = (before.len() as u64, after.len() as u64);
    let null = b"/dev/null".to_vec();
    let a = if old.is_some() { a } else { null.clone() };
    let b = if new.is_some() { b } else { null };
    if is_binary(&before) || is_binary(&after) {
        file.binary = true;
        out.extend_from_slice(b"Binary files ");
        out.extend_from_slice(&a);
        out.extend_from_slice(b" and ");
        out.extend_from_slice(&b);
        out.extend_from_slice(b" differ\n");
        return Ok(());
    }
    let text = unified(&before, &after);
    if !text.hunks.is_empty() {
        for (mark, name) in [(&b"--- "[..], a), (b"+++ ", b)] {
            out.extend_from_slice(mark);
            // Git ends a name with a space in it by a tab, so that `patch` sees where.
            let tab = name.contains(&b' ');
            out.extend(name);
            if tab {
                out.push(b'\t');
            }
            out.push(b'\n');
        }
        out.extend(text.hunks);
        file.insertions += text.insertions;
        file.deletions += text.deletions;
    }
    Ok(())
}

/// Reads the contents of the changed files and compares them.
pub fn files(objects: &impl Objects, changes: Vec<Change>) -> Result<Vec<FileDiff>> {
    changes
        .into_iter()
        .map(|change| {
            let (old, new) = (change.old, change.new);
            let path = change.path.clone();
            let mut file = FileDiff {
                change,
                binary: false,
                sizes: (0, 0),
                insertions: 0,
                deletions: 0,
                patch: Vec::new(),
            };
            // A file that becomes a symlink or gitlink is removed and made anew.
            if old.zip(new).is_some_and(|(x, y)| x.0 & 0o170000 != y.0 & 0o170000) {
                section(objects, &path, old, None, &mut file)?;
                section(objects, &path, None, new, &mut file)?;
                // The counts are of one content against the other, as `git diff --stat` has
                // them.
                if !file.binary {
                    let text = unified(&content(objects, old)?, &content(objects, new)?);
                    (file.insertions, file.deletions) = (text.insertions, text.deletions);
                }
                file.sizes = (
                    content(objects, old)?.len() as u64,
                    content(objects, new)?.len() as u64,
                );
            } else {
                section(objects, &path, old, new, &mut file)?;
            }
            Ok(file)
        })
        .collect()
}

pub fn patch(files: &[FileDiff]) -> Vec<u8> {
    files.iter().flat_map(|f| f.patch.iter().copied()).collect()
}

fn totals(files: &[FileDiff]) -> (u64, u64) {
    files.iter().fold((0, 0), |(i, d), f| (i + f.insertions, d + f.deletions))
}

/// As `git diff --stat`, with bars of at most 50 characters.
pub fn stat(files: &[FileDiff]) -> Vec<u8> {
    let mut out = Vec::new();
    if files.is_empty() {
        return out;
    }
    let names: Vec<Vec<u8>> = files.iter().map(|f| quote_path("", &f.change.path)).collect();
    let width = names.iter().map(|n| String::from_utf8_lossy(n).chars().count()).max().unwrap_or(0);
    let most = files.iter().map(|f| f.insertions + f.deletions).max().unwrap_or(0);
    let digits = most.to_string().len().max(if files.iter().any(|f| f.binary) { 3 } else { 1 });
    for (f, name) in files.iter().zip(&names) {
        out.push(b' ');
        out.extend_from_slice(name);
        let pad = width - String::from_utf8_lossy(name).chars().count();
        let value = if f.binary {
            format!("Bin {} -> {} bytes", f.sizes.0, f.sizes.1)
        } else {
            let scale = |n: u64| match n {
                0 => 0,
                n if most <= 50 => n,
                n => (n * 50 / most).max(1),
            };
            let bar = "+".repeat(scale(f.insertions) as usize)
                + &"-".repeat(scale(f.deletions) as usize);
            let count = f.insertions + f.deletions;
            let gap = if bar.is_empty() { "" } else { " " };
            format!("{count:>digits$}{gap}{bar}")
        };
        out.extend(format!("{:pad$} | {value}\n", "").bytes());
    }
    let (insertions, deletions) = totals(files);
    let plural = |n: u64, what: &str| format!("{n} {what}{}", if n == 1 { "" } else { "s" });
    let n = files.len() as u64;
    let mut summary = format!(" {} changed", plural(n, "file"));
    if insertions > 0 || deletions == 0 {
        let _ = write!(summary, ", {}(+)", plural(insertions, "insertion"));
    }
    if deletions > 0 || insertions == 0 {
        let _ = write!(summary, ", {}(-)", plural(deletions, "deletion"));
    }
    out.extend(summary.bytes());
    out.push(b'\n');
    out
}

/// The files and totals, each file with its patch if `patches`.
pub fn json(old: Option<Oid>, new: Option<Oid>, files: &[FileDiff], patches: bool) -> String {
    let id = |oid: Option<Oid>| oid.map_or("null".into(), |o| format!("\"{o}\""));
    let mode = |side: Option<(u32, Oid)>| {
        side.map_or("null".into(), |(m, _)| format!("\"{m:06o}\""))
    };
    let items: Vec<String> = files
        .iter()
        .map(|f| {
            let c = &f.change;
            let patch = if patches {
                format!(",\"patch\":{}", quote(&String::from_utf8_lossy(&f.patch)))
            } else {
                String::new()
            };
            format!(
                "{{\"path\":{},\"status\":\"{}\",\"old_mode\":{},\"new_mode\":{},\
                 \"old_oid\":{},\"new_oid\":{},\"binary\":{},\"insertions\":{},\
                 \"deletions\":{}{patch}}}",
                quote(&String::from_utf8_lossy(&c.path)),
                c.status.name(),
                mode(c.old),
                mode(c.new),
                id(c.old.map(|s| s.1)),
                id(c.new.map(|s| s.1)),
                f.binary,
                f.insertions,
                f.deletions,
            )
        })
        .collect();
    let (insertions, deletions) = totals(files);
    format!(
        "{{\"base_tree\":{},\"head_tree\":{},\"files\":[{}],\"insertions\":{insertions},\
         \"deletions\":{deletions}}}",
        id(old),
        id(new),
        items.join(",")
    )
}
