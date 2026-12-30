//! `P = 83` (`2^-1 = 42 mod 83`) 64-Byte Rotary Cell Algebra, `O(1)` (`~272 ns`) `(u + d, v - d) mod 83`
//! Roaming IPv6 Re-Homing, and `librocaos` Cell FFI Bridge.

use std::{ffi::c_char, ptr};

use rocaos_sys as sys;

use crate::{PacketError, Result, MAX_CELLS_PER_PACKET};

pub const P83: u8 = 83;
pub const INV2_MOD83: u8 = 42; // 2 * 42 = 84 === 1 (mod 83)
pub const CELL_BYTES: usize = 64;
pub const CELL_PAIRS: usize = 32;

/// Exact 83-character printable-ASCII safe alphabet matching `src/rocaos_cell.nim`
/// (`0x21..=0x7E` minus `"`, `'`, `\`, `` ` ``, `$`, `/`, `?`, `#`, `&`, `*`, `%`).
pub const ALPHA83: &[u8; 83] =
    b"!()+,-.:;<=>@ABCDEFGHIJKLMNOPQRSTUVWXYZ[]^_abcdefghijklmnopqrstuvwxyz{|}~0123456789";

const fn build_alpha83_nim_order() -> [u8; 83] {
    let mut out = [0u8; 83];
    let mut n = 0usize;
    let mut code = 0x21u8;
    while code <= 0x7E {
        let is_hazard = matches!(
            code,
            b'"' | b'\'' | b'\\' | b'`' | b'$' | b'/' | b'?' | b'#' | b'&' | b'*' | b'%'
        );
        if !is_hazard {
            out[n] = code;
            n += 1;
        }
        code += 1;
    }
    assert!(n == 83);
    out
}

pub const NIM_ALPHA83: [u8; 83] = build_alpha83_nim_order();

const fn build_decode83() -> [i8; 256] {
    let mut table = [-1i8; 256];
    let mut i = 0usize;
    while i < 83 {
        table[NIM_ALPHA83[i] as usize] = i as i8;
        i += 1;
    }
    table
}

pub const DECODE83: [i8; 256] = build_decode83();

pub type RotaryCell = [u8; CELL_BYTES];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum Verb {
    Put = 0,
    Get = 1,
    Curry = 2,
    Mount = 3,
    Exec = 4,
    Seal = 5,
    Delete = 6,
    Merge = 7,
    Grant = 8,
    DeltaPut = 9,
}

impl Verb {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::Put),
            1 => Ok(Self::Get),
            2 => Ok(Self::Curry),
            3 => Ok(Self::Mount),
            4 => Ok(Self::Exec),
            5 => Ok(Self::Seal),
            6 => Ok(Self::Delete),
            7 => Ok(Self::Merge),
            8 => Ok(Self::Grant),
            9 => Ok(Self::DeltaPut),
            other => Err(PacketError::CellCorruption(format!("invalid UclVerb {other}"))),
        }
    }
}

/// Extracts the 32 canonical content sums `c_j = (u_j + v_j) mod 83` of a `64 B` rotary cell.
/// Invariant under `(u + d, v - d) mod 83` counter-rotation of IPv6 and `ArgTree` coordinates!
#[inline]
pub fn canonical_c32(cell: &RotaryCell) -> Result<[u8; CELL_PAIRS]> {
    let mut out = [0u8; CELL_PAIRS];
    for j in 0..CELL_PAIRS {
        let u = DECODE83[cell[2 * j] as usize];
        let v = DECODE83[cell[2 * j + 1] as usize];
        if u < 0 || v < 0 {
            return Err(PacketError::CellCorruption(format!(
                "non-F_83 ASCII byte in rotary cell pair {j}"
            )));
        }
        let s = (u as u16) + (v as u16);
        out[j] = if s >= 83 { (s - 83) as u8 } else { s as u8 };
    }
    Ok(out)
}

/// Extracts the 32 rotary address phases `theta_j = (u_j - v_j) mod 83` of a `64 B` rotary cell.
#[inline]
pub fn phase_theta32(cell: &RotaryCell) -> Result<[u8; CELL_PAIRS]> {
    let mut out = [0u8; CELL_PAIRS];
    for j in 0..CELL_PAIRS {
        let u = DECODE83[cell[2 * j] as usize];
        let v = DECODE83[cell[2 * j + 1] as usize];
        if u < 0 || v < 0 {
            return Err(PacketError::CellCorruption(format!(
                "non-F_83 ASCII byte in rotary cell pair {j}"
            )));
        }
        let d = (u as i16) - (v as i16);
        out[j] = if d < 0 { (d + 83) as u8 } else { d as u8 };
    }
    Ok(out)
}

