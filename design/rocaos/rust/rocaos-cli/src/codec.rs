//! SHA-1 / SHA-256 object ids, RFC 1950/1951 zlib and RFC 1952 gzip, on `std` alone.

use std::io::{self, Write};

/// SHA-1 (no collision detection, as in the store engine).
pub fn sha1(data: &[u8]) -> [u8; 20] {
    let mut h: [u32; 5] = [0x67452301, 0xEFCDAB89, 0x98BADCFE, 0x10325476, 0xC3D2E1F0];
    for block in padded(data).chunks_exact(64) {
        let mut w = [0u32; 80];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..80 {
            w[i] = (w[i - 3] ^ w[i - 8] ^ w[i - 14] ^ w[i - 16]).rotate_left(1);
        }
        let [mut a, mut b, mut c, mut d, mut e] = h;
        for (i, &word) in w.iter().enumerate() {
            let (f, k) = match i {
                0..=19 => ((b & c) | (!b & d), 0x5A827999),
                20..=39 => (b ^ c ^ d, 0x6ED9EBA1),
                40..=59 => ((b & c) | (b & d) | (c & d), 0x8F1BBCDC),
                _ => (b ^ c ^ d, 0xCA62C1D6),
            };
            let t = a
                .rotate_left(5)
                .wrapping_add(f)
                .wrapping_add(e)
                .wrapping_add(k)
                .wrapping_add(word);
            (e, d, c, b, a) = (d, c, b.rotate_left(30), a, t);
        }
        for (s, v) in h.iter_mut().zip([a, b, c, d, e]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0; 20];
    for (o, v) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&v.to_be_bytes());
    }
    out
}

#[rustfmt::skip]
const K256: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h: [u32; 8] = [
        0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
        0x5be0cd19,
    ];
    for block in padded(data).chunks_exact(64) {
        let mut w = [0u32; 64];
        for (i, word) in block.chunks_exact(4).enumerate() {
            w[i] = u32::from_be_bytes(word.try_into().unwrap());
        }
        for i in 16..64 {
            let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
            let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
            w[i] = w[i - 16].wrapping_add(s0).wrapping_add(w[i - 7]).wrapping_add(s1);
        }
        let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut hh] = h;
        for i in 0..64 {
            let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
            let ch = (e & f) ^ (!e & g);
            let t1 = hh.wrapping_add(s1).wrapping_add(ch).wrapping_add(K256[i]).wrapping_add(w[i]);
            let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
            let t2 = s0.wrapping_add((a & b) ^ (a & c) ^ (b & c));
            (hh, g, f, e) = (g, f, e, d.wrapping_add(t1));
            (d, c, b, a) = (c, b, a, t1.wrapping_add(t2));
        }
        for (s, v) in h.iter_mut().zip([a, b, c, d, e, f, g, hh]) {
            *s = s.wrapping_add(v);
        }
    }
    let mut out = [0; 32];
    for (o, v) in out.chunks_exact_mut(4).zip(h) {
        o.copy_from_slice(&v.to_be_bytes());
    }
    out
}

fn padded(data: &[u8]) -> Vec<u8> {
    let mut m = Vec::with_capacity(data.len() + 72);
    m.extend_from_slice(data);
    m.push(0x80);
    while m.len() % 64 != 56 {
        m.push(0);
    }
    m.extend_from_slice(&(data.len() as u64 * 8).to_be_bytes());
    m
}

fn adler32(data: &[u8]) -> u32 {
    let (mut a, mut b) = (1u32, 0u32);
    for chunk in data.chunks(5552) {
        for &x in chunk {
            a += u32::from(x);
            b += a;
        }
        a %= 65521;
        b %= 65521;
    }
    (b << 16) | a
}

const LEN_BASE: [u16; 29] = [
    3, 4, 5, 6, 7, 8, 9, 10, 11, 13, 15, 17, 19, 23, 27, 31, 35, 43, 51, 59, 67, 83, 99, 115,
    131, 163, 195, 227, 258,
];
const LEN_EXTRA: [u8; 29] = [
    0, 0, 0, 0, 0, 0, 0, 0, 1, 1, 1, 1, 2, 2, 2, 2, 3, 3, 3, 3, 4, 4, 4, 4, 5, 5, 5, 5, 0,
];
const DIST_BASE: [u16; 30] = [
    1, 2, 3, 4, 5, 7, 9, 13, 17, 25, 33, 49, 65, 97, 129, 193, 257, 385, 513, 769, 1025, 1537,
    2049, 3073, 4097, 6145, 8193, 12289, 16385, 24577,
];
const DIST_EXTRA: [u8; 30] = [
    0, 0, 0, 0, 1, 1, 2, 2, 3, 3, 4, 4, 5, 5, 6, 6, 7, 7, 8, 8, 9, 9, 10, 10, 11, 11, 12, 12,
    13, 13,
];

