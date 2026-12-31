//! Rank-5 `(5, 3, 2)` Horospheric `fd00::/8` Deictic Spindle Header (`24 B`, `Bytes 0..24`),
//! Closed-Form `camoptmag` `scale_q8` Aperture Controller, `¡F -> !F` Collar Firewall, and
//! `48`-Bit `cinv` Two-Aperture Occluded Vault Table with Prefix-Free `T_2` Kraft Homing.

use std::collections::HashMap;

use crate::{PacketError, Result, MAX_CELLS_PER_PACKET};

pub const DEICTIC_HEADER_BYTES: usize = 24;
pub const DEICTIC_MAGIC: u8 = 0xD5;
pub const MASK48: u64 = (1u64 << 48) - 1;
pub const T2_ROOT_SENTINEL: u32 = 1u32 << 21;
pub const T2_FULL_MASK: u32 = (1u32 << 22) - 1;
pub const IPV6_T5_DEPTH: usize = 8;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum PacketKind {
    /// `1..=19` `P = 83` rotary commit cells (`uvPut`, `uvDeltaPut`, `uvDelete`, etc.).
    DataCells = 0,
    /// Roaming / session `SYN` carrying client `fd00::/8` torsor chart + `LtHash1024` step ID.
    Syn = 1,
    /// Server `SYN-ACK` returning torsor endpoint delta, active lease epoch, and `RIB1` hint.
    SynAck = 2,
    /// Client `ACK` locking the torsor chart.
    Ack = 3,
    /// 1-RTT `"RIB1"` Rateless IBLT workspace reconciliation sketch chunk.
    Rib1Sketch = 4,
    /// Token-gated `cinv` occluded vault seal / read / unbox operation.
    CinvVaultOp = 5,
    /// Sequenced reliable-session data frame (see `reliable.rs`).
    ReliableData = 6,
    /// Selective-ACK feedback frame of a reliable session.
    ReliableSack = 7,
}

impl PacketKind {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::DataCells),
            1 => Ok(Self::Syn),
            2 => Ok(Self::SynAck),
            3 => Ok(Self::Ack),
            4 => Ok(Self::Rib1Sketch),
            5 => Ok(Self::CinvVaultOp),
            6 => Ok(Self::ReliableData),
            7 => Ok(Self::ReliableSack),
            other => Err(PacketError::MalformedHeader(format!("unknown PacketKind {other}"))),
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(u8)]
pub enum CinvVaultState {
    Free = 0,
    OpenIn = 1,
    Occluded = 2,
}

impl CinvVaultState {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::Free),
            1 => Ok(Self::OpenIn),
            2 => Ok(Self::Occluded),
            other => Err(PacketError::MalformedHeader(format!("invalid CinvVaultState {other}"))),
        }
    }
}

/// Rank-5 `(5, 3, 2)` horospheric `fd00::/8` coordinate (`12 B` in `Bytes 4..16` of the Deictic header,
/// expanding losslessly to a `16-byte` RFC-4193 `fd00::/8` IPv6 address).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct HoroCoordFd00 {
    /// `8` base-5 ultrametric tree digits `d_k in 0..5` (`T_5` Bruhat-Tits tree).
    pub t5_digits: [u8; IPV6_T5_DEPTH],
    /// `5` base-3 ternary clade digits `t_k in 0..3` (`3^5 = 243 < 256`).
    pub t3_digits: [u8; 5],
    /// `22`-bit prefix-free dyadic sentinel coordinate `xi_2 in 1..=0x3FFFFF` (`T_2`).
    pub xi_2: u32,
    /// `2`-bit `cinv` aperture state (`Free`, `OpenIn`, `Occluded`).
    pub aperture_state: CinvVaultState,
    /// `32`-bit endpoint leaf salt / `iroh` short node tag.
    pub endpoint_salt: u32,
}

impl Default for HoroCoordFd00 {
    fn default() -> Self {
        Self {
            t5_digits: [0; IPV6_T5_DEPTH],
            t3_digits: [0; 5],
            xi_2: T2_ROOT_SENTINEL,
            aperture_state: CinvVaultState::Free,
            endpoint_salt: 1,
        }
    }
}

