//! Phase 5 `1,280 B` Deictic IPv6 + `RoCAOS` + `Fermat-65537` `Cornet` Packet Plane client
//! for `caos-runnerd` (keeping vendor LLM calls on `:8780` / `:8781` untouched while moving
//! workspace deltas, `cinv` vault unboxing, lease fencing, and roaming 1-RTT `RIB1` sync onto
//! unfragmented `64 + 64 * K` IPv6 datagrams).

#![allow(dead_code)]

use std::{
    collections::HashMap,
    net::{SocketAddr, UdpSocket},
    path::Path,
};

use caos_rocaos_packet::{
    rocaos::{ObjectKind, ObjectStore, Sha1Oid, Store},
    rocaos_packet::{
        HoroCoordFd00, PacketPlaneRunner, Phase5Datagram, TorsorSynAck, IPV6_MIN_MTU_BYTES,
    },
};

pub struct RunnerPacketSession {
    pub local_store: Store,
    pub runner: PacketPlaneRunner,
    socket: UdpSocket,
    server_addr: SocketAddr,
    tracked_files: HashMap<String, (Sha1Oid, Vec<u8>)>,
    pub datagrams_sent: u64,
    pub wire_bytes_sent: u64,
}

impl RunnerPacketSession {
    pub fn open(
        local_store_dir: &Path,
        grant_id: u64,
        lease_epoch16: u16,
        lease_secret: [u8; 32],
        workspace_id: &str,
        horo: HoroCoordFd00,
        scale_q8: u8,
        server_addr: SocketAddr,
    ) -> Result<Self, String> {
        let local_store = Store::open(local_store_dir).map_err(|e| e.to_string())?;
        local_store
            .create_workspace::<Sha1Oid>(workspace_id)
            .map_err(|e| e.to_string())?;
        let bind_addr = if server_addr.is_ipv6() {
            "[::1]:0"
        } else {
            "127.0.0.1:0"
        };
        let socket = UdpSocket::bind(bind_addr).map_err(|e| e.to_string())?;
        socket
            .set_read_timeout(Some(std::time::Duration::from_secs(2)))
            .map_err(|e| e.to_string())?;
        Ok(Self {
            local_store,
            runner: PacketPlaneRunner::new(
                grant_id,
                lease_epoch16,
                lease_secret,
                workspace_id,
                true,
                horo,
                scale_q8,
            ),
            socket,
            server_addr,
            tracked_files: HashMap::new(),
            datagrams_sent: 0,
            wire_bytes_sent: 0,
        })
    }

    fn exchange(&mut self, dgram: &Phase5Datagram) -> Result<(u8, Vec<u8>), String> {
        let raw = dgram.encode().map_err(|e| e.to_string())?;
        debug_assert!(raw.len() <= IPV6_MIN_MTU_BYTES && raw.len().is_multiple_of(64));
        self.socket
            .send_to(&raw, self.server_addr)
            .map_err(|e| format!("send_to {}: {e}", self.server_addr))?;
        self.datagrams_sent += 1;
        self.wire_bytes_sent += raw.len() as u64;
        let mut reply = [0u8; 2048];
        let (n, _) = self
            .socket
            .recv_from(&mut reply)
            .map_err(|e| format!("recv_from: {e}"))?;
        if n == 0 {
            return Err("empty UDP reply".into());
        }
        Ok((reply[0], reply[1..n].to_vec()))
    }

    /// Streams a workspace file write or localized edit in a single `<= 1,280 B` rotary datagram:
    /// - Small files (`<= 760 B`) go inline via `uvPut`.
    /// - Larger edited files send a `gitformat-pack(5)` `COPY`/`INSERT` `uvDeltaPut` against the
    ///   tracked base SHA-1 blob (`~256–320 B` total wire bytes even on `32 KiB` source files!).
    pub fn push_workspace_file(
        &mut self,
        path: &str,
        mode: &str,
        new_bytes: &[u8],
        arg_path: &[u8; 5],
    ) -> Result<Sha1Oid, String> {
        let dgram = if let Some((base_oid, base_bytes)) = self.tracked_files.get(path) {
            self.runner
                .build_delta_put_sha1_datagram(path, mode, base_oid, base_bytes, new_bytes, arg_path)
                .map_err(|e| e.to_string())?
        } else {
            self.runner
                .build_put_datagram(path, mode, new_bytes, arg_path, false, true)
                .map_err(|e| e.to_string())?
        };
        let (status, body) = self.exchange(&dgram)?;
        if status != 0 {
            return Err(format!(
                "server rejected packet: {}",
                String::from_utf8_lossy(&body)
            ));
        }
        let oid: Sha1Oid = self
            .local_store
            .post(ObjectKind::Blob, new_bytes)
            .map_err(|e| e.to_string())?;
        self.local_store
            .workspace_put_leaf(&self.runner.workspace_id, path, mode, &oid)
            .map_err(|e| e.to_string())?;
        self.tracked_files
            .insert(path.to_string(), (oid, new_bytes.to_vec()));
        Ok(oid)
    }

    /// Seeds a known baseline file on the runner without network transmission.
    pub fn seed_known_file(&mut self, path: &str, mode: &str, bytes: &[u8]) -> Result<Sha1Oid, String> {
        let oid: Sha1Oid = self
            .local_store
            .post(ObjectKind::Blob, bytes)
            .map_err(|e| e.to_string())?;
        self.local_store
            .workspace_put_leaf(&self.runner.workspace_id, path, mode, &oid)
            .map_err(|e| e.to_string())?;
        self.tracked_files
            .insert(path.to_string(), (oid, bytes.to_vec()));
        Ok(oid)
    }

