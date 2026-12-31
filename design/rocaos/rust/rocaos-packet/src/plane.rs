//! End-to-End `64 + 64 * K` (`<= 1,280 B`) Phase 5 Packet Plane, `SYN -> SYN-ACK -> ACK`
//! Roaming Torsor Handshake, 1-RTT `RIB1` Rateless IBLT Session Sync, `uvDeltaPut` Slab Ingest,
//! and Canonical Git `.pack` v2 Boundary Export.

use std::fmt;

use rocaos::{
    create_git_delta, ObjectKind, ObjectStore, ReconcileOutcome, RocaosError, Sha1Oid, Sha256Oid,
    Store,
};

use crate::{
    encode_commit_cells, encode_delta_put_cells, rehome_packet_cells_ipv6, unpack_commit_cells,
    CinvVaultTable, CornetLeaseLedger, CornetState, CornetTicket, DeicticHeader, HoroCoordFd00,
    PacketKind, RotaryCell, UnpackedRotaryCommit, Verb, CELL_BYTES, CORNET_TICKET_BYTES, DEICTIC_HEADER_BYTES,
};

pub const WIRE_HEADER_BYTES: usize = DEICTIC_HEADER_BYTES + CORNET_TICKET_BYTES; // 64 B
pub const IPV6_MIN_MTU_BYTES: usize = 1280;
pub const MAX_CELLS_PER_PACKET: usize = (IPV6_MIN_MTU_BYTES - WIRE_HEADER_BYTES) / CELL_BYTES; // 19 cells

pub type Result<T> = std::result::Result<T, PacketError>;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum PacketError {
    MalformedHeader(String),
    CollarFirewall(String),
    CinvOccluded(String),
    KraftHomingViolation(String),
    StaleEpochFenced {
        grant_id: u64,
        packet_epoch: u16,
        active_epoch: u16,
    },
    LeaseNotActive(String),
    CornetDeficitNonZero(u8),
    ReplayCageDuplicate {
        window_gen: u16,
        cage_slot: u8,
    },
    SpliceWindowOutOfRange(String),
    TicketAuthFailed,
    CellCorruption(String),
    Store(String),
}

impl fmt::Display for PacketError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::MalformedHeader(m) => write!(f, "malformed packet header: {m}"),
            Self::CollarFirewall(m) => write!(f, "collar firewall violation: {m}"),
            Self::CinvOccluded(m) => write!(f, "cinv vault occluded: {m}"),
            Self::KraftHomingViolation(m) => write!(f, "T_2 Kraft homing violation: {m}"),
            Self::StaleEpochFenced {
                grant_id,
                packet_epoch,
                active_epoch,
            } => write!(
                f,
                "stale-epoch packet fenced on grant {grant_id}: packet epoch {packet_epoch} != active {active_epoch}"
            ),
            Self::LeaseNotActive(m) => write!(f, "cornet lease not active: {m}"),
            Self::CornetDeficitNonZero(d) => {
                write!(f, "cannot transition to Committed with nonzero deficit {d}")
            }
            Self::ReplayCageDuplicate {
                window_gen,
                cage_slot,
            } => write!(
                f,
                "duplicate packet dropped in 8-packet replay cage (window {window_gen}, slot {cage_slot})"
            ),
            Self::SpliceWindowOutOfRange(m) => write!(f, "splice cage out of range: {m}"),
            Self::TicketAuthFailed => write!(f, "Fermat-65537 Cornet ticket MAC mismatch"),
            Self::CellCorruption(m) => write!(f, "rotary cell corruption: {m}"),
            Self::Store(m) => write!(f, "RoCAOS store error: {m}"),
        }
    }
}

impl std::error::Error for PacketError {}

impl From<RocaosError> for PacketError {
    fn from(e: RocaosError) -> Self {
        Self::Store(e.to_string())
    }
}

/// Complete `64 + 64 * K` (`1 <= K <= 19`, `128..=1,280 B`) Phase 5 unfragmented IPv6 datagram.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Phase5Datagram {
    pub header: DeicticHeader,
    pub ticket: CornetTicket,
    pub cells: Vec<RotaryCell>,
}

impl Phase5Datagram {
    pub fn wire_len(&self) -> usize {
        WIRE_HEADER_BYTES + self.cells.len() * CELL_BYTES
    }

    pub fn encode(&self) -> Result<Vec<u8>> {
        if self.cells.is_empty()
            || self.cells.len() > MAX_CELLS_PER_PACKET
            || self.cells.len() != (self.header.cell_count_k as usize)
        {
            return Err(PacketError::MalformedHeader(format!(
                "cell count {} mismatches header K={} or 1..={MAX_CELLS_PER_PACKET}",
                self.cells.len(),
                self.header.cell_count_k
            )));
        }
        let total = self.wire_len();
        debug_assert!(total <= IPV6_MIN_MTU_BYTES && total.is_multiple_of(64));
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(&self.header.encode()?);
        out.extend_from_slice(&self.ticket.encode());
        for cell in &self.cells {
            out.extend_from_slice(cell);
        }
        Ok(out)
    }

    pub fn decode(raw: &[u8]) -> Result<Self> {
        if raw.len() < WIRE_HEADER_BYTES + CELL_BYTES
            || raw.len() > IPV6_MIN_MTU_BYTES
            || !raw.len().is_multiple_of(CELL_BYTES)
        {
            return Err(PacketError::MalformedHeader(format!(
                "datagram len {} violates 64 + 64*K (1 <= K <= 19, <= 1280 B)",
                raw.len()
            )));
        }
        let h_arr: [u8; DEICTIC_HEADER_BYTES] = raw[0..24].try_into().unwrap();
        let t_arr: [u8; CORNET_TICKET_BYTES] = raw[24..64].try_into().unwrap();
        let header = DeicticHeader::decode(&h_arr)?;
        let ticket = CornetTicket::decode(&t_arr)?;
        let k = (raw.len() - WIRE_HEADER_BYTES) / CELL_BYTES;
        if k != (header.cell_count_k as usize) {
            return Err(PacketError::MalformedHeader(format!(
                "trailing cells {k} != header.cell_count_k {}",
                header.cell_count_k
            )));
        }
        let mut cells = Vec::with_capacity(k);
        for idx in 0..k {
            let start = WIRE_HEADER_BYTES + idx * CELL_BYTES;
            let mut cell = [0u8; CELL_BYTES];
            cell.copy_from_slice(&raw[start..start + CELL_BYTES]);
            cells.push(cell);
        }
        Ok(Self {
            header,
            ticket,
            cells,
        })
    }

