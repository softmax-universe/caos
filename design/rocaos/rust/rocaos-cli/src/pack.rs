//! Canonical Git pack version 2: a writer of full objects and a reader that also resolves
//! `OBJ_OFS_DELTA` and `OBJ_REF_DELTA` entries.

use std::collections::HashMap;

use crate::{
    codec,
    object::{self, Algo, Kind, Oid},
    Error, Result,
};

const OFS_DELTA: u8 = 6;
const REF_DELTA: u8 = 7;
/// The engine's cap on one object.
const MAX_OBJECT: usize = 128 << 20;

fn type_code(kind: Kind) -> u8 {
    match kind {
        Kind::Commit => 1,
        Kind::Tree => 2,
        Kind::Blob => 3,
        Kind::Tag => 4,
    }
}

pub fn write(algo: Algo, objects: &[(Kind, Vec<u8>)]) -> Vec<u8> {
    let mut out = b"PACK\0\0\0\x02".to_vec();
    out.extend_from_slice(&(objects.len() as u32).to_be_bytes());
    for (kind, body) in objects {
        let mut size = body.len();
        let mut byte = (type_code(*kind) << 4) | (size & 0x0f) as u8;
        size >>= 4;
        while size > 0 {
            out.push(byte | 0x80);
            byte = (size & 0x7f) as u8;
            size >>= 7;
        }
        out.push(byte);
        out.extend_from_slice(&codec::zlib_compress(body));
    }
    let trailer = algo.digest(&out);
    out.extend_from_slice(trailer.bytes());
    out
}

fn bad(what: &str) -> Error {
    Error::corruption(format!("invalid pack: {what}"))
}

fn byte(data: &[u8], pos: &mut usize) -> Result<u8> {
    let b = *data.get(*pos).ok_or_else(|| bad("truncated"))?;
    *pos += 1;
    Ok(b)
}

/// Little-endian base-128 number continuing `value` at bit `shift`.
fn varint(data: &[u8], pos: &mut usize, mut value: usize, mut shift: u32) -> Result<usize> {
    loop {
        let b = byte(data, pos)?;
        if shift > 50 {
            return Err(bad("oversized number"));
        }
        value |= usize::from(b & 0x7f) << shift;
        shift += 7;
        if b & 0x80 == 0 {
            return Ok(value);
        }
    }
}

fn apply_delta(base: &[u8], delta: &[u8]) -> Result<Vec<u8>> {
    let mut pos = 0;
    if varint(delta, &mut pos, 0, 0)? != base.len() {
        return Err(bad("delta base size mismatch"));
    }
    let size = varint(delta, &mut pos, 0, 0)?;
    if size > MAX_OBJECT {
        return Err(bad("object too large"));
    }
    let mut out = Vec::with_capacity(size);
    while pos < delta.len() {
        let op = byte(delta, &mut pos)?;
        if op & 0x80 != 0 {
            let (mut offset, mut len) = (0usize, 0usize);
            for bit in 0..7 {
                if op & (1 << bit) != 0 {
                    let v = usize::from(byte(delta, &mut pos)?);
                    if bit < 4 {
                        offset |= v << (8 * bit);
                    } else {
                        len |= v << (8 * (bit - 4));
                    }
                }
            }
            let len = if len == 0 { 0x10000 } else { len };
            out.extend_from_slice(
                base.get(offset..offset + len).ok_or_else(|| bad("delta copy out of range"))?,
            );
        } else if op != 0 {
            let end = pos + usize::from(op);
            out.extend_from_slice(delta.get(pos..end).ok_or_else(|| bad("truncated delta"))?);
            pos = end;
        } else {
            return Err(bad("reserved delta opcode"));
        }
        if out.len() > size {
            return Err(bad("delta result too long"));
        }
    }
    if out.len() != size {
        return Err(bad("delta result size mismatch"));
    }
    Ok(out)
}

enum Base {
    Offset(usize),
    Id(Oid),
}

pub struct Pack {
    pub objects: HashMap<Oid, (Kind, Vec<u8>)>,
    /// Ids in pack order.
    pub order: Vec<Oid>,
}

