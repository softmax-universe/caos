//! Selective-ACK reliable sessions over lossy datagram links.
//!
//! Every frame is an ordinary `64 + 64 * K <= 1,280 B` [`Phase5Datagram`] sealed with a
//! [`CornetTicket`]. The sequence number travels inside the authenticated cell payload, so a
//! relay may still re-home the frame in `O(1)`. The server applies operations exactly once, in
//! sequence order, and only while the lease epoch that sent them is active.
//! Wire format: `docs/RELIABLE_ROTARY_TRANSPORT.md`.

use std::{
    collections::{BTreeMap, VecDeque},
    io,
    net::{SocketAddr, UdpSocket},
};

use crate::{
    encode_commit_cells, unpack_commit_cells, CornetState, CornetTicket, DeicticHeader,
    HoroCoordFd00, IngestOutcome, PacketError, PacketKind, PacketPlaneServer, Phase5Datagram,
    Result, TorsorSynAck, UnpackedRotaryCommit, Verb,
};

/// Frames in flight per session.
pub const RELIABLE_WINDOW: u32 = 64;
const VERSION: u8 = 1;
/// `version, seq (u32), inner kind, inner verb`.
const DATA_ENVELOPE: usize = 7;
/// `version, status, ack_seq (u32), sack_bitmap64, reply_seq (u32), reply_len`.
const SACK_FIXED: usize = 19;
const MAX_PAYLOAD: usize = 864;
pub const RELIABLE_MAX_INNER_PAYLOAD: usize = MAX_PAYLOAD - DATA_ENVELOPE;
const STATUS_OK: u8 = 0;
const STATUS_APPLY_FAILED: u8 = 1;
const MIN_RTO: u64 = 8;
const MAX_RTO: u64 = 2_000;
const INITIAL_RTO: u64 = 50;
const MAX_SENDS: u32 = 40;
const MAX_DRAIN: usize = 1024;

/// A non-blocking, unreliable datagram channel.
pub trait DatagramLink {
    fn send(&mut self, datagram: &[u8]) -> io::Result<()>;
    /// `Ok(None)` when nothing is waiting.
    fn recv(&mut self) -> io::Result<Option<Vec<u8>>>;
}

fn udp_would_block<T>(r: io::Result<T>) -> io::Result<Option<T>> {
    match r {
        Ok(v) => Ok(Some(v)),
        // A refused or reset error reports an earlier datagram: that is loss.
        Err(e)
            if matches!(
                e.kind(),
                io::ErrorKind::WouldBlock
                    | io::ErrorKind::TimedOut
                    | io::ErrorKind::ConnectionRefused
                    | io::ErrorKind::ConnectionReset
            ) =>
        {
            Ok(None)
        }
        Err(e) => Err(e),
    }
}

/// A connected socket. Set it non-blocking (or give it a read timeout) before polling.
impl DatagramLink for UdpSocket {
    fn send(&mut self, datagram: &[u8]) -> io::Result<()> {
        udp_would_block(UdpSocket::send(self, datagram)).map(|_| ())
    }

    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut buf = [0u8; 2048];
        Ok(udp_would_block(UdpSocket::recv(self, &mut buf))?.map(|n| buf[..n].to_vec()))
    }
}

/// Server side of an unconnected socket: replies go to the sender of the last datagram read.
pub struct UdpReplyLink {
    pub socket: UdpSocket,
    peer: Option<SocketAddr>,
}

impl UdpReplyLink {
    pub fn new(socket: UdpSocket) -> Self {
        Self { socket, peer: None }
    }
}

impl DatagramLink for UdpReplyLink {
    fn send(&mut self, datagram: &[u8]) -> io::Result<()> {
        if let Some(peer) = self.peer {
            udp_would_block(self.socket.send_to(datagram, peer))?;
        }
        Ok(())
    }