    /// Confocal `Cont` / roaming relay transform: counter-rotates every Mode-0 Head cell's
    /// `fd00::/8` endpoint to `new_horo` in `O(1)` (`~272 ns`) and updates the outer Deictic
    /// `horo` coordinate WITHOUT invalidating the `Fermat-65537` `Cornet` ticket MAC or touching
    /// payload bytes!
    pub fn rehome_roaming_endpoint(&mut self, new_horo: HoroCoordFd00) -> Result<usize> {
        let new_ip = new_horo.to_overlay_ipv6(self.header.vault_id16, self.header.scale_q8);
        let n = rehome_packet_cells_ipv6(&mut self.cells, &new_ip, 0)?;
        self.header.horo = new_horo;
        Ok(n)
    }
}

/// `SYN` payload carried inside a single rotary commit (`<= 864 B`) when a runner/laptop connects
/// or roams to a new `fd00::/8` endpoint.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorsorSyn {
    pub workspace_id: String,
    pub client_step_id: [u8; 32],
    pub client_ipv6: [u8; 16],
}

impl TorsorSyn {
    pub fn encode_bytes(&self) -> Result<Vec<u8>> {
        let w = self.workspace_id.as_bytes();
        if w.is_empty() || w.len() > 255 {
            return Err(PacketError::MalformedHeader("workspace_id len out of 1..=255".into()));
        }
        let mut out = Vec::with_capacity(1 + 32 + 16 + w.len());
        out.push(w.len() as u8);
        out.extend_from_slice(&self.client_step_id);
        out.extend_from_slice(&self.client_ipv6);
        out.extend_from_slice(w);
        Ok(out)
    }

    pub fn decode_bytes(raw: &[u8]) -> Result<Self> {
        if raw.len() < 50 {
            return Err(PacketError::MalformedHeader("TorsorSyn too short".into()));
        }
        let wlen = raw[0] as usize;
        if raw.len() != 49 + wlen {
            return Err(PacketError::MalformedHeader("TorsorSyn len mismatch".into()));
        }
        let mut client_step_id = [0u8; 32];
        client_step_id.copy_from_slice(&raw[1..33]);
        let mut client_ipv6 = [0u8; 16];
        client_ipv6.copy_from_slice(&raw[33..49]);
        let workspace_id = std::str::from_utf8(&raw[49..])
            .map_err(|_| PacketError::MalformedHeader("non-UTF8 workspace_id".into()))?
            .to_string();
        Ok(Self {
            workspace_id,
            client_step_id,
            client_ipv6,
        })
    }
}

/// `SYN-ACK` payload returned by `caosd` synthesizing the torsor endpoint delta (`new_ip xor prev_ip`)
/// and indicating whether the workspace `LtHash1024` step commitments already match or need a 1-RTT
/// `RIB1` Rateless IBLT sketch.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorsorSynAck {
    pub active_epoch16: u16,
    pub in_sync: bool,
    pub suggested_iblt_buckets: u16,
    pub torsor_ip_delta: [u8; 16],
    pub server_step_id: [u8; 32],
}

impl TorsorSynAck {
    pub fn encode_bytes(&self) -> [u8; 53] {
        let mut out = [0u8; 53];
        out[0..2].copy_from_slice(&self.active_epoch16.to_be_bytes());
        out[2] = self.in_sync.into();
        out[3..5].copy_from_slice(&self.suggested_iblt_buckets.to_be_bytes());
        out[5..21].copy_from_slice(&self.torsor_ip_delta);
        out[21..53].copy_from_slice(&self.server_step_id);
        out
    }

    pub fn decode_bytes(raw: &[u8]) -> Result<Self> {
        if raw.len() != 53 {
            return Err(PacketError::MalformedHeader(format!(
                "TorsorSynAck len {} != 53",
                raw.len()
            )));
        }
        let active_epoch16 = u16::from_be_bytes([raw[0], raw[1]]);
        let in_sync = raw[2] != 0;
        let suggested_iblt_buckets = u16::from_be_bytes([raw[3], raw[4]]);
        let mut torsor_ip_delta = [0u8; 16];
        torsor_ip_delta.copy_from_slice(&raw[5..21]);
        let mut server_step_id = [0u8; 32];
        server_step_id.copy_from_slice(&raw[21..53]);
        Ok(Self {
            active_epoch16,
            in_sync,
            suggested_iblt_buckets,
            torsor_ip_delta,
            server_step_id,
        })
    }
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TorsorAck {
    pub locked_ipv6: [u8; 16],
    pub active_epoch16: u16,
}

impl TorsorAck {
    pub fn encode_bytes(&self) -> [u8; 18] {
        let mut out = [0u8; 18];
        out[0..16].copy_from_slice(&self.locked_ipv6);
        out[16..18].copy_from_slice(&self.active_epoch16.to_be_bytes());
        out
    }

    pub fn decode_bytes(raw: &[u8]) -> Result<Self> {
        if raw.len() != 18 {
            return Err(PacketError::MalformedHeader("TorsorAck len != 18".into()));
        }
        let mut locked_ipv6 = [0u8; 16];
        locked_ipv6.copy_from_slice(&raw[0..16]);
        let active_epoch16 = u16::from_be_bytes([raw[16], raw[17]]);
        Ok(Self {
            locked_ipv6,
            active_epoch16,
        })
    }
}

/// Wire framing for a workspace mutation inside `PacketKind::DataCells`:
/// - `Verb::Put`: `[mode_code (1 B), path_len (1 B), path_bytes, raw_blob_bytes]`
/// - `Verb::DeltaPut`: `[32 B wide base_oid, mode_code (1 B), path_len (1 B), path_bytes, git_delta_bytes]`
///   Wait: `rocaos_cell_encode_commit` for `uvDeltaPut` expects the first 32 bytes of `payload` to be
///   the 32-byte base OID followed by `>= 2` bytes! Placing `(mode_code, path_len, path)` right after
///   the 32-byte base OID followed by `git_delta_bytes` satisfies `rocaos_cell_encode_commit`'s 32-byte
///   base prefix rule while carrying the exact workspace path & file mode in one `3`-cell (`192 B`) commit!
/// - `Verb::Delete`: `[path_len (1 B), path_bytes]`
fn encode_mode_code(mode: &str) -> Result<u8> {
    match mode {
        "100644" => Ok(0),
        "100755" => Ok(1),
        "120000" => Ok(2),
        "160000" => Ok(3),
        other => Err(PacketError::MalformedHeader(format!("unsupported Git mode {other}"))),
    }
}

fn decode_mode_code(code: u8) -> Result<&'static str> {
    match code {
        0 => Ok("100644"),
        1 => Ok("100755"),
        2 => Ok("120000"),
        3 => Ok("160000"),
        other => Err(PacketError::MalformedHeader(format!("invalid mode_code {other}"))),
    }
}

