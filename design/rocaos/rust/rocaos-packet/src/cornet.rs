//! `40 B` (`Bytes 24..64`) `Fermat-65537` `Cornet` Synchronize Ticket & 4-State Lease Ledger.
//!
//! Enforces:
//! - Exact 4-state exclusive grant partition (`Open -> Leased -> Committed | Expired`, matching
//!   `UCCCornetLedger` conservation `open + leased + committed + expired == 1`).
//! - `16`-epoch `Fermat-65537` (`F_4 = 2^16 + 1 = 65537`, primitive root `g = 3`) algebraic lease
//!   ratchet + monotonic epoch fencing so timed-out or zombie workers cannot land stale mutations
//!   (`0` slab writes on stale epochs).
//! - `<= 8`-packet replay/splice cage (`cage_slot in 0..8`, `window_gen`, 8-bit occupancy bitmap)
//!   dropping duplicate replays and out-of-window splices at wire ingest.
//! - Content-sum MAC invariance under rotary IPv6 re-homing: the `F_65537` lanes and 80-bit
//!   authenticator bind the 32 canonical sums `c_j = (u_j + v_j) mod 83` of every trailing cell
//!   (never the rotatable endpoint angles `theta_j`), so `(u + d, v - d) mod 83` roaming re-homing
//!   preserves ticket validity without re-hashing payload bytes.

use std::collections::HashMap;

use crate::{canonical_c32, DeicticHeader, PacketError, RotaryCell, Result};

pub const CORNET_TICKET_BYTES: usize = 40;
pub const FERMAT_65537: u32 = 65_537;
pub const FERMAT_GEN: u32 = 3; // Primitive root mod 65537
pub const LEASE_EPOCH_RING: u16 = 16;
pub const SPLICE_CAGE_WINDOW: u8 = 8;

#[inline]
pub fn f65537_add(a: u32, b: u32) -> u32 {
    let s = (a % FERMAT_65537) + (b % FERMAT_65537);
    if s >= FERMAT_65537 { s - FERMAT_65537 } else { s }
}

#[inline]
pub fn f65537_sub(a: u32, b: u32) -> u32 {
    let a = a % FERMAT_65537;
    let b = b % FERMAT_65537;
    if a >= b { a - b } else { a + FERMAT_65537 - b }
}

#[inline]
pub fn f65537_mul(a: u32, b: u32) -> u32 {
    (((a as u64) * (b as u64)) % (FERMAT_65537 as u64)) as u32
}

