//! Client-side peeling of `RIB1` Rateless IBLT sketches (layout: `src/rocaos_iblt.nim`).
//!
//! The engine encodes sketches but its reconcile call only reports counts, so the entries of the
//! symmetric difference are recovered here: subtract the two sketches bucket by bucket and peel.

use std::collections::HashMap;

const SYMBOL: usize = 214;
const CHUNK: usize = 192;
const BUCKET: usize = 236;
const HEADER: usize = 40;
const TAG: usize = 16;
const MAX_INDEX: u64 = 4_194_304;

/// Keccak-f[1600].
fn permute(a: &mut [u64; 25]) {
    let mut rc_state = 1u8;
    for _ in 0..24 {
        let mut c = [0u64; 5];
        for (x, c) in c.iter_mut().enumerate() {
            *c = a[x] ^ a[x + 5] ^ a[x + 10] ^ a[x + 15] ^ a[x + 20];
        }
        for x in 0..5 {
            let d = c[(x + 4) % 5] ^ c[(x + 1) % 5].rotate_left(1);
            for y in 0..5 {
                a[x + 5 * y] ^= d;
            }
        }
        let (mut x, mut y, mut current) = (1usize, 0usize, a[1]);
        for t in 0..24u32 {
            (x, y) = (y, (2 * x + 3 * y) % 5);
            current = std::mem::replace(&mut a[x + 5 * y], current.rotate_left((t + 1) * (t + 2) / 2 % 64));
        }
        for y in 0..5 {
            let row: [u64; 5] = std::array::from_fn(|x| a[x + 5 * y]);
            for x in 0..5 {
                a[x + 5 * y] = row[x] ^ (!row[(x + 1) % 5] & row[(x + 2) % 5]);
            }
        }
        for j in 0..7 {
            let bit = rc_state & 1 != 0;
            rc_state = (rc_state << 1) ^ if rc_state & 0x80 != 0 { 0x71 } else { 0 };
            if bit {
                a[0] ^= 1u64 << ((1u32 << j) - 1);
            }
        }
    }
}

/// An incremental SHAKE128 output stream over the concatenation of `parts`.
struct Shake {
    state: [u64; 25],
    at: usize,
}

impl Shake {
    const RATE: usize = 168;

    fn new(parts: &[&[u8]]) -> Shake {
        let mut s = Shake { state: [0; 25], at: 0 };
        for &b in parts.iter().flat_map(|p| p.iter()) {
            s.xor(s.at, b);
            s.at += 1;
            if s.at == Self::RATE {
                permute(&mut s.state);
                s.at = 0;
            }
        }
        s.xor(s.at, 0x1f);
        s.xor(Self::RATE - 1, 0x80);
        permute(&mut s.state);
        s.at = 0;
        s
    }

    fn xor(&mut self, at: usize, b: u8) {
        self.state[at / 8] ^= u64::from(b) << (8 * (at % 8));
    }

    fn fill(&mut self, out: &mut [u8]) {
        for o in out {
            if self.at == Self::RATE {
                permute(&mut self.state);
                self.at = 0;
            }
            *o = (self.state[self.at / 8] >> (8 * (self.at % 8))) as u8;
            self.at += 1;
        }
    }
}

fn digest16(domain: &[u8], data: &[u8]) -> [u8; 16] {
    let mut out = [0; 16];
    Shake::new(&[domain, data]).fill(&mut out);
    out
}

#[derive(Clone, Copy)]
struct Bucket {
    count: i32,
    check: [u8; 16],
    symbol: [u8; SYMBOL],
}

impl Bucket {
    fn add(&mut self, sign: i32, check: &[u8; 16], symbol: &[u8; SYMBOL]) {
        self.count = self.count.wrapping_add(sign);
        self.check.iter_mut().zip(check).for_each(|(a, b)| *a ^= b);
        self.symbol.iter_mut().zip(symbol).for_each(|(a, b)| *a ^= b);
    }