impl HoroCoordFd00 {
    pub fn new(
        t5_digits: [u8; IPV6_T5_DEPTH],
        t3_digits: [u8; 5],
        xi_2: u32,
        aperture_state: CinvVaultState,
        endpoint_salt: u32,
    ) -> Result<Self> {
        if t5_digits.iter().any(|&d| d >= 5) {
            return Err(PacketError::MalformedHeader("T_5 digit out of 0..5".into()));
        }
        if t3_digits.iter().any(|&t| t >= 3) {
            return Err(PacketError::MalformedHeader("T_3 digit out of 0..3".into()));
        }
        if xi_2 == 0 || xi_2 > T2_FULL_MASK {
            return Err(PacketError::MalformedHeader("T_2 xi_2 sentinel out of 1..=0x3FFFFF".into()));
        }
        Ok(Self {
            t5_digits,
            t3_digits,
            xi_2,
            aperture_state,
            endpoint_salt,
        })
    }

    pub fn encode12(&self) -> [u8; 12] {
        let mut t5_bits: u32 = 0;
        for (i, &d) in self.t5_digits.iter().enumerate() {
            t5_bits |= ((d % 5) as u32) << (21 - 3 * i);
        }
        let mut t3_byte: u8 = 0;
        for &t in &self.t3_digits {
            t3_byte = t3_byte * 3 + (t % 3);
        }
        let t2_word: u32 = ((self.aperture_state as u32) << 22) | (self.xi_2 & T2_FULL_MASK);
        let mut out = [0u8; 12];
        out[0] = 0xFD; // RFC-4193 fd00::/8 ULA prefix
        out[1] = ((t5_bits >> 16) & 0xFF) as u8;
        out[2] = ((t5_bits >> 8) & 0xFF) as u8;
        out[3] = (t5_bits & 0xFF) as u8;
        out[4] = t3_byte;
        out[5] = ((t2_word >> 16) & 0xFF) as u8;
        out[6] = ((t2_word >> 8) & 0xFF) as u8;
        out[7] = (t2_word & 0xFF) as u8;
        out[8..12].copy_from_slice(&self.endpoint_salt.to_be_bytes());
        out
    }

    pub fn decode12(raw: &[u8; 12]) -> Result<Self> {
        if raw[0] != 0xFD {
            return Err(PacketError::MalformedHeader(format!(
                "expected fd00::/8 prefix 0xFD, got 0x{:02X}",
                raw[0]
            )));
        }
        let t5_bits = ((raw[1] as u32) << 16) | ((raw[2] as u32) << 8) | (raw[3] as u32);
        let mut t5_digits = [0u8; IPV6_T5_DEPTH];
        for (i, slot) in t5_digits.iter_mut().enumerate() {
            let d = ((t5_bits >> (21 - 3 * i)) & 0x7) as u8;
            if d >= 5 {
                return Err(PacketError::MalformedHeader(format!("invalid base-5 digit {d}")));
            }
            *slot = d;
        }
        let mut t3_val = raw[4];
        if t3_val >= 243 {
            return Err(PacketError::MalformedHeader(format!(
                "base-3 packed byte {t3_val} >= 3^5 (243)"
            )));
        }
        let mut t3_digits = [0u8; 5];
        for i in (0..5).rev() {
            t3_digits[i] = t3_val % 3;
            t3_val /= 3;
        }
        let t2_word = ((raw[5] as u32) << 16) | ((raw[6] as u32) << 8) | (raw[7] as u32);
        let aperture_state = CinvVaultState::from_u8(((t2_word >> 22) & 0x3) as u8)?;
        let xi_2 = t2_word & T2_FULL_MASK;
        if xi_2 == 0 {
            return Err(PacketError::MalformedHeader("zero T_2 sentinel xi_2".into()));
        }
        let endpoint_salt = u32::from_be_bytes([raw[8], raw[9], raw[10], raw[11]]);
        Ok(Self {
            t5_digits,
            t3_digits,
            xi_2,
            aperture_state,
            endpoint_salt,
        })
    }

    /// Expands this `(5, 3, 2)` coordinate + `vault_id16` + `scale_q8` into a 128-bit `fd00::/8` IPv6 address
    /// stored inside Mode-0 rotary cells (`theta[6..26]`).
    pub fn to_overlay_ipv6(&self, vault_id16: u16, scale_q8: u8) -> [u8; 16] {
        let mut ip = [0u8; 16];
        ip[0..12].copy_from_slice(&self.encode12());
        ip[12..14].copy_from_slice(&vault_id16.to_be_bytes());
        ip[14] = scale_q8;
        ip[15] = 0x53; // P = 83 horospheric rotary marker
        ip
    }