pub fn f65537_pow(mut base: u32, mut exp: u32) -> u32 {
    base %= FERMAT_65537;
    let mut acc = 1u32;
    while exp > 0 {
        if (exp & 1) != 0 {
            acc = f65537_mul(acc, base);
        }
        base = f65537_mul(base, base);
        exp >>= 1;
    }
    acc
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum CornetState {
    Open = 0,
    Leased = 1,
    Committed = 2,
    Expired = 3,
}

impl CornetState {
    pub fn from_u8(v: u8) -> Result<Self> {
        match v {
            0 => Ok(Self::Open),
            1 => Ok(Self::Leased),
            2 => Ok(Self::Committed),
            3 => Ok(Self::Expired),
            other => Err(PacketError::MalformedHeader(format!("invalid CornetState {other}"))),
        }
    }

    /// Exact 4-state one-hot conservation vector `(open, leased, committed, expired)`.
    pub fn onehot(self) -> (u8, u8, u8, u8) {
        match self {
            Self::Open => (1, 0, 0, 0),
            Self::Leased => (0, 1, 0, 0),
            Self::Committed => (0, 0, 1, 0),
            Self::Expired => (0, 0, 0, 1),
        }
    }
}

/// Fast self-contained 64-bit keyed Sip-style PRF / authenticator mixer (`0` external crates)
/// paired with `8`-lane `F_65537` algebraic epoch ratcheting.
struct KeyedMixer {
    v0: u64,
    v1: u64,
    v2: u64,
    v3: u64,
}

impl KeyedMixer {
    fn new(key: &[u8; 32], domain: u64) -> Self {
        let k0 = u64::from_le_bytes(key[0..8].try_into().unwrap());
        let k1 = u64::from_le_bytes(key[8..16].try_into().unwrap());
        let k2 = u64::from_le_bytes(key[16..24].try_into().unwrap());
        let k3 = u64::from_le_bytes(key[24..32].try_into().unwrap());
        let mut m = Self {
            v0: k0 ^ 0x736f_6d65_7073_6575 ^ domain,
            v1: k1 ^ 0x646f_7261_6e64_6f6d,
            v2: k2 ^ 0x6c79_6765_6e65_7261,
            v3: k3 ^ 0x7465_6462_7974_6573 ^ domain.rotate_left(17),
        };
        m.round();
        m
    }

    #[inline]
    fn round(&mut self) {
        self.v0 = self.v0.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(13) ^ self.v0;
        self.v0 = self.v0.rotate_left(32);
        self.v2 = self.v2.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(16) ^ self.v2;
        self.v0 = self.v0.wrapping_add(self.v3);
        self.v3 = self.v3.rotate_left(21) ^ self.v0;
        self.v2 = self.v2.wrapping_add(self.v1);
        self.v1 = self.v1.rotate_left(17) ^ self.v2;
        self.v2 = self.v2.rotate_left(32);
    }

    fn absorb_u64(&mut self, w: u64) {
        self.v3 ^= w;
        self.round();
        self.round();
        self.v0 ^= w;
    }

    fn absorb_bytes(&mut self, bytes: &[u8]) {
        let mut i = 0;
        while i + 8 <= bytes.len() {
            let w = u64::from_le_bytes(bytes[i..i + 8].try_into().unwrap());
            self.absorb_u64(w);
            i += 8;
        }
        let mut tail = (bytes.len() as u64) << 56;
        for (sh, &b) in bytes[i..].iter().enumerate() {
            tail |= (b as u64) << (sh * 8);
        }
        self.absorb_u64(tail);
    }

    fn squeeze_u64(&mut self) -> u64 {
        self.v2 ^= 0xFF;
        self.round();
        self.round();
        self.round();
        self.round();
        self.v0 ^ self.v1 ^ self.v2 ^ self.v3
    }
}

/// Computes the 8 nonzero `F_65537*` (`1..=65536`, stored on wire as `(lane - 1) as u16`)
/// algebraic ticket lanes and 10-byte authenticator tag over:
/// - `lease_secret` ratcheted by `3^((epoch16 % 16) + 1)` in `F_65537*`,
/// - endpoint-invariant Deictic fields (`kind`, `collar_public`, `promoted_ok`, `cinv_occluded`,
///   `sha1_mode`, `scale_q8`, `cell_count_k`, `vault_id16`, `cinv_token48`),
/// - Cornet fields (`grant_id`, `lease_epoch16`, `state`, `cage_slot`, `window_gen`,
///   `cage_ack_bitmap8`, `cornet_deficit8`), and
/// - the 32 canonical content sums `c_j = (u_j + v_j) mod 83` of every rotary cell!
fn compute_fermat_lanes_and_tag(
    lease_secret: &[u8; 32],
    header: &DeicticHeader,
    grant_id: u64,
    lease_epoch16: u16,
    state: CornetState,
    cage_slot: u8,
    window_gen: u16,
    cage_ack_bitmap8: u8,
    cornet_deficit8: u8,
    cells: &[RotaryCell],
) -> Result<([u16; 8], [u8; 10])> {
    let ring_step = ((lease_epoch16 % LEASE_EPOCH_RING) as u32) + 1;
    let epoch_ratchet = f65537_pow(FERMAT_GEN, ring_step * 257 + ((lease_epoch16 as u32) & 0xFF));

    let mut mixer = KeyedMixer::new(lease_secret, grant_id ^ ((lease_epoch16 as u64) << 48));
    let inv_header = [
        header.kind as u8,
        (header.collar_public as u8)
            | ((header.promoted_ok as u8) << 1)
            | ((header.cinv_occluded as u8) << 2)
            | ((header.sha1_mode as u8) << 3),
        header.scale_q8,
        header.cell_count_k,
        (header.vault_id16 >> 8) as u8,
        (header.vault_id16 & 0xFF) as u8,
    ];
    mixer.absorb_bytes(&inv_header);
    mixer.absorb_u64(header.cinv_token48);
    mixer.absorb_u64(grant_id);
    let meta_word = ((lease_epoch16 as u64) << 48)
        | ((state as u64) << 40)
        | ((cage_slot as u64) << 32)
        | ((window_gen as u64) << 16)
        | ((cage_ack_bitmap8 as u64) << 8)
        | (cornet_deficit8 as u64);
    mixer.absorb_u64(meta_word);

    let mut base_lanes = [0u32; 8];
    let s0 = mixer.squeeze_u64();
    let s1 = mixer.squeeze_u64();
    for lane in 0..4 {
        let raw_a = (((s0 >> (lane * 16)) & 0xFFFF) as u32) + 1;
        let raw_b = (((s1 >> (lane * 16)) & 0xFFFF) as u32) + 1;
        base_lanes[lane] = f65537_mul(raw_a, epoch_ratchet);
        base_lanes[4 + lane] = f65537_mul(raw_b, epoch_ratchet);
    }

    for (cell_idx, cell) in cells.iter().enumerate() {
        let c32 = canonical_c32(cell)?;
        mixer.absorb_bytes(&c32);
        for lane in 0..8 {
            let poly_pt = f65537_pow(
                FERMAT_GEN,
                ((lane as u32) + 1) * 17 + ((cell_idx as u32) + 1) * 5,
            );
            let mut sum_acc = 1u32;
            for &c_digit in c32.iter().skip(lane * 4).take(4) {
                sum_acc = f65537_add(f65537_mul(sum_acc, poly_pt), (c_digit as u32) + 2);
            }
            base_lanes[lane] = f65537_add(base_lanes[lane], sum_acc);
            if base_lanes[lane] == 0 {
                base_lanes[lane] = 1; // Keep strictly inside F_65537* (1..=65536)
            }
        }
    }

    let mut encoded_lanes = [0u16; 8];
    for i in 0..8 {
        debug_assert!((1..=65536).contains(&base_lanes[i]));
        encoded_lanes[i] = (base_lanes[i] - 1) as u16;
        mixer.absorb_u64(base_lanes[i] as u64);
    }
    let t0 = mixer.squeeze_u64().to_be_bytes();
    let t1 = mixer.squeeze_u64().to_be_bytes();
    let mut tag10 = [0u8; 10];
    tag10[0..8].copy_from_slice(&t0);
    tag10[8..10].copy_from_slice(&t1[0..2]);
    Ok((encoded_lanes, tag10))
}

/// `Bytes 24..64` (`40 B`) `Fermat-65537` `Cornet` Synchronize Ticket.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct CornetTicket {
    pub grant_id: u64,
    pub lease_epoch16: u16,
    pub state: CornetState,
    /// Slot `0..8` inside the `<= 8`-packet replay/splice cage.
    pub cage_slot: u8,
    /// `11`-bit (`0..2048`) monotonic 8-packet window generation.
    pub window_gen: u16,
    /// `8`-bit replay/occupancy bitmap for the current `window_gen`.
    pub cage_ack_bitmap8: u8,
    /// Dijkstra-Scholten pointed-cone child deficit (`Committed` requires `0`).
    pub cornet_deficit8: u8,
    /// `8 x u16` (`16 B`) `F_65537*` (`1..=65536` encoded as `lane - 1`) algebraic ticket lanes.
    pub fermat_lanes: [u16; 8],
    /// `80`-bit (`10 B`) cryptographic authenticator over invariants + cell `c[0..31]` sums.
    pub ticket_tag10: [u8; 10],
}

