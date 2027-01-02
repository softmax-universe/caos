//! Zero-checkout history and tree listings over snapshot reads, and live workspaces as trees
//! that exist in memory only; see `docs/GIT_LOG_TREE_AND_DIFF.md`.

use std::{
    collections::{BTreeMap, BinaryHeap, HashMap, HashSet},
    fmt::Write as _,
};

use rocaos::RocaosError;

use crate::{
    archive,
    json::quote,
    object::{self, Algo, Kind, Oid},
    repo::{Host, Objects, Repo},
    sync::iblt,
    Error, Result, EXIT_NOT_FOUND,
};

/// Directories and mounts nested deeper than this are refused.
pub const MAX_DEPTH: usize = 2048;

// ---- commit history ----

#[derive(Debug)]
pub struct Commit {
    pub oid: Oid,
    pub tree: Oid,
    pub parents: Vec<Oid>,
    pub author: String,
    pub committer: String,
    /// Committer time, seconds since the epoch.
    pub timestamp: i64,
    pub message: Vec<u8>,
    /// A parent was pruned by the commit horizon, so history stops here on that side.
    pub shallow: bool,
}

/// The time at the end of an `author` or `committer` line.
fn time_of(who: &str) -> i64 {
    who.rsplit(' ').nth(1).and_then(|t| t.parse().ok()).unwrap_or(0)
}

fn parse_commit(oid: Oid, body: &[u8]) -> Result<Commit> {
    let end = body.windows(2).position(|w| w == b"\n\n");
    let (headers, message) = match end {
        Some(at) => (&body[..at], &body[at + 2..]),
        None => (body, &body[..0]),
    };
    let (mut tree, mut parents) = (None, Vec::new());
    let (mut author, mut committer) = (String::new(), String::new());
    for line in headers.split(|&b| b == b'\n') {
        let line = String::from_utf8_lossy(line);
        let id = |hex: &str| {
            Oid::parse(hex)
                .ok()
                .filter(|o| o.algo() == oid.algo())
                .ok_or_else(|| Error::corruption(format!("bad object id in commit {oid}")))
        };
        match line.split_once(' ') {
            Some(("tree", v)) if tree.is_none() => tree = Some(id(v)?),
            Some(("parent", v)) => parents.push(id(v)?),
            Some(("author", v)) if author.is_empty() => author = v.into(),
            Some(("committer", v)) if committer.is_empty() => committer = v.into(),
            _ => {}
        }
    }
    let tree = tree.ok_or_else(|| Error::corruption(format!("commit {oid} names no tree")))?;
    let timestamp = time_of(&committer);
    Ok(Commit {
        oid,
        tree,
        parents,
        author,
        committer,
        timestamp,
        message: message.to_vec(),
        shallow: false,
    })
}

/// The commit behind a commit or tag.
pub fn peel_to_commit(objects: &impl Objects, mut oid: Oid) -> Result<Commit> {
    loop {
        let (kind, body) = objects.get(&oid)?;
        match kind {
            Kind::Commit => return parse_commit(oid, &body),
            Kind::Tag => oid = object::references(oid.algo(), kind, &body)?[0],
            _ => return Err(Error::usage(format!("{oid} is a {}, not a commit", kind.name()))),
        }
    }
}

/// A commit waiting to be listed: the newest first, then the one found first.
struct Queued(usize, Commit);

impl Queued {
    fn key(&self) -> (i64, std::cmp::Reverse<usize>) {
        (self.1.timestamp, std::cmp::Reverse(self.0))
    }
}
impl PartialEq for Queued {
    fn eq(&self, other: &Self) -> bool {
        self.key() == other.key()
    }
}
impl Eq for Queued {}
impl PartialOrd for Queued {
    fn partial_cmp(&self, other: &Self) -> Option<std::cmp::Ordering> {
        Some(self.cmp(other))
    }
}
impl Ord for Queued {
    fn cmp(&self, other: &Self) -> std::cmp::Ordering {
        self.key().cmp(&other.key())
    }
}