/// LSB-first bit reader.
struct Bits<'a> {
    data: &'a [u8],
    pos: usize,
    acc: u32,
    n: u32,
}

impl Bits<'_> {
    fn get(&mut self, count: u32) -> Option<u32> {
        while self.n < count {
            self.acc |= u32::from(*self.data.get(self.pos)?) << self.n;
            self.pos += 1;
            self.n += 8;
        }
        let v = self.acc & ((1u32 << count) - 1);
        self.acc >>= count;
        self.n -= count;
        Some(v)
    }
}

/// Canonical Huffman code: symbol counts per length and symbols in code order.
struct Huffman {
    count: [u16; 16],
    symbols: Vec<u16>,
}

impl Huffman {
    fn new(lengths: &[u8]) -> Self {
        let mut count = [0u16; 16];
        for &l in lengths {
            count[l as usize] += 1;
        }
        count[0] = 0;
        let mut offset = [0u16; 16];
        for i in 1..16 {
            offset[i] = offset[i - 1] + count[i - 1];
        }
        let mut symbols = vec![0; lengths.len()];
        for (s, &l) in lengths.iter().enumerate() {
            if l != 0 {
                symbols[offset[l as usize] as usize] = s as u16;
                offset[l as usize] += 1;
            }
        }
        Self { count, symbols }
    }

    fn decode(&self, bits: &mut Bits) -> Option<u16> {
        let (mut code, mut first, mut index) = (0i32, 0i32, 0i32);
        for len in 1..16 {
            code |= bits.get(1)? as i32;
            let count = i32::from(self.count[len]);
            if code - first < count {
                return self.symbols.get((index + code - first) as usize).copied();
            }
            index += count;
            first = (first + count) << 1;
            code <<= 1;
        }
        None
    }
}

fn fixed_lengths() -> [u8; 288] {
    let mut l = [8u8; 288];
    l[144..256].fill(9);
    l[256..280].fill(7);
    l
}

/// Inflates one zlib stream at the start of `data`, expecting exactly `size` bytes of output.
/// Returns the output and the number of input bytes consumed; `None` if malformed.
pub fn zlib_decompress(data: &[u8], size: usize) -> Option<(Vec<u8>, usize)> {
    let header = u16::from_be_bytes([*data.first()?, *data.get(1)?]);
    if header % 31 != 0 || data[0] & 0x0f != 8 || data[1] & 0x20 != 0 {
        return None;
    }
    let (out, end) = inflate(data, 2, size)?;
    let sum = data.get(end..end + 4)?;
    (out.len() == size && u32::from_be_bytes(sum.try_into().ok()?) == adler32(&out))
        .then_some((out, end + 4))
}

/// Inflates and checks one RFC 1952 gzip member of at most `max` bytes.
pub fn gzip_decompress(data: &[u8], max: usize) -> Option<Vec<u8>> {
    let h = data.get(..10)?;
    if h[..3] != [0x1f, 0x8b, 8] || h[3] & 0xe0 != 0 {
        return None;
    }
    let flags = h[3];
    let mut pos = 10;
    if flags & 4 != 0 {
        pos += 2 + usize::from(u16::from_le_bytes([*data.get(pos)?, *data.get(pos + 1)?]));
    }
    for flag in [8, 16] {
        if flags & flag != 0 {
            pos += data.get(pos..)?.iter().position(|&b| b == 0)? + 1;
        }
    }
    pos += if flags & 2 != 0 { 2 } else { 0 };
    let size = u32::from_le_bytes(data.get(data.len().checked_sub(4)?..)?.try_into().ok()?) as usize;
    if size > max {
        return None;
    }
    let (out, end) = inflate(data, pos, size)?;
    let trailer = data.get(end..end + 8)?;
    let mut crc = !0u32;
    for &byte in &out {
        crc ^= u32::from(byte);
        for _ in 0..8 {
            crc = (crc >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(crc & 1));
        }
    }
    (out.len() == size && end + 8 == data.len()
        && !crc == u32::from_le_bytes(trailer[..4].try_into().ok()?)).then_some(out)
}