impl CornetTicket {
    #[allow(clippy::too_many_arguments)]
    pub fn seal(
        lease_secret: &[u8; 32],
        header: &DeicticHeader,
        grant_id: u64,
        lease_epoch16: u16,
        state: CornetState,
        cage_slot: u8,
        window_gen: u16,
        cage_ack_bitmap8: u8,
        cornet_deficit8: u8,
        cells: &[RotaryCell],
    ) -> Result<Self> {
        if cage_slot >= SPLICE_CAGE_WINDOW {
            return Err(PacketError::SpliceWindowOutOfRange(format!(
                "cage_slot {cage_slot} >= {SPLICE_CAGE_WINDOW}"
            )));
        }
        if window_gen >= 2048 {
            return Err(PacketError::SpliceWindowOutOfRange(format!(
                "window_gen {window_gen} >= 2048"
            )));
        }
        let (fermat_lanes, ticket_tag10) = compute_fermat_lanes_and_tag(
            lease_secret,
            header,
            grant_id,
            lease_epoch16,
            state,
            cage_slot,
            window_gen,
            cage_ack_bitmap8,
            cornet_deficit8,
            cells,
        )?;
        Ok(Self {
            grant_id,
            lease_epoch16,
            state,
            cage_slot,
            window_gen,
            cage_ack_bitmap8,
            cornet_deficit8,
            fermat_lanes,
            ticket_tag10,
        })
    }