fn widen_sha1_to_32(oid20: &[u8; 20]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0..20].copy_from_slice(oid20);
    out
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum IngestOutcome {
    PutApplied {
        workspace_id: String,
        path: String,
        blob_oid_hex: String,
        step_id: Sha256Oid,
    },
    DeltaApplied {
        workspace_id: String,
        path: String,
        blob_oid_hex: String,
        step_id: Sha256Oid,
    },
    DeleteApplied {
        workspace_id: String,
        path: String,
        step_id: Sha256Oid,
    },
    SynAnswered(Phase5Datagram),
    AckLocked {
        grant_id: u64,
        locked_ipv6: [u8; 16],
    },
    Rib1ChunkBuffered {
        chunk_idx: u16,
        total_chunks: u16,
    },
    Rib1Reconciled {
        workspace_id: String,
        outcome: ReconcileOutcome,
        step_id: Sha256Oid,
    },
    CinvVaultUnboxed(Vec<u8>),
    ChunkBuffered {
        chunk_idx: u32,
        total_chunks: u32,
    },
    RawObjectStored {
        oid_hex: String,
    },
    WorkspaceCheckpointed {
        workspace_id: String,
        root_tree_hex: String,
    },
    TreeMounted {
        tree_oid_hex: String,
    },
}

/// Server-side (`caosd`) Phase 5 Packet Plane endpoint backed by `rocaos::Store`,
/// `CornetLeaseLedger`, and `CinvVaultTable`.
pub struct PacketPlaneServer {
    pub store: Store,
    pub cornet: CornetLeaseLedger,
    pub vaults: CinvVaultTable,
    pub server_horo: HoroCoordFd00,
    rib1_reassembly: std::collections::HashMap<(u64, u16), Vec<Option<Vec<u8>>>>,
    curry_reassembly: std::collections::HashMap<(u64, u16), (u8, Vec<Option<Vec<u8>>>)>,
    grant_workspaces: std::collections::HashMap<u64, (String, bool)>,
    pub slab_mutations_applied: u64,
}

impl PacketPlaneServer {
    pub fn new(store: Store, server_horo: HoroCoordFd00, vault_seed: u64) -> Self {
        Self {
            store,
            cornet: CornetLeaseLedger::new(),
            vaults: CinvVaultTable::new(vault_seed),
            server_horo,
            rib1_reassembly: std::collections::HashMap::new(),
            curry_reassembly: std::collections::HashMap::new(),
            grant_workspaces: std::collections::HashMap::new(),
            slab_mutations_applied: 0,
        }
    }

    /// Binds a `Cornet` grant lease to a workspace (`sha1 == true` for `caosd` 40-hex SHA-1)
    /// and returns the active `lease_epoch16`.
    pub fn lease_workspace(
        &mut self,
        grant_id: u64,
        workspace_id: &str,
        sha1: bool,
        lease_secret: [u8; 32],
        initial_client_ipv6: [u8; 16],
    ) -> Result<u16> {
        if sha1 {
            self.store.create_workspace::<Sha1Oid>(workspace_id)?;
        } else {
            self.store.create_workspace::<Sha256Oid>(workspace_id)?;
        }
        let epoch = self
            .cornet
            .issue_lease(grant_id, lease_secret, initial_client_ipv6)?;
        // A new epoch never completes a transfer that an older one started.
        self.purge_reassembly(grant_id);
        self.grant_workspaces
            .insert(grant_id, (workspace_id.to_string(), sha1));
        Ok(epoch)
    }

    /// Processes one raw `<= 1,280 B` datagram (`64 + 64 * K` bytes).
    /// Enforces Deictic collar firewall, `cinv` 48-bit capability occlusion, and `Fermat-65537`
    /// `Cornet` 16-epoch fencing + 8-packet replay cage BEFORE touching `self.store`!
    pub fn ingest_wire_datagram(&mut self, wire: &[u8]) -> Result<IngestOutcome> {
        let dgram = Phase5Datagram::decode(wire)?;

        // Gate 1: `¡F -> !F` private-to-public collar firewall (`0` slab writes on failure)
        dgram.header.enforce_collar_firewall()?;

        // Reliable-session frames are only accepted by `ReliableServerEndpoint`.
        if matches!(
            dgram.header.kind,
            PacketKind::ReliableData | PacketKind::ReliableSack
        ) {
            return Err(PacketError::MalformedHeader(
                "reliable frame on the unsequenced ingest path".into(),
            ));
        }

        // Gate 2: `48`-bit `cinv` occluded vault capability token check (`0` leaks / `0` slab writes)
        self.vaults.authorize_wire_header(&dgram.header)?;

        // Gate 3: `Fermat-65537` `Cornet` 16-epoch stale-worker fencing & 8-packet replay/splice cage
        self.cornet
            .verify_and_fence_wire(&dgram.header, &dgram.ticket, &dgram.cells)?;

        if dgram.header.kind == PacketKind::CinvVaultOp {
            let unboxed = self.vaults.unbox_authorized(&dgram.header)?;
            return Ok(IngestOutcome::CinvVaultUnboxed(unboxed));
        }

        let commit = unpack_commit_cells(&dgram.cells)?;
        self.apply_commit(&dgram, commit)
    }

    /// Drops every partial multi-packet transfer of `grant_id`.
    pub(crate) fn purge_reassembly(&mut self, grant_id: u64) {
        self.rib1_reassembly.retain(|k, _| k.0 != grant_id);
        self.curry_reassembly.retain(|k, _| k.0 != grant_id);
    }

    /// Number of partial multi-packet transfers buffered for `grant_id`.
    pub fn pending_transfers(&self, grant_id: u64) -> usize {
        self.rib1_reassembly.keys().filter(|k| k.0 == grant_id).count()
            + self.curry_reassembly.keys().filter(|k| k.0 == grant_id).count()
    }