    /// Longest common `T_5` ultrametric prefix (`0..=8`).
    pub fn lcp_t5(&self, other: &Self) -> usize {
        self.t5_digits
            .iter()
            .zip(other.t5_digits.iter())
            .take_while(|(a, b)| a == b)
            .count()
    }

    /// Exact `T_5` bi-horospherical Busemann spindle detour `k + lcp(src, dst) - min(k, lcp(x, src)) - min(k, lcp(x, dst))`.
    pub fn spindle_corridor_detour(&self, src: &Self, dst: &Self, shell_k: usize) -> usize {
        let k = shell_k.min(IPV6_T5_DEPTH);
        let l_sd = src.lcp_t5(dst);
        let p_xs = self.lcp_t5(src).min(k);
        let p_xd = self.lcp_t5(dst).min(k);
        (k + l_sd).saturating_sub(p_xs + p_xd)
    }
}

/// Closed-form `camoptmag` optimal magnification solver (`Theorem 2(2b)` in `ipv6-spindle-camera-router`):
/// solves `(1 + v*) ln(1 + v*) / (rho + v*) = 2 / n_d` (`rho = beta / alpha`, `0` schedule constants)
/// and encodes Busemann axial shift `Delta_l = 2 * log_5(M*)` around neutral shell `4.0` as `scale_q8`.
pub fn solve_camoptmag_scale_q8(alpha: f64, beta: f64, n_d: f64) -> Result<u8> {
    if !(alpha > 0.0 && beta > 0.0 && n_d > 0.0 && alpha.is_finite() && beta.is_finite() && n_d.is_finite()) {
        return Err(PacketError::MalformedHeader("alpha, beta, n_d must be finite > 0".into()));
    }
    let rho = beta / alpha;
    let target = 2.0 / n_d;
    let mut lo = 0.0_f64;
    let mut hi = 1.0_f64;
    while (1.0 + hi) * (1.0 + hi).ln() / (rho + hi) < target {
        hi *= 2.0;
        if hi > 1e12 {
            break;
        }
    }
    for _ in 0..64 {
        let mid = 0.5 * (lo + hi);
        let val = (1.0 + mid) * (1.0 + mid).ln() / (rho + mid);
        if val < target {
            lo = mid;
        } else {
            hi = mid;
        }
    }
    let v_star = 0.5 * (lo + hi);
    let m_star = (v_star / beta).sqrt();
    let delta_l = 2.0 * m_star.ln() / 5.0_f64.ln();
    let target_shell = (4.0 + delta_l).clamp(0.0, 8.0);
    Ok((target_shell * 31.875).round().clamp(0.0, 255.0) as u8)
}

/// `Bytes 0..24` (`24 B`) Rank-5 Deictic / Spindle Header.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DeicticHeader {
    pub kind: PacketKind,
    /// `¡F -> !F` collar bit: `false` = private scratch (`¡F`), `true` = public boundary crossing (`!F`).
    pub collar_public: bool,
    /// `true` iff authority tokens were stripped / segment was explicitly promoted to `!F`.
    pub promoted_ok: bool,
    /// `true` iff addressing a `STATE_OCCLUDED` `cinv` capability-locked vault.
    pub cinv_occluded: bool,
    /// `true` = 40-hex Git SHA-1 workspace/objects; `false` = 64-hex Git SHA-256.
    pub sha1_mode: bool,
    /// 1-byte `camoptmag` aperture zoom (`scale_q8`).
    pub scale_q8: u8,
    /// Number of trailing `64 B` rotary cells `K in 1..=19`.
    pub cell_count_k: u8,
    /// Rank-5 `(5, 3, 2)` horospheric `fd00::/8` coordinate.
    pub horo: HoroCoordFd00,
    /// `0` for ordinary workspace slab operations; `> 0` for `cinv` vault slot ID.
    pub vault_id16: u16,
    /// `48`-bit `cinv` linear capability token (`masked to 48 bits`).
    pub cinv_token48: u64,
}