/// A path inside a tree, looked up along its own spine only: sibling subtrees are never read,
/// and a tree shared by many commits is read once.
pub struct PathSpine {
    parts: Vec<Vec<u8>>,
    /// The path ended in `/`, so it only names a directory.
    dir_only: bool,
    /// `(tree, depth)` to the entry of `parts[depth]` in that tree.
    seen: HashMap<(Oid, usize), Option<(u32, Oid)>>,
}

impl PathSpine {
    pub fn new(path: &[u8]) -> Result<PathSpine> {
        let parts: Vec<Vec<u8>> = path
            .split(|&b| b == b'/')
            .filter(|p| !p.is_empty() && *p != b".")
            .map(<[u8]>::to_vec)
            .collect();
        if parts.is_empty() || parts.iter().any(|p| p == b"..") {
            return Err(Error::usage(format!("invalid path {:?}", String::from_utf8_lossy(path))));
        }
        if parts.len() > MAX_DEPTH {
            return Err(Error::usage("path is nested too deeply"));
        }
        Ok(PathSpine { parts, dir_only: path.ends_with(b"/"), seen: HashMap::new() })
    }

    /// The path without redundant `/`.
    pub fn path(&self) -> Vec<u8> {
        self.parts.join(&b'/')
    }

    /// Mode and object id of the path below the root tree `tree`, if it is there.
    pub fn entry(&mut self, objects: &impl Objects, mut tree: Oid) -> Result<Option<(u32, Oid)>> {
        let mut found = None;
        for (depth, part) in self.parts.iter().enumerate() {
            if let Some((mode, oid)) = found {
                if mode & 0o170000 != 0o040000 {
                    return Ok(None);
                }
                tree = oid;
            }
            found = match self.seen.get(&(tree, depth)) {
                Some(&entry) => entry,
                None => {
                    let entry = read_tree(objects, &tree)?
                        .into_iter()
                        .find(|n| n.name == *part)
                        .map(|n| (n.mode, n.oid));
                    self.seen.insert((tree, depth), entry);
                    entry
                }
            };
            if found.is_none() {
                break;
            }
        }
        Ok(found.filter(|(mode, _)| !self.dir_only || mode & 0o170000 == 0o040000))
    }
}

/// The parent `oid` of a commit; `None` if the commit horizon pruned it.
pub fn parent_commit(objects: &impl Objects, oid: Oid) -> Result<Option<Commit>> {
    match objects.get(&oid) {
        Ok((Kind::Commit, body)) => parse_commit(oid, &body).map(Some),
        Ok(_) => Err(Error::corruption(format!("parent {oid} is not a commit"))),
        Err(e) if e.code == EXIT_NOT_FOUND && objects.shallow() => Ok(None),
        Err(e) if e.code == EXIT_NOT_FOUND => {
            Err(Error::corruption(format!("parent {oid} is missing")))
        }
        Err(e) => Err(e),
    }
}

/// The history of `start`, newest committer time first as `git log` lists it, at most `limit`
/// commits. A missing parent ends a shallow history and is corruption in any other.
pub fn log(objects: &impl Objects, start: Oid, limit: usize) -> Result<Vec<Commit>> {
    history(objects, start, limit, None)
}

/// [`log`] of the commits that change `path`, with the history simplification of
/// `git log -- <path>`: where a commit has the path as one of its parents has it, the commit is
/// left out and only that parent is followed.
pub fn log_path(
    objects: &impl Objects,
    start: Oid,
    limit: usize,
    path: &[u8],
) -> Result<Vec<Commit>> {
    history(objects, start, limit, Some(PathSpine::new(path)?))
}

