//! The requests of `POST /replicate` and their encodings.

use crate::{
    object::{Algo, Oid},
    sync::rpc::{put_bytes, Cursor},
    Error, Result,
};

/// A ref change: compare `old` (`None`: absent), then set `new` (`None`: delete).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Update {
    pub name: String,
    pub old: Option<Oid>,
    pub new: Option<Oid>,
}

/// An object to send, and an older version of it to send it as a delta against.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Item {
    pub oid: Oid,
    /// Present in the destination by the time the object is.
    pub base: Option<Oid>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Leaf {
    pub path: String,
    pub mode: String,
    pub oid: Oid,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Request {
    /// Refs, `HEAD`s and, if asked, the live workspaces (`extra` names ones not on record).
    State { workspaces: bool, extra: Vec<String> },
    /// Ids reachable from `wants` that a holder of `haves` may lack, dependencies first.
    Plan { wants: Vec<Oid>, haves: Vec<Oid> },
    /// Which of `oids` are not live here, in the same order.
    Missing { oids: Vec<Oid> },
    /// A pack of a prefix of `items` (all of one namespace).
    Fetch { items: Vec<Item> },
    Store { algo: Algo, pack: Vec<u8> },
    /// Applies all ref changes, or none if one of them does not fit.
    Update { updates: Vec<Update>, heads: Vec<(Algo, String)> },
    /// Changes SHA-1 workspace leaves whose objects are already here.
    Workspace { handle: String, deletes: Vec<String>, puts: Vec<Leaf> },
}

#[derive(Debug, Default)]
pub struct State {
    pub refs: Vec<(String, Oid)>,
    pub heads: Vec<(Algo, String)>,
    /// Id and whether it is a SHA-1 workspace.
    pub workspaces: Vec<(String, bool)>,
}

fn bad() -> Error {
    Error::usage("malformed replication message")
}

fn put_count(out: &mut Vec<u8>, n: usize) {
    out.extend_from_slice(&(n as u32).to_be_bytes());
}

fn count(c: &mut Cursor) -> Result<usize> {
    Ok(u32::from_be_bytes(c.take(4)?.try_into().map_err(|_| bad())?) as usize)
}

fn put_str(out: &mut Vec<u8>, s: &str) {
    put_bytes(out, s.as_bytes());
}

/// An id, or nothing.
fn put_oid(out: &mut Vec<u8>, oid: Option<&Oid>) {
    put_bytes(out, oid.map_or(&[][..], Oid::bytes));
}

fn optional(c: &mut Cursor) -> Result<Option<Oid>> {
    Ok(match c.bytes()? {
        [] => None,
        b if b.len() == 20 => Algo::Sha1.oid_from_bytes(b),
        b => Some(Algo::Sha256.oid_from_bytes(b).ok_or_else(bad)?),
    })
}

fn oid(c: &mut Cursor) -> Result<Oid> {
    optional(c)?.ok_or_else(bad)
}

fn algo(c: &mut Cursor) -> Result<Algo> {
    match c.byte()? {
        0 => Ok(Algo::Sha1),
        1 => Ok(Algo::Sha256),
        _ => Err(bad()),
    }
}

fn put_list<T>(out: &mut Vec<u8>, items: &[T], mut put: impl FnMut(&mut Vec<u8>, &T)) {
    put_count(out, items.len());
    items.iter().for_each(|item| put(out, item));
}

/// A list; a forged count runs out of input before it costs memory.
fn list<T>(c: &mut Cursor, mut get: impl FnMut(&mut Cursor) -> Result<T>) -> Result<Vec<T>> {
    (0..count(c)?).map(|_| get(c)).collect()
}

pub fn encode_oids(oids: &[Oid]) -> Vec<u8> {
    let mut out = Vec::new();
    put_list(&mut out, oids, |out, o| put_oid(out, Some(o)));
    out
}

pub fn decode_oids(data: &[u8]) -> Result<Vec<Oid>> {
    list(&mut Cursor(data), oid)
}

pub fn encode_items(items: &[Item]) -> Vec<u8> {
    let mut out = Vec::new();
    put_list(&mut out, items, |out, i| {
        put_oid(out, Some(&i.oid));
        put_oid(out, i.base.as_ref());
    });
    out
}

fn item(c: &mut Cursor) -> Result<Item> {
    Ok(Item { oid: oid(c)?, base: optional(c)? })
}

pub fn decode_items(data: &[u8]) -> Result<Vec<Item>> {
    list(&mut Cursor(data), item)
}

impl State {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        put_list(&mut out, &self.refs, |out, (name, o)| {
            put_str(out, name);
            put_oid(out, Some(o));
        });
        put_list(&mut out, &self.heads, |out, (algo, name)| {
            out.push(*algo as u8);
            put_str(out, name);
        });
        put_list(&mut out, &self.workspaces, |out, (name, sha1)| {
            out.push((*sha1).into());
            put_str(out, name);
        });
        out
    }

    pub fn decode(data: &[u8]) -> Result<State> {
        let c = &mut Cursor(data);
        Ok(State {
            refs: list(c, |c| Ok((c.string()?, oid(c)?)))?,
            heads: list(c, |c| Ok((algo(c)?, c.string()?)))?,
            workspaces: list(c, |c| {
                let sha1 = c.byte()? != 0;
                Ok((c.string()?, sha1))
            })?,
        })
    }
}