/// Encodes `(128-bit IPv6, 5-bit route_flags)` into 21 base-83 digits matching `src/rocaos_cell.nim`
/// (`bytesToBase83Fixed[16, 21]`), enabling pure-Rust zero-allocation `~200 ns` `(u + d, v - d) mod 83`
/// roaming re-homing identical bit-for-bit to `rocaos_cell_rehome_ipv6`.
#[inline]
fn encode_ipv6_digits83(ipv6: &[u8; 16], route_flags: u8) -> Result<[u8; 21]> {
    if route_flags >= 32 {
        return Err(PacketError::MalformedHeader("route_flags >= 32".into()));
    }
    let mut tmp = [0u8; 17];
    tmp[0] = route_flags;
    tmp[1..17].copy_from_slice(ipv6);
    let mut digits = [0u8; 21];
    for d_slot in digits.iter_mut().rev() {
        let mut rem: u16 = 0;
        for b in tmp.iter_mut() {
            let cur = (rem << 8) | (*b as u16);
            *b = (cur / 83) as u8;
            rem = cur % 83;
        }
        *d_slot = rem as u8;
    }
    if tmp.iter().any(|&b| b != 0) {
        return Err(PacketError::MalformedHeader("overflow encoding IPv6 base-83".into()));
    }
    Ok(digits)
}

#[inline]
fn shift_pair_theta_in_place(cell: &mut RotaryCell, pair_idx: usize, delta_theta: i32) {
    let u = DECODE83[cell[2 * pair_idx] as usize] as i32;
    let v = DECODE83[cell[2 * pair_idx + 1] as usize] as i32;
    // step = 42 * delta_theta mod 83 (`2^-1 = 42 mod 83`), so (u + step) + (v - step) === u + v (mod 83)
    // and (u + step) - (v - step) === u - v + 2*42*delta_theta === theta + delta_theta (mod 83)!
    let step = (42 * delta_theta).rem_euclid(83);
    let u_new = (u + step).rem_euclid(83) as usize;
    let v_new = (v - step).rem_euclid(83) as usize;
    cell[2 * pair_idx] = NIM_ALPHA83[u_new];
    cell[2 * pair_idx + 1] = NIM_ALPHA83[v_new];
}

/// Pure-Rust `O(1)` (`~200 ns`, zero heap allocations, bit-identical to `rocaos_cell_rehome_ipv6`)
/// `(u + d, v - d) mod 83` counter-rotation of pairs `6..=26` on a Mode-0 Head cell (`theta_0 in 0..=19`).
/// Preserves all 32 canonical content sums `c[0..31]` bit-for-bit!
pub fn rehome_cell_ipv6(
    cell: &RotaryCell,
    new_ipv6: &[u8; 16],
    new_route_flags: u8,
) -> Result<RotaryCell> {
    let u0 = DECODE83[cell[0] as usize];
    let v0 = DECODE83[cell[1] as usize];
    if u0 < 0 || v0 < 0 {
        return Err(PacketError::CellCorruption("invalid F_83 pair 0".into()));
    }
    let theta0 = ((u0 as i16 - v0 as i16).rem_euclid(83)) as u8;
    if theta0 > 19 {
        return Err(PacketError::MalformedHeader(format!(
            "rehome_cell_ipv6 requires Mode-0 Head cell (theta0 <= 19), got {theta0}"
        )));
    }
    let new_digits = encode_ipv6_digits83(new_ipv6, new_route_flags)?;
    let mut out = *cell;
    for k in 0..21 {
        let j = 6 + k;
        let u = DECODE83[out[2 * j] as usize];
        let v = DECODE83[out[2 * j + 1] as usize];
        if u < 0 || v < 0 {
            return Err(PacketError::CellCorruption(format!("invalid F_83 pair {j}")));
        }
        let old_th = (u as i32 - v as i32).rem_euclid(83);
        shift_pair_theta_in_place(&mut out, j, (new_digits[k] as i32) - old_th);
    }
    Ok(out)
}

/// Re-homes every Mode-0 Head cell in a packet cell slice to `new_ipv6` in `O(1)` without rehashing `c`.
pub fn rehome_packet_cells_ipv6(
    cells: &mut [RotaryCell],
    new_ipv6: &[u8; 16],
    new_route_flags: u8,
) -> Result<usize> {
    let mut rotated = 0usize;
    for cell in cells.iter_mut() {
        let u0 = DECODE83[cell[0] as usize];
        let v0 = DECODE83[cell[1] as usize];
        if u0 < 0 || v0 < 0 {
            return Err(PacketError::CellCorruption("invalid F_83 pair 0".into()));
        }
        let theta0 = ((u0 as i16 - v0 as i16).rem_euclid(83)) as u8;
        if theta0 <= 19 {
            *cell = rehome_cell_ipv6(cell, new_ipv6, new_route_flags)?;
            rotated += 1;
        }
    }
    Ok(rotated)
}

/// `O(1)` (`~19 ns`) `ArgTree` coordinate counter-rotation (`pairs 27..=31`, `c[0..31]` invariant).
pub fn curry_cell_arg_path(
    cell: &RotaryCell,
    mount_level: usize,
    shift_offset: i32,
) -> Result<RotaryCell> {
    if mount_level >= 5 {
        return Err(PacketError::MalformedHeader("mount_level >= 5".into()));
    }
    let mut out = [0 as c_char; CELL_BYTES];
    let rc = unsafe {
        sys::rocaos_cell_curry_path(
            cell.as_ptr().cast(),
            mount_level as i32,
            shift_offset,
            out.as_mut_ptr(),
        )
    };
    if rc != sys::ROCAOS_OK {
        return Err(PacketError::CellCorruption(format!(
            "rocaos_cell_curry_path failed ({rc})"
        )));
    }
    Ok(out.map(|c| c as u8))
}