    fn is_zero(&self) -> bool {
        self.count == 0 && self.check == [0; 16] && self.symbol == [0; SYMBOL]
    }

    fn is_pure(&self) -> bool {
        (self.count == 1 || self.count == -1)
            && digest16(b"rocaos:iblt:chk:v1:", &self.symbol) == self.check
    }
}

/// Calls `visit` with the buckets below `n` that `symbol` belongs to.
fn each_bucket(symbol: &[u8; SYMBOL], n: u64, mut visit: impl FnMut(usize)) {
    let mut stream = Shake::new(&[b"rocaos:riblt:v1:", symbol]);
    let mut at = 0u64;
    while at < n {
        visit(at as usize);
        let mut raw = [0; 8];
        stream.fill(&mut raw);
        let s = u64::from_le_bytes(raw).isqrt().max(1);
        let next = (((2 * at + 3) << 32) + (s - 1)) / (2 * s);
        at = next.min(MAX_INDEX + 1).max(at + 1);
    }
}

/// The `RIB1` sketch of serialized entries, as the engine would encode it (step id left zero).
pub fn encode(entries: &[Vec<u8>], n: usize) -> Vec<u8> {
    let empty = Bucket { count: 0, check: [0; 16], symbol: [0; SYMBOL] };
    let mut table = vec![empty; n];
    for raw in entries {
        let id = digest16(b"rocaos:iblt:eid:v1:", raw);
        let total = raw.len().div_ceil(CHUNK).max(1);
        for (index, chunk) in raw.chunks(CHUNK).enumerate() {
            let mut symbol = [0; SYMBOL];
            symbol[..16].copy_from_slice(&id);
            symbol[16..18].copy_from_slice(&(index as u16).to_be_bytes());
            symbol[18..20].copy_from_slice(&(total as u16).to_be_bytes());
            symbol[20] = chunk.len() as u8;
            symbol[22..22 + chunk.len()].copy_from_slice(chunk);
            let check = digest16(b"rocaos:iblt:chk:v1:", &symbol);
            each_bucket(&symbol, n as u64, |i| table[i].add(1, &check, &symbol));
        }
    }
    let mut out = b"RIB1".to_vec();
    out.extend_from_slice(&(n as u32).to_be_bytes());
    out.extend_from_slice(&[0; 32]);
    for b in &table {
        out.extend_from_slice(&b.count.to_be_bytes());
        out.extend_from_slice(&b.check);
        out.extend_from_slice(&b.symbol);
        out.extend_from_slice(&[0; 2]);
    }
    let tag = crate::codec::sha256(&out);
    out.extend_from_slice(&tag[..TAG]);
    out
}

/// The `LtHash1024` step id of a SHA-1 workspace holding exactly the leaves
/// `(mode, path, blob id)`.
pub fn step_id_of<'a>(leaves: impl IntoIterator<Item = (&'a str, &'a str, &'a [u8])>) -> [u8; 32] {
    let mut lanes = [0u32; 1024];
    for (mode, path, oid) in leaves {
        let mut stream = Shake::new(&[
            b"rocaos:lthash:v2:L:\x01",
            mode.as_bytes(),
            b"\0",
            path.as_bytes(),
            b"\0",
            oid,
        ]);
        let mut lane = 0;
        while lane < lanes.len() {
            let mut word = [0; 4];
            stream.fill(&mut word);
            let word = u32::from_le_bytes(word);
            if word != u32::MAX {
                lanes[lane] = (lanes[lane] + word % 65537) % 65537;
                lane += 1;
            }
        }
    }
    let mut data = b"rocaos:lthash:step:v2:".to_vec();
    let start = data.len();
    data.resize(start + 2176, 0);
    for (i, v) in lanes.iter().enumerate() {
        data[start + 2 * i..start + 2 * i + 2].copy_from_slice(&(*v as u16).to_le_bytes());
        if *v == 65536 {
            data[start + 2048 + i / 8] |= 1 << (i % 8);
        }
    }
    crate::codec::sha256(&data)
}