impl DeicticHeader {
    pub fn encode(&self) -> Result<[u8; DEICTIC_HEADER_BYTES]> {
        if self.cell_count_k == 0 || (self.cell_count_k as usize) > MAX_CELLS_PER_PACKET {
            return Err(PacketError::MalformedHeader(format!(
                "cell_count_k {} out of 1..={MAX_CELLS_PER_PACKET}",
                self.cell_count_k
            )));
        }
        let mut out = [0u8; DEICTIC_HEADER_BYTES];
        out[0] = DEICTIC_MAGIC;
        let mut flags = (self.kind as u8) & 0x07;
        if self.collar_public {
            flags |= 1 << 3;
        }
        if self.promoted_ok {
            flags |= 1 << 4;
        }
        if self.cinv_occluded {
            flags |= 1 << 5;
        }
        if self.sha1_mode {
            flags |= 1 << 6;
        }
        out[1] = flags;
        out[2] = self.scale_q8;
        out[3] = self.cell_count_k;
        out[4..16].copy_from_slice(&self.horo.encode12());
        out[16..18].copy_from_slice(&self.vault_id16.to_be_bytes());
        let tok = self.cinv_token48 & MASK48;
        let tok_be = tok.to_be_bytes();
        out[18..24].copy_from_slice(&tok_be[2..8]);
        Ok(out)
    }

    pub fn decode(raw: &[u8; DEICTIC_HEADER_BYTES]) -> Result<Self> {
        if raw[0] != DEICTIC_MAGIC {
            return Err(PacketError::MalformedHeader(format!(
                "invalid Deictic magic 0x{:02X} (expected 0x{:02X})",
                raw[0], DEICTIC_MAGIC
            )));
        }
        let flags = raw[1];
        if (flags & 0x80) != 0 {
            return Err(PacketError::MalformedHeader("reserved Deictic flag bit 7 set".into()));
        }
        let kind = PacketKind::from_u8(flags & 0x07)?;
        let collar_public = (flags & (1 << 3)) != 0;
        let promoted_ok = (flags & (1 << 4)) != 0;
        let cinv_occluded = (flags & (1 << 5)) != 0;
        let sha1_mode = (flags & (1 << 6)) != 0;
        let scale_q8 = raw[2];
        let cell_count_k = raw[3];
        if cell_count_k == 0 || (cell_count_k as usize) > MAX_CELLS_PER_PACKET {
            return Err(PacketError::MalformedHeader(format!(
                "invalid cell_count_k {cell_count_k}"
            )));
        }
        let mut h12 = [0u8; 12];
        h12.copy_from_slice(&raw[4..16]);
        let horo = HoroCoordFd00::decode12(&h12)?;
        let vault_id16 = u16::from_be_bytes([raw[16], raw[17]]);
        let mut tok8 = [0u8; 8];
        tok8[2..8].copy_from_slice(&raw[18..24]);
        let cinv_token48 = u64::from_be_bytes(tok8) & MASK48;
        Ok(Self {
            kind,
            collar_public,
            promoted_ok,
            cinv_occluded,
            sha1_mode,
            scale_q8,
            cell_count_k,
            horo,
            vault_id16,
            cinv_token48,
        })
    }

    /// Enforces the `¡F -> !F` private-to-public collar firewall before touching any slab:
    /// an unpromoted scratch frame (`!promoted_ok`) cannot cross a public collar (`collar_public`).
    pub fn enforce_collar_firewall(&self) -> Result<()> {
        if self.collar_public && !self.promoted_ok {
            return Err(PacketError::CollarFirewall(
                "unpromoted ¡F scratch mutation blocked at !F public collar".into(),
            ));
        }
        Ok(())
    }
}

/// Verifies exact prefix-free dyadic-interval Kraft homing (`Theorem 4(2)` in `ipv6-spindle-camera-router`):
/// every `xi_2 in [1, 2^22 - 1]` has half-width `w = xi_2 & (!xi_2 + 1)`, intervals `[xi_2 - w, xi_2 + w)`
/// are pairwise disjoint, and `sum w_i == 2^21` (`T2_ROOT_SENTINEL`).
pub fn verify_t2_kraft_homing(xi_coords: &[u32]) -> Result<()> {
    if xi_coords.is_empty() {
        return Err(PacketError::KraftHomingViolation("empty T_2 leaf set".into()));
    }
    let mut kraft_sum: u64 = 0;
    let mut sorted = Vec::with_capacity(xi_coords.len());
    for &x in xi_coords {
        if x == 0 || x > T2_FULL_MASK {
            return Err(PacketError::KraftHomingViolation(format!(
                "T_2 sentinel 0x{x:X} out of 1..=0x3FFFFF"
            )));
        }
        let w = x & x.wrapping_neg();
        kraft_sum += w as u64;
        sorted.push((x, w));
    }
    if kraft_sum != T2_ROOT_SENTINEL as u64 {
        return Err(PacketError::KraftHomingViolation(format!(
            "Kraft sum {kraft_sum} != {T2_ROOT_SENTINEL}"
        )));
    }
    sorted.sort_unstable_by_key(|&(x, _)| x);
    let mut prev_hi: u32 = 0;
    for (i, &(x, w)) in sorted.iter().enumerate() {
        if i > 0 && (x == sorted[i - 1].0 || prev_hi > x - w) {
            return Err(PacketError::KraftHomingViolation(
                "overlapping non-prefix-free T_2 dyadic intervals".into(),
            ));
        }
        prev_hi = x + w;
    }
    Ok(())
}