    /// Applies an already authenticated and fenced commit.
    pub(crate) fn apply_commit(
        &mut self,
        dgram: &Phase5Datagram,
        commit: UnpackedRotaryCommit,
    ) -> Result<IngestOutcome> {
        let (workspace_id, sha1) = self
            .grant_workspaces
            .get(&dgram.ticket.grant_id)
            .cloned()
            .ok_or_else(|| {
                PacketError::LeaseNotActive("grant has no bound workspace".into())
            })?;

        match dgram.header.kind {
            PacketKind::Syn => {
                let syn = TorsorSyn::decode_bytes(&commit.payload)?;
                let prev_ip = self
                    .cornet
                    .grant(dgram.ticket.grant_id)
                    .map(|g| g.active_overlay_ipv6)
                    .unwrap_or([0; 16]);
                let mut delta_ip = [0u8; 16];
                for i in 0..16 {
                    delta_ip[i] = syn.client_ipv6[i] ^ prev_ip[i];
                }
                let server_step = self.store.workspace_step_id(&syn.workspace_id)?;
                let in_sync = server_step.0 == syn.client_step_id;
                let syn_ack = TorsorSynAck {
                    active_epoch16: dgram.ticket.lease_epoch16,
                    in_sync,
                    suggested_iblt_buckets: if in_sync { 0 } else { 16 },
                    torsor_ip_delta: delta_ip,
                    server_step_id: server_step.0,
                };
                let srv_ip = self
                    .server_horo
                    .to_overlay_ipv6(0, dgram.header.scale_q8);
                let reply_cells = encode_commit_cells(
                    Verb::Grant,
                    0,
                    &syn_ack.encode_bytes(),
                    &srv_ip,
                    &[0; 5],
                    0,
                    false,
                )?;
                let reply_hdr = DeicticHeader {
                    kind: PacketKind::SynAck,
                    collar_public: false,
                    promoted_ok: true,
                    cinv_occluded: false,
                    sha1_mode: sha1,
                    scale_q8: dgram.header.scale_q8,
                    cell_count_k: reply_cells.len() as u8,
                    horo: self.server_horo,
                    vault_id16: 0,
                    cinv_token48: 0,
                };
                let secret = self
                    .cornet
                    .grant(dgram.ticket.grant_id)
                    .unwrap()
                    .lease_secret;
                let reply_tkt = CornetTicket::seal(
                    &secret,
                    &reply_hdr,
                    dgram.ticket.grant_id,
                    dgram.ticket.lease_epoch16,
                    CornetState::Leased,
                    0,
                    dgram.ticket.window_gen,
                    0,
                    0,
                    &reply_cells,
                )?;
                Ok(IngestOutcome::SynAnswered(Phase5Datagram {
                    header: reply_hdr,
                    ticket: reply_tkt,
                    cells: reply_cells,
                }))
            }
            PacketKind::Ack => {
                let ack = TorsorAck::decode_bytes(&commit.payload)?;
                self.cornet
                    .update_roaming_endpoint(dgram.ticket.grant_id, ack.locked_ipv6)?;
                Ok(IngestOutcome::AckLocked {
                    grant_id: dgram.ticket.grant_id,
                    locked_ipv6: ack.locked_ipv6,
                })
            }
            PacketKind::Rib1Sketch => {
                // Chunk framing: `[transfer_id: u16, chunk_idx: u16, total_chunks: u16, chunk_bytes...]`
                if commit.payload.len() < 7 {
                    return Err(PacketError::MalformedHeader("RIB1 chunk too short".into()));
                }
                let xfer_id = u16::from_be_bytes([commit.payload[0], commit.payload[1]]);
                let chunk_idx = u16::from_be_bytes([commit.payload[2], commit.payload[3]]);
                let total_chunks = u16::from_be_bytes([commit.payload[4], commit.payload[5]]);
                if total_chunks == 0 || total_chunks > 256 || chunk_idx >= total_chunks {
                    return Err(PacketError::MalformedHeader("invalid RIB1 chunk header".into()));
                }
                let slots = self
                    .rib1_reassembly
                    .entry((dgram.ticket.grant_id, xfer_id))
                    .or_insert_with(|| vec![None; total_chunks as usize]);
                if slots.len() != (total_chunks as usize) {
                    return Err(PacketError::MalformedHeader("RIB1 total_chunks mismatch".into()));
                }
                slots[chunk_idx as usize] = Some(commit.payload[6..].to_vec());
                if slots.iter().all(|s| s.is_some()) {
                    let full_sketch: Vec<u8> = self
                        .rib1_reassembly
                        .remove(&(dgram.ticket.grant_id, xfer_id))
                        .unwrap()
                        .into_iter()
                        .flatten()
                        .flatten()
                        .collect();
                    let outcome =
                        self.store
                            .workspace_iblt_reconcile(&workspace_id, &full_sketch, true)?;
                    self.slab_mutations_applied += 1;
                    let step_id = self.store.workspace_step_id(&workspace_id)?;
                    Ok(IngestOutcome::Rib1Reconciled {
                        workspace_id,
                        outcome,
                        step_id,
                    })
                } else {
                    Ok(IngestOutcome::Rib1ChunkBuffered {
                        chunk_idx,
                        total_chunks,
                    })
                }
            }
            PacketKind::DataCells => match commit.verb {
                Verb::Put => {
                    if commit.payload.len() < 3 {
                        return Err(PacketError::MalformedHeader("uvPut frame too short".into()));
                    }
                    let mode = decode_mode_code(commit.payload[0])?;
                    let path_len = commit.payload[1] as usize;
                    if path_len == 0 || commit.payload.len() < 2 + path_len {
                        return Err(PacketError::MalformedHeader("uvPut path len invalid".into()));
                    }
                    let path = std::str::from_utf8(&commit.payload[2..2 + path_len])
                        .map_err(|_| PacketError::MalformedHeader("non-UTF8 path".into()))?
                        .to_string();
                    let body = &commit.payload[2 + path_len..];
                    let blob_hex = if sha1 {
                        let oid: Sha1Oid = self.store.post(ObjectKind::Blob, body)?;
                        self.store
                            .workspace_put_leaf(&workspace_id, &path, mode, &oid)?;
                        oid.to_string()
                    } else {
                        let oid: Sha256Oid = self.store.post(ObjectKind::Blob, body)?;
                        self.store
                            .workspace_put_leaf(&workspace_id, &path, mode, &oid)?;
                        oid.to_string()
                    };
                    self.slab_mutations_applied += 1;
                    let step_id = self.store.workspace_step_id(&workspace_id)?;
                    Ok(IngestOutcome::PutApplied {
                        workspace_id,
                        path,
                        blob_oid_hex: blob_hex,
                        step_id,
                    })
                }
                Verb::DeltaPut => {
                    if commit.payload.len() < 36 {
                        return Err(PacketError::MalformedHeader(
                            "uvDeltaPut frame too short".into(),
                        ));
                    }
                    let base_wide = &commit.payload[0..32];
                    let mode = decode_mode_code(commit.payload[32])?;
                    let path_len = commit.payload[33] as usize;
                    if path_len == 0 || commit.payload.len() < 34 + path_len + 2 {
                        return Err(PacketError::MalformedHeader(
                            "uvDeltaPut path/delta len invalid".into(),
                        ));
                    }
                    let path = std::str::from_utf8(&commit.payload[34..34 + path_len])
                        .map_err(|_| PacketError::MalformedHeader("non-UTF8 path".into()))?
                        .to_string();
                    let delta = &commit.payload[34 + path_len..];
                    let blob_hex = if sha1 {
                        let mut b20 = [0u8; 20];
                        b20.copy_from_slice(&base_wide[0..20]);
                        let base_oid = Sha1Oid(b20);
                        let new_oid = self.store.apply_delta_put(&base_oid, delta)?;
                        self.store
                            .workspace_put_leaf(&workspace_id, &path, mode, &new_oid)?;
                        new_oid.to_string()
                    } else {
                        let mut b32 = [0u8; 32];
                        b32.copy_from_slice(base_wide);
                        let base_oid = Sha256Oid(b32);
                        let new_oid = self.store.apply_delta_put(&base_oid, delta)?;
                        self.store
                            .workspace_put_leaf(&workspace_id, &path, mode, &new_oid)?;
                        new_oid.to_string()
                    };
                    self.slab_mutations_applied += 1;
                    let step_id = self.store.workspace_step_id(&workspace_id)?;
                    Ok(IngestOutcome::DeltaApplied {
                        workspace_id,
                        path,
                        blob_oid_hex: blob_hex,
                        step_id,
                    })
                }
                Verb::Delete => {
                    if commit.payload.len() < 2 {
                        return Err(PacketError::MalformedHeader(
                            "uvDelete frame too short".into(),
                        ));
                    }
                    let path_len = commit.payload[0] as usize;
                    if path_len == 0 || commit.payload.len() != 1 + path_len {
                        return Err(PacketError::MalformedHeader(
                            "uvDelete path len mismatch".into(),
                        ));
                    }
                    let path = std::str::from_utf8(&commit.payload[1..])
                        .map_err(|_| PacketError::MalformedHeader("non-UTF8 path".into()))?
                        .to_string();
                    self.store.workspace_delete_leaf(&workspace_id, &path)?;
                    self.slab_mutations_applied += 1;
                    let step_id = self.store.workspace_step_id(&workspace_id)?;
                    Ok(IngestOutcome::DeleteApplied {
                        workspace_id,
                        path,
                        step_id,
                    })
                }
                Verb::Curry => {
                    // Chunked rotary continuation: `[xfer_id: u16, chunk_idx: u32, total_chunks: u32, inner_op: u8, chunk...]`
                    if commit.payload.len() < 11 {
                        return Err(PacketError::MalformedHeader("uvCurry chunk too short".into()));
                    }
                    let xfer_id = u16::from_be_bytes([commit.payload[0], commit.payload[1]]);
                    let chunk_idx = u32::from_be_bytes([
                        commit.payload[2],
                        commit.payload[3],
                        commit.payload[4],
                        commit.payload[5],
                    ]);
                    let total_chunks = u32::from_be_bytes([
                        commit.payload[6],
                        commit.payload[7],
                        commit.payload[8],
                        commit.payload[9],
                    ]);
                    let inner_op = commit.payload[10];
                    if total_chunks == 0
                        || total_chunks > 262_144
                        || chunk_idx >= total_chunks
                    {
                        return Err(PacketError::MalformedHeader("invalid uvCurry chunk header".into()));
                    }
                    let entry = self
                        .curry_reassembly
                        .entry((dgram.ticket.grant_id, xfer_id))
                        .or_insert_with(|| (inner_op, vec![None; total_chunks as usize]));
                    if entry.0 != inner_op || entry.1.len() != (total_chunks as usize) {
                        return Err(PacketError::MalformedHeader("uvCurry metadata mismatch".into()));
                    }
                    entry.1[chunk_idx as usize] = Some(commit.payload[11..].to_vec());
                    if entry.1.iter().all(|s| s.is_some()) {
                        let (op, chunks) = self
                            .curry_reassembly
                            .remove(&(dgram.ticket.grant_id, xfer_id))
                            .unwrap();
                        let full: Vec<u8> = chunks.into_iter().flatten().flatten().collect();
                        match op {
                            0 => {
                                // Full Put frame: `[mode_code, path_len, path, body...]`
                                if full.len() < 2 {
                                    return Err(PacketError::MalformedHeader("chunked Put too short".into()));
                                }
                                let mode = decode_mode_code(full[0])?;
                                let path_len = full[1] as usize;
                                if path_len == 0 || full.len() < 2 + path_len {
                                    return Err(PacketError::MalformedHeader("chunked Put path invalid".into()));
                                }
                                let path = std::str::from_utf8(&full[2..2 + path_len])
                                    .map_err(|_| PacketError::MalformedHeader("non-UTF8 path".into()))?
                                    .to_string();
                                let body = &full[2 + path_len..];
                                let blob_hex = if sha1 {
                                    let oid: Sha1Oid = self.store.post(ObjectKind::Blob, body)?;
                                    self.store.workspace_put_leaf(&workspace_id, &path, mode, &oid)?;
                                    oid.to_string()
                                } else {
                                    let oid: Sha256Oid = self.store.post(ObjectKind::Blob, body)?;
                                    self.store.workspace_put_leaf(&workspace_id, &path, mode, &oid)?;
                                    oid.to_string()
                                };
                                self.slab_mutations_applied += 1;
                                let step_id = self.store.workspace_step_id(&workspace_id)?;
                                Ok(IngestOutcome::PutApplied {
                                    workspace_id,
                                    path,
                                    blob_oid_hex: blob_hex,
                                    step_id,
                                })
                            }
                            1 => {
                                // Full DeltaPut frame: `[32-byte wide_base, mode_code, path_len, path, delta...]`
                                if full.len() < 36 {
                                    return Err(PacketError::MalformedHeader("chunked DeltaPut too short".into()));
                                }
                                let base_wide = &full[0..32];
                                let mode = decode_mode_code(full[32])?;
                                let path_len = full[33] as usize;
                                if path_len == 0 || full.len() < 34 + path_len + 2 {
                                    return Err(PacketError::MalformedHeader("chunked DeltaPut path invalid".into()));
                                }
                                let path = std::str::from_utf8(&full[34..34 + path_len])
                                    .map_err(|_| PacketError::MalformedHeader("non-UTF8 path".into()))?
                                    .to_string();
                                let delta = &full[34 + path_len..];
                                let blob_hex = if sha1 {
                                    let mut b20 = [0u8; 20];
                                    b20.copy_from_slice(&base_wide[0..20]);
                                    let base_oid = Sha1Oid(b20);
                                    let new_oid = self.store.apply_delta_put(&base_oid, delta)?;
                                    self.store.workspace_put_leaf(&workspace_id, &path, mode, &new_oid)?;
                                    new_oid.to_string()
                                } else {
                                    let mut b32 = [0u8; 32];
                                    b32.copy_from_slice(base_wide);
                                    let base_oid = Sha256Oid(b32);
                                    let new_oid = self.store.apply_delta_put(&base_oid, delta)?;
                                    self.store.workspace_put_leaf(&workspace_id, &path, mode, &new_oid)?;
                                    new_oid.to_string()
                                };
                                self.slab_mutations_applied += 1;
                                let step_id = self.store.workspace_step_id(&workspace_id)?;
                                Ok(IngestOutcome::DeltaApplied {
                                    workspace_id,
                                    path,
                                    blob_oid_hex: blob_hex,
                                    step_id,
                                })
                            }
                            2 => {
                                // Standalone raw Git object `<type> <size>\0<content>`
                                let oid_hex = if sha1 {
                                    self.store.post_raw::<Sha1Oid>(&full)?.to_string()
                                } else {
                                    self.store.post_raw::<Sha256Oid>(&full)?.to_string()
                                };
                                self.slab_mutations_applied += 1;
                                Ok(IngestOutcome::RawObjectStored { oid_hex })
                            }
                            other => Err(PacketError::MalformedHeader(format!(
                                "unknown uvCurry inner_op {other}"
                            ))),
                        }
                    } else {
                        Ok(IngestOutcome::ChunkBuffered {
                            chunk_idx,
                            total_chunks,
                        })
                    }
                }
                Verb::Seal => {
                    let root_tree_hex = if sha1 {
                        self.store
                            .workspace_checkpoint_tree::<Sha1Oid>(&workspace_id)?
                            .to_string()
                    } else {
                        self.store
                            .workspace_checkpoint_tree::<Sha256Oid>(&workspace_id)?
                            .to_string()
                    };
                    self.slab_mutations_applied += 1;
                    Ok(IngestOutcome::WorkspaceCheckpointed {
                        workspace_id,
                        root_tree_hex,
                    })
                }
                Verb::Mount => {
                    let tree_oid_hex = if sha1 {
                        let oid: Sha1Oid = self.store.post(ObjectKind::Tree, &commit.payload)?;
                        oid.to_string()
                    } else {
                        let oid: Sha256Oid = self.store.post(ObjectKind::Tree, &commit.payload)?;
                        oid.to_string()
                    };
                    self.slab_mutations_applied += 1;
                    Ok(IngestOutcome::TreeMounted { tree_oid_hex })
                }
                other => Err(PacketError::MalformedHeader(format!(
                    "unsupported DataCells verb {other:?}"
                ))),
            },
            PacketKind::SynAck
            | PacketKind::CinvVaultOp
            | PacketKind::ReliableData
            | PacketKind::ReliableSack => Err(PacketError::MalformedHeader(
                "unexpected server-inbound PacketKind".into(),
            )),
        }
    }

