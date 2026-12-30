//! Phase 5 `1,280 B` Deictic IPv6 + `RoCAOS` + `Fermat-65537` `Cornet` Packet Plane over `iroh`.
//!
//! Coexists cleanly beside `DUMBPIPEV0` (`super::ALPN`):
//! - Stock `git-remote-caos` and HTTP `/run` / `/eval` continue to use `DUMBPIPEV0` unchanged.
//! - Distributed `CAOS` runners and roaming laptops dial `PACKET_PLANE_ALPN` (`b"CAOSROCAOSP5"`)
//!   to exchange unfragmented `64 + 64 * K` (`128..=1,280 B`) rotary datagrams, synthesize
//!   roaming `fd00::/8` torsor charts via `SYN -> SYN-ACK -> ACK` + `~272 ns` `(u + d, v - d) mod 83`
//!   re-homing, and reconcile diverged workspaces in 1 RTT via `RIB1` Rateless IBLT.

use std::sync::{Arc, Mutex};

use caos_rocaos_packet::{
    rocaos::Store,
    rocaos_packet::{
        HoroCoordFd00, IngestOutcome, PacketPlaneRunner, PacketPlaneServer, Phase5Datagram,
        TorsorSynAck, IPV6_MIN_MTU_BYTES,
    },
};
use iroh::{
    endpoint::{Connection, Incoming, RecvStream, SendStream},
    Endpoint, EndpointAddr,
};

/// Dedicated ALPN for the Phase 5 `<= 1,280 B` `RoCAOS` + `Cornet` rotary packet plane.
pub const PACKET_PLANE_ALPN: &[u8] = b"CAOSROCAOSP5";

/// Writes one length-prefixed (`u16` BE, strictly `128..=1,280 B`, `len % 64 == 0`) Phase 5 frame.
pub async fn write_phase5_frame(send: &mut SendStream, raw_dgram: &[u8]) -> Result<(), String> {
    if raw_dgram.len() < 128
        || raw_dgram.len() > IPV6_MIN_MTU_BYTES
        || !raw_dgram.len().is_multiple_of(64)
    {
        return Err(format!(
            "Phase 5 frame len {} violates 64 + 64*K <= 1280 B",
            raw_dgram.len()
        ));
    }
    let len_be = (raw_dgram.len() as u16).to_be_bytes();
    send.write_all(&len_be)
        .await
        .map_err(|e| format!("writing Phase 5 frame length: {e}"))?;
    send.write_all(raw_dgram)
        .await
        .map_err(|e| format!("writing Phase 5 frame payload: {e}"))?;
    Ok(())
}

/// Reads one length-prefixed (`128..=1,280 B`, `len % 64 == 0`) Phase 5 frame.
pub async fn read_phase5_frame(recv: &mut RecvStream) -> Result<Option<Vec<u8>>, String> {
    let mut len_buf = [0u8; 2];
    match recv.read_exact(&mut len_buf).await {
        Ok(()) => {}
        Err(iroh::endpoint::ReadExactError::FinishedEarly(0)) => return Ok(None),
        Err(e) => return Err(format!("reading Phase 5 frame length: {e}")),
    }
    let len = u16::from_be_bytes(len_buf) as usize;
    if len < 128 || len > IPV6_MIN_MTU_BYTES || !len.is_multiple_of(64) {
        return Err(format!("received invalid Phase 5 frame len {len}"));
    }
    let mut buf = vec![0u8; len];
    recv.read_exact(&mut buf)
        .await
        .map_err(|e| format!("reading Phase 5 frame body: {e}"))?;
    Ok(Some(buf))
}

/// Server-side `caos-iroh` handler ingesting `CAOSROCAOSP5` frames into `PacketPlaneServer`
/// (`Cornet` 16-epoch fencing + `cinv` 48-bit occlusion + `uvDeltaPut` slabs + 1-RTT `RIB1` IBLT).
/// Optionally re-homes incoming Mode-0 Head cells to an observed confocal relay `fd00::/8` chart.
pub struct IrohPacketPlaneListener {
    pub engine: Arc<Mutex<PacketPlaneServer>>,
    pub relay_rehome_horo: Option<HoroCoordFd00>,
}

impl IrohPacketPlaneListener {
    pub fn new(engine: Arc<Mutex<PacketPlaneServer>>) -> Self {
        Self {
            engine,
            relay_rehome_horo: None,
        }
    }

    pub async fn accept(self: Arc<Self>, incoming: Incoming) -> Result<(), String> {
        let conn = incoming
            .accept()
            .map_err(|e| format!("accepting CAOSROCAOSP5: {e}"))?
            .await
            .map_err(|e| format!("handshake CAOSROCAOSP5: {e}"))?;
        self.serve_connection(conn).await
    }