#[derive(Clone, Debug)]
pub struct CinvVaultSlot {
    pub vault_id: u16,
    pub state: CinvVaultState,
    pub lock_token48: u64,
    pub xi_leaves: Vec<u32>,
    pub sealed_payload: Vec<u8>,
}

/// Server-side Iris `cinv` capability-gated vault table keeping occluded context vaults
/// `STATE_OCCLUDED` on the wire with `0` leaks to untokened or wrong-token probes.
#[derive(Default)]
pub struct CinvVaultTable {
    slots: HashMap<u16, CinvVaultSlot>,
    secret_seed: u64,
    pub rejected_probes: u64,
    pub authorized_unboxes: u64,
}

impl CinvVaultTable {
    pub fn new(secret_seed: u64) -> Self {
        Self {
            slots: HashMap::new(),
            secret_seed: secret_seed ^ 0x9E37_79B9_7F4A_7C15,
            rejected_probes: 0,
            authorized_unboxes: 0,
        }
    }

    /// Aperture 1 (Intake): verifies `T_2` Kraft homing once, seals `payload` in `Occluded` state,
    /// and returns the exclusive `48`-bit linear capability token.
    pub fn seal_occluded(
        &mut self,
        vault_id: u16,
        xi_leaves: Vec<u32>,
        payload: Vec<u8>,
    ) -> Result<u64> {
        if vault_id == 0 {
            return Err(PacketError::MalformedHeader("vault_id 0 is reserved for non-vault frames".into()));
        }
        verify_t2_kraft_homing(&xi_leaves)?;
        let mut z = self
            .secret_seed
            .wrapping_add((vault_id as u64).wrapping_mul(0xBF58_476D_1CE4_E5B9));
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        let tok48 = (z ^ (z >> 31)) & MASK48;
        let tok48 = if tok48 == 0 { 1 } else { tok48 };
        self.slots.insert(
            vault_id,
            CinvVaultSlot {
                vault_id,
                state: CinvVaultState::Occluded,
                lock_token48: tok48,
                xi_leaves,
                sealed_payload: payload,
            },
        );
        Ok(tok48)
    }

    /// Wire-ingest gate: any packet referencing `vault_id16 > 0` or `cinv_occluded` MUST present
    /// the exact `48`-bit capability token for an `Occluded` vault, otherwise it is dropped with
    /// `PacketError::CinvOccluded` (`0` payload bytes leaked, `0` slab writes).
    pub fn authorize_wire_header(&mut self, header: &DeicticHeader) -> Result<()> {
        if header.vault_id16 == 0 && !header.cinv_occluded && header.kind != PacketKind::CinvVaultOp {
            return Ok(());
        }
        let Some(slot) = self.slots.get(&header.vault_id16) else {
            self.rejected_probes += 1;
            return Err(PacketError::CinvOccluded(format!(
                "vault {} stays STATE_OCCLUDED (unknown or unallocated vault)",
                header.vault_id16
            )));
        };
        if slot.state != CinvVaultState::Occluded {
            self.rejected_probes += 1;
            return Err(PacketError::CinvOccluded(format!(
                "vault {} is not in STATE_OCCLUDED",
                header.vault_id16
            )));
        }
        if (header.cinv_token48 & MASK48) != slot.lock_token48 {
            self.rejected_probes += 1;
            return Err(PacketError::CinvOccluded(format!(
                "vault {} STATE_OCCLUDED: invalid 48-bit cinv capability token",
                header.vault_id16
            )));
        }
        Ok(())
    }

    /// Aperture 2 (Authorized Unbox / Read): requires a pre-authorized header and re-verifies Kraft homing.
    pub fn unbox_authorized(&mut self, header: &DeicticHeader) -> Result<Vec<u8>> {
        self.authorize_wire_header(header)?;
        let slot = self.slots.get(&header.vault_id16).expect("verified above");
        verify_t2_kraft_homing(&slot.xi_leaves)?;
        self.authorized_unboxes += 1;
        Ok(slot.sealed_payload.clone())
    }
}