    fn recv(&mut self) -> io::Result<Option<Vec<u8>>> {
        let mut buf = [0u8; 2048];
        Ok(udp_would_block(self.socket.recv_from(&mut buf))?.map(|(n, peer)| {
            self.peer = Some(peer);
            buf[..n].to_vec()
        }))
    }
}

/// Seals `payload` into one datagram. `seq` also fills the ticket's window/slot fields.
#[allow(clippy::too_many_arguments)]
fn seal_frame(
    secret: &[u8; 32],
    grant_id: u64,
    epoch: u16,
    mut header: DeicticHeader,
    seq: u32,
    payload: &[u8],
    arg_path: &[u8; 5],
) -> Result<Phase5Datagram> {
    let ip = header.horo.to_overlay_ipv6(0, header.scale_q8);
    let cells = encode_commit_cells(Verb::Merge, 0, payload, &ip, arg_path, 0, false)?;
    header.cell_count_k = cells.len() as u8;
    let ticket = CornetTicket::seal(
        secret,
        &header,
        grant_id,
        epoch,
        CornetState::Leased,
        (seq % 8) as u8,
        ((seq / 8) % 2048) as u16,
        0,
        0,
        &cells,
    )?;
    Ok(Phase5Datagram {
        header,
        ticket,
        cells,
    })
}

fn be32(b: &[u8]) -> u32 {
    u32::from_be_bytes([b[0], b[1], b[2], b[3]])
}