/// The sender's step id of a sketch.
pub fn step_id(sketch: &[u8]) -> Option<[u8; 32]> {
    sketch.get(..4).filter(|m| *m == b"RIB1")?;
    sketch.get(8..HEADER)?.try_into().ok()
}

fn buckets(sketch: &[u8]) -> Option<Vec<Bucket>> {
    let n = u32::from_be_bytes(sketch.get(4..8)?.try_into().ok()?) as usize;
    let end = n.checked_mul(BUCKET)?.checked_add(HEADER)?;
    if step_id(sketch).is_none()
        || sketch.len() != end + TAG
        || crate::codec::sha256(&sketch[..end])[..TAG] != sketch[end..]
    {
        return None;
    }
    Some(
        sketch[HEADER..end]
            .chunks_exact(BUCKET)
            .map(|b| Bucket {
                count: i32::from_be_bytes(b[..4].try_into().unwrap()),
                check: b[4..20].try_into().unwrap(),
                symbol: b[20..20 + SYMBOL].try_into().unwrap(),
            })
            .collect(),
    )
}

/// Serialized entries only in `remote` and only in `local`.
pub type Difference = (Vec<Vec<u8>>, Vec<Vec<u8>>);

/// Peels `remote - local`. `None` if the sketches are malformed or too small for the difference.
pub fn difference(remote: &[u8], local: &[u8]) -> Option<Difference> {
    let (mut diff, local) = (buckets(remote)?, buckets(local)?);
    if diff.len() != local.len() {
        return None;
    }
    for (d, l) in diff.iter_mut().zip(&local) {
        d.add(l.count.wrapping_neg(), &l.check, &l.symbol);
    }
    let n = diff.len() as u64;
    let mut queue: Vec<usize> = (0..diff.len()).collect();
    let mut peeled: Vec<(i32, [u8; SYMBOL])> = Vec::new();
    while let Some(i) = queue.pop() {
        if !diff[i].is_pure() {
            continue;
        }
        let Bucket { count, check, symbol } = diff[i];
        // A forged sketch must not cycle for ever.
        if peeled.len() > 4 * diff.len() {
            return None;
        }
        peeled.push((count, symbol));
        each_bucket(&symbol, n, |at| {
            diff[at].add(-count, &check, &symbol);
            queue.push(at);
        });
    }
    if !diff.iter().all(Bucket::is_zero) {
        return None;
    }

    // Join the chunks of each entry and check its id.
    let mut entries: HashMap<[u8; 16], (i32, Vec<Option<Vec<u8>>>)> = HashMap::new();
    for (sign, symbol) in peeled {
        let id: [u8; 16] = symbol[..16].try_into().ok()?;
        let index = usize::from(u16::from_be_bytes([symbol[16], symbol[17]]));
        let total = usize::from(u16::from_be_bytes([symbol[18], symbol[19]]));
        let len = usize::from(symbol[20]);
        if len > CHUNK || index >= total {
            return None;
        }
        let entry = entries.entry(id).or_insert_with(|| (sign, vec![None; total]));
        if entry.0 != sign || entry.1.len() != total || entry.1[index].is_some() {
            return None;
        }
        entry.1[index] = Some(symbol[22..22 + len].to_vec());
    }
    let (mut theirs, mut ours) = (Vec::new(), Vec::new());
    for (id, (sign, chunks)) in entries {
        let raw = chunks.into_iter().collect::<Option<Vec<_>>>()?.concat();
        if digest16(b"rocaos:iblt:eid:v1:", &raw) != id {
            return None;
        }
        if sign > 0 { &mut theirs } else { &mut ours }.push(raw);
    }
    Some((theirs, ours))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shake128_of_the_empty_string() {
        let mut out = [0; 16];
        Shake::new(&[]).fill(&mut out);
        assert_eq!(u128::from_be_bytes(out), 0x7f9c2ba4e88f827d616045507605853e);
    }
}
