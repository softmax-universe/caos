//! Phase 5 `1,280 B` Deictic IPv6 + `RoCAOS` + `Fermat-65537` `Cornet` Packet Plane Codec & Node.
//!
//! Every datagram on the wire has exact length **`64 + 64 * K` bytes (`1 <= K <= 19`,
//! `128..=1,280 B` IPv6 minimum MTU, zero IPv6 fragmentation, zero dummy padding cells)**:
//! - **`Bytes 0..24` (`24 B` Rank-5 Deictic / Spindle Header):** `(5, 3, 2)` horospheric
//!   `fd00::/8` endpoint & tree coordinates, closed-form `camoptmag` `scale_q8` aperture zoom,
//!   `¡F -> !F` private-to-public collar firewall bit, and `48`-bit `cinv` linear capability token.
//! - **`Bytes 24..64` (`40 B` `Fermat-65537` `Cornet` Synchronize Ticket):** `16`-epoch stale-worker
//!   lease fencing + `<= 8`-packet replay/splice cage + 4-state `Open -> Leased -> Committed | Expired`
//!   ledger transitions + 8-lane `F_65537` algebraic epoch ratchet binding the 32 canonical sums
//!   `c_j = (u_j + v_j) mod 83` of every rotary cell while leaving address phases `theta_j` freely
//!   rotatable in `O(1)` (`~272 ns`).
//! - **`Bytes 64..(64 + 64*K)` (`1..=19` `64 B` `P = 83` Rotary Cells):** inline `<= 32 B` commits,
//!   `<= 864 B` multi-cell commits, 3-cell (`192 B`) `uvDeltaPut` `gitformat-pack(5)` `COPY`/`INSERT`
//!   delta frames, `SYN -> SYN-ACK -> ACK` torsor handshake frames, or 1-RTT `RIB1` Rateless IBLT
//!   workspace reconciliation sketches.

mod cornet;
mod deictic;
mod faulty_link;
mod plane;
mod reliable;
mod rotary;

pub use cornet::{
    f65537_add, f65537_mul, f65537_pow, f65537_sub, CornetGrantEntry, CornetLeaseLedger,
    CornetState, CornetTicket, CORNET_TICKET_BYTES, FERMAT_65537, LEASE_EPOCH_RING,
    SPLICE_CAGE_WINDOW,
};
pub use deictic::{
    solve_camoptmag_scale_q8, verify_t2_kraft_homing, CinvVaultSlot, CinvVaultState,
    CinvVaultTable, DeicticHeader, HoroCoordFd00, PacketKind, DEICTIC_HEADER_BYTES, DEICTIC_MAGIC,
    MASK48, T2_FULL_MASK, T2_ROOT_SENTINEL,
};
pub use faulty_link::{FaultConfig, FaultStats, FaultyEnd, FaultyLinkSimulator};
pub use reliable::{
    DatagramLink, ReliableRunnerTransport, ReliableServerEndpoint, ReliableStats, ServerStats,
    UdpReplyLink, Handled, RELIABLE_MAX_INNER_PAYLOAD, RELIABLE_WINDOW,
};
pub use plane::{
    IngestOutcome, PacketError, PacketPlaneRunner, PacketPlaneServer, Phase5Datagram, Result,
    TorsorAck, TorsorSyn, TorsorSynAck, IPV6_MIN_MTU_BYTES, MAX_CELLS_PER_PACKET,
    WIRE_HEADER_BYTES,
};
pub use rotary::{
    canonical_c32, curry_cell_arg_path, encode_commit_cells, encode_delta_put_cells,
    phase_theta32, rehome_cell_ipv6, rehome_packet_cells_ipv6, unpack_commit_cells, RotaryCell,
    UnpackedRotaryCommit, Verb, ALPHA83, CELL_BYTES, INV2_MOD83, P83,
};