    pub fn verify_mac(
        &self,
        lease_secret: &[u8; 32],
        header: &DeicticHeader,
        cells: &[RotaryCell],
    ) -> Result<()> {
        let (expected_lanes, expected_tag) = compute_fermat_lanes_and_tag(
            lease_secret,
            header,
            self.grant_id,
            self.lease_epoch16,
            self.state,
            self.cage_slot,
            self.window_gen,
            self.cage_ack_bitmap8,
            self.cornet_deficit8,
            cells,
        )?;
        let mut diff = 0u16;
        for i in 0..8 {
            diff |= self.fermat_lanes[i] ^ expected_lanes[i];
        }
        let mut tag_diff = 0u8;
        for i in 0..10 {
            tag_diff |= self.ticket_tag10[i] ^ expected_tag[i];
        }
        if diff != 0 || tag_diff != 0 {
            return Err(PacketError::TicketAuthFailed);
        }
        Ok(())
    }

    pub fn encode(&self) -> [u8; CORNET_TICKET_BYTES] {
        let mut out = [0u8; CORNET_TICKET_BYTES];
        out[0..8].copy_from_slice(&self.grant_id.to_be_bytes());
        out[8..10].copy_from_slice(&self.lease_epoch16.to_be_bytes());
        let state_seq: u16 = (((self.state as u16) & 0x3) << 14)
            | (((self.cage_slot as u16) & 0x7) << 11)
            | (self.window_gen & 0x07FF);
        out[10..12].copy_from_slice(&state_seq.to_be_bytes());
        out[12] = self.cage_ack_bitmap8;
        out[13] = self.cornet_deficit8;
        for i in 0..8 {
            let b = self.fermat_lanes[i].to_be_bytes();
            out[14 + 2 * i] = b[0];
            out[15 + 2 * i] = b[1];
        }
        out[30..40].copy_from_slice(&self.ticket_tag10);
        out
    }

    pub fn decode(raw: &[u8; CORNET_TICKET_BYTES]) -> Result<Self> {
        let grant_id = u64::from_be_bytes(raw[0..8].try_into().unwrap());
        let lease_epoch16 = u16::from_be_bytes([raw[8], raw[9]]);
        let state_seq = u16::from_be_bytes([raw[10], raw[11]]);
        let state = CornetState::from_u8(((state_seq >> 14) & 0x3) as u8)?;
        let cage_slot = ((state_seq >> 11) & 0x7) as u8;
        let window_gen = state_seq & 0x07FF;
        let cage_ack_bitmap8 = raw[12];
        let cornet_deficit8 = raw[13];
        let mut fermat_lanes = [0u16; 8];
        for i in 0..8 {
            fermat_lanes[i] = u16::from_be_bytes([raw[14 + 2 * i], raw[15 + 2 * i]]);
        }
        let mut ticket_tag10 = [0u8; 10];
        ticket_tag10.copy_from_slice(&raw[30..40]);
        Ok(Self {
            grant_id,
            lease_epoch16,
            state,
            cage_slot,
            window_gen,
            cage_ack_bitmap8,
            cornet_deficit8,
            fermat_lanes,
            ticket_tag10,
        })
    }
}

#[derive(Clone, Debug)]
pub struct CornetGrantEntry {
    pub grant_id: u64,
    pub state: CornetState,
    pub active_epoch16: u16,
    pub window_gen: u16,
    pub seen_bitmap8: u8,
    pub active_deficit8: u8,
    pub lease_secret: [u8; 32],
    pub active_overlay_ipv6: [u8; 16],
}

/// 4-State `Cornet` Lease Ledger enforcing `Open -> Leased -> Committed | Expired`,
/// `16`-epoch stale-worker fencing, and the `<= 8`-packet replay/splice cage.
#[derive(Default)]
pub struct CornetLeaseLedger {
    grants: HashMap<u64, CornetGrantEntry>,
    pub fenced_stale_packets: u64,
    pub dropped_replays: u64,
}

