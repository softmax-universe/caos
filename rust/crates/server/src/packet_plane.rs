//! Server-side (`caosd`) Phase 5 `1,280 B` Deictic IPv6 + `RoCAOS` + `Fermat-65537` `Cornet`
//! Packet Plane endpoint.
//!
//! Accepts unfragmented `64 + 64 * K` (`128..=1,280 B`) IPv6 rotary datagrams, enforces
//! `Cornet` 16-epoch stale-worker lease fencing + 8-packet replay cage + `48`-bit `cinv` vault
//! capability occlusion + `¡F -> !F` collar firewall BEFORE touching `RoCAOS` slabs, maintains
//! `O(1)` `LtHash1024` workspace step commitments, and materializes canonical SHA-1 Git `.pack` v2
//! commits directly into `caosd`'s `git_dir/objects/pack/` at commit/push boundaries.

#![allow(dead_code)]

use std::{
    fs,
    net::{SocketAddr, UdpSocket},
    path::Path,
    process::Command,
};

use caos_rocaos_packet::{
    rocaos::{Sha1Oid, Store},
    rocaos_packet::{HoroCoordFd00, IngestOutcome, PacketPlaneServer},
};

pub struct CaosdPacketPlane {
    pub engine: PacketPlaneServer,
    socket: UdpSocket,
}

impl CaosdPacketPlane {
    pub fn bind(
        slab_dir: &Path,
        bind_addr: &str,
        server_horo: HoroCoordFd00,
        vault_seed: u64,
    ) -> Result<Self, String> {
        fs::create_dir_all(slab_dir).map_err(|e| e.to_string())?;
        let store = Store::open(slab_dir).map_err(|e| e.to_string())?;
        let socket = UdpSocket::bind(bind_addr).map_err(|e| e.to_string())?;
        Ok(Self {
            engine: PacketPlaneServer::new(store, server_horo, vault_seed),
            socket,
        })
    }

    pub fn local_addr(&self) -> Result<SocketAddr, String> {
        self.socket.local_addr().map_err(|e| e.to_string())
    }

    /// Processes one inbound `<= 1,280 B` IPv6 UDP datagram and replies with a status/SYN-ACK packet.
    pub fn poll_once(&mut self) -> Result<IngestOutcome, String> {
        let mut buf = [0u8; 2048];
        let (n, peer) = self.socket.recv_from(&mut buf).map_err(|e| e.to_string())?;
        match self.engine.ingest_wire_datagram(&buf[..n]) {
            Ok(outcome) => {
                let mut resp = vec![0u8];
                match &outcome {
                    IngestOutcome::SynAnswered(syn_ack) => {
                        let raw = syn_ack.encode().map_err(|e| e.to_string())?;
                        resp.extend_from_slice(&raw);
                    }
                    IngestOutcome::CinvVaultUnboxed(secret) => {
                        resp[0] = 1;
                        resp.extend_from_slice(secret);
                    }
                    _ => {}
                }
                let _ = self.socket.send_to(&resp, peer);
                Ok(outcome)
            }
            Err(err) => {
                let mut resp = vec![0xFFu8];
                resp.extend_from_slice(err.to_string().as_bytes());
                let _ = self.socket.send_to(&resp, peer);
                Err(err.to_string())
            }
        }
    }

    /// Boundary flush into `caosd`'s bare Git repository (`git_dir`): exports the workspace's
    /// reachable SHA-1 closure as a canonical `.pack` v2 file and indexes it via `git index-pack --strict`
    /// so `gix::Repository` (`storage::get_object`) and `git http-backend` read the commit directly.
    pub fn publish_workspace_commit_to_git_dir(
        &self,
        workspace_id: &str,
        parents: &[Sha1Oid],
        author_line: &str,
        message: &str,
        git_dir: &Path,
    ) -> Result<(Sha1Oid, Sha1Oid), String> {
        let (commit_oid, root_tree_oid, pack_bytes) = self
            .engine
            .flush_workspace_commit_pack_sha1(workspace_id, parents, author_line, message)
            .map_err(|e| e.to_string())?;
        let pack_dir = git_dir.join("objects/pack");
        fs::create_dir_all(&pack_dir).map_err(|e| e.to_string())?;
        let pack_file = pack_dir.join(format!("pack-{commit_oid}.pack"));
        fs::write(&pack_file, &pack_bytes).map_err(|e| e.to_string())?;
        let status = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["index-pack", "--strict", "--threads=1"])
            .arg(&pack_file)
            .status()
            .map_err(|e| format!("spawning git index-pack: {e}"))?;
        if !status.success() {
            return Err("git index-pack --strict rejected exported RoCAOS Pack v2".into());
        }
        Ok((commit_oid, root_tree_oid))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use caos_rocaos_packet::{
        rocaos::{ObjectKind, ObjectStore},
        rocaos_packet::{CinvVaultState, T2_ROOT_SENTINEL},
    };

    #[test]
    fn caosd_packet_plane_publishes_pack_v2_readable_by_gix() {
        let tmp = std::env::temp_dir().join(format!("caosd_p5_{}", std::process::id()));
        let _ = fs::remove_dir_all(&tmp);
        let slab_dir = tmp.join("slabs");
        let git_dir = tmp.join("repo.git");
        fs::create_dir_all(&git_dir).unwrap();
        let repo = gix::init_bare(&git_dir).unwrap();

        let horo = HoroCoordFd00::new(
            [2, 1, 0, 3, 4, 2, 1, 0],
            [1, 2, 0, 1, 2],
            T2_ROOT_SENTINEL,
            CinvVaultState::Free,
            777,
        )
        .unwrap();
        let mut plane = CaosdPacketPlane::bind(&slab_dir, "[::1]:0", horo, 42).unwrap();
        plane
            .engine
            .lease_workspace(9, "ws/job-9", true, [0x33; 32], [0xFD; 16])
            .unwrap();
        let b1: Sha1Oid = plane
            .engine
            .store
            .post(ObjectKind::Blob, b"hello from RoCAOS slab into caosd gix!\n")
            .unwrap();
        plane
            .engine
            .store
            .workspace_put_leaf("ws/job-9", "dir/greeting.txt", "100644", &b1)
            .unwrap();

        let (commit_oid, _tree_oid) = plane
            .publish_workspace_commit_to_git_dir(
                "ws/job-9",
                &[],
                "CAOS Server <server@caos.local> 1798610000 +0000",
                "boundary flush\n",
                &git_dir,
            )
            .unwrap();

        let gix_id = gix::ObjectId::from_hex(commit_oid.to_string().as_bytes()).unwrap();
        let commit_obj = repo.find_object(gix_id).unwrap();
        assert_eq!(commit_obj.kind, gix::object::Kind::Commit);
        let b1_gix = gix::ObjectId::from_hex(b1.to_string().as_bytes()).unwrap();
        let blob_obj = repo.find_object(b1_gix).unwrap();
        assert_eq!(blob_obj.data.as_slice(), b"hello from RoCAOS slab into caosd gix!\n");
        let _ = fs::remove_dir_all(&tmp);
    }
}