fn history(
    objects: &impl Objects,
    start: Oid,
    limit: usize,
    mut spine: Option<PathSpine>,
) -> Result<Vec<Commit>> {
    let first = peel_to_commit(objects, start)?;
    // Each queued commit with its root tree.
    let mut seen = HashMap::from([(first.oid, first.tree)]);
    let mut pruned = HashSet::new();
    let mut queue = BinaryHeap::from([Queued(0, first)]);
    let mut out = Vec::new();
    while out.len() < limit {
        let Some(Queued(_, mut commit)) = queue.pop() else { break };
        let mine = match &mut spine {
            Some(spine) => spine.entry(objects, commit.tree)?,
            None => None,
        };
        // The parents to go on with, those not queued yet with their content.
        let mut next: Vec<Commit> = Vec::new();
        let mut present = 0;
        let mut same = false;
        for &parent in &commit.parents {
            if pruned.contains(&parent) {
                commit.shallow = true;
                continue;
            }
            let (tree, unseen) = match seen.get(&parent) {
                Some(&tree) => (tree, None),
                None => match parent_commit(objects, parent)? {
                    Some(found) => (found.tree, Some(found)),
                    None => {
                        pruned.insert(parent);
                        commit.shallow = true;
                        continue;
                    }
                },
            };
            present += 1;
            if let Some(spine) = &mut spine {
                if spine.entry(objects, tree)? == mine {
                    same = true;
                    next.clear();
                    next.extend(unseen);
                    break;
                }
            }
            next.extend(unseen);
        }
        for parent in next {
            if seen.insert(parent.oid, parent.tree).is_none() {
                queue.push(Queued(seen.len(), parent));
            }
        }
        // A root (or horizon floor) commit changes the path if it has it.
        if spine.is_none() || (!same && (present > 0 || mine.is_some())) {
            out.push(commit);
        }
    }
    Ok(out)
}