    /// Boundary Git commit & `.pack` v2 flush for a SHA-1 workspace (`caosd` native format):
    /// splices the workspace's `LtHash1024` leaves & mounts into canonical Git tree recipes,
    /// writes a Git `commit` object, and exports a `/usr/bin/git --object-format=sha1 index-pack --strict`
    /// Pack v2 stream!
    pub fn flush_workspace_commit_pack_sha1(
        &self,
        workspace_id: &str,
        parents: &[Sha1Oid],
        author_line: &str,
        message: &str,
    ) -> Result<(Sha1Oid, Sha1Oid, Vec<u8>)> {
        let root_tree: Sha1Oid = self.store.workspace_checkpoint_tree(workspace_id)?;
        let mut commit_body = format!("tree {root_tree}\n");
        for p in parents {
            commit_body.push_str(&format!("parent {p}\n"));
        }
        commit_body.push_str(&format!(
            "author {author_line}\ncommitter {author_line}\n\n{message}"
        ));
        let commit_oid: Sha1Oid = self
            .store
            .post(ObjectKind::Commit, commit_body.as_bytes())?;
        let pack = self.store.export_pack_v2(&[commit_oid])?;
        Ok((commit_oid, root_tree, pack))
    }

    /// SHA-256 counterpart of [`Self::flush_workspace_commit_pack_sha1`].
    pub fn flush_workspace_commit_pack_sha256(
        &self,
        workspace_id: &str,
        parents: &[Sha256Oid],
        author_line: &str,
        message: &str,
    ) -> Result<(Sha256Oid, Sha256Oid, Vec<u8>)> {
        let root_tree: Sha256Oid = self.store.workspace_checkpoint_tree(workspace_id)?;
        let mut commit_body = format!("tree {root_tree}\n");
        for p in parents {
            commit_body.push_str(&format!("parent {p}\n"));
        }
        commit_body.push_str(&format!(
            "author {author_line}\ncommitter {author_line}\n\n{message}"
        ));
        let commit_oid: Sha256Oid = self
            .store
            .post(ObjectKind::Commit, commit_body.as_bytes())?;
        let pack = self.store.export_pack_v2(&[commit_oid])?;
        Ok((commit_oid, root_tree, pack))
    }
}

