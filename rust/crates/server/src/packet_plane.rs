//! Server-side (`caosd`) Phase 5 `1,280 B` Deictic IPv6 + `RoCAOS` + `Fermat-65537` `Cornet`
//! Packet Plane endpoint and `RoCAOS` rolling-slab storage backend.
//!
//! Accepts unfragmented `64 + 64 * K` (`128..=1,280 B`) IPv6 rotary datagrams, enforces
//! `Cornet` 16-epoch stale-worker lease fencing + 8-packet replay cage + `48`-bit `cinv` vault
//! capability occlusion + `¡F -> !F` collar firewall BEFORE touching `RoCAOS` slabs, maintains
//! `O(1)` `LtHash1024` workspace step commitments, and materializes canonical SHA-1 Git objects
//! and trees directly inside `caosd`'s `RoCAOS` rolling slabs (`0` loose files in `objects/xx/`).

#![allow(dead_code)]

use std::{
    fs,
    io::Read,
    net::{SocketAddr, UdpSocket},
    os::unix::fs::MetadataExt,
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex, PoisonError,
    },
};

use caos_rocaos_packet::{
    rocaos::{Expect, HeadStatus, ObjectKind, ObjectRead, ObjectStore, RocaosError, Sha1Oid, Store},
    rocaos_packet::{
        CinvVaultState, HoroCoordFd00, IngestOutcome, PacketPlaneServer, T2_ROOT_SENTINEL,
    },
};

fn encode_ingest_reply(outcome: &IngestOutcome) -> Result<Vec<u8>, String> {
    let mut resp = vec![0u8];
    match outcome {
        IngestOutcome::SynAnswered(syn_ack) => {
            let raw = syn_ack.encode().map_err(|e| e.to_string())?;
            resp.extend_from_slice(&raw);
        }
        IngestOutcome::CinvVaultUnboxed(secret) => {
            resp[0] = 1;
            resp.extend_from_slice(secret);
        }
        IngestOutcome::RawObjectStored { oid_hex }
        | IngestOutcome::WorkspaceCheckpointed {
            root_tree_hex: oid_hex,
            ..
        }
        | IngestOutcome::TreeMounted {
            tree_oid_hex: oid_hex,
        } => {
            resp[0] = 2;
            resp.extend_from_slice(oid_hex.as_bytes());
        }
        IngestOutcome::PutApplied { blob_oid_hex, .. }
        | IngestOutcome::DeltaApplied { blob_oid_hex, .. } => {
            resp[0] = 2;
            resp.extend_from_slice(blob_oid_hex.as_bytes());
        }
        _ => {}
    }
    Ok(resp)
}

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
                let resp = encode_ingest_reply(&outcome)?;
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
    /// reachable SHA-1 closure as a canonical `.pack` v2 file and indexes it via `git index-pack --strict`.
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

/// Live `caosd` telemetry counters for both `rocaos` and `loose` storage modes.
#[derive(Default)]
pub(crate) struct StorageMetrics {
    pub(crate) http_object_gets: AtomicU64,
    pub(crate) http_object_heads: AtomicU64,
    pub(crate) http_object_posts: AtomicU64,
    pub(crate) http_object_bytes_in: AtomicU64,
    pub(crate) http_object_bytes_out: AtomicU64,
    pub(crate) udp_datagrams_rx: AtomicU64,
    pub(crate) udp_wire_bytes_rx: AtomicU64,
    pub(crate) udp_wire_bytes_tx: AtomicU64,
    pub(crate) max_udp_datagram_bytes: AtomicU64,
    pub(crate) uv_put_applied: AtomicU64,
    pub(crate) uv_delta_put_applied: AtomicU64,
    pub(crate) uv_delete_applied: AtomicU64,
    pub(crate) uv_seal_checkpoints: AtomicU64,
    pub(crate) uv_mount_trees: AtomicU64,
    pub(crate) uv_raw_objects: AtomicU64,
    pub(crate) cornet_fenced_or_rejected: AtomicU64,
}

/// Shared `RoCAOS` rolling-slab + Phase 5 IPv6 UDP Packet Plane backend held by `caosd` `Config`.
pub(crate) struct RocaosBackend {
    pub(crate) slab_dir: PathBuf,
    engine: Mutex<PacketPlaneServer>,
    pub(crate) udp_addr: Option<SocketAddr>,
    next_grant_id: AtomicU64,
}