/// Seconds since the epoch at `zone` (`+hhmm`) as ISO 8601.
pub fn iso8601(seconds: i64, zone: &str) -> String {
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

pub fn log_json(commits: &[Commit]) -> String {
    let items: Vec<String> = commits
        .iter()
        .map(|c| {
            let parents: Vec<String> = c.parents.iter().map(|p| format!("\"{p}\"")).collect();
            let shallow = if c.shallow { ",\"shallow\":true" } else { "" };
            format!(
                "{{\"oid\":\"{}\",\"tree\":\"{}\",\"parents\":[{}],\"author\":{},\
                 \"committer\":{},\"timestamp\":{},\"message\":{}{shallow}}}",
                c.oid,
                c.tree,
                parents.join(","),
                quote(&c.author),
                quote(&c.committer),
                c.timestamp,
                quote(&String::from_utf8_lossy(&c.message)),
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

pub fn log_text(commits: &[Commit]) -> String {
    let mut out = String::new();
    for (i, c) in commits.iter().enumerate() {
        if i > 0 {
            out.push('\n');
        }
        let _ = writeln!(out, "commit {}\ntree {}", c.oid, c.tree);
        for p in &c.parents {
            let _ = writeln!(out, "parent {p}");
        }
        let _ = writeln!(out, "author {}\ncommitter {}", c.author, c.committer);
        let _ = writeln!(out, "timestamp {}", c.timestamp);
        if c.shallow {
            out.push_str("shallow: true\n");
        }
        out.push('\n');
        for line in String::from_utf8_lossy(&c.message).lines() {
            let _ = writeln!(out, "    {line}");
        }
    }
    out
}

// ---- trees ----

/// One entry of a tree.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Node {
    pub name: Vec<u8>,
    pub mode: u32,
    pub oid: Oid,
}

impl Node {
    pub fn is_dir(&self) -> bool {
        self.mode & 0o170000 == 0o040000
    }

    pub fn is_gitlink(&self) -> bool {
        self.mode & 0o170000 == 0o160000
    }

    pub fn kind(&self) -> &'static str {
        if self.is_dir() {
            "tree"
        } else if self.is_gitlink() {
            "commit"
        } else {
            "blob"
        }
    }

    /// Git's tree order: a directory sorts as if its name ended in `/`.
    pub fn sort_key(&self) -> impl Iterator<Item = u8> + '_ {
        self.name.iter().copied().chain(self.is_dir().then_some(b'/'))
    }
}

/// The entries of a tree in Git's order. Names that are no path component are refused.
pub fn read_tree(objects: &impl Objects, tree: &Oid) -> Result<Vec<Node>> {
    let (kind, body) = objects.get(tree)?;
    if kind != Kind::Tree {
        return Err(Error::corruption(format!("{tree} is not a tree")));
    }
    let mut out = Vec::new();
    for e in object::tree_entries(tree.algo(), &body)? {
        if matches!(e.name, b"" | b"." | b"..") || e.name.contains(&b'/') {
            return Err(Error::corruption(format!("unsafe name in {tree}")));
        }
        let mode = u32::from_str_radix(e.mode, 8)
            .map_err(|_| Error::corruption(format!("bad file mode in {tree}")))?;
        out.push(Node { name: e.name.to_vec(), mode, oid: e.oid });
    }
    out.sort_by(|a, b| a.sort_key().cmp(b.sort_key()));
    Ok(out)
}

/// `name` as Git prints paths: quoted only if it has control characters, `"` or `\`.
pub fn quote_path(prefix: &str, path: &[u8]) -> Vec<u8> {
    let odd = |b: u8| b < b' ' || b == 0x7f || b == b'"' || b == b'\\';
    let plain = [prefix.as_bytes(), path].concat();
    if !path.iter().any(|&b| odd(b)) {
        return plain;
    }
    let mut out = vec![b'"'];
    for b in plain {
        match b {
            b'"' | b'\\' => out.extend([b'\\', b]),
            b'\n' => out.extend(b"\\n"),
            b'\t' => out.extend(b"\\t"),
            b'\r' => out.extend(b"\\r"),
            b if odd(b) => out.extend(format!("\\{b:03o}").bytes()),
            b => out.push(b),
        }
    }
    out.push(b'"');
    out
}

/// One line of a listing.
#[derive(Debug)]
pub struct Listed {
    pub path: Vec<u8>,
    pub node: Node,
    /// Bytes of a blob; `None` for trees and gitlinks.
    pub size: Option<u64>,
}

fn listed(objects: &impl Objects, path: Vec<u8>, node: Node) -> Result<Listed> {
    let size = if node.is_dir() || node.is_gitlink() {
        None
    } else {
        match objects.get(&node.oid)? {
            (Kind::Blob, body) => Some(body.len() as u64),
            _ => return Err(Error::corruption(format!("{} is not a blob", node.oid))),
        }
    };
    Ok(Listed { path, node, size })
}

fn list_into(
    objects: &impl Objects,
    tree: &Oid,
    prefix: &[u8],
    recursive: bool,
    depth: usize,
    out: &mut Vec<Listed>,
) -> Result<()> {
    if depth > MAX_DEPTH {
        return Err(Error::usage("tree is nested too deeply"));
    }
    for node in read_tree(objects, tree)? {
        let path = [prefix, &node.name].concat();
        if recursive && node.is_dir() {
            let below = [path.as_slice(), b"/"].concat();
            list_into(objects, &node.oid, &below, recursive, depth + 1, out)?;
        } else {
            out.push(listed(objects, path, node)?);
        }
    }
    Ok(())
}

/// The entries of `tree`, or of its `subpath`: the content of a directory, or the one entry
/// that is no directory. With `recursive`, the files below instead of directories.
pub fn ls_tree(
    objects: &impl Objects,
    tree: Oid,
    subpath: &str,
    recursive: bool,
) -> Result<Vec<Listed>> {
    let missing = || Error::not_found(format!("path not found: {subpath}"));
    let mut at = tree;
    let mut prefix = Vec::new();
    let mut parts = subpath.split('/').filter(|p| !p.is_empty()).peekable();
    while let Some(part) = parts.next() {
        let node = read_tree(objects, &at)?
            .into_iter()
            .find(|n| n.name == part.as_bytes())
            .ok_or_else(missing)?;
        if node.is_dir() {
            prefix.extend_from_slice(part.as_bytes());
            prefix.push(b'/');
            at = node.oid;
        } else if parts.peek().is_none() && !subpath.ends_with('/') {
            prefix.extend_from_slice(part.as_bytes());
            return Ok(vec![listed(objects, prefix, node)?]);
        } else {
            return Err(missing());
        }
    }
    let mut out = Vec::new();
    list_into(objects, &at, &prefix, recursive, 0, &mut out)?;
    Ok(out)
}

/// As `git ls-tree --long`.
pub fn ls_tree_text(entries: &[Listed]) -> Vec<u8> {
    let mut out = Vec::new();
    for e in entries {
        let size = e.size.map_or("-".into(), |s| s.to_string());
        let line = format!("{:06o} {} {} {size:>7}\t", e.node.mode, e.node.kind(), e.node.oid);
        out.extend(line.bytes());
        out.extend(quote_path("", &e.path));
        out.push(b'\n');
    }
    out
}

pub fn ls_tree_json(entries: &[Listed]) -> String {
    let items: Vec<String> = entries
        .iter()
        .map(|e| {
            format!(
                "{{\"mode\":\"{:06o}\",\"kind\":\"{}\",\"oid\":\"{}\",\"size\":{},\"path\":{}}}",
                e.node.mode,
                e.node.kind(),
                e.node.oid,
                e.size.map_or("null".into(), |s| s.to_string()),
                quote(&String::from_utf8_lossy(&e.path)),
            )
        })
        .collect();
    format!("[{}]", items.join(","))
}

// ---- live workspaces ----

/// Trees that exist in memory only, over the objects of a store.
pub struct Overlay<'a, O: Objects> {
    pub objects: &'a O,
    pub trees: HashMap<Oid, Vec<u8>>,
}

impl<O: Objects> Objects for Overlay<'_, O> {
    fn get(&self, oid: &Oid) -> Result<(Kind, Vec<u8>)> {
        match self.trees.get(oid) {
            Some(body) => Ok((Kind::Tree, body.clone())),
            None => self.objects.get(oid),
        }
    }

    fn shallow(&self) -> bool {
        self.objects.shallow()
    }
}