    pub async fn serve_connection(self: Arc<Self>, conn: Connection) -> Result<(), String> {
        loop {
            let (mut send, mut recv) = match conn.accept_bi().await {
                Ok(pair) => pair,
                Err(_) => return Ok(()),
            };
            let this = self.clone();
            tokio::spawn(async move {
                while let Ok(Some(mut raw)) = read_phase5_frame(&mut recv).await {
                    if let Some(relay_horo) = this.relay_rehome_horo {
                        if let Ok(mut d) = Phase5Datagram::decode(&raw) {
                            let _ = d.rehome_roaming_endpoint(relay_horo);
                            if let Ok(re_enc) = d.encode() {
                                raw = re_enc;
                            }
                        }
                    }
                    let reply = {
                        let mut guard = this.engine.lock().unwrap();
                        match guard.ingest_wire_datagram(&raw) {
                            Ok(IngestOutcome::SynAnswered(syn_ack)) => {
                                Some((0u8, syn_ack.encode().unwrap_or_default()))
                            }
                            Ok(IngestOutcome::CinvVaultUnboxed(secret)) => Some((1u8, secret)),
                            Ok(_) => Some((0u8, Vec::new())),
                            Err(err) => Some((0xFFu8, err.to_string().into_bytes())),
                        }
                    };
                    if let Some((status, payload)) = reply {
                        let mut hdr = [0u8; 3];
                        hdr[0] = status;
                        hdr[1..3].copy_from_slice(&(payload.len() as u16).to_be_bytes());
                        if send.write_all(&hdr).await.is_err() {
                            break;
                        }
                        if !payload.is_empty() && send.write_all(&payload).await.is_err() {
                            break;
                        }
                    }
                }
                let _ = send.finish();
            });
        }
    }
}

/// Client-side `caos-iroh` `CAOSROCAOSP5` session supporting roaming endpoint re-bind and
/// `SYN -> SYN-ACK -> ACK` + 1-RTT `RIB1` Rateless IBLT workspace reconciliation.
pub struct IrohPacketPlaneClient {
    endpoint: Endpoint,
    connection: Connection,
}

impl IrohPacketPlaneClient {
    pub async fn connect_on(endpoint: Endpoint, server_addr: EndpointAddr) -> Result<Self, String> {
        let connection = endpoint
            .connect(server_addr, PACKET_PLANE_ALPN)
            .await
            .map_err(|e| format!("connecting CAOSROCAOSP5: {e}"))?;
        Ok(Self {
            endpoint,
            connection,
        })
    }

    pub async fn send_datagram(&self, dgram: &Phase5Datagram) -> Result<(u8, Vec<u8>), String> {
        let raw = dgram.encode().map_err(|e| e.to_string())?;
        let (mut send, mut recv) = self
            .connection
            .open_bi()
            .await
            .map_err(|e| format!("open_bi CAOSROCAOSP5: {e}"))?;
        write_phase5_frame(&mut send, &raw).await?;
        send.finish().map_err(|e| format!("finish stream: {e}"))?;
        let mut hdr = [0u8; 3];
        recv.read_exact(&mut hdr)
            .await
            .map_err(|e| format!("reading status header: {e}"))?;
        let len = u16::from_be_bytes([hdr[1], hdr[2]]) as usize;
        let mut body = vec![0u8; len];
        if len > 0 {
            recv.read_exact(&mut body)
                .await
                .map_err(|e| format!("reading status body: {e}"))?;
        }
        Ok((hdr[0], body))
    }

    /// Executes roaming `SYN -> SYN-ACK -> ACK` torsor synthesis and, if `LtHash1024` step IDs
    /// diverged while offline, streams the 1-RTT `RIB1` Rateless IBLT sketch over `iroh`.
    pub async fn roam_and_reconcile(
        &self,
        runner: &mut PacketPlaneRunner,
        new_horo: HoroCoordFd00,
        local_store: &Store,
    ) -> Result<TorsorSynAck, String> {
        let syn = runner
            .roam_and_build_syn(new_horo, local_store)
            .map_err(|e| e.to_string())?;
        let (st, syn_ack_wire) = self.send_datagram(&syn).await?;
        if st != 0 {
            return Err(format!(
                "SYN rejected: {}",
                String::from_utf8_lossy(&syn_ack_wire)
            ));
        }
        let (syn_ack, ack) = runner
            .handle_syn_ack_and_build_ack(&syn_ack_wire)
            .map_err(|e| e.to_string())?;
        let (st_ack, err_ack) = self.send_datagram(&ack).await?;
        if st_ack != 0 {
            return Err(format!(
                "ACK rejected: {}",
                String::from_utf8_lossy(&err_ack)
            ));
        }
        if !syn_ack.in_sync {
            let sketches = runner
                .build_rib1_sketch_datagrams(local_store, syn_ack.suggested_iblt_buckets as usize)
                .map_err(|e| e.to_string())?;
            for sk in &sketches {
                let (st_sk, err_sk) = self.send_datagram(sk).await?;
                if st_sk != 0 {
                    return Err(format!(
                        "RIB1 reconcile failed: {}",
                        String::from_utf8_lossy(&err_sk)
                    ));
                }
            }
        }
        Ok(syn_ack)
    }

    pub async fn close(self) {
        self.connection.close(0u32.into(), b"done");
        let _ = tokio::time::timeout(
            std::time::Duration::from_millis(25),
            self.endpoint.close(),
        )
        .await;
    }
}