/// Distributed Runner / Roaming Laptop (`runnerd` / `caos-cli`) Phase 5 Packet Plane emitter.
pub struct PacketPlaneRunner {
    pub grant_id: u64,
    pub lease_epoch16: u16,
    pub lease_secret: [u8; 32],
    pub workspace_id: String,
    pub sha1_mode: bool,
    pub horo: HoroCoordFd00,
    pub scale_q8: u8,
    window_gen: u16,
    cage_slot: u8,
    cage_bitmap8: u8,
    next_rib1_xfer: u16,
}

impl PacketPlaneRunner {
    pub fn new(
        grant_id: u64,
        lease_epoch16: u16,
        lease_secret: [u8; 32],
        workspace_id: impl Into<String>,
        sha1_mode: bool,
        horo: HoroCoordFd00,
        scale_q8: u8,
    ) -> Self {
        Self {
            grant_id,
            lease_epoch16,
            lease_secret,
            workspace_id: workspace_id.into(),
            sha1_mode,
            horo,
            scale_q8,
            window_gen: 0,
            cage_slot: 0,
            cage_bitmap8: 0,
            next_rib1_xfer: 1,
        }
    }

    fn next_cage_coords(&mut self) -> (u16, u8, u8) {
        if self.cage_slot >= 8 {
            self.window_gen = (self.window_gen + 1) & 0x07FF;
            self.cage_slot = 0;
            self.cage_bitmap8 = 0;
        }
        let slot = self.cage_slot;
        self.cage_bitmap8 |= 1u8 << slot;
        self.cage_slot += 1;
        (self.window_gen, slot, self.cage_bitmap8)
    }

    pub fn current_ipv6(&self) -> [u8; 16] {
        self.horo.to_overlay_ipv6(0, self.scale_q8)
    }

    fn wrap_cells(
        &mut self,
        kind: PacketKind,
        cells: Vec<RotaryCell>,
        state: CornetState,
        collar_public: bool,
        promoted_ok: bool,
        vault_id16: u16,
        cinv_token48: u64,
    ) -> Result<Phase5Datagram> {
        let (wgen, slot, bmap) = self.next_cage_coords();
        let header = DeicticHeader {
            kind,
            collar_public,
            promoted_ok,
            cinv_occluded: vault_id16 > 0,
            sha1_mode: self.sha1_mode,
            scale_q8: self.scale_q8,
            cell_count_k: cells.len() as u8,
            horo: self.horo,
            vault_id16,
            cinv_token48,
        };
        let ticket = CornetTicket::seal(
            &self.lease_secret,
            &header,
            self.grant_id,
            self.lease_epoch16,
            state,
            slot,
            wgen,
            bmap,
            0,
            &cells,
        )?;
        Ok(Phase5Datagram {
            header,
            ticket,
            cells,
        })
    }