/// Path to mode and object id.
pub type Leaves = BTreeMap<String, (u32, Oid)>;

/// The files of a live workspace, as read from the writer without writing anything.
pub enum Workspace {
    Leaves(Leaves),
    /// A mounted snapshot that no workspace holds any more could only be expanded by the
    /// engine, which stored the workspace's tree objects for this.
    Stored(Oid),
}

impl Workspace {
    /// The root tree (`None` if there are no files), adding trees made here to `trees`.
    pub fn root(&self, trees: &mut HashMap<Oid, Vec<u8>>) -> Result<Option<Oid>> {
        match self {
            Workspace::Stored(tree) => Ok(Some(*tree)),
            Workspace::Leaves(leaves) => {
                let Some(algo) = leaves.values().next().map(|(_, oid)| oid.algo()) else {
                    return Ok(None);
                };
                let entries: Vec<_> = leaves.iter().map(|(p, &v)| (p.as_str(), v)).collect();
                build_tree(algo, &entries, trees, 0).map(Some)
            }
        }
    }

    /// The objects this needs from the store.
    pub fn needs(&self) -> Vec<Oid> {
        match self {
            Workspace::Stored(tree) => vec![*tree],
            Workspace::Leaves(leaves) => leaves
                .values()
                .filter(|(mode, _)| *mode != 0o160000)
                .map(|(_, oid)| *oid)
                .collect(),
        }
    }
}

/// The canonical Git tree of `entries`, which are sorted by their paths below this directory.
fn build_tree(
    algo: Algo,
    mut entries: &[(&str, (u32, Oid))],
    trees: &mut HashMap<Oid, Vec<u8>>,
    depth: usize,
) -> Result<Oid> {
    if depth > MAX_DEPTH {
        return Err(Error::usage("tree is nested too deeply"));
    }
    let mut nodes = Vec::new();
    while let Some(&(path, (mode, oid))) = entries.first() {
        let Some((dir, _)) = path.split_once('/') else {
            nodes.push(Node { name: path.into(), mode, oid });
            entries = &entries[1..];
            continue;
        };
        let prefix = &path[..dir.len() + 1];
        let n = entries.iter().take_while(|(p, _)| p.starts_with(prefix)).count();
        let below: Vec<_> = entries[..n].iter().map(|&(p, v)| (&p[prefix.len()..], v)).collect();
        let oid = build_tree(algo, &below, trees, depth + 1)?;
        nodes.push(Node { name: dir.into(), mode: 0o040000, oid });
        entries = &entries[n..];
    }
    nodes.sort_by(|a, b| a.sort_key().cmp(b.sort_key()));
    let mut names = HashSet::new();
    let mut body = Vec::new();
    for node in &nodes {
        if !names.insert(&node.name) {
            return Err(Error::usage("a workspace path is both a file and a directory"));
        }
        body.extend(format!("{:o} ", node.mode).bytes());
        body.extend_from_slice(&node.name);
        body.push(0);
        body.extend_from_slice(node.oid.bytes());
    }
    let oid = object::hash(algo, Kind::Tree, &body);
    trees.insert(oid, body);
    Ok(oid)
}