/// Inflates the deflate stream at `data[pos..]`; returns the output and where the stream ends.
fn inflate(data: &[u8], pos: usize, size: usize) -> Option<(Vec<u8>, usize)> {
    let mut bits = Bits { data, pos, acc: 0, n: 0 };
    let mut out = Vec::with_capacity(size.min(1 << 20));
    loop {
        let last = bits.get(1)? == 1;
        match bits.get(2)? {
            0 => {
                (bits.acc, bits.n) = (0, 0);
                let h = data.get(bits.pos..bits.pos + 4)?;
                let len = u16::from_le_bytes([h[0], h[1]]);
                if len != !u16::from_le_bytes([h[2], h[3]]) {
                    return None;
                }
                let start = bits.pos + 4;
                out.extend_from_slice(data.get(start..start + len as usize)?);
                bits.pos = start + len as usize;
            }
            1 => {
                let lit = Huffman::new(&fixed_lengths());
                let dist = Huffman::new(&[5; 30]);
                inflate_block(&mut bits, &lit, &dist, &mut out, size)?;
            }
            2 => {
                let (lit, dist) = dynamic_codes(&mut bits)?;
                inflate_block(&mut bits, &lit, &dist, &mut out, size)?;
            }
            _ => return None,
        }
        if out.len() > size {
            return None;
        }
        if last {
            break;
        }
    }
    Some((out, bits.pos))
}

fn dynamic_codes(bits: &mut Bits) -> Option<(Huffman, Huffman)> {
    const ORDER: [usize; 19] =
        [16, 17, 18, 0, 8, 7, 9, 6, 10, 5, 11, 4, 12, 3, 13, 2, 14, 1, 15];
    let hlit = bits.get(5)? as usize + 257;
    let hdist = bits.get(5)? as usize + 1;
    let hclen = bits.get(4)? as usize + 4;
    let mut code_lengths = [0u8; 19];
    for &i in ORDER.iter().take(hclen) {
        code_lengths[i] = bits.get(3)? as u8;
    }
    let codes = Huffman::new(&code_lengths);
    let mut lengths = Vec::with_capacity(hlit + hdist);
    while lengths.len() < hlit + hdist {
        let (value, repeat) = match codes.decode(bits)? {
            s @ 0..=15 => (s as u8, 1),
            16 => (*lengths.last()?, 3 + bits.get(2)?),
            17 => (0, 3 + bits.get(3)?),
            _ => (0, 11 + bits.get(7)?),
        };
        lengths.extend(std::iter::repeat_n(value, repeat as usize));
    }
    (lengths.len() == hlit + hdist)
        .then(|| (Huffman::new(&lengths[..hlit]), Huffman::new(&lengths[hlit..])))
}

fn inflate_block(
    bits: &mut Bits,
    lit: &Huffman,
    dist: &Huffman,
    out: &mut Vec<u8>,
    size: usize,
) -> Option<()> {
    loop {
        match lit.decode(bits)? {
            s @ 0..=255 => out.push(s as u8),
            256 => return Some(()),
            s => {
                let i = s as usize - 257;
                let len = *LEN_BASE.get(i)? as usize + bits.get(LEN_EXTRA[i].into())? as usize;
                let d = dist.decode(bits)? as usize;
                let back = *DIST_BASE.get(d)? as usize + bits.get(DIST_EXTRA[d].into())? as usize;
                let start = out.len().checked_sub(back)?;
                for k in 0..len {
                    out.push(out[start + k]);
                }
            }
        }
        if out.len() > size {
            return None;
        }
    }
}

/// LSB-first bit writer.
struct Sink {
    out: Vec<u8>,
    acc: u32,
    n: u32,
}

impl Sink {
    fn put(&mut self, value: u32, count: u32) {
        self.acc |= value << self.n;
        self.n += count;
        while self.n >= 8 {
            self.out.push(self.acc as u8);
            self.acc >>= 8;
            self.n -= 8;
        }
    }

    /// Huffman codes go most significant bit first.
    fn code(&mut self, code: u32, len: u32) {
        self.put(code.reverse_bits() >> (32 - len), len);
    }