impl CornetLeaseLedger {
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a grant in `Open` state (`open=1, leased=0, committed=0, expired=0`).
    pub fn register_open(&mut self, grant_id: u64, lease_secret: [u8; 32]) {
        self.grants.insert(
            grant_id,
            CornetGrantEntry {
                grant_id,
                state: CornetState::Open,
                active_epoch16: 0,
                window_gen: 0,
                seen_bitmap8: 0,
                active_deficit8: 0,
                lease_secret,
                active_overlay_ipv6: [0; 16],
            },
        );
    }

    /// Transitions `Open | Expired | Leased -> Leased` while advancing `active_epoch16` by `+1`,
    /// immediately fencing any timed-out or zombie worker holding an earlier epoch ticket!
    pub fn issue_lease(
        &mut self,
        grant_id: u64,
        lease_secret: [u8; 32],
        overlay_ipv6: [u8; 16],
    ) -> Result<u16> {
        let entry = self.grants.entry(grant_id).or_insert(CornetGrantEntry {
            grant_id,
            state: CornetState::Open,
            active_epoch16: 0,
            window_gen: 0,
            seen_bitmap8: 0,
            active_deficit8: 0,
            lease_secret,
            active_overlay_ipv6: overlay_ipv6,
        });
        if entry.state == CornetState::Committed {
            return Err(PacketError::LeaseNotActive(format!(
                "grant {grant_id} is already Committed"
            )));
        }
        entry.active_epoch16 = entry.active_epoch16.wrapping_add(1);
        if entry.active_epoch16 == 0 {
            entry.active_epoch16 = 1;
        }
        entry.state = CornetState::Leased;
        entry.window_gen = 0;
        entry.seen_bitmap8 = 0;
        entry.active_deficit8 = 0;
        entry.lease_secret = lease_secret;
        entry.active_overlay_ipv6 = overlay_ipv6;
        Ok(entry.active_epoch16)
    }

    /// Marks an active lease `Expired` (e.g. on worker heartbeat timeout) and bumps epoch ring.
    pub fn expire_lease(&mut self, grant_id: u64) -> Result<()> {
        let Some(entry) = self.grants.get_mut(&grant_id) else {
            return Err(PacketError::LeaseNotActive(format!("unknown grant {grant_id}")));
        };
        entry.state = CornetState::Expired;
        entry.active_epoch16 = entry.active_epoch16.wrapping_add(1);
        Ok(())
    }

    /// Updates the roaming `fd00::/8` torsor endpoint chart after `SYN -> SYN-ACK -> ACK`.
    pub fn update_roaming_endpoint(&mut self, grant_id: u64, new_ipv6: [u8; 16]) -> Result<()> {
        let Some(entry) = self.grants.get_mut(&grant_id) else {
            return Err(PacketError::LeaseNotActive(format!("unknown grant {grant_id}")));
        };
        if entry.state != CornetState::Leased {
            return Err(PacketError::LeaseNotActive(format!(
                "grant {grant_id} cannot roam in state {:?}",
                entry.state
            )));
        }
        entry.active_overlay_ipv6 = new_ipv6;
        Ok(())
    }

    pub fn grant(&self, grant_id: u64) -> Option<&CornetGrantEntry> {
        self.grants.get(&grant_id)
    }

    /// Gate for reliable-session frames: the same epoch fence, `Leased` check and MAC as
    /// [`Self::verify_and_fence_wire`], without the 8-packet cage (the session's own
    /// sequence window suppresses duplicates). Mutates nothing but the fence counter.
    pub fn verify_and_fence_reliable(
        &mut self,
        header: &DeicticHeader,
        ticket: &CornetTicket,
        cells: &[RotaryCell],
    ) -> Result<()> {
        let Some(entry) = self.grants.get(&ticket.grant_id) else {
            return Err(PacketError::LeaseNotActive(format!(
                "unknown grant_id {}",
                ticket.grant_id
            )));
        };
        if ticket.lease_epoch16 != entry.active_epoch16 {
            self.fenced_stale_packets += 1;
            return Err(PacketError::StaleEpochFenced {
                grant_id: ticket.grant_id,
                packet_epoch: ticket.lease_epoch16,
                active_epoch: entry.active_epoch16,
            });
        }
        if entry.state != CornetState::Leased || ticket.state != CornetState::Leased {
            return Err(PacketError::LeaseNotActive(format!(
                "grant {} is {:?}, not Leased",
                ticket.grant_id, entry.state
            )));
        }
        ticket.verify_mac(&entry.lease_secret, header, cells)
    }

