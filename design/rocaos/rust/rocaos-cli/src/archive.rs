//! Reproducible POSIX tar (`ustar` with PAX extensions) and tar.gz archives of a tree, written
//! straight from the object store; see `docs/STREAMING_TAR_ARCHIVE.md`.
//!
//! The output depends on the tree, the prefix and the format alone. Entries are in bytewise
//! order of their paths, times and owners are zero.

use std::{
    collections::HashSet,
    io::{self, Write},
};

use rocaos::{RocaosError, Sha1Oid, Sha256Oid};

use crate::{
    codec::GzipWriter,
    object::{self, Algo, Kind, Oid},
    repo::{check_ref_name, Host, Objects, Repo},
    Error, Result,
};

const BLOCK: usize = 512;
/// The output is padded to a multiple of this, as `tar` and `git archive` do.
const RECORD: usize = 20 * BLOCK;
/// Longer paths and link targets go into a PAX extended header.
const NAME: usize = 100;
/// Directories nested deeper than this are refused.
const MAX_DEPTH: usize = 2048;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Format {
    Tar,
    TarGz,
}

impl Format {
    pub fn parse(name: &str) -> Result<Format> {
        match name {
            "tar" => Ok(Format::Tar),
            "tar.gz" => Ok(Format::TarGz),
            _ => Err(Error::usage(format!("format is tar or tar.gz, not {name:?}"))),
        }
    }

    pub fn content_type(self) -> &'static str {
        match self {
            Format::Tar => "application/x-tar",
            Format::TarGz => "application/gzip",
        }
    }
}

/// `prefix` as a directory inside the archive: empty, or relative and ending in `/`.
pub fn check_prefix(prefix: &str) -> Result<String> {
    if prefix.is_empty() {
        return Ok(String::new());
    }
    let dir = prefix.strip_suffix('/').unwrap_or(prefix);
    if dir.contains('\0') || dir.split('/').any(|p| matches!(p, "" | "." | "..")) {
        return Err(Error::usage(format!("prefix must be a relative directory: {prefix:?}")));
    }
    Ok(format!("{dir}/"))
}

/// The object `name` stands for: a full object id, `HEAD`, a ref, a tag or a branch. Without
/// `algo`, SHA-1 refs are tried before SHA-256 ones.
pub fn resolve<H: Host>(repo: &Repo<H>, name: &str, algo: Option<Algo>) -> Result<Oid> {
    resolve_with(name, algo, |a| repo.head_ref(a), |a, full| repo.get_ref(a, full))
}

/// [`resolve`] over any source of refs: `head` names the branch of `HEAD`, `get` reads a ref.
pub fn resolve_with(
    name: &str,
    algo: Option<Algo>,
    head: impl Fn(Algo) -> Result<Option<String>>,
    get: impl Fn(Algo, &str) -> Result<Option<Oid>>,
) -> Result<Oid> {
    if matches!(name.len(), 40 | 64) && name.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Oid::parse(&name.to_ascii_lowercase());
    }
    for algo in Algo::ALL.into_iter().filter(|a| algo.is_none_or(|w| w == *a)) {
        let candidates = if name == "HEAD" {
            head(algo)?.into_iter().collect()
        } else {
            vec![
                name.to_string(),
                format!("refs/{name}"),
                format!("refs/tags/{name}"),
                format!("refs/heads/{name}"),
            ]
        };
        for full in candidates.iter().filter(|n| check_ref_name(n).is_ok()) {
            if let Some(oid) = get(algo, full)? {
                return Ok(oid);
            }
        }
    }
    Err(Error::not_found(format!("ref not found: {name}")))
}

/// The tree of a live workspace as it is now. This stores the workspace's tree objects (not
/// its files, which the store has already); no ref is created.
pub fn workspace_tree<H: Host>(repo: &Repo<H>, id: &str, algo: Option<Algo>) -> Result<Oid> {
    let store = repo.store();
    let sha1 = || store.workspace_checkpoint_tree::<Sha1Oid>(id).map(Oid::Sha1);
    let sha256 = || store.workspace_checkpoint_tree::<Sha256Oid>(id).map(Oid::Sha256);
    let tree = match algo {
        Some(Algo::Sha1) => sha1(),
        Some(Algo::Sha256) => sha256(),
        // The engine refuses the namespace a workspace is not in.
        None => match sha1() {
            Err(RocaosError::InvalidArgument(_)) => sha256(),
            other => other,
        },
    };
    tree.map_err(|e| match e {
        RocaosError::NotFound => Error::not_found(format!("workspace not found: {id}")),
        e => e.into(),
    })
}