/// Parses and verifies a whole pack. `external` supplies bases of a thin pack.
pub fn read(
    algo: Algo,
    data: &[u8],
    mut external: impl FnMut(&Oid) -> Option<(Kind, Vec<u8>)>,
) -> Result<Pack> {
    let end = data.len().checked_sub(algo.raw_len()).filter(|&n| n >= 12);
    let end = end.ok_or_else(|| bad("truncated"))?;
    if &data[..4] != b"PACK" || data[4..8] != [0, 0, 0, 2] {
        return Err(bad("not a version 2 pack"));
    }
    if algo.digest(&data[..end]).bytes() != &data[end..] {
        return Err(bad("checksum mismatch (wrong --sha1/--sha256?)"));
    }
    let count = u32::from_be_bytes(data[8..12].try_into().unwrap()) as usize;
    let data = &data[..end];

    let mut pos = 12;
    let mut pack = Pack { objects: HashMap::new(), order: Vec::new() };
    let mut by_offset: HashMap<usize, Oid> = HashMap::new();
    let mut pending: Vec<(usize, Base, Vec<u8>)> = Vec::new();
    for _ in 0..count {
        let start = pos;
        let first = byte(data, &mut pos)?;
        let code = (first >> 4) & 7;
        let mut size = usize::from(first & 0x0f);
        if first & 0x80 != 0 {
            size = varint(data, &mut pos, size, 4)?;
        }
        if size > MAX_OBJECT {
            return Err(bad("object too large"));
        }
        let base = match code {
            OFS_DELTA => {
                let mut b = byte(data, &mut pos)?;
                let mut back = usize::from(b & 0x7f);
                while b & 0x80 != 0 {
                    b = byte(data, &mut pos)?;
                    if back >= 1 << 50 {
                        return Err(bad("oversized offset"));
                    }
                    back = ((back + 1) << 7) | usize::from(b & 0x7f);
                }
                Some(Base::Offset(start.checked_sub(back).ok_or_else(|| bad("bad offset"))?))
            }
            REF_DELTA => {
                let id = data.get(pos..pos + algo.raw_len());
                pos += algo.raw_len();
                Some(Base::Id(id.and_then(|b| algo.oid_from_bytes(b)).ok_or_else(|| bad("truncated"))?))
            }
            _ => None,
        };
        let (body, used) = codec::zlib_decompress(data.get(pos..).unwrap_or_default(), size)
            .ok_or_else(|| bad("bad zlib stream"))?;
        pos += used;
        match base {
            Some(base) => pending.push((start, base, body)),
            None => {
                let kind = match code {
                    1 => Kind::Commit,
                    2 => Kind::Tree,
                    3 => Kind::Blob,
                    4 => Kind::Tag,
                    _ => return Err(bad("unknown object type")),
                };
                let oid = object::hash(algo, kind, &body);
                by_offset.insert(start, oid);
                pack.order.push(oid);
                pack.objects.insert(oid, (kind, body));
            }
        }
    }
    if pos != data.len() {
        return Err(bad("trailing bytes"));
    }

    // A base may itself be a later delta: resolve in passes while there is progress.
    while !pending.is_empty() {
        let before = pending.len();
        let mut waiting = Vec::new();
        for (start, base, delta) in pending {
            let id = match &base {
                Base::Offset(offset) => by_offset.get(offset).copied(),
                Base::Id(id) => Some(*id),
            };
            let resolved = match id {
                Some(id) => match pack.objects.get(&id) {
                    Some((kind, body)) => Some((*kind, apply_delta(body, &delta)?)),
                    None => match external(&id) {
                        Some((kind, body)) => Some((kind, apply_delta(&body, &delta)?)),
                        None => None,
                    },
                },
                None => None,
            };
            match resolved {
                Some((kind, body)) => {
                    let oid = object::hash(algo, kind, &body);
                    by_offset.insert(start, oid);
                    pack.order.push(oid);
                    pack.objects.insert(oid, (kind, body));
                }
                None => waiting.push((start, base, delta)),
            }
        }
        if waiting.len() == before {
            return Err(bad("unresolvable delta base"));
        }
        pending = waiting;
    }
    Ok(pack)
}