/// The entries of a workspace's sketch: leaves `(path, mode, oid)` and mounts
/// `(prefix, snapshot step id)`. `None` if the workspace is too large for one sketch.
type Entries = (Vec<(String, u32, Oid)>, Vec<(String, [u8; 32])>);

fn sketch_entries<H: Host>(repo: &Repo<H>, id: &str) -> Result<Option<Entries>> {
    let bad = || Error::corruption(format!("bad sketch entry in workspace {id}"));
    // Encoding only reads the workspace. A sketch with about twice as many buckets as entries
    // gives all of them back.
    for buckets in [128, 1 << 9, 1 << 11, 1 << 13, 1 << 15, 1 << 17, 1 << 19, 1 << 21] {
        let sketch = repo.store().workspace_iblt_encode(id, buckets).map_err(|e| match e {
            RocaosError::NotFound => Error::not_found(format!("workspace not found: {id}")),
            e => e.into(),
        })?;
        let Some((raw, _)) = iblt::difference(&sketch, &iblt::encode(&[], buckets)) else {
            continue;
        };
        let (mut leaves, mut mounts) = (Vec::new(), Vec::new());
        // `kind, namespace, mode, path length (2), target (32), path`
        for e in raw {
            if e.len() < 38 {
                return Err(bad());
            }
            let path = String::from_utf8(e[37..].to_vec()).map_err(|_| bad())?;
            if e[0] == 1 {
                mounts.push((path, e[5..37].try_into().map_err(|_| bad())?));
                continue;
            }
            let algo = if e[1] == 1 { Algo::Sha1 } else { Algo::Sha256 };
            let mode = match e[2] {
                1 => 0o100644,
                2 => 0o100755,
                3 => 0o120000,
                4 => 0o160000,
                _ => return Err(bad()),
            };
            let oid = algo.oid_from_bytes(&e[5..5 + algo.raw_len()]).ok_or_else(bad)?;
            leaves.push((path, mode, oid));
        }
        return Ok(Some((leaves, mounts)));
    }
    Ok(None)
}

/// Adds the files of `id` under `prefix`; `false` if a mount cannot be expanded from here.
fn collect<H: Host>(
    repo: &Repo<H>,
    id: &str,
    prefix: &str,
    depth: usize,
    known: &mut Option<HashMap<[u8; 32], String>>,
    out: &mut Leaves,
) -> Result<bool> {
    if depth > 64 {
        return Ok(false);
    }
    let Some((leaves, mounts)) = sketch_entries(repo, id)? else { return Ok(false) };
    for (path, mode, oid) in leaves {
        out.insert(format!("{prefix}{path}"), (mode, oid));
    }
    for (at, step) in mounts {
        // A mount pins a snapshot; a workspace still at that step holds the same files.
        if known.is_none() {
            let mut steps = HashMap::new();
            for name in repo.workspaces()? {
                if let Ok(step) = repo.store().workspace_step_id(&name) {
                    steps.insert(step.0, name);
                }
            }
            *known = Some(steps);
        }
        let Some(child) = known.as_ref().and_then(|k| k.get(&step)).cloned() else {
            return Ok(false);
        };
        if !collect(repo, &child, &format!("{prefix}{at}/"), depth + 1, known, out)? {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Reads a workspace as it is now.
pub fn workspace<H: Host>(repo: &Repo<H>, id: &str, algo: Option<Algo>) -> Result<Workspace> {
    let mut leaves = Leaves::new();
    if collect(repo, id, "", 0, &mut None, &mut leaves)? {
        if let Some((_, oid)) = leaves.values().next() {
            if algo.is_some_and(|a| a != oid.algo()) {
                return Err(Error::usage(format!("workspace {id} is {}", oid.algo().name())));
            }
        }
        Ok(Workspace::Leaves(leaves))
    } else {
        archive::workspace_tree(repo, id, algo).map(Workspace::Stored)
    }
}