/// The tree behind a commit, tag or tree.
pub fn root_tree(objects: &impl Objects, mut oid: Oid) -> Result<Oid> {
    loop {
        let (kind, body) = objects.get(&oid)?;
        match kind {
            Kind::Tree => return Ok(oid),
            Kind::Commit | Kind::Tag => {
                let target = object::references(oid.algo(), kind, &body)?.first().copied();
                oid = target.ok_or_else(|| Error::corruption(format!("{oid} names no tree")))?;
            }
            Kind::Blob => return Err(Error::usage(format!("{oid} is a file, not a tree"))),
        }
    }
}

/// Streams `tree` to `out`. On an error the archive is left without its end, so that readers
/// see that it is truncated.
pub fn write(
    objects: &impl Objects,
    tree: Oid,
    prefix: &str,
    format: Format,
    out: &mut dyn Write,
) -> Result<()> {
    match format {
        Format::Tar => {
            write_tar(objects, tree, prefix, out)?;
            out.flush()?;
        }
        Format::TarGz => {
            let mut gzip = GzipWriter::new(out);
            write_tar(objects, tree, prefix, &mut gzip)?;
            gzip.finish()?;
        }
    }
    Ok(())
}

struct Entry {
    /// The name, ending in `/` for a directory: the sort key within its tree.
    name: Vec<u8>,
    mode: u32,
    oid: Oid,
}

/// The entries of a tree in output order, without gitlinks. Names that would leave the
/// directory of the archive, or that occur twice, are refused.
fn entries(objects: &impl Objects, tree: Oid) -> Result<Vec<Entry>> {
    let (kind, body) = objects.get(&tree)?;
    if kind != Kind::Tree {
        return Err(Error::corruption(format!("{tree} is not a tree")));
    }
    let mut names = HashSet::new();
    let mut out = Vec::new();
    for e in object::tree_entries(tree.algo(), &body)? {
        let unsafe_name = matches!(e.name, b"" | b"." | b"..")
            || e.name.contains(&b'/')
            || e.name.eq_ignore_ascii_case(b".git");
        if unsafe_name || !names.insert(e.name) {
            let name = String::from_utf8_lossy(e.name);
            return Err(Error::corruption(format!("unsafe or repeated name {name:?} in {tree}")));
        }
        let mode = u32::from_str_radix(e.mode, 8)
            .map_err(|_| Error::corruption(format!("bad file mode in {tree}")))?;
        let mut name = e.name.to_vec();
        match mode & 0o170000 {
            0o040000 => name.push(b'/'),
            0o100000 | 0o120000 => {}
            // A gitlink names a commit of another repository.
            0o160000 => continue,
            _ => return Err(Error::corruption(format!("unknown file mode {mode:o} in {tree}"))),
        }
        out.push(Entry { name, mode, oid: e.oid });
    }
    out.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(out)
}

/// One level of the walk: a directory path and its entries still to be written.
struct Level {
    path: Vec<u8>,
    rest: std::vec::IntoIter<Entry>,
}

fn write_tar(objects: &impl Objects, tree: Oid, prefix: &str, out: &mut dyn Write) -> Result<()> {
    let mut tar = Tar { out, written: 0 };
    let top = entries(objects, tree)?;
    if !prefix.is_empty() {
        tar.entry(prefix.as_bytes(), b'5', 0o755, &[], &[], &tree)?;
    }
    // Depth first over sorted trees is the order of the full paths.
    let mut stack = vec![Level { path: prefix.into(), rest: top.into_iter() }];
    while let Some(level) = stack.last_mut() {
        let Some(e) = level.rest.next() else {
            stack.pop();
            continue;
        };
        let path = [level.path.as_slice(), &e.name].concat();
        if e.mode & 0o170000 == 0o040000 {
            if stack.len() >= MAX_DEPTH {
                return Err(Error::usage("tree is nested too deeply"));
            }
            tar.entry(&path, b'5', 0o755, &[], &[], &e.oid)?;
            let rest = entries(objects, e.oid)?.into_iter();
            stack.push(Level { path, rest });
            continue;
        }
        let (kind, body) = objects.get(&e.oid)?;
        if kind != Kind::Blob {
            return Err(Error::corruption(format!("{} is not a blob", e.oid)));
        }
        if e.mode & 0o170000 == 0o120000 {
            if body.is_empty() || body.contains(&0) {
                return Err(Error::corruption(format!("bad symlink target in {}", e.oid)));
            }
            tar.entry(&path, b'2', 0o777, &body, &[], &e.oid)?;
        } else {
            let mode = if e.mode & 0o100 != 0 { 0o755 } else { 0o644 };
            tar.entry(&path, b'0', mode, &[], &body, &e.oid)?;
        }
    }
    tar.finish()?;
    Ok(())
}