    fn symbol(&mut self, s: u32) {
        match s {
            0..=143 => self.code(0x30 + s, 8),
            144..=255 => self.code(0x190 + s - 144, 9),
            256..=279 => self.code(s - 256, 7),
            _ => self.code(0xc0 + s - 280, 8),
        }
    }
}

/// The symbols of `data[start..end]` in the fixed code, with greedy single-probe LZ77 matching.
/// Matches may reach back into `data[..start]`; `head` maps a hash to its last position.
fn lz77(s: &mut Sink, data: &[u8], start: usize, end: usize, head: &mut [usize]) {
    let mut i = start;
    while i < end {
        let (mut len, mut back) = (0, 0);
        if i + 3 <= end {
            let key = u32::from_le_bytes([data[i], data[i + 1], data[i + 2], 0]);
            let slot = (key.wrapping_mul(0x9E37_79B1) >> 17) as usize;
            let prev = std::mem::replace(&mut head[slot], i);
            if prev != usize::MAX && i - prev <= WINDOW {
                let max = (end - i).min(258);
                len = (0..max).take_while(|&k| data[prev + k] == data[i + k]).count();
                back = i - prev;
            }
        }
        if len < 3 {
            s.symbol(data[i].into());
            i += 1;
            continue;
        }
        let l = LEN_BASE.iter().rposition(|&b| b as usize <= len).unwrap();
        s.symbol(257 + l as u32);
        s.put((len - LEN_BASE[l] as usize) as u32, LEN_EXTRA[l].into());
        let d = DIST_BASE.iter().rposition(|&b| b as usize <= back).unwrap();
        s.code(d as u32, 5);
        s.put((back - DIST_BASE[d] as usize) as u32, DIST_EXTRA[d].into());
        i += len;
    }
}

/// The furthest a match may reach back.
const WINDOW: usize = 32768;
const HASH_SLOTS: usize = 1 << 15;

/// One fixed-Huffman block.
pub fn zlib_compress(data: &[u8]) -> Vec<u8> {
    let mut s = Sink { out: vec![0x78, 0x01], acc: 0, n: 0 };
    s.put(1, 1); // final block
    s.put(1, 2); // fixed codes
    lz77(&mut s, data, 0, data.len(), &mut vec![usize::MAX; HASH_SLOTS]);
    s.symbol(256);
    s.put(0, 7); // flush to a byte boundary
    s.out.extend_from_slice(&adler32(data).to_be_bytes());
    s.out
}

/// Input bytes of one deflate block of a [`GzipWriter`]; a stored block holds at most 65535.
const BLOCK: usize = 32768;

/// A streaming RFC 1952 gzip member in bounded memory. The header carries no name and no time,
/// so equal input gives equal output. Without [`GzipWriter::finish`] the member is truncated.
pub struct GzipWriter<W: Write> {
    out: W,
    sink: Sink,
    /// Up to [`WINDOW`] bytes of history, then the bytes not yet compressed from `start`.
    buf: Vec<u8>,
    start: usize,
    head: Vec<usize>,
    crc_table: [u32; 256],
    crc: u32,
    len: u32,
}

impl<W: Write> GzipWriter<W> {
    pub fn new(out: W) -> Self {
        let crc_table = std::array::from_fn(|i| {
            (0..8).fold(i as u32, |c, _| (c >> 1) ^ (0xedb88320 & 0u32.wrapping_sub(c & 1)))
        });
        Self {
            out,
            sink: Sink { out: vec![0x1f, 0x8b, 8, 0, 0, 0, 0, 0, 0, 0xff], acc: 0, n: 0 },
            buf: Vec::new(),
            start: 0,
            head: vec![usize::MAX; HASH_SLOTS],
            crc_table,
            crc: !0,
            len: 0,
        }
    }

    /// Compresses the next `size` pending bytes as one block and writes it out.
    fn block(&mut self, size: usize) -> io::Result<()> {
        let (start, end) = (self.start, self.start + size);
        let s = &mut self.sink;
        let mark = (s.out.len(), s.acc, s.n);
        s.put(0, 1); // not the final block
        s.put(1, 2); // fixed codes
        lz77(s, &self.buf, start, end, &mut self.head);
        s.symbol(256);
        // Incompressible data grows in the fixed code: store it instead.
        if s.out.len() - mark.0 > size + 5 {
            s.out.truncate(mark.0);
            (s.acc, s.n) = (mark.1, mark.2);
            s.put(0, 3); // not final, stored
            s.put(0, (8 - s.n) % 8);
            s.put(size as u32, 16);
            s.put(!(size as u32) & 0xffff, 16);
            s.out.extend_from_slice(&self.buf[start..end]);
        }
        self.out.write_all(&s.out)?;
        s.out.clear();
        self.start = end;
        if let Some(drop) = end.checked_sub(WINDOW).filter(|&d| d > 0) {
            self.buf.drain(..drop);
            self.start -= drop;
            for p in &mut self.head {
                *p = if *p == usize::MAX { *p } else { p.checked_sub(drop).unwrap_or(usize::MAX) };
            }
        }
        Ok(())
    }

