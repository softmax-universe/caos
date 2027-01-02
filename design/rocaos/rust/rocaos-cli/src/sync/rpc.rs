//! Requests of `rocaos sync` against the store that owns a workspace, and their encodings.

use std::{
    collections::BTreeSet,
    time::{SystemTime, UNIX_EPOCH},
};

use rocaos::{RocaosError, Sha1Oid};

use super::tree::{check_path, Entry, Manifest};
use crate::{
    codec,
    object::{self, Algo, Kind, Oid},
    repo::{check_ref_name, Host, Objects, Repo},
    Error, Result, EXIT_CONFLICT,
};

pub const BUCKETS: usize = 128;

/// What a pull or status reads: a workspace handle or a Git ref.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Source {
    pub is_ref: bool,
    pub name: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Change {
    pub path: String,
    /// Mode and content; `None` deletes.
    pub file: Option<(String, Vec<u8>)>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// The `RIB1` sketch of a workspace; empty if there is no such workspace.
    Sketch { handle: String },
    Manifest { source: Source },
    Blob { oid: Oid },
    /// Applies changes to a workspace and returns its step id.
    Apply { handle: String, changes: Vec<Change> },
    /// Commits the workspace on a ref and returns the commit id.
    Checkpoint { handle: String, name: String },
}

const MODES: [&str; 4] = ["100644", "100755", "120000", "160000"];

fn mode_code(mode: &str) -> Result<u8> {
    let at = MODES.iter().position(|m| *m == mode);
    at.map(|i| i as u8 + 1).ok_or_else(|| Error::usage(format!("unsupported file mode {mode}")))
}

fn mode_of(code: u8) -> Result<String> {
    let mode = usize::from(code).checked_sub(1).and_then(|i| MODES.get(i));
    mode.map(|m| m.to_string()).ok_or_else(bad)
}

fn bad() -> Error {
    Error::usage("malformed sync message")
}

pub(crate) fn put_bytes(out: &mut Vec<u8>, bytes: &[u8]) {
    out.extend_from_slice(&(bytes.len() as u32).to_be_bytes());
    out.extend_from_slice(bytes);
}

pub(crate) struct Cursor<'a>(pub(crate) &'a [u8]);

impl<'a> Cursor<'a> {
    pub(crate) fn take(&mut self, n: usize) -> Result<&'a [u8]> {
        if n > self.0.len() {
            return Err(bad());
        }
        let (head, rest) = self.0.split_at(n);
        self.0 = rest;
        Ok(head)
    }
    pub(crate) fn byte(&mut self) -> Result<u8> {
        Ok(self.take(1)?[0])
    }
    pub(crate) fn bytes(&mut self) -> Result<&'a [u8]> {
        let n = u32::from_be_bytes(self.take(4)?.try_into().unwrap());
        self.take(n as usize)
    }
    pub(crate) fn string(&mut self) -> Result<String> {
        String::from_utf8(self.bytes()?.to_vec()).map_err(|_| bad())
    }
}

impl Request {
    pub fn encode(&self) -> Result<Vec<u8>> {
        let mut out = Vec::new();
        match self {
            Request::Sketch { handle } => {
                out.push(1);
                put_bytes(&mut out, handle.as_bytes());
            }
            Request::Manifest { source } => {
                out.extend([2, source.is_ref.into()]);
                put_bytes(&mut out, source.name.as_bytes());
            }
            Request::Blob { oid } => {
                out.push(3);
                put_bytes(&mut out, oid.bytes());
            }
            Request::Apply { handle, changes } => {
                out.push(4);
                put_bytes(&mut out, handle.as_bytes());
                for c in changes {
                    out.push(match &c.file {
                        Some((mode, _)) => mode_code(mode)?,
                        None => 0,
                    });
                    put_bytes(&mut out, c.path.as_bytes());
                    if let Some((_, body)) = &c.file {
                        put_bytes(&mut out, body);
                    }
                }
            }
            Request::Checkpoint { handle, name } => {
                out.push(5);
                put_bytes(&mut out, handle.as_bytes());
                put_bytes(&mut out, name.as_bytes());
            }
        }
        Ok(out)
    }