struct Tar<'a> {
    out: &'a mut dyn Write,
    written: u64,
}

impl Tar<'_> {
    fn put(&mut self, data: &[u8]) -> io::Result<()> {
        self.written += data.len() as u64;
        self.out.write_all(data)
    }

    /// Zeros up to the next multiple of `unit`.
    fn pad(&mut self, unit: usize) -> io::Result<()> {
        let n = (unit - (self.written % unit as u64) as usize) % unit;
        self.put(&[0; RECORD][..n])
    }

    /// One member; `oid` names the PAX header if one is needed.
    fn entry(
        &mut self,
        path: &[u8],
        kind: u8,
        mode: u32,
        link: &[u8],
        data: &[u8],
        oid: &Oid,
    ) -> io::Result<()> {
        let mut pax = Vec::new();
        if path.len() > NAME {
            pax_record(&mut pax, "path", path);
        }
        if link.len() > NAME {
            pax_record(&mut pax, "linkpath", link);
        }
        if !pax.is_empty() {
            let name = format!("{oid}.paxheader");
            self.put(&header(name.as_bytes(), b'x', 0o644, &[], pax.len()))?;
            self.put(&pax)?;
            self.pad(BLOCK)?;
        }
        self.put(&header(path, kind, mode, link, data.len()))?;
        self.put(data)?;
        self.pad(BLOCK)
    }

    fn finish(&mut self) -> io::Result<()> {
        self.put(&[0; 2 * BLOCK])?;
        self.pad(RECORD)
    }
}

/// `<length> <key>=<value>\n`, where the length counts its own digits.
fn pax_record(out: &mut Vec<u8>, key: &str, value: &[u8]) {
    let rest = key.len() + value.len() + 3;
    let mut len = rest;
    while len != rest + len.to_string().len() {
        len = rest + len.to_string().len();
    }
    out.extend_from_slice(format!("{len} {key}=").as_bytes());
    out.extend_from_slice(value);
    out.push(b'\n');
}

/// A `ustar` header. Names too long for it are cut; the PAX header before has them whole.
/// An object is far below the 8 GiB that the size field holds.
fn header(name: &[u8], kind: u8, mode: u32, link: &[u8], size: usize) -> [u8; BLOCK] {
    let mut h = [0; BLOCK];
    let mut set = |at: usize, value: &[u8]| h[at..at + value.len()].copy_from_slice(value);
    set(0, &name[..name.len().min(NAME)]);
    set(100, format!("{mode:07o}").as_bytes());
    set(108, b"0000000"); // uid
    set(116, b"0000000"); // gid
    set(124, format!("{size:011o}").as_bytes());
    set(136, b"00000000000"); // mtime
    set(148, b"        "); // the checksum counts as spaces
    set(156, &[kind]);
    set(157, &link[..link.len().min(NAME)]);
    set(257, b"ustar\x0000");
    set(329, b"0000000"); // devmajor
    set(337, b"0000000"); // devminor
    let sum: u32 = h.iter().map(|&b| u32::from(b)).sum();
    h[148..156].copy_from_slice(format!("{sum:06o}\0 ").as_bytes());
    h
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn pax_lengths_count_themselves() {
        for len in [1, 90, 91, 92, 93, 990, 991, 992] {
            let mut out = Vec::new();
            pax_record(&mut out, "path", &vec![b'a'; len]);
            let text = String::from_utf8(out).unwrap();
            assert_eq!(text.split(' ').next().unwrap().parse::<usize>().unwrap(), text.len());
        }
    }

    #[test]
    fn prefixes_stay_inside() {
        assert_eq!(check_prefix("a/b").unwrap(), "a/b/");
        assert_eq!(check_prefix("a/").unwrap(), "a/");
        for bad in ["/", "/a", "..", "a/../b", "a//b", "./a"] {
            assert!(check_prefix(bad).is_err(), "{bad}");
        }
    }
}