    /// Emits a single-packet inline `uvPut` datagram (`<= 1,280 B`, `64 + 64*K` bytes).
    pub fn build_put_datagram(
        &mut self,
        path: &str,
        mode: &str,
        body: &[u8],
        arg_path: &[u8; 5],
        collar_public: bool,
        promoted_ok: bool,
    ) -> Result<Phase5Datagram> {
        let p = path.as_bytes();
        if p.is_empty() || p.len() > 255 {
            return Err(PacketError::MalformedHeader("invalid path len".into()));
        }
        let mut frame = Vec::with_capacity(2 + p.len() + body.len());
        frame.push(encode_mode_code(mode)?);
        frame.push(p.len() as u8);
        frame.extend_from_slice(p);
        frame.extend_from_slice(body);
        let ip = self.current_ipv6();
        let cells = encode_commit_cells(Verb::Put, 0, &frame, &ip, arg_path, 0, false)?;
        self.wrap_cells(
            PacketKind::DataCells,
            cells,
            CornetState::Leased,
            collar_public,
            promoted_ok,
            0,
            0,
        )
    }

    /// Computes a `gitformat-pack(5)` `COPY`/`INSERT` delta from `base_bytes -> target_bytes` and
    /// frames a single unfragmented `uvDeltaPut` datagram (`typically 3 rotary cells = 256 B total`
    /// even for edits inside `32..64 KiB` source files!).
    pub fn build_delta_put_sha1_datagram(
        &mut self,
        path: &str,
        mode: &str,
        base_oid: &Sha1Oid,
        base_bytes: &[u8],
        target_bytes: &[u8],
        arg_path: &[u8; 5],
    ) -> Result<Phase5Datagram> {
        let delta = create_git_delta(base_bytes, target_bytes)?;
        let p = path.as_bytes();
        if p.is_empty() || p.len() > 255 {
            return Err(PacketError::MalformedHeader("invalid path len".into()));
        }
        let mut meta_and_delta = Vec::with_capacity(2 + p.len() + delta.len());
        meta_and_delta.push(encode_mode_code(mode)?);
        meta_and_delta.push(p.len() as u8);
        meta_and_delta.extend_from_slice(p);
        meta_and_delta.extend_from_slice(&delta);
        let wide_base = widen_sha1_to_32(&base_oid.0);
        let ip = self.current_ipv6();
        let cells = encode_delta_put_cells(0, &wide_base, &meta_and_delta, &ip, arg_path, 0)?;
        self.wrap_cells(
            PacketKind::DataCells,
            cells,
            CornetState::Leased,
            false,
            true,
            0,
            0,
        )
    }

    /// Builds `SYN` when roaming/waking on `new_horo`.
    pub fn roam_and_build_syn(
        &mut self,
        new_horo: HoroCoordFd00,
        local_store: &Store,
    ) -> Result<Phase5Datagram> {
        self.horo = new_horo;
        let step_id = local_store.workspace_step_id(&self.workspace_id)?;
        let ip = self.current_ipv6();
        let syn = TorsorSyn {
            workspace_id: self.workspace_id.clone(),
            client_step_id: step_id.0,
            client_ipv6: ip,
        };
        let cells = encode_commit_cells(Verb::Grant, 0, &syn.encode_bytes()?, &ip, &[0; 5], 0, false)?;
        self.wrap_cells(
            PacketKind::Syn,
            cells,
            CornetState::Leased,
            false,
            true,
            0,
            0,
        )
    }

    /// Emits the `ACK` answering an already verified `SYN-ACK` (as a reliable session returns it).
    pub fn build_ack_datagram(&mut self, syn_ack: &TorsorSynAck) -> Result<Phase5Datagram> {
        let ip = self.current_ipv6();
        let ack = TorsorAck {
            locked_ipv6: ip,
            active_epoch16: syn_ack.active_epoch16,
        };
        let cells = encode_commit_cells(Verb::Grant, 0, &ack.encode_bytes(), &ip, &[0; 5], 0, false)?;
        self.wrap_cells(
            PacketKind::Ack,
            cells,
            CornetState::Leased,
            false,
            true,
            0,
            0,
        )
    }

    /// Verifies `SYN-ACK` and emits `ACK` locking the new roaming `fd00::/8` endpoint.
    pub fn handle_syn_ack_and_build_ack(
        &mut self,
        syn_ack_wire: &[u8],
    ) -> Result<(TorsorSynAck, Phase5Datagram)> {
        let dgram = Phase5Datagram::decode(syn_ack_wire)?;
        if dgram.header.kind != PacketKind::SynAck {
            return Err(PacketError::MalformedHeader("expected SynAck".into()));
        }
        dgram
            .ticket
            .verify_mac(&self.lease_secret, &dgram.header, &dgram.cells)?;
        let unpacked = unpack_commit_cells(&dgram.cells)?;
        let syn_ack = TorsorSynAck::decode_bytes(&unpacked.payload)?;
        let ack_dgram = self.build_ack_datagram(&syn_ack)?;
        Ok((syn_ack, ack_dgram))
    }

    /// Encodes a 1-RTT `"RIB1"` Rateless IBLT workspace sketch from `local_store` into `1..=N`
    /// unfragmented `<= 1,280 B` rotary datagrams (`<= 840 B` sketch payload per datagram).
    pub fn build_rib1_sketch_datagrams(
        &mut self,
        local_store: &Store,
        bucket_count: usize,
    ) -> Result<Vec<Phase5Datagram>> {
        let sketch = local_store.workspace_iblt_encode(&self.workspace_id, bucket_count)?;
        const MAX_CHUNK: usize = 840; // 6 B header + 840 B = 846 B <= 864 B single-packet cell limit!
        let chunks: Vec<&[u8]> = sketch.chunks(MAX_CHUNK).collect();
        let total = chunks.len() as u16;
        let xfer_id = self.next_rib1_xfer;
        self.next_rib1_xfer = self.next_rib1_xfer.wrapping_add(1);
        let ip = self.current_ipv6();
        let mut out = Vec::with_capacity(chunks.len());
        for (idx, ch) in chunks.iter().enumerate() {
            let mut body = Vec::with_capacity(6 + ch.len());
            body.extend_from_slice(&xfer_id.to_be_bytes());
            body.extend_from_slice(&(idx as u16).to_be_bytes());
            body.extend_from_slice(&total.to_be_bytes());
            body.extend_from_slice(ch);
            let cells = encode_commit_cells(Verb::Merge, 0, &body, &ip, &[0; 5], 0, false)?;
            out.push(self.wrap_cells(
                PacketKind::Rib1Sketch,
                cells,
                CornetState::Leased,
                false,
                true,
                0,
                0,
            )?);
        }
        Ok(out)
    }

    /// Builds a capability-authenticated `cinv` vault unbox datagram.
    pub fn build_cinv_unbox_datagram(
        &mut self,
        vault_id16: u16,
        cinv_token48: u64,
    ) -> Result<Phase5Datagram> {
        let ip = self.current_ipv6();
        let cells = encode_commit_cells(Verb::Get, 0, b"unbox", &ip, &[0; 5], 0, false)?;
        self.wrap_cells(
            PacketKind::CinvVaultOp,
            cells,
            CornetState::Leased,
            false,
            true,
            vault_id16,
            cinv_token48,
        )
    }