impl Request {
    pub fn encode(&self) -> Vec<u8> {
        let mut out = Vec::new();
        match self {
            Request::State { workspaces, extra } => {
                out.extend([1, (*workspaces).into()]);
                put_list(&mut out, extra, |out, s| put_str(out, s));
            }
            Request::Plan { wants, haves } => {
                out.push(2);
                out.extend(encode_oids(wants));
                out.extend(encode_oids(haves));
            }
            Request::Missing { oids } => {
                out.push(3);
                out.extend(encode_oids(oids));
            }
            Request::Fetch { items } => {
                out.push(4);
                out.extend(encode_items(items));
            }
            Request::Store { algo, pack } => {
                out.extend([5, *algo as u8]);
                out.extend_from_slice(pack);
            }
            Request::Update { updates, heads } => {
                out.push(6);
                put_list(&mut out, updates, |out, u| {
                    put_str(out, &u.name);
                    put_oid(out, u.old.as_ref());
                    put_oid(out, u.new.as_ref());
                });
                put_list(&mut out, heads, |out, (algo, name)| {
                    out.push(*algo as u8);
                    put_str(out, name);
                });
            }
            Request::Workspace { handle, deletes, puts } => {
                out.push(7);
                put_str(&mut out, handle);
                put_list(&mut out, deletes, |out, s| put_str(out, s));
                put_list(&mut out, puts, |out, l| {
                    put_str(out, &l.path);
                    put_str(out, &l.mode);
                    put_oid(out, Some(&l.oid));
                });
            }
        }
        out
    }

    pub fn decode(data: &[u8]) -> Result<Request> {
        let c = &mut Cursor(data);
        let request = match c.byte()? {
            1 => Request::State {
                workspaces: c.byte()? != 0,
                extra: list(c, |c| c.string())?,
            },
            2 => Request::Plan { wants: list(c, oid)?, haves: list(c, oid)? },
            3 => Request::Missing { oids: list(c, oid)? },
            4 => Request::Fetch { items: list(c, item)? },
            5 => Request::Store { algo: algo(c)?, pack: c.take(c.0.len())?.to_vec() },
            6 => Request::Update {
                updates: list(c, |c| {
                    Ok(Update { name: c.string()?, old: optional(c)?, new: optional(c)? })
                })?,
                heads: list(c, |c| Ok((algo(c)?, c.string()?)))?,
            },
            7 => Request::Workspace {
                handle: c.string()?,
                deletes: list(c, |c| c.string())?,
                puts: list(c, |c| {
                    Ok(Leaf { path: c.string()?, mode: c.string()?, oid: oid(c)? })
                })?,
            },
            _ => return Err(bad()),
        };
        if c.0.is_empty() {
            Ok(request)
        } else {
            Err(bad())
        }
    }
}