    /// Wire-ingest gate: verifies 4-state `Leased` authority, `16`-epoch Fermat fencing,
    /// cryptographic Fermat/MAC tags, `cornet_deficit == 0` on `Committed`, and `<= 8`-packet
    /// replay/splice cage deduplication BEFORE touching any `RoCAOS` slab.
    pub fn verify_and_fence_wire(
        &mut self,
        header: &DeicticHeader,
        ticket: &CornetTicket,
        cells: &[RotaryCell],
    ) -> Result<()> {
        let Some(entry) = self.grants.get_mut(&ticket.grant_id) else {
            return Err(PacketError::LeaseNotActive(format!(
                "unknown grant_id {}",
                ticket.grant_id
            )));
        };

        // 1. Stale-epoch fencing (16-epoch ring & exact active epoch check) BEFORE state check
        // so expired/re-leased zombie packets are counted and fenced deterministically.
        if ticket.lease_epoch16 != entry.active_epoch16
            || (ticket.lease_epoch16 % LEASE_EPOCH_RING) != (entry.active_epoch16 % LEASE_EPOCH_RING)
        {
            self.fenced_stale_packets += 1;
            return Err(PacketError::StaleEpochFenced {
                grant_id: ticket.grant_id,
                packet_epoch: ticket.lease_epoch16,
                active_epoch: entry.active_epoch16,
            });
        }

        // 2. 4-state exclusivity check: only an active `Leased` grant accepts wire frames.
        if entry.state != CornetState::Leased {
            return Err(PacketError::LeaseNotActive(format!(
                "grant {} is {:?}, not Leased",
                ticket.grant_id, entry.state
            )));
        }
        if ticket.state != CornetState::Leased && ticket.state != CornetState::Committed {
            return Err(PacketError::LeaseNotActive(format!(
                "invalid wire transition to {:?}",
                ticket.state
            )));
        }

        // 3. Pointed-cone Dijkstra-Scholten deficit gate: `Committed` requires `deficit == 0`.
        if ticket.state == CornetState::Committed && ticket.cornet_deficit8 != 0 {
            return Err(PacketError::CornetDeficitNonZero(ticket.cornet_deficit8));
        }

        // 4. Verify 8-lane Fermat-65537 ratchet + 80-bit tag over canonical cell `c` sums.
        ticket.verify_mac(&entry.lease_secret, header, cells)?;

        // 5. Enforce `<= 8`-packet replay & splice cage (`window_gen` + `cage_slot in 0..8`).
        if ticket.cage_slot >= SPLICE_CAGE_WINDOW {
            return Err(PacketError::SpliceWindowOutOfRange(format!(
                "slot {} >= 8",
                ticket.cage_slot
            )));
        }
        if entry.window_gen == 2047 && ticket.window_gen == 0 {
            entry.window_gen = 0;
            entry.seen_bitmap8 = 0;
        } else if ticket.window_gen < entry.window_gen {
            self.dropped_replays += 1;
            return Err(PacketError::ReplayCageDuplicate {
                window_gen: ticket.window_gen,
                cage_slot: ticket.cage_slot,
            });
        } else if ticket.window_gen > entry.window_gen + 1 {
            return Err(PacketError::SpliceWindowOutOfRange(format!(
                "window_gen {} jumped past active {} + 1",
                ticket.window_gen, entry.window_gen
            )));
        } else if ticket.window_gen == entry.window_gen + 1 {
            entry.window_gen = ticket.window_gen;
            entry.seen_bitmap8 = 0;
        }
        let bit = 1u8 << ticket.cage_slot;
        if (entry.seen_bitmap8 & bit) != 0 {
            self.dropped_replays += 1;
            return Err(PacketError::ReplayCageDuplicate {
                window_gen: ticket.window_gen,
                cage_slot: ticket.cage_slot,
            });
        }
        entry.seen_bitmap8 |= bit;
        entry.active_deficit8 = ticket.cornet_deficit8;
        if ticket.state == CornetState::Committed {
            entry.state = CornetState::Committed;
        }
        Ok(())
    }
}