    /// Writes the rest and the trailer.
    pub fn finish(mut self) -> io::Result<W> {
        let rest = self.buf.len() - self.start;
        if rest > 0 {
            self.block(rest)?;
        }
        self.sink.put(1, 1); // an empty final block
        self.sink.put(1, 2);
        self.sink.symbol(256);
        self.sink.put(0, 7);
        self.sink.out.extend_from_slice(&(!self.crc).to_le_bytes());
        self.sink.out.extend_from_slice(&self.len.to_le_bytes());
        self.out.write_all(&self.sink.out)?;
        self.out.flush()?;
        Ok(self.out)
    }
}

impl<W: Write> Write for GzipWriter<W> {
    fn write(&mut self, data: &[u8]) -> io::Result<usize> {
        let taken = data.len().min(BLOCK);
        for &b in &data[..taken] {
            self.crc = (self.crc >> 8) ^ self.crc_table[usize::from(self.crc as u8 ^ b)];
        }
        self.len = self.len.wrapping_add(taken as u32);
        self.buf.extend_from_slice(&data[..taken]);
        while self.buf.len() - self.start >= BLOCK {
            self.block(BLOCK)?;
        }
        Ok(taken)
    }

    /// Flushes what has been compressed; a partial block stays buffered.
    fn flush(&mut self) -> io::Result<()> {
        self.out.flush()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hex(b: &[u8]) -> String {
        b.iter().map(|x| format!("{x:02x}")).collect()
    }

    #[test]
    fn known_digests() {
        assert_eq!(hex(&sha1(b"blob 6\0hello\n")), "ce013625030ba8dba906f756967f9e9ca394464a");
        assert_eq!(
            hex(&sha256(b"blob 6\0hello\n")),
            "2cf8d83d9ee29543b34a87727421fdecb7e3f3a183d337639025de576db9ebb4"
        );
    }

    #[test]
    fn gzip_members() {
        let gz = b"\x1f\x8b\x08\x00\x00\x00\x00\x00\x02\xff\xcb\x48\xcd\xc9\xc9\x57\xc8\x40\x27\xb9\x00\x00\x88\x59\x0b\x18\x00\x00\x00";
        let plain = b"hello hello hello hello\n";
        assert_eq!(gzip_decompress(gz, 100).as_deref(), Some(&plain[..]));
        assert_eq!(gzip_decompress(gz, plain.len() - 1), None);
        assert_eq!(gzip_decompress(&gz[..gz.len() - 1], 100), None);
    }

    #[test]
    fn gzip_streams_round_trip() {
        let mut x = 1u32;
        let noise: Vec<u8> = (0..200_000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (x >> 16) as u8
            })
            .collect();
        let text = b"abcdefgh, the same line again\n".repeat(9000);
        for data in [vec![], b"a".to_vec(), vec![0; BLOCK], text, noise] {
            let gzip = |step: usize| {
                let mut w = GzipWriter::new(Vec::new());
                data.chunks(step).for_each(|c| w.write_all(c).unwrap());
                w.finish().unwrap()
            };
            let z = gzip(70_001);
            assert_eq!(z, gzip(511), "output depends on how the input was split");
            assert!(z.len() <= data.len() + data.len() / 1000 + 64);
            assert_eq!(gzip_decompress(&z, data.len()), Some(data));
        }
    }

    #[test]
    fn zlib_round_trips() {
        let mut x = 1u32;
        let noise: Vec<u8> = (0..5000)
            .map(|_| {
                x = x.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (x >> 16) as u8
            })
            .collect();
        for data in [vec![], b"a".to_vec(), b"abcabcabcabc".repeat(9000), vec![0; 70000], noise] {
            let z = zlib_compress(&data);
            assert_eq!(zlib_decompress(&z, data.len()), Some((data, z.len())));
        }
    }
}