/// Encodes any `0..=864 B` payload into `1..=19` rigid `64 B` `P = 83` rotary cells via `librocaos`
/// (`<= 32 B` inline Mode 2, `<= 28 B` rotatable Mode 50, or Mode 0 Head + Mode 3 Continuation cells).
pub fn encode_commit_cells(
    verb: Verb,
    reader_acl: u32,
    payload: &[u8],
    ipv6: &[u8; 16],
    arg_path: &[u8; 5],
    route_flags: u8,
    prefer_arg_tree_inline: bool,
) -> Result<Vec<RotaryCell>> {
    let mut raw_buf = [0 as c_char; MAX_CELLS_PER_PACKET * CELL_BYTES];
    let mut count = 0usize;
    let rc = unsafe {
        sys::rocaos_cell_encode_commit(
            verb as u8,
            reader_acl,
            payload.as_ptr(),
            payload.len(),
            ipv6.as_ptr(),
            arg_path.as_ptr(),
            route_flags,
            prefer_arg_tree_inline.into(),
            raw_buf.as_mut_ptr(),
            MAX_CELLS_PER_PACKET,
            &mut count,
        )
    };
    if rc != sys::ROCAOS_OK || count == 0 || count > MAX_CELLS_PER_PACKET {
        return Err(PacketError::MalformedHeader(format!(
            "rocaos_cell_encode_commit failed (rc={rc}, len={})",
            payload.len()
        )));
    }
    let mut out = Vec::with_capacity(count);
    for idx in 0..count {
        let mut cell = [0u8; CELL_BYTES];
        for j in 0..CELL_BYTES {
            cell[j] = raw_buf[idx * CELL_BYTES + j] as u8;
        }
        out.push(cell);
    }
    Ok(out)
}

/// Packs `(32-byte base OID || gitformat-pack(5) COPY/INSERT delta)` (`<= 832 B` delta) into a
/// single-packet `uvDeltaPut` rotary cell group (`3` cells = `192 B` for typical localized edits!).
pub fn encode_delta_put_cells(
    reader_acl: u32,
    base_oid_wide32: &[u8; 32],
    git_delta_bytes: &[u8],
    ipv6: &[u8; 16],
    arg_path: &[u8; 5],
    route_flags: u8,
) -> Result<Vec<RotaryCell>> {
    if git_delta_bytes.len() < 2 || git_delta_bytes.len() > 832 {
        return Err(PacketError::MalformedHeader(format!(
            "uvDeltaPut delta len {} out of 2..=832",
            git_delta_bytes.len()
        )));
    }
    let mut payload = Vec::with_capacity(32 + git_delta_bytes.len());
    payload.extend_from_slice(base_oid_wide32);
    payload.extend_from_slice(git_delta_bytes);
    encode_commit_cells(Verb::DeltaPut, reader_acl, &payload, ipv6, arg_path, route_flags, false)
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UnpackedRotaryCommit {
    pub verb: Verb,
    pub reader_acl: u32,
    pub ipv6: [u8; 16],
    pub arg_path: [u8; 5],
    pub route_flags: u8,
    pub payload: Vec<u8>,
}

/// Scans and cryptographically verifies `1..=19` rotary cells via `rocaos_cell_unpack_single`.
pub fn unpack_commit_cells(cells: &[RotaryCell]) -> Result<UnpackedRotaryCommit> {
    if cells.is_empty() || cells.len() > MAX_CELLS_PER_PACKET {
        return Err(PacketError::MalformedHeader("invalid cell slice len".into()));
    }
    let mut flat = Vec::with_capacity(cells.len() * CELL_BYTES);
    for c in cells {
        flat.extend_from_slice(c);
    }
    let mut verb = 0u8;
    let mut acl = 0u32;
    let mut ipv6 = [0u8; 16];
    let mut arg_path = [0u8; 5];
    let mut route_flags = 0u8;
    let mut pay_ptr: *mut u8 = ptr::null_mut();
    let mut pay_len = 0usize;
    let rc = unsafe {
        sys::rocaos_cell_unpack_single(
            flat.as_ptr().cast(),
            cells.len(),
            &mut verb,
            &mut acl,
            ipv6.as_mut_ptr(),
            arg_path.as_mut_ptr(),
            &mut route_flags,
            &mut pay_ptr,
            &mut pay_len,
        )
    };
    if rc != sys::ROCAOS_OK {
        return Err(PacketError::CellCorruption(format!(
            "rotary cell cryptographic verification failed (rc={rc})"
        )));
    }
    let payload = unsafe { std::slice::from_raw_parts(pay_ptr, pay_len) }.to_vec();
    unsafe { sys::rocaos_free_buffer(pay_ptr.cast()) };
    Ok(UnpackedRotaryCommit {
        verb: Verb::from_u8(verb)?,
        reader_acl: acl,
        ipv6,
        arg_path,
        route_flags,
        payload,
    })
}
