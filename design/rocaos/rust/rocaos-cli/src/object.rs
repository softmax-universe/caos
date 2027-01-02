//! Object ids of either namespace, object kinds and the references inside an object.

use std::fmt;

use rocaos::{Sha1Oid, Sha256Oid};

use crate::{codec, Error, Result};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Algo {
    Sha1,
    Sha256,
}

impl Algo {
    pub const ALL: [Algo; 2] = [Algo::Sha1, Algo::Sha256];

    pub fn name(self) -> &'static str {
        match self {
            Algo::Sha1 => "sha1",
            Algo::Sha256 => "sha256",
        }
    }

    pub fn raw_len(self) -> usize {
        match self {
            Algo::Sha1 => 20,
            Algo::Sha256 => 32,
        }
    }

    pub fn digest(self, data: &[u8]) -> Oid {
        match self {
            Algo::Sha1 => Oid::Sha1(Sha1Oid(codec::sha1(data))),
            Algo::Sha256 => Oid::Sha256(Sha256Oid(codec::sha256(data))),
        }
    }

    /// The id from `raw_len()` binary bytes.
    pub fn oid_from_bytes(self, bytes: &[u8]) -> Option<Oid> {
        Some(match self {
            Algo::Sha1 => Oid::Sha1(Sha1Oid(bytes.try_into().ok()?)),
            Algo::Sha256 => Oid::Sha256(Sha256Oid(bytes.try_into().ok()?)),
        })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Oid {
    Sha1(Sha1Oid),
    Sha256(Sha256Oid),
}

impl Oid {
    /// Detects the namespace from the length: 40 hex is SHA-1, 64 hex is SHA-256.
    pub fn parse(hex: &str) -> Result<Oid> {
        let oid = match hex.len() {
            40 => hex.parse().ok().map(Oid::Sha1),
            64 => hex.parse().ok().map(Oid::Sha256),
            _ => None,
        };
        oid.ok_or_else(|| Error::usage(format!("not a 40-hex or 64-hex object id: {hex:?}")))
    }

    pub fn algo(&self) -> Algo {
        match self {
            Oid::Sha1(_) => Algo::Sha1,
            Oid::Sha256(_) => Algo::Sha256,
        }
    }

    pub fn bytes(&self) -> &[u8] {
        match self {
            Oid::Sha1(o) => &o.0,
            Oid::Sha256(o) => &o.0,
        }
    }
}

impl fmt::Display for Oid {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Oid::Sha1(o) => o.fmt(f),
            Oid::Sha256(o) => o.fmt(f),
        }
    }
}

/// Git object types. The engine stores the first three; tags are kept as blobs (see `repo`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Kind {
    Blob,
    Tree,
    Commit,
    Tag,
}

impl Kind {
    pub fn name(self) -> &'static str {
        match self {
            Kind::Blob => "blob",
            Kind::Tree => "tree",
            Kind::Commit => "commit",
            Kind::Tag => "tag",
        }
    }

    pub fn parse(s: &str) -> Result<Kind> {
        match s {
            "blob" => Ok(Kind::Blob),
            "tree" => Ok(Kind::Tree),
            "commit" => Ok(Kind::Commit),
            "tag" => Ok(Kind::Tag),
            _ => Err(Error::usage(format!("unknown object type {s:?}"))),
        }
    }
}

/// `<type> <size>\0<content>`.
pub fn frame(kind: Kind, body: &[u8]) -> Vec<u8> {
    let mut raw = format!("{} {}\0", kind.name(), body.len()).into_bytes();
    raw.extend_from_slice(body);
    raw
}

pub fn hash(algo: Algo, kind: Kind, body: &[u8]) -> Oid {
    algo.digest(&frame(kind, body))
}

pub struct TreeEntry<'a> {
    pub mode: &'a str,
    pub name: &'a [u8],
    pub oid: Oid,
}

pub fn tree_entries(algo: Algo, mut body: &[u8]) -> Result<Vec<TreeEntry<'_>>> {
    let bad = || Error::corruption("malformed tree object");
    let mut entries = Vec::new();
    while !body.is_empty() {
        let space = body.iter().position(|&b| b == b' ').ok_or_else(bad)?;
        let nul = body.iter().position(|&b| b == 0).filter(|&n| n > space).ok_or_else(bad)?;
        let end = nul + 1 + algo.raw_len();
        let oid = body.get(nul + 1..end).and_then(|b| algo.oid_from_bytes(b)).ok_or_else(bad)?;
        let mode = std::str::from_utf8(&body[..space]).map_err(|_| bad())?;
        entries.push(TreeEntry { mode, name: &body[space + 1..nul], oid });
        body = &body[end..];
    }
    Ok(entries)
}

/// Objects that `body` requires. Gitlinks name commits of other repositories and are left out.
pub fn references(algo: Algo, kind: Kind, body: &[u8]) -> Result<Vec<Oid>> {
    let header_oid = |line: &[u8], key: &str| {
        let hex = line.strip_prefix(key.as_bytes())?;
        Oid::parse(std::str::from_utf8(hex).ok()?).ok().filter(|o| o.algo() == algo)
    };
    let headers = body.split(|&b| b == b'\n').take_while(|l| !l.is_empty());
    Ok(match kind {
        Kind::Blob => Vec::new(),
        Kind::Tree => tree_entries(algo, body)?
            .into_iter()
            .filter(|e| e.mode != "160000")
            .map(|e| e.oid)
            .collect(),
        Kind::Commit => headers
            .filter_map(|l| header_oid(l, "tree ").or_else(|| header_oid(l, "parent ")))
            .collect(),
        Kind::Tag => {
            let target = headers.filter_map(|l| header_oid(l, "object ")).next();
            vec![target.ok_or_else(|| Error::corruption("tag without an object header"))?]
        }
    })
}

/// Parents of a commit body.
pub fn parents(algo: Algo, body: &[u8]) -> Result<Vec<Oid>> {
    let mut refs = references(algo, Kind::Commit, body)?;
    if !refs.is_empty() {
        refs.remove(0); // the tree
    }
    Ok(refs)
}