    pub fn decode(data: &[u8]) -> Result<Request> {
        let mut c = Cursor(data);
        let request = match c.byte()? {
            1 => Request::Sketch { handle: c.string()? },
            2 => {
                let is_ref = c.byte()? != 0;
                Request::Manifest { source: Source { is_ref, name: c.string()? } }
            }
            3 => Request::Blob { oid: Algo::Sha1.oid_from_bytes(c.bytes()?).ok_or_else(bad)? },
            4 => {
                let handle = c.string()?;
                let mut changes = Vec::new();
                while !c.0.is_empty() {
                    let code = c.byte()?;
                    let path = c.string()?;
                    let file = match code {
                        0 => None,
                        _ => Some((mode_of(code)?, c.bytes()?.to_vec())),
                    };
                    changes.push(Change { path, file });
                }
                Request::Apply { handle, changes }
            }
            5 => Request::Checkpoint { handle: c.string()?, name: c.string()? },
            _ => return Err(bad()),
        };
        if c.0.is_empty() {
            Ok(request)
        } else {
            Err(bad())
        }
    }
}

pub fn encode_manifest(manifest: &Manifest) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    for (path, e) in manifest {
        out.push(mode_code(&e.mode)?);
        put_bytes(&mut out, path.as_bytes());
        out.extend_from_slice(e.oid.bytes());
    }
    Ok(out)
}

pub fn decode_manifest(data: &[u8]) -> Result<Manifest> {
    let mut c = Cursor(data);
    let mut out = Manifest::new();
    while !c.0.is_empty() {
        let mode = mode_of(c.byte()?)?;
        let path = c.string()?;
        check_path(&path)?;
        let oid = Algo::Sha1.oid_from_bytes(c.take(20)?).ok_or_else(bad)?;
        out.insert(path, Entry { mode, oid });
    }
    Ok(out)
}

/// A leaf as the sketches serialize it (inverse of [`decode_sync_entry`]).
pub fn encode_sync_entry(path: &str, e: &Entry) -> Result<Vec<u8>> {
    let mut raw = vec![0, 1, mode_code(&e.mode)?];
    raw.extend_from_slice(&u16::try_from(path.len()).map_err(|_| bad())?.to_be_bytes());
    raw.extend_from_slice(e.oid.bytes());
    raw.extend_from_slice(b"\0RoCAOS-SHA1");
    raw.extend_from_slice(path.as_bytes());
    Ok(raw)
}

/// A leaf entry as the sketches serialize it (`src/rocaos_iblt.nim`); `None` for mounts.
pub fn decode_sync_entry(raw: &[u8]) -> Option<(String, Entry)> {
    if raw.len() < 38 || raw[0] != 0 || raw[1] != 1 {
        return None;
    }
    let path = std::str::from_utf8(&raw[37..]).ok()?;
    check_path(path).ok()?;
    let entry = Entry { mode: mode_of(raw[2]).ok()?, oid: Algo::Sha1.oid_from_bytes(&raw[5..25])? };
    Some((path.into(), entry))
}

fn workspace_tree<H: Host>(repo: &Repo<H>, handle: &str) -> Result<Option<Oid>> {
    match repo.store().workspace_checkpoint_tree::<Sha1Oid>(handle) {
        Ok(tree) => Ok(Some(Oid::Sha1(tree))),
        Err(RocaosError::NotFound) => Ok(None),
        Err(e) => Err(e.into()),
    }
}

fn flatten<H: Host>(repo: &Repo<H>, tree: Oid, prefix: &str, out: &mut Manifest) -> Result<()> {
    let (kind, body) = repo.get(&tree)?;
    if kind != Kind::Tree {
        return Err(Error::corruption(format!("{tree} is not a tree")));
    }
    for e in object::tree_entries(Algo::Sha1, &body)? {
        let name = std::str::from_utf8(e.name).map_err(|_| Error::usage("non-UTF-8 path"))?;
        let path = format!("{prefix}{name}");
        if e.mode == "40000" {
            flatten(repo, e.oid, &format!("{path}/"), out)?;
        } else {
            // Old histories hold other permission bits.
            let mode = match e.mode {
                "120000" | "160000" | "100755" => e.mode,
                _ => "100644",
            };
            out.insert(path, Entry { mode: mode.into(), oid: e.oid });
        }
    }
    Ok(())
}

/// The full ref name for `name`, which may be a short branch or tag.
fn find_ref<H: Host>(repo: &Repo<H>, name: &str) -> Result<Oid> {
    for full in [name.to_string(), format!("refs/heads/{name}"), format!("refs/tags/{name}")] {
        if let Some(oid) = repo.get_ref(Algo::Sha1, &full)? {
            return Ok(oid);
        }
    }
    Err(Error::not_found(format!("ref not found: {name}")))
}