impl RocaosBackend {
    pub(crate) fn open(
        git_dir: &Path,
        udp_bind: Option<&str>,
        metrics: Arc<StorageMetrics>,
    ) -> Result<Arc<Self>, String> {
        let slab_dir = git_dir.join("rocaos-slabs");
        fs::create_dir_all(&slab_dir).map_err(|e| format!("creating {}: {e}", slab_dir.display()))?;
        let store = Store::open(&slab_dir).map_err(|e| format!("opening RoCAOS slabs: {e}"))?;
        // Pre-seed the canonical empty Git tree (`4b825dc642cb6eb9a060e54bf8d69288fbee4904`)
        // so `CaosExecutor::infrastructure_unavailable()` and empty initial workspaces resolve at once.
        let _: Result<Sha1Oid, _> = store.post(ObjectKind::Tree, b"");

        let horo = HoroCoordFd00::new(
            [2, 1, 0, 3, 4, 2, 1, 0],
            [1, 2, 0, 1, 2],
            T2_ROOT_SENTINEL,
            CinvVaultState::Free,
            777,
        )
        .map_err(|e| e.to_string())?;

        let (socket, udp_addr) = match udp_bind.filter(|s| !s.trim().is_empty()) {
            Some(bind) => {
                let sock = UdpSocket::bind(bind)
                    .map_err(|e| format!("binding Phase 5 UDP {bind}: {e}"))?;
                let addr = sock.local_addr().map_err(|e| e.to_string())?;
                (Some(sock), Some(addr))
            }
            None => (None, None),
        };

        let backend = Arc::new(Self {
            slab_dir,
            engine: Mutex::new(PacketPlaneServer::new(store, horo, 0xCA05_F577)),
            udp_addr,
            next_grant_id: AtomicU64::new(1),
        });

        if let Some(sock) = socket {
            let b = Arc::clone(&backend);
            std::thread::Builder::new()
                .name("caosd-phase5-udp".to_string())
                .spawn(move || b.serve_udp_loop(sock, metrics))
                .map_err(|e| format!("spawning caosd-phase5-udp: {e}"))?;
        }

        Ok(backend)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, PacketPlaneServer> {
        self.engine.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn serve_udp_loop(&self, socket: UdpSocket, metrics: Arc<StorageMetrics>) {
        let mut buf = [0u8; 2048];
        loop {
            let (n, peer) = match socket.recv_from(&mut buf) {
                Ok(pair) => pair,
                Err(_) => continue,
            };
            metrics.udp_datagrams_rx.fetch_add(1, Ordering::Relaxed);
            metrics
                .udp_wire_bytes_rx
                .fetch_add(n as u64, Ordering::Relaxed);
            let _ = metrics
                .max_udp_datagram_bytes
                .fetch_max(n as u64, Ordering::Relaxed);

            let res = {
                let mut eng = self.lock();
                eng.ingest_wire_datagram(&buf[..n])
            };
            match res {
                Ok(outcome) => {
                    match &outcome {
                        IngestOutcome::PutApplied { .. } => {
                            metrics.uv_put_applied.fetch_add(1, Ordering::Relaxed);
                        }
                        IngestOutcome::DeltaApplied { .. } => {
                            metrics.uv_delta_put_applied.fetch_add(1, Ordering::Relaxed);
                        }
                        IngestOutcome::DeleteApplied { .. } => {
                            metrics.uv_delete_applied.fetch_add(1, Ordering::Relaxed);
                        }
                        IngestOutcome::WorkspaceCheckpointed { .. } => {
                            metrics.uv_seal_checkpoints.fetch_add(1, Ordering::Relaxed);
                        }
                        IngestOutcome::TreeMounted { .. } => {
                            metrics.uv_mount_trees.fetch_add(1, Ordering::Relaxed);
                        }
                        IngestOutcome::RawObjectStored { .. } => {
                            metrics.uv_raw_objects.fetch_add(1, Ordering::Relaxed);
                        }
                        _ => {}
                    }
                    if let Ok(resp) = encode_ingest_reply(&outcome) {
                        metrics
                            .udp_wire_bytes_tx
                            .fetch_add(resp.len() as u64, Ordering::Relaxed);
                        let _ = socket.send_to(&resp, peer);
                    }
                }
                Err(err) => {
                    metrics
                        .cornet_fenced_or_rejected
                        .fetch_add(1, Ordering::Relaxed);
                    let mut resp = vec![0xFFu8];
                    resp.extend_from_slice(err.to_string().as_bytes());
                    metrics
                        .udp_wire_bytes_tx
                        .fetch_add(resp.len() as u64, Ordering::Relaxed);
                    let _ = socket.send_to(&resp, peer);
                }
            }
        }
    }

    pub(crate) fn get_raw_object(&self, hash: &str) -> Result<Option<(String, Vec<u8>, Vec<u8>)>, String> {
        let oid: Sha1Oid = hash
            .parse()
            .map_err(|_| format!("invalid hash: {hash}"))?;
        let eng = self.lock();
        match eng.store.get(&oid) {
            Ok(obj) => {
                let kind = obj.kind.as_str().to_string();
                let body = obj.body().to_vec();
                Ok(Some((kind, body, obj.raw().to_vec())))
            }
            Err(RocaosError::NotFound) => Ok(None),
            Err(e) => Err(e.to_string()),
        }
    }

    pub(crate) fn head_object(&self, hash: &str) -> Result<bool, String> {
        let oid: Sha1Oid = hash
            .parse()
            .map_err(|_| format!("invalid hash: {hash}"))?;
        let eng = self.lock();
        match eng.store.head(&oid) {
            Ok(HeadStatus::Live) => Ok(true),
            Ok(_) => Ok(false),
            Err(e) => Err(e.to_string()),
        }
    }

    pub(crate) fn post_raw_object(&self, raw: &[u8]) -> Result<gix::ObjectId, (u16, String)> {
        let eng = self.lock();
        match eng.store.post_raw::<Sha1Oid>(raw) {
            Ok(oid) => gix::ObjectId::from_hex(oid.to_string().as_bytes())
                .map_err(|e| (500, e.to_string())),
            Err(RocaosError::Closure(msg) | RocaosError::InvalidArgument(msg)) => Err((400, msg)),
            Err(e) => Err((500, e.to_string())),
        }
    }

    pub(crate) fn post_typed(&self, kind: ObjectKind, body: &[u8]) -> Result<gix::ObjectId, String> {
        let eng = self.lock();
        let oid: Sha1Oid = eng.store.post(kind, body).map_err(|e| e.to_string())?;
        gix::ObjectId::from_hex(oid.to_string().as_bytes()).map_err(|e| e.to_string())
    }

    pub(crate) fn get_ref(&self, name: &str) -> Result<Option<String>, String> {
        let eng = self.lock();
        eng.store
            .get_ref::<Sha1Oid>(name)
            .map(|opt| opt.map(|o| o.to_string()))
            .map_err(|e| e.to_string())
    }

    pub(crate) fn cas_ref(
        &self,
        name: &str,
        target_hex: &str,
        expected: Option<Option<&str>>,
    ) -> Result<(), RocaosError> {
        let target: Sha1Oid = target_hex
            .parse()
            .map_err(|_| RocaosError::InvalidArgument(format!("invalid SHA-1 {target_hex}")))?;
        let exp = match expected {
            None => Expect::Any,
            Some(None) => Expect::Absent,
            Some(Some(old_hex)) => {
                let old: Sha1Oid = old_hex.parse().map_err(|_| {
                    RocaosError::InvalidArgument(format!("invalid expected SHA-1 {old_hex}"))
                })?;
                Expect::Current(old)
            }
        };
        let eng = self.lock();
        eng.store.cas_ref(name, &target, exp)
    }

    pub(crate) fn delete_ref(&self, name: &str, expected_old: Option<&str>) -> Result<(), RocaosError> {
        let old = match expected_old {
            Some(h) => Some(
                h.parse::<Sha1Oid>()
                    .map_err(|_| RocaosError::InvalidArgument(format!("invalid SHA-1 {h}")))?,
            ),
            None => None,
        };
        let eng = self.lock();
        eng.store.delete_ref::<Sha1Oid>(name, old.as_ref())
    }

    /// Issues a `Fermat-65537` `Cornet` grant lease + `LtHash1024` workspace for a dispatched job,
    /// seeding the workspace leaves from `base_workspace_oid` (if present and plain-leaf compatible).
    pub(crate) fn mint_job_lease(
        &self,
        base_workspace_oid: Option<&str>,
    ) -> Result<Option<(u64, serde_json::Value)>, String> {
        let Some(udp_addr) = self.udp_addr else {
            return Ok(None);
        };
        let grant_id = self.next_grant_id.fetch_add(1, Ordering::Relaxed);
        let mut lease_secret = [0u8; 32];
        fs::File::open("/dev/urandom")
            .and_then(|mut f| f.read_exact(&mut lease_secret))
            .map_err(|e| format!("reading /dev/urandom: {e}"))?;
        let secret_hex: String = lease_secret.iter().map(|b| format!("{b:02x}")).collect();
        let workspace_id = format!("ws/job-{grant_id}");

        let mut eng = self.lock();
        let epoch16 = eng
            .lease_workspace(grant_id, &workspace_id, true, lease_secret, [0xFD; 16])
            .map_err(|e| e.to_string())?;

        let mut seeded = false;
        if let Some(ws_hex) = base_workspace_oid {
            seeded = seed_workspace_tree(&eng.store, &workspace_id, ws_hex, "").unwrap_or(false);
        }

        let json = serde_json::json!({
            "udp_addr": udp_addr.to_string(),
            "grant_id": grant_id,
            "lease_epoch16": epoch16,
            "lease_secret_hex": secret_hex,
            "workspace_id": workspace_id,
            "base_workspace_seeded": seeded,
        });
        Ok(Some((grant_id, json)))
    }

    pub(crate) fn expire_lease(&self, grant_id: u64) {
        let mut eng = self.lock();
        let _ = eng.cornet.expire_lease(grant_id);
    }

    /// Exports all reachable objects from `roots` into `git_dir/objects/pack/` so external `git fsck`
    /// can inspect the exact SHA-1 Git closure materialized inside `RoCAOS` rolling slabs.
    pub(crate) fn export_roots_pack_to_git_dir(
        &self,
        roots: &[String],
        git_dir: &Path,
    ) -> Result<usize, String> {
        let mut parsed = Vec::new();
        for r in roots {
            if let Ok(oid) = r.trim().parse::<Sha1Oid>() {
                parsed.push(oid);
            }
        }
        if parsed.is_empty() {
            return Ok(0);
        }
        let pack_bytes = {
            let eng = self.lock();
            eng.store
                .export_pack_v2(&parsed)
                .map_err(|e| e.to_string())?
        };
        let len = pack_bytes.len();
        let pack_dir = git_dir.join("objects/pack");
        fs::create_dir_all(&pack_dir).map_err(|e| e.to_string())?;
        let pack_file = pack_dir.join(format!("pack-export-{}.pack", parsed[0]));
        fs::write(&pack_file, &pack_bytes).map_err(|e| e.to_string())?;
        let status = Command::new("git")
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .arg("--git-dir")
            .arg(git_dir)
            .args(["index-pack", "--strict", "--threads=1"])
            .arg(&pack_file)
            .status()
            .map_err(|e| format!("git index-pack: {e}"))?;
        if !status.success() {
            return Err("git index-pack --strict failed on exported RoCAOS pack".into());
        }
        Ok(len)
    }
}

fn seed_workspace_tree(
    store: &Store,
    workspace_id: &str,
    tree_hex: &str,
    prefix: &str,
) -> Result<bool, String> {
    let oid: Sha1Oid = tree_hex.parse().map_err(|_| "bad tree hex".to_string())?;
    let obj = store.get(&oid).map_err(|e| e.to_string())?;
    if obj.kind != ObjectKind::Tree {
        return Ok(false);
    }
    let tree = gix::objs::TreeRef::from_bytes(obj.body(), gix::hash::Kind::Sha1)
        .map_err(|e| e.to_string())?;
    if !prefix.is_empty() && tree.entries.is_empty() {
        return Ok(false);
    }
    for entry in &tree.entries {
        let Ok(name) = std::str::from_utf8(entry.filename) else {
            return Ok(false);
        };
        let rel = if prefix.is_empty() {
            name.to_string()
        } else {
            format!("{prefix}/{name}")
        };
        if rel.len() > 255 {
            return Ok(false);
        }
        let child_hex = entry.oid.to_string();
        if entry.mode.is_tree() {
            if !seed_workspace_tree(store, workspace_id, &child_hex, &rel)? {
                return Ok(false);
            }
        } else {
            let mode_str = match entry.mode.kind() {
                gix::objs::tree::EntryKind::Blob => "100644",
                gix::objs::tree::EntryKind::BlobExecutable => "100755",
                gix::objs::tree::EntryKind::Link => "120000",
                gix::objs::tree::EntryKind::Commit => "160000",
                gix::objs::tree::EntryKind::Tree => unreachable!(),
            };
            let leaf_oid: Sha1Oid = child_hex.parse().map_err(|_| "bad leaf oid".to_string())?;
            store
                .workspace_put_leaf(workspace_id, &rel, mode_str, &leaf_oid)
                .map_err(|e| e.to_string())?;
        }
    }
    Ok(true)
}

fn walk_disk_usage(root: &Path) -> (u64, u64, u64) {
    let mut apparent_bytes = 0u64;
    let mut physical_ext4_bytes = 0u64;
    let mut inodes = 0u64;
    let Ok(meta) = fs::symlink_metadata(root) else {
        return (0, 0, 0);
    };
    inodes += 1;
    physical_ext4_bytes += meta.blocks() * 512;
    if meta.is_file() {
        apparent_bytes += meta.len();
    } else if meta.is_dir() {
        if let Ok(entries) = fs::read_dir(root) {
            for entry in entries.flatten() {
                let (a, p, i) = walk_disk_usage(&entry.path());
                apparent_bytes += a;
                physical_ext4_bytes += p;
                inodes += i;
            }
        }
    }
    (apparent_bytes, physical_ext4_bytes, inodes)
}

fn count_loose_object_files(objects_dir: &Path) -> u64 {
    let mut count = 0u64;
    let Ok(entries) = fs::read_dir(objects_dir) else {
        return 0;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(s) = name.to_str() else { continue };
        if s.len() == 2 && s.bytes().all(|b| b.is_ascii_hexdigit()) {
            if let Ok(sub) = fs::read_dir(entry.path()) {
                for f in sub.flatten() {
                    if f.path().is_file() {
                        count += 1;
                    }
                }
            }
        }
    }
    count
}

pub(crate) fn metrics_endpoint(config: &crate::Config) -> Vec<u8> {
    let git_dir = Path::new(&config.git_dir);
    let objects_dir = git_dir.join("objects");
    let loose_files = count_loose_object_files(&objects_dir);
    let (obj_apparent, obj_phys, obj_inodes) = walk_disk_usage(&objects_dir);
    let (slab_apparent, slab_phys, slab_inodes) = match &config.rocaos {
        Some(r) => walk_disk_usage(&r.slab_dir),
        None => (0, 0, 0),
    };
    let m = &config.metrics;
    let json = serde_json::json!({
        "storage_backend": if config.rocaos.is_some() { "rocaos" } else { "loose" },
        "packet_plane_udp": config.rocaos.as_ref().and_then(|r| r.udp_addr).map(|a| a.to_string()),
        "loose_object_files": loose_files,
        "git_objects_dir": {
            "apparent_bytes": obj_apparent,
            "physical_ext4_bytes": obj_phys,
            "inodes": obj_inodes,
        },
        "rocaos_slabs_dir": {
            "apparent_bytes": slab_apparent,
            "physical_ext4_bytes": slab_phys,
            "inodes": slab_inodes,
        },
        "http_object": {
            "gets": m.http_object_gets.load(Ordering::Relaxed),
            "heads": m.http_object_heads.load(Ordering::Relaxed),
            "posts": m.http_object_posts.load(Ordering::Relaxed),
            "bytes_in": m.http_object_bytes_in.load(Ordering::Relaxed),
            "bytes_out": m.http_object_bytes_out.load(Ordering::Relaxed),
        },
        "phase5_packet_plane": {
            "udp_datagrams_rx": m.udp_datagrams_rx.load(Ordering::Relaxed),
            "udp_wire_bytes_rx": m.udp_wire_bytes_rx.load(Ordering::Relaxed),
            "udp_wire_bytes_tx": m.udp_wire_bytes_tx.load(Ordering::Relaxed),
            "max_udp_datagram_bytes": m.max_udp_datagram_bytes.load(Ordering::Relaxed),
            "uv_put_applied": m.uv_put_applied.load(Ordering::Relaxed),
            "uv_delta_put_applied": m.uv_delta_put_applied.load(Ordering::Relaxed),
            "uv_delete_applied": m.uv_delete_applied.load(Ordering::Relaxed),
            "uv_seal_checkpoints": m.uv_seal_checkpoints.load(Ordering::Relaxed),
            "uv_mount_trees": m.uv_mount_trees.load(Ordering::Relaxed),
            "uv_raw_objects": m.uv_raw_objects.load(Ordering::Relaxed),
            "cornet_fenced_or_rejected": m.cornet_fenced_or_rejected.load(Ordering::Relaxed),
        }
    });
    let mut out = serde_json::to_vec_pretty(&json).unwrap_or_default();
    out.push(b'\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(
            blob_obj.data.as_slice(),
            b"hello from RoCAOS slab into caosd gix!\n"
        );
        let _ = fs::remove_dir_all(&tmp);
    }
}