    /// Roams to `new_horo` and runs `SYN -> SYN-ACK -> ACK` + 1-RTT `RIB1` Rateless IBLT sync.
    pub fn roam_and_reconcile(&mut self, new_horo: HoroCoordFd00) -> Result<TorsorSynAck, String> {
        let syn = self
            .runner
            .roam_and_build_syn(new_horo, &self.local_store)
            .map_err(|e| e.to_string())?;
        let (st, syn_ack_wire) = self.exchange(&syn)?;
        if st != 0 {
            return Err(format!(
                "SYN failed: {}",
                String::from_utf8_lossy(&syn_ack_wire)
            ));
        }
        let (syn_ack, ack) = self
            .runner
            .handle_syn_ack_and_build_ack(&syn_ack_wire)
            .map_err(|e| e.to_string())?;
        let (st_ack, body_ack) = self.exchange(&ack)?;
        if st_ack != 0 {
            return Err(format!(
                "ACK failed: {}",
                String::from_utf8_lossy(&body_ack)
            ));
        }
        if !syn_ack.in_sync {
            let sketches = self
                .runner
                .build_rib1_sketch_datagrams(
                    &self.local_store,
                    syn_ack.suggested_iblt_buckets as usize,
                )
                .map_err(|e| e.to_string())?;
            for sk in &sketches {
                let (st_sk, body_sk) = self.exchange(sk)?;
                if st_sk != 0 {
                    return Err(format!(
                        "RIB1 failed: {}",
                        String::from_utf8_lossy(&body_sk)
                    ));
                }
            }
        }
        Ok(syn_ack)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caos_rocaos_packet::rocaos_packet::{CinvVaultState, PacketPlaneServer, T2_ROOT_SENTINEL};

    #[test]
    fn runnerd_packet_session_pushes_inline_and_delta_edits_over_ipv6_udp() {
        let tmp = std::env::temp_dir().join(format!("runnerd_p5_{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let srv_dir = tmp.join("srv");
        let run_dir = tmp.join("run");
        std::fs::create_dir_all(&srv_dir).unwrap();
        std::fs::create_dir_all(&run_dir).unwrap();

        let srv_horo = HoroCoordFd00::new(
            [1, 0, 2, 0, 3, 0, 4, 0],
            [0, 1, 2, 0, 1],
            T2_ROOT_SENTINEL,
            CinvVaultState::Free,
            10,
        )
        .unwrap();
        let run_horo = HoroCoordFd00::new(
            [1, 0, 2, 0, 1, 1, 1, 1],
            [0, 1, 0, 0, 1],
            T2_ROOT_SENTINEL,
            CinvVaultState::Free,
            20,
        )
        .unwrap();
        let secret = [0x5Au8; 32];

        let srv_store = Store::open(&srv_dir).unwrap();
        let mut srv = PacketPlaneServer::new(srv_store, srv_horo, 99);
        let epoch = srv
            .lease_workspace(1, "ws/r1", true, secret, run_horo.to_overlay_ipv6(0, 128))
            .unwrap();
        let base_bytes = b"fn compute() -> i32 { 41 }\n".repeat(400);
        let base_oid: Sha1Oid = srv.store.post(ObjectKind::Blob, &base_bytes).unwrap();
        srv.store
            .workspace_put_leaf("ws/r1", "src/main.rs", "100644", &base_oid)
            .unwrap();

        let srv_sock = UdpSocket::bind("[::1]:0").unwrap();
        let srv_addr = srv_sock.local_addr().unwrap();
        let handle = std::thread::spawn(move || {
            let mut buf = [0u8; 2048];
            for _ in 0..2 {
                let (n, peer) = srv_sock.recv_from(&mut buf).unwrap();
                let resp = match srv.ingest_wire_datagram(&buf[..n]) {
                    Ok(_) => vec![0u8],
                    Err(e) => {
                        let mut v = vec![0xFFu8];
                        v.extend_from_slice(e.to_string().as_bytes());
                        v
                    }
                };
                srv_sock.send_to(&resp, peer).unwrap();
            }
            srv
        });

        let mut sess = RunnerPacketSession::open(
            &run_dir, 1, epoch, secret, "ws/r1", run_horo, 128, srv_addr,
        )
        .unwrap();
        sess.seed_known_file("src/main.rs", "100644", &base_bytes)
            .unwrap();

        let mut edited = base_bytes.clone();
        edited.extend_from_slice(b"pub const ANSWER: i32 = 42;\n");
        sess.push_workspace_file("src/main.rs", "100644", &edited, &[1, 0, 0, 0, 0])
            .unwrap();
        sess.push_workspace_file("Cargo.toml", "100644", b"[package]\nname = \"demo\"\n", &[2, 0, 0, 0, 0])
            .unwrap();

        let srv_after = handle.join().unwrap();
        assert_eq!(
            srv_after.store.workspace_step_id("ws/r1").unwrap(),
            sess.local_store.workspace_step_id("ws/r1").unwrap()
        );
        assert!(sess.wire_bytes_sent < 700, "10.8 KiB edit + Cargo.toml took only {} B on wire!", sess.wire_bytes_sent);
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