/// The files of a source. A workspace that does not exist has none.
pub fn manifest<H: Host>(repo: &Repo<H>, source: &Source) -> Result<Manifest> {
    let mut out = Manifest::new();
    let tree = if source.is_ref {
        let mut oid = find_ref(repo, &source.name)?;
        loop {
            let (kind, body) = repo.get(&oid)?;
            match kind {
                Kind::Tree => break Some(oid),
                Kind::Commit | Kind::Tag => oid = object::references(Algo::Sha1, kind, &body)?[0],
                Kind::Blob => return Err(Error::usage(format!("{} is a file", source.name))),
            }
        }
    } else {
        workspace_tree(repo, &source.name)?
    };
    if let Some(tree) = tree {
        flatten(repo, tree, "", &mut out)?;
    }
    Ok(out)
}

fn apply<H: Host>(repo: &mut Repo<H>, handle: &str, changes: &[Change]) -> Result<Vec<u8>> {
    repo.store().create_workspace::<Sha1Oid>(handle)?;
    repo.register_workspaces([handle])?;
    // Deletions first: a file may turn into a directory.
    for c in changes.iter().filter(|c| c.file.is_none()) {
        match repo.store().workspace_delete_leaf(handle, &c.path) {
            Ok(()) | Err(RocaosError::NotFound) => {}
            Err(e) => return Err(e.into()),
        }
    }
    for c in changes {
        let Some((mode, body)) = &c.file else { continue };
        check_path(&c.path)?;
        let Oid::Sha1(oid) = repo.put(Algo::Sha1, Kind::Blob, body)? else { return Err(bad()) };
        repo.store().workspace_put_leaf(handle, &c.path, mode, &oid)?;
    }
    repo.flush()?;
    Ok(repo.store().workspace_step_id(handle)?.0.to_vec())
}

/// Commits the workspace tree on `name`, unless the ref has that tree already.
fn checkpoint<H: Host>(repo: &mut Repo<H>, handle: &str, name: &str) -> Result<Oid> {
    check_ref_name(name)?;
    let tree = workspace_tree(repo, handle)?
        .ok_or_else(|| Error::not_found(format!("workspace {handle} not found")))?;
    let old = repo.get_ref(Algo::Sha1, name)?;
    let mut parent = String::new();
    if let Some(old) = old {
        let (kind, body) = repo.get(&old)?;
        if kind != Kind::Commit {
            return Err(Error::new(EXIT_CONFLICT, format!("{name} does not name a commit")));
        }
        if body.starts_with(format!("tree {tree}\n").as_bytes()) {
            return Ok(old);
        }
        parent = format!("parent {old}\n");
    } else {
        let names: BTreeSet<String> = repo.refs(Algo::Sha1)?.into_iter().map(|r| r.0).collect();
        let nested = |a: &str, b: &str| a.strip_prefix(b).is_some_and(|r| r.starts_with('/'));
        if names.iter().any(|n| nested(n, name) || nested(name, n)) {
            return Err(Error::new(EXIT_CONFLICT, "directory/file conflict with another ref"));
        }
    }
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let who = format!("rocaos sync <rocaos@localhost> {now} +0000");
    let body = format!("tree {tree}\n{parent}author {who}\ncommitter {who}\n\nSync {handle}\n");
    let commit = repo.put(Algo::Sha1, Kind::Commit, body.as_bytes())?;
    repo.set_ref(name, commit, Some(old))?;
    repo.flush()?;
    Ok(commit)
}

/// Answers one request. Whoever calls it has checked that the peer may make it.
pub fn handle<H: Host>(repo: &mut Repo<H>, request: &Request) -> Result<Vec<u8>> {
    match request {
        Request::Sketch { handle } => {
            match repo.store().workspace_iblt_encode(handle, BUCKETS) {
                Ok(sketch) => Ok(sketch),
                Err(RocaosError::NotFound) => Ok(Vec::new()),
                Err(e) => Err(e.into()),
            }
        }
        Request::Manifest { source } => encode_manifest(&manifest(repo, source)?),
        Request::Blob { oid } => match repo.get(oid)? {
            (Kind::Blob, body) => Ok(body),
            _ => Err(Error::usage(format!("{oid} is not a blob"))),
        },
        Request::Apply { handle, changes } => apply(repo, handle, changes),
        Request::Checkpoint { handle, name } => {
            Ok(checkpoint(repo, handle, name)?.to_string().into_bytes())
        }
    }
}