fn link_error(e: io::Error) -> PacketError {
    PacketError::Store(format!("datagram link: {e}"))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ReliableStats {
    /// Distinct operations given a sequence number.
    pub frames: u64,
    /// Data datagrams put on the link, retransmissions included.
    pub data_sends: u64,
    pub rto_retransmits: u64,
    pub fast_retransmits: u64,
    pub first_send_bytes: u64,
    pub retransmit_bytes: u64,
    pub sacks_received: u64,
    /// Feedback that failed decoding, authentication or the epoch check.
    pub sacks_rejected: u64,
}

struct Pending {
    header: DeicticHeader,
    kind: PacketKind,
    verb: Verb,
    payload: Vec<u8>,
    arg_path: [u8; 5],
}

struct InFlight {
    dgram: Phase5Datagram,
    last_sent: u64,
    sends: u32,
    sacked: bool,
    fast_done: bool,
}

/// Sending half of a session: one per `(grant, lease epoch)`, starting at sequence `0`.
pub struct ReliableRunnerTransport {
    grant_id: u64,
    epoch: u16,
    secret: [u8; 32],
    roamed: Option<HoroCoordFd00>,
    pending: VecDeque<Pending>,
    inflight: BTreeMap<u32, InFlight>,
    base: u32,
    next_seq: u32,
    srtt: Option<u64>,
    rttvar: u64,
    reply: Option<(u32, Vec<u8>)>,
    failed: Option<String>,
    pub stats: ReliableStats,
}

impl ReliableRunnerTransport {
    pub fn new(grant_id: u64, lease_epoch16: u16, lease_secret: [u8; 32]) -> Self {
        Self {
            grant_id,
            epoch: lease_epoch16,
            secret: lease_secret,
            roamed: None,
            pending: VecDeque::new(),
            inflight: BTreeMap::new(),
            base: 0,
            next_seq: 0,
            srtt: None,
            rttvar: 0,
            reply: None,
            failed: None,
            stats: ReliableStats::default(),
        }
    }

    /// Queues the operation of a datagram built by [`crate::PacketPlaneRunner`]; its cage
    /// coordinates are replaced by a session sequence number.
    pub fn submit(&mut self, dgram: &Phase5Datagram) -> Result<()> {
        if dgram.ticket.grant_id != self.grant_id || dgram.ticket.lease_epoch16 != self.epoch {
            return Err(PacketError::LeaseNotActive(
                "datagram belongs to another grant or epoch".into(),
            ));
        }
        let kind = dgram.header.kind;
        if !matches!(
            kind,
            PacketKind::DataCells | PacketKind::Syn | PacketKind::Ack | PacketKind::Rib1Sketch
        ) {
            return Err(PacketError::MalformedHeader(format!(
                "{kind:?} cannot be sent over a reliable session"
            )));
        }
        let commit = unpack_commit_cells(&dgram.cells)?;
        if commit.payload.len() > RELIABLE_MAX_INNER_PAYLOAD {
            return Err(PacketError::MalformedHeader(format!(
                "payload {} B exceeds {RELIABLE_MAX_INNER_PAYLOAD} B; use the chunked builders",
                commit.payload.len()
            )));
        }
        self.pending.push_back(Pending {
            header: dgram.header,
            kind,
            verb: commit.verb,
            payload: commit.payload,
            arg_path: commit.arg_path,
        });
        Ok(())
    }

    /// Every submitted operation has been acknowledged.
    pub fn is_idle(&self) -> bool {
        self.pending.is_empty() && self.inflight.is_empty()
    }

    /// The server's latest `SYN-ACK`, once its `SYN` is acknowledged.
    pub fn syn_ack(&self) -> Option<TorsorSynAck> {
        let (_, bytes) = self.reply.as_ref()?;
        TorsorSynAck::decode_bytes(bytes).ok()
    }

    /// Moves to a new overlay endpoint, re-homing frames already in flight without re-sealing.
    pub fn rehome(&mut self, horo: HoroCoordFd00) -> Result<()> {
        for f in self.inflight.values_mut() {
            f.dgram.rehome_roaming_endpoint(horo)?;
        }
        self.roamed = Some(horo);
        Ok(())
    }

    fn rto(&self) -> u64 {
        self.srtt
            .map_or(INITIAL_RTO, |s| s + 4 * self.rttvar)
            .clamp(MIN_RTO, MAX_RTO)
    }

    /// Takes feedback, fills the window and retransmits. `now` is a monotonic tick count
    /// (milliseconds over UDP). An error is final for this session.
    pub fn poll(&mut self, now: u64, link: &mut impl DatagramLink) -> Result<()> {
        for _ in 0..MAX_DRAIN {
            let Some(wire) = link.recv().map_err(link_error)? else {
                break;
            };
            if self.on_sack(now, &wire).is_err() {
                self.stats.sacks_rejected += 1;
            }
        }
        if let Some(why) = &self.failed {
            return Err(PacketError::Store(why.clone()));
        }
        while self.next_seq - self.base < RELIABLE_WINDOW {
            let Some(p) = self.pending.pop_front() else {
                break;
            };
            self.start(now, p, link)?;
        }
        self.retransmit(now, link)
    }

    fn start(&mut self, now: u64, p: Pending, link: &mut impl DatagramLink) -> Result<()> {
        let seq = self.next_seq;
        let mut payload = Vec::with_capacity(DATA_ENVELOPE + p.payload.len());
        payload.push(VERSION);
        payload.extend_from_slice(&seq.to_be_bytes());
        payload.push(p.kind as u8);
        payload.push(p.verb as u8);
        payload.extend_from_slice(&p.payload);
        let mut header = p.header;
        header.kind = PacketKind::ReliableData;
        if let Some(horo) = self.roamed {
            header.horo = horo;
        }
        let dgram = seal_frame(
            &self.secret,
            self.grant_id,
            self.epoch,
            header,
            seq,
            &payload,
            &p.arg_path,
        )?;
        let wire = dgram.encode()?;
        link.send(&wire).map_err(link_error)?;
        self.next_seq = seq
            .checked_add(1)
            .ok_or_else(|| PacketError::SpliceWindowOutOfRange("session sequence spent".into()))?;
        self.stats.frames += 1;
        self.stats.data_sends += 1;
        self.stats.first_send_bytes += wire.len() as u64;
        self.inflight.insert(
            seq,
            InFlight {
                dgram,
                last_sent: now,
                sends: 1,
                sacked: false,
                fast_done: false,
            },
        );
        Ok(())
    }

    fn retransmit(&mut self, now: u64, link: &mut impl DatagramLink) -> Result<()> {
        let rto = self.rto();
        let highest_sacked = self
            .inflight
            .iter()
            .rev()
            .find(|(_, f)| f.sacked)
            .map(|(s, _)| *s);
        for (&seq, f) in self.inflight.iter_mut().filter(|(_, f)| !f.sacked) {
            let fast = !f.fast_done && highest_sacked.is_some_and(|h| h >= seq.saturating_add(2));
            let backoff = (rto << (f.sends - 1).min(4)).min(MAX_RTO);
            let expired = now.saturating_sub(f.last_sent) >= backoff;
            if !fast && !expired {
                continue;
            }
            if f.sends >= MAX_SENDS {
                let why = format!("sequence {seq} unacknowledged after {MAX_SENDS} sends");
                self.failed = Some(why.clone());
                return Err(PacketError::Store(why));
            }
            let wire = f.dgram.encode()?;
            link.send(&wire).map_err(link_error)?;
            f.sends += 1;
            f.last_sent = now;
            f.fast_done |= fast;
            if fast {
                self.stats.fast_retransmits += 1;
            } else {
                self.stats.rto_retransmits += 1;
            }
            self.stats.data_sends += 1;
            self.stats.retransmit_bytes += wire.len() as u64;
        }
        Ok(())
    }

    fn on_sack(&mut self, now: u64, wire: &[u8]) -> Result<()> {
        let dgram = Phase5Datagram::decode(wire)?;
        if dgram.header.kind != PacketKind::ReliableSack
            || dgram.ticket.grant_id != self.grant_id
            || dgram.ticket.lease_epoch16 != self.epoch
        {
            return Err(PacketError::MalformedHeader("not this session's SACK".into()));
        }
        dgram
            .ticket
            .verify_mac(&self.secret, &dgram.header, &dgram.cells)?;
        let p = unpack_commit_cells(&dgram.cells)?.payload;
        if p.len() < SACK_FIXED || p[0] != VERSION || p.len() != SACK_FIXED + p[18] as usize {
            return Err(PacketError::MalformedHeader("bad SACK payload".into()));
        }
        let ack = be32(&p[2..6]);
        let bitmap = u64::from_be_bytes(p[6..14].try_into().unwrap());
        if ack > self.next_seq {
            return Err(PacketError::SpliceWindowOutOfRange(
                "SACK acknowledges unsent frames".into(),
            ));
        }
        self.stats.sacks_received += 1;

        // Karn: only frames sent once give a round-trip sample; take the newest one.
        let mut sample = None;
        while self.base < ack {
            if let Some(f) = self.inflight.remove(&self.base) {
                if f.sends == 1 && !f.sacked {
                    sample = Some(now.saturating_sub(f.last_sent));
                }
            }
            self.base += 1;
        }
        for bit in 0..63u32 {
            if bitmap & (1u64 << bit) != 0 {
                if let Some(f) = self.inflight.get_mut(&ack.saturating_add(1 + bit)) {
                    if f.sends == 1 && !f.sacked {
                        sample = Some(now.saturating_sub(f.last_sent));
                    }
                    f.sacked = true;
                }
            }
        }
        if let Some(r) = sample {
            match self.srtt {
                None => {
                    self.srtt = Some(r);
                    self.rttvar = r / 2;
                }
                Some(s) => {
                    self.rttvar = (3 * self.rttvar + s.abs_diff(r)) / 4;
                    self.srtt = Some((7 * s + r) / 8);
                }
            }
        }
        if p[18] > 0 {
            let reply_seq = be32(&p[14..18]);
            if self.reply.as_ref().is_none_or(|(s, _)| reply_seq >= *s) {
                self.reply = Some((reply_seq, p[SACK_FIXED..].to_vec()));
            }
        }
        if p[1] == STATUS_APPLY_FAILED {
            self.failed = Some(format!("server could not apply sequence {ack}"));
        }
        Ok(())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ServerStats {
    pub frames_accepted: u64,
    pub applied: u64,
    pub duplicates: u64,
    pub out_of_order: u64,
    pub fenced_stale: u64,
    /// Undecodable or unauthenticated datagrams.
    pub rejected: u64,
    pub sacks_sent: u64,
    pub sack_bytes: u64,
}

struct Session {
    epoch: u16,
    next: u32,
    buffered: BTreeMap<u32, (Phase5Datagram, UnpackedRotaryCommit)>,
    failed: bool,
    reply: Option<(u32, Vec<u8>)>,
}

impl Session {
    fn new(epoch: u16) -> Self {
        Self {
            epoch,
            next: 0,
            buffered: BTreeMap::new(),
            failed: false,
            reply: None,
        }
    }
}

/// What one accepted data frame produced: the SACK to return and the operations it released.
#[derive(Debug)]
pub struct Handled {
    pub sack: Vec<u8>,
    pub applied: Vec<IngestOutcome>,
}

/// Receiving half: authenticates, reorders and deduplicates in front of [`PacketPlaneServer`].
pub struct ReliableServerEndpoint {
    pub server: PacketPlaneServer,
    sessions: BTreeMap<u64, Session>,
    pub stats: ServerStats,
}

impl ReliableServerEndpoint {
    pub fn new(server: PacketPlaneServer) -> Self {
        Self {
            server,
            sessions: BTreeMap::new(),
            stats: ServerStats::default(),
        }
    }

    /// Out-of-order frames held for `grant_id`.
    pub fn buffered_frames(&self, grant_id: u64) -> usize {
        self.sessions.get(&grant_id).map_or(0, |s| s.buffered.len())
    }

    /// Processes one datagram. On `Err` nothing was applied or buffered.
    ///
    /// A failure to apply an operation is not an `Err`: it stops the session, and the SACK
    /// tells the sender. Operations are never skipped.
    pub fn handle(&mut self, wire: &[u8]) -> Result<Handled> {
        let result = self.handle_inner(wire);
        match &result {
            Ok(_) => self.stats.frames_accepted += 1,
            Err(PacketError::StaleEpochFenced { grant_id, .. }) => {
                self.stats.fenced_stale += 1;
                // Drop whatever the preempted session still holds.
                let active = self.server.cornet.grant(*grant_id).map(|g| g.active_epoch16);
                if self
                    .sessions
                    .get(grant_id)
                    .is_some_and(|s| Some(s.epoch) != active)
                {
                    self.sessions.remove(grant_id);
                    self.server.purge_reassembly(*grant_id);
                }
            }
            Err(_) => self.stats.rejected += 1,
        }
        result
    }

    fn handle_inner(&mut self, wire: &[u8]) -> Result<Handled> {
        let dgram = Phase5Datagram::decode(wire)?;
        if dgram.header.kind != PacketKind::ReliableData {
            return Err(PacketError::MalformedHeader("expected ReliableData".into()));
        }
        dgram.header.enforce_collar_firewall()?;
        self.server.vaults.authorize_wire_header(&dgram.header)?;
        self.server
            .cornet
            .verify_and_fence_reliable(&dgram.header, &dgram.ticket, &dgram.cells)?;
        let mut commit = unpack_commit_cells(&dgram.cells)?;
        if commit.payload.len() < DATA_ENVELOPE || commit.payload[0] != VERSION {
            return Err(PacketError::MalformedHeader("bad reliable envelope".into()));
        }
        let seq = be32(&commit.payload[1..5]);
        let kind = PacketKind::from_u8(commit.payload[5])?;
        commit.verb = Verb::from_u8(commit.payload[6])?;
        commit.payload.drain(..DATA_ENVELOPE);

        let grant_id = dgram.ticket.grant_id;
        let epoch = dgram.ticket.lease_epoch16;
        if self.sessions.get(&grant_id).is_none_or(|s| s.epoch != epoch) {
            if self.sessions.remove(&grant_id).is_some() {
                self.server.purge_reassembly(grant_id);
            }
            self.sessions.insert(grant_id, Session::new(epoch));
        }
        let session = self.sessions.get_mut(&grant_id).expect("inserted above");

        let mut applied = Vec::new();
        if seq < session.next || session.buffered.contains_key(&seq) {
            self.stats.duplicates += 1;
        } else if seq - session.next >= RELIABLE_WINDOW {
            return Err(PacketError::SpliceWindowOutOfRange(format!(
                "sequence {seq} is beyond the window at {}",
                session.next
            )));
        } else if !session.failed {
            if seq != session.next {
                self.stats.out_of_order += 1;
            }
            let mut inner = dgram.clone();
            inner.header.kind = kind;
            session.buffered.insert(seq, (inner, commit));
            while let Some((inner, commit)) = session.buffered.remove(&session.next) {
                match self.server.apply_commit(&inner, commit) {
                    Ok(outcome) => {
                        if let IngestOutcome::SynAnswered(reply) = &outcome {
                            let bytes = unpack_commit_cells(&reply.cells)?.payload;
                            session.reply = Some((session.next, bytes));
                        }
                        session.next += 1;
                        self.stats.applied += 1;
                        applied.push(outcome);
                    }
                    Err(_) => {
                        session.failed = true;
                        session.buffered.clear();
                        self.server.purge_reassembly(grant_id);
                        break;
                    }
                }
            }
        }

        let mut bitmap = 0u64;
        for &s in session.buffered.keys() {
            bitmap |= 1u64 << (s - session.next - 1);
        }
        let mut payload = Vec::with_capacity(SACK_FIXED + 64);
        payload.push(VERSION);
        payload.push(if session.failed {
            STATUS_APPLY_FAILED
        } else {
            STATUS_OK
        });
        payload.extend_from_slice(&session.next.to_be_bytes());
        payload.extend_from_slice(&bitmap.to_be_bytes());
        let (reply_seq, reply) = session
            .reply
            .as_ref()
            .map_or((0, &[][..]), |(s, b)| (*s, b.as_slice()));
        payload.extend_from_slice(&reply_seq.to_be_bytes());
        payload.push(reply.len() as u8);
        payload.extend_from_slice(reply);

        let secret = self
            .server
            .cornet
            .grant(grant_id)
            .ok_or_else(|| PacketError::LeaseNotActive("grant vanished".into()))?
            .lease_secret;
        let header = DeicticHeader {
            kind: PacketKind::ReliableSack,
            collar_public: false,
            promoted_ok: true,
            cinv_occluded: false,
            sha1_mode: dgram.header.sha1_mode,
            scale_q8: dgram.header.scale_q8,
            cell_count_k: 1,
            horo: self.server.server_horo,
            vault_id16: 0,
            cinv_token48: 0,
        };
        let sack = seal_frame(
            &secret,
            grant_id,
            epoch,
            header,
            session.next,
            &payload,
            &[0; 5],
        )?
        .encode()?;
        self.stats.sacks_sent += 1;
        self.stats.sack_bytes += sack.len() as u64;
        Ok(Handled { sack, applied })
    }

    /// Drains `link`, answering each accepted frame. Rejected datagrams are dropped silently;
    /// their errors are returned for logging.
    pub fn poll(
        &mut self,
        link: &mut impl DatagramLink,
    ) -> Result<(Vec<IngestOutcome>, Vec<PacketError>)> {
        let (mut applied, mut rejected) = (Vec::new(), Vec::new());
        for _ in 0..MAX_DRAIN {
            let Some(wire) = link.recv().map_err(link_error)? else {
                break;
            };
            match self.handle(&wire) {
                Ok(h) => {
                    link.send(&h.sack).map_err(link_error)?;
                    applied.extend(h.applied);
                }
                Err(e) => rejected.push(e),
            }
        }
        Ok((applied, rejected))
    }
}