    pub fn cursor(&self) -> (u16, u8, u8, u16) {
        (
            self.window_gen,
            self.cage_slot,
            self.cage_bitmap8,
            self.next_rib1_xfer,
        )
    }

    pub fn set_cursor(&mut self, window_gen: u16, cage_slot: u8, cage_bitmap8: u8, next_xfer: u16) {
        self.window_gen = window_gen;
        self.cage_slot = cage_slot;
        self.cage_bitmap8 = cage_bitmap8;
        self.next_rib1_xfer = next_xfer;
    }

    pub fn build_delete_datagram(&mut self, path: &str, arg_path: &[u8; 5]) -> Result<Phase5Datagram> {
        let p = path.as_bytes();
        if p.is_empty() || p.len() > 255 {
            return Err(PacketError::MalformedHeader("invalid delete path len".into()));
        }
        let mut frame = Vec::with_capacity(1 + p.len());
        frame.push(p.len() as u8);
        frame.extend_from_slice(p);
        let ip = self.current_ipv6();
        let cells = encode_commit_cells(Verb::Delete, 0, &frame, &ip, arg_path, 0, false)?;
        self.wrap_cells(PacketKind::DataCells, cells, CornetState::Leased, false, true, 0, 0)
    }

    /// Streams an arbitrary-length frame (`inner_op = 0` Put, `1` DeltaPut, `2` Raw Git Object)
    /// across `1..=N` unfragmented `64 + 64*K <= 1,280 B` rotary datagrams.
    pub fn build_curry_chunk_datagrams(
        &mut self,
        inner_op: u8,
        full_payload: &[u8],
        arg_path: &[u8; 5],
    ) -> Result<Vec<Phase5Datagram>> {
        const MAX_CHUNK: usize = 800; // 11 B header + 800 B = 811 B <= 864 B rotary commit limit
        let chunks: Vec<&[u8]> = if full_payload.is_empty() {
            vec![&[][..]]
        } else {
            full_payload.chunks(MAX_CHUNK).collect()
        };
        let total = chunks.len() as u32;
        let xfer_id = self.next_rib1_xfer;
        self.next_rib1_xfer = self.next_rib1_xfer.wrapping_add(1);
        let ip = self.current_ipv6();
        let mut out = Vec::with_capacity(chunks.len());
        for (idx, ch) in chunks.iter().enumerate() {
            let mut body = Vec::with_capacity(11 + ch.len());
            body.extend_from_slice(&xfer_id.to_be_bytes());
            body.extend_from_slice(&(idx as u32).to_be_bytes());
            body.extend_from_slice(&total.to_be_bytes());
            body.push(inner_op);
            body.extend_from_slice(ch);
            let cells = encode_commit_cells(Verb::Curry, 0, &body, &ip, arg_path, 0, false)?;
            out.push(self.wrap_cells(
                PacketKind::DataCells,
                cells,
                CornetState::Leased,
                false,
                true,
                0,
                0,
            )?);
        }
        Ok(out)
    }

    pub fn build_put_or_chunked_datagrams(
        &mut self,
        path: &str,
        mode: &str,
        body: &[u8],
        arg_path: &[u8; 5],
    ) -> Result<Vec<Phase5Datagram>> {
        let p = path.as_bytes();
        if p.is_empty() || p.len() > 255 {
            return Err(PacketError::MalformedHeader("invalid path len".into()));
        }
        if 2 + p.len() + body.len() <= 800 {
            Ok(vec![self.build_put_datagram(path, mode, body, arg_path, false, true)?])
        } else {
            let mut frame = Vec::with_capacity(2 + p.len() + body.len());
            frame.push(encode_mode_code(mode)?);
            frame.push(p.len() as u8);
            frame.extend_from_slice(p);
            frame.extend_from_slice(body);
            self.build_curry_chunk_datagrams(0, &frame, arg_path)
        }
    }

    pub fn build_delta_put_or_chunked_sha1_datagrams(
        &mut self,
        path: &str,
        mode: &str,
        base_oid: &Sha1Oid,
        base_bytes: &[u8],
        target_bytes: &[u8],
        arg_path: &[u8; 5],
    ) -> Result<Vec<Phase5Datagram>> {
        let delta = create_git_delta(base_bytes, target_bytes)?;
        let p = path.as_bytes();
        if p.is_empty() || p.len() > 255 {
            return Err(PacketError::MalformedHeader("invalid path len".into()));
        }
        if 34 + p.len() + delta.len() <= 800 {
            let mut meta_and_delta = Vec::with_capacity(2 + p.len() + delta.len());
            meta_and_delta.push(encode_mode_code(mode)?);
            meta_and_delta.push(p.len() as u8);
            meta_and_delta.extend_from_slice(p);
            meta_and_delta.extend_from_slice(&delta);
            let wide_base = widen_sha1_to_32(&base_oid.0);
            let ip = self.current_ipv6();
            let cells = encode_delta_put_cells(0, &wide_base, &meta_and_delta, &ip, arg_path, 0)?;
            Ok(vec![self.wrap_cells(
                PacketKind::DataCells,
                cells,
                CornetState::Leased,
                false,
                true,
                0,
                0,
            )?])
        } else {
            let mut full = Vec::with_capacity(34 + p.len() + delta.len());
            full.extend_from_slice(&widen_sha1_to_32(&base_oid.0));
            full.push(encode_mode_code(mode)?);
            full.push(p.len() as u8);
            full.extend_from_slice(p);
            full.extend_from_slice(&delta);
            self.build_curry_chunk_datagrams(1, &full, arg_path)
        }
    }

    pub fn build_seal_checkpoint_datagram(&mut self) -> Result<Phase5Datagram> {
        let ip = self.current_ipv6();
        let cells = encode_commit_cells(Verb::Seal, 0, b"checkpoint", &ip, &[0; 5], 0, false)?;
        self.wrap_cells(
            PacketKind::DataCells,
            cells,
            CornetState::Leased,
            false,
            true,
            0,
            0,
        )
    }

    pub fn build_mount_tree_datagram(&mut self, tree_bytes: &[u8]) -> Result<Vec<Phase5Datagram>> {
        if !tree_bytes.is_empty() && tree_bytes.len() <= 800 {
            let ip = self.current_ipv6();
            let cells = encode_commit_cells(Verb::Mount, 0, tree_bytes, &ip, &[0; 5], 0, false)?;
            Ok(vec![self.wrap_cells(
                PacketKind::DataCells,
                cells,
                CornetState::Leased,
                false,
                true,
                0,
                0,
            )?])
        } else {
            let mut raw = format!("tree {}\0", tree_bytes.len()).into_bytes();
            raw.extend_from_slice(tree_bytes);
            self.build_curry_chunk_datagrams(2, &raw, &[0; 5])
        }
    }
}