/// A result as it travels: the exit code (`0` for success), then the answer or the message.
pub fn encode_reply(result: Result<Vec<u8>>) -> Vec<u8> {
    let (code, body) = match result {
        Ok(body) => (0, body),
        Err(e) => (e.code, e.message.into_bytes()),
    };
    [vec![code], body].concat()
}

pub fn decode_reply(mut data: Vec<u8>) -> Result<Vec<u8>> {
    if data.is_empty() {
        return Err(bad());
    }
    let code = data.remove(0);
    if code == 0 {
        Ok(data)
    } else {
        Err(Error::new(code, String::from_utf8_lossy(&data).into_owned()))
    }
}

// Datagrams of the UDP port. Both are authenticated with the lease secret, and a request is
// padded to the size of a reply so that the server cannot be used to amplify traffic.

pub const REQUEST_MAGIC: &[u8; 4] = b"RSQ1";
pub const REPLY_MAGIC: &[u8; 4] = b"RSP1";
pub const DATAGRAM: usize = 1280;
pub const REPLY_CHUNK: usize = 1200;
const TAG: usize = 16;

fn mac(secret: &[u8; 32], data: &[u8]) -> [u8; TAG] {
    let pad = |x: u8| {
        let mut block = [x; 64];
        block.iter_mut().zip(secret).for_each(|(b, k)| *b ^= k);
        block.to_vec()
    };
    let inner = codec::sha256(&[pad(0x36), data.to_vec()].concat());
    let outer = codec::sha256(&[pad(0x5c), inner.to_vec()].concat());
    outer[..TAG].try_into().unwrap()
}

/// One datagram of either direction.
#[derive(Debug, PartialEq, Eq)]
pub struct Frame {
    pub grant: u64,
    pub epoch: u16,
    /// Names one logical request and its reply.
    pub nonce: u64,
    /// The wanted or carried chunk.
    pub chunk: u32,
    /// Bytes of the whole body.
    pub total: u32,
    pub body: Vec<u8>,
}

impl Frame {
    pub fn seal(&self, magic: &[u8; 4], secret: &[u8; 32]) -> Result<Vec<u8>> {
        let mut out = magic.to_vec();
        out.extend_from_slice(&self.grant.to_be_bytes());
        out.extend_from_slice(&self.epoch.to_be_bytes());
        out.extend_from_slice(&self.nonce.to_be_bytes());
        out.extend_from_slice(&self.chunk.to_be_bytes());
        out.extend_from_slice(&self.total.to_be_bytes());
        put_bytes(&mut out, &self.body);
        if out.len() + TAG > DATAGRAM {
            return Err(Error::usage("sync request too long for a datagram"));
        }
        if magic == REQUEST_MAGIC {
            out.resize(DATAGRAM - TAG, 0);
        }
        let tag = mac(secret, &out);
        out.extend_from_slice(&tag);
        Ok(out)
    }

    /// The grant a datagram claims, before it is authenticated.
    pub fn grant_of(magic: &[u8; 4], wire: &[u8]) -> Option<u64> {
        wire.starts_with(magic).then(|| wire.get(4..12)?.try_into().ok().map(u64::from_be_bytes))?
    }

    pub fn open(magic: &[u8; 4], secret: &[u8; 32], wire: &[u8]) -> Result<Frame> {
        if !wire.starts_with(magic)
            || wire.len() < 4 + TAG
            || (magic == REQUEST_MAGIC && wire.len() != DATAGRAM)
        {
            return Err(bad());
        }
        let (data, tag) = wire.split_at(wire.len() - TAG);
        if mac(secret, data).iter().zip(tag).fold(0, |d, (a, b)| d | (a ^ b)) != 0 {
            return Err(Error::usage("sync datagram failed authentication"));
        }
        let mut c = Cursor(&data[4..]);
        let be = |b: &[u8]| b.iter().fold(0u64, |v, &b| (v << 8) | u64::from(b));
        Ok(Frame {
            grant: be(c.take(8)?),
            epoch: be(c.take(2)?) as u16,
            nonce: be(c.take(8)?),
            chunk: be(c.take(4)?) as u32,
            total: be(c.take(4)?) as u32,
            body: c.bytes()?.to_vec(),
        })
    }
}
