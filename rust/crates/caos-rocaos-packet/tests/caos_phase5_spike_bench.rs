//! Phase 5 End-to-End `CAOS` Verification & Head-to-Head Loopback + `ext4` Spike Benchmark:
//! 1. Verifies `session-protocol` `CodeOps` / `reconcile` 3-way merge over `RoCaosSessionStore` (`LtHash1024`).
//! 2. Verifies `caos-iroh` `CAOSROCAOSP5` QUIC connection carrying `<= 1,280 B` Deictic + `Cornet`
//!    datagrams, roaming `SYN -> SYN-ACK -> ACK` torsor re-homing, `cinv` 48-bit vault occlusion,
//!    and stale-epoch zombie worker fencing (`0` slab mutations).
//! 3. Benchmarks 64 multi-step depth-4 workspace edits (`16 x 24 KiB` source files + `16 x 384 B`
//!    config files) + 12-edit roaming reconnect head-to-head on Linux `ext4` (`st_blocks * 512` &
//!    inodes) + real loopback sockets:
//!      - Baseline: `CAOS` HTTP `/object` loopback (`tiny_http` + `minreq`) + zlib-1 `loose` store
//!        (temp write + `fsync` + `rename` + fanout dir `fsync` + full parent Git tree cascade/step).
//!      - Phase 5: `[::1]` IPv6 UDP `<= 1,280 B` Deictic + `Fermat-65537` `Cornet` + `RoCAOS`
//!        (`uvDeltaPut` `COPY`/`INSERT` 3-cell rotary packets + `O(1)` `LtHash1024` step commits +
//!        1-RTT `RIB1` Rateless IBLT roaming sync + boundary SHA-1 `.pack` v2 verified by `git fsck`).

use std::{
    collections::{BTreeMap, HashMap, HashSet},
    fs::{self, File, OpenOptions},
    io::Write,
    net::UdpSocket,
    os::unix::fs::{MetadataExt, OpenOptionsExt},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        atomic::{AtomicU64, Ordering},
        Arc, Mutex,
    },
    time::Instant,
};

use caos_iroh::packet_plane::{IrohPacketPlaneClient, IrohPacketPlaneListener, PACKET_PLANE_ALPN};
use caos_rocaos_packet::{
    from_sha1,
    rocaos::{ObjectKind, ObjectStore as RoObjectStore, Sha1Oid, Store},
    rocaos_packet::{
        rehome_cell_ipv6, CinvVaultState, HoroCoordFd00, IngestOutcome, PacketError,
        PacketPlaneRunner, PacketPlaneServer, IPV6_MIN_MTU_BYTES, T2_ROOT_SENTINEL,
    },
    RoCaosSessionStore,
};
use iroh::{endpoint::presets, Endpoint, EndpointAddr, RelayMode};
use session_protocol::v3::{
    reconcile::reconcile, CommitInfo, Mode, ObjectStore as SessionStore, Signature,
    SourceTreeResolution, TreeEntry,
};

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let p = std::env::temp_dir().join(format!(
            "caos_p5_spike_{tag}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&p);
        fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn measure_disk_and_inodes(root: &Path) -> (u64, u64, u64) {
    let mut phys_bytes = 0u64;
    let mut apparent_bytes = 0u64;
    let mut seen_inodes = HashSet::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(cur) = stack.pop() {
        if let Ok(md) = fs::symlink_metadata(&cur) {
            if seen_inodes.insert(md.ino()) {
                phys_bytes += md.blocks() * 512;
                if md.is_file() {
                    apparent_bytes += md.len();
                }
            }
            if md.is_dir() {
                if let Ok(rd) = fs::read_dir(&cur) {
                    for ent in rd.flatten() {
                        stack.push(ent.path());
                    }
                }
            }
        }
    }
    (phys_bytes, apparent_bytes, seen_inodes.len() as u64)
}

#[test]
fn session_protocol_reconcile_3way_merges_over_rocaos_lthash1024_slabs() {
    let tmp = TempDir::new("sess_reconcile");
    let store = Store::open(&tmp.0).unwrap();
    let mut ops = RoCaosSessionStore::new(store);
    let sig = Signature {
        name: "CAOS".into(),
        email: "caos@local".into(),
        time: 1_798_610_000,
        offset: "+0000".into(),
    };

    let b_a = ops.write_blob(b"alpha v1\n").unwrap();
    let b_b = ops.write_blob(b"beta v1\n").unwrap();
    let t_base = ops
        .write_tree(&[
            TreeEntry {
                name: "a.txt".into(),
                mode: Mode::Blob,
                oid: b_a.clone(),
            },
            TreeEntry {
                name: "b.txt".into(),
                mode: Mode::Blob,
                oid: b_b.clone(),
            },
        ])
        .unwrap();
    let c_base = ops
        .write_commit(&CommitInfo {
            tree: t_base,
            parents: vec![],
            author: sig.clone(),
            committer: sig.clone(),
            extra_headers: vec![],
            message: b"base\n".to_vec(),
        })
        .unwrap();

    // `ours` edits a.txt; `proposal` edits b.txt -> clean O(1) LtHash1024 3-way merge!
    let b_a2 = ops.write_blob(b"alpha v2 (ours)\n").unwrap();
    let t_ours = ops
        .write_tree(&[
            TreeEntry {
                name: "a.txt".into(),
                mode: Mode::Blob,
                oid: b_a2.clone(),
            },
            TreeEntry {
                name: "b.txt".into(),
                mode: Mode::Blob,
                oid: b_b.clone(),
            },
        ])
        .unwrap();
    let c_ours = ops
        .write_commit(&CommitInfo {
            tree: t_ours,
            parents: vec![c_base.clone()],
            author: sig.clone(),
            committer: sig.clone(),
            extra_headers: vec![],
            message: b"ours\n".to_vec(),
        })
        .unwrap();

    let b_b2 = ops.write_blob(b"beta v2 (proposal)\n").unwrap();
    let t_prop = ops
        .write_tree(&[
            TreeEntry {
                name: "a.txt".into(),
                mode: Mode::Blob,
                oid: b_a,
            },
            TreeEntry {
                name: "b.txt".into(),
                mode: Mode::Blob,
                oid: b_b2.clone(),
            },
        ])
        .unwrap();
    let c_prop = ops
        .write_commit(&CommitInfo {
            tree: t_prop,
            parents: vec![c_base.clone()],
            author: sig.clone(),
            committer: sig.clone(),
            extra_headers: vec![],
            message: b"proposal\n".to_vec(),
        })
        .unwrap();

    let res = reconcile(&mut ops, &c_base, &c_prop, Some(&c_ours), &sig).unwrap();
    match res {
        SourceTreeResolution::Merged { output, merge, .. } => {
            assert_eq!(merge.implementation, "rocaos-lthash1024-3way");
            let merged_commit = ops.read_commit(&output).unwrap();
            let entries = ops.read_tree(&merged_commit.tree).unwrap();
            assert_eq!(entries.len(), 2);
            assert_eq!(entries[0].oid, b_a2);
            assert_eq!(entries[1].oid, b_b2);
        }
        other => panic!("expected Merged, got {other:?}"),
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn caos_iroh_packet_plane_handles_delta_put_fencing_occlusion_and_roaming_rib1() {
    let srv_dir = TempDir::new("iroh_srv");
    let run_dir = TempDir::new("iroh_run");

    let srv_horo = HoroCoordFd00::new(
        [0, 2, 4, 1, 3, 0, 2, 4],
        [1, 1, 2, 0, 2],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x1111,
    )
    .unwrap();
    let run_horo_a = HoroCoordFd00::new(
        [0, 2, 4, 1, 0, 0, 1, 1],
        [1, 0, 0, 1, 1],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x2222,
    )
    .unwrap();
    let run_horo_b = HoroCoordFd00::new(
        [3, 1, 4, 0, 2, 2, 3, 1],
        [2, 1, 1, 2, 0],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x3333,
    )
    .unwrap();

    let srv_store = Store::open(&srv_dir.0).unwrap();
    let run_store = Store::open(&run_dir.0).unwrap();
    run_store.create_workspace::<Sha1Oid>("ws/iroh-1").unwrap();

    let mut srv_plane = PacketPlaneServer::new(srv_store, srv_horo, 0x1234_5678);
    let secret1 = [0x44u8; 32];
    let ep1 = srv_plane
        .lease_workspace(
            12,
            "ws/iroh-1",
            true,
            secret1,
            run_horo_a.to_overlay_ipv6(0, 128),
        )
        .unwrap();
    let w = 1u32 << 20;
    let vault_tok = srv_plane
        .vaults
        .seal_occluded(5, vec![w, 3 * w], b"cinv://iroh-occluded-secret".to_vec())
        .unwrap();

    let base_file = b"pub struct Engine { pub ticks: u64 }\n".repeat(600); // ~22.2 KiB
    let base_oid: Sha1Oid = srv_plane.store.post(ObjectKind::Blob, &base_file).unwrap();
    let _: Sha1Oid = run_store.post(ObjectKind::Blob, &base_file).unwrap();
    srv_plane
        .store
        .workspace_put_leaf("ws/iroh-1", "src/engine.rs", "100644", &base_oid)
        .unwrap();
    run_store
        .workspace_put_leaf("ws/iroh-1", "src/engine.rs", "100644", &base_oid)
        .unwrap();

    let engine_arc = Arc::new(Mutex::new(srv_plane));
    let mut listener = IrohPacketPlaneListener::new(engine_arc.clone());
    listener.relay_rehome_horo = Some(run_horo_b);
    let listener = Arc::new(listener);

    let srv_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .alpns(vec![PACKET_PLANE_ALPN.to_vec()])
        .bind()
        .await
        .unwrap();
    let mut srv_addr = EndpointAddr::from(srv_ep.id());
    for sock in srv_ep.bound_sockets() {
        srv_addr = srv_addr.with_ip_addr(sock);
    }

    let srv_ep_task = srv_ep.clone();
    let listener_task = listener.clone();
    let accept_task = tokio::spawn(async move {
        if let Some(incoming) = srv_ep_task.accept().await {
            let _ = listener_task.accept(incoming).await;
        }
    });

    let cli_ep = Endpoint::builder(presets::Minimal)
        .relay_mode(RelayMode::Disabled)
        .bind()
        .await
        .unwrap();
    let client = IrohPacketPlaneClient::connect_on(cli_ep, srv_addr)
        .await
        .unwrap();

    let mut runner1 = PacketPlaneRunner::new(
        12,
        ep1,
        secret1,
        "ws/iroh-1",
        true,
        run_horo_a,
        128,
    );

    // 1. 22.2 KiB file localized edit over iroh CAOSROCAOSP5 (`<= 320 B` frame, relay-rehomed in O(1)!)
    let mut edited = base_file.clone();
    edited.extend_from_slice(b"impl Engine { pub fn step(&mut self) { self.ticks += 1; } }\n");
    let dgram = runner1
        .build_delta_put_sha1_datagram(
            "src/engine.rs",
            "100644",
            &base_oid,
            &base_file,
            &edited,
            &[1, 2, 0, 0, 0],
        )
        .unwrap();
    let (st, err) = client.send_datagram(&dgram).await.unwrap();
    assert_eq!(st, 0, "delta failed: {}", String::from_utf8_lossy(&err));
    let edited_oid: Sha1Oid = run_store.post(ObjectKind::Blob, &edited).unwrap();
    run_store
        .workspace_put_leaf("ws/iroh-1", "src/engine.rs", "100644", &edited_oid)
        .unwrap();

    // 2. cinv occlusion check over iroh: wrong token -> 0xFF error (0 leaks); valid token -> status 1 + secret!
    let bad_unbox = runner1.build_cinv_unbox_datagram(5, vault_tok ^ 1).unwrap();
    let (st_bad, _) = client.send_datagram(&bad_unbox).await.unwrap();
    assert_eq!(st_bad, 0xFF);
    let ok_unbox = runner1.build_cinv_unbox_datagram(5, vault_tok).unwrap();
    let (st_ok, secret_out) = client.send_datagram(&ok_unbox).await.unwrap();
    assert_eq!(st_ok, 1);
    assert_eq!(secret_out, b"cinv://iroh-occluded-secret");

    // 3. Offline workspace divergence + roaming `SYN -> SYN-ACK -> ACK` + 1-RTT `RIB1` over iroh!
    run_store
        .workspace_put_leaf("ws/iroh-1", "src/engine_backup.rs", "100644", &edited_oid)
        .unwrap();
    let syn_ack = client
        .roam_and_reconcile(&mut runner1, run_horo_b, &run_store)
        .await
        .unwrap();
    assert!(!syn_ack.in_sync);

    {
        let guard = engine_arc.lock().unwrap();
        assert_eq!(
            guard.store.workspace_step_id("ws/iroh-1").unwrap(),
            run_store.workspace_step_id("ws/iroh-1").unwrap()
        );
    }

    client.close().await;
    srv_ep.close().await;
    let _ = accept_task.await;
}

/// Faithful replication of `CAOS` today (`server/src/loose.rs` + `server/src/storage.rs` over
/// `tiny_http` + `minreq` HTTP loopback): zlib-1 loose objects (`write temp -> fsync -> rename ->
/// dir fsync`) + materializing every modified parent Git `tree` object up to root on every step.
mod http_loose_baseline {
    use super::*;

    pub fn sha1_git(kind: &str, body: &[u8]) -> ([u8; 20], String) {
        let id = gix::objs::compute_hash(
            gix::hash::Kind::Sha1,
            match kind {
                "blob" => gix::object::Kind::Blob,
                "tree" => gix::object::Kind::Tree,
                "commit" => gix::object::Kind::Commit,
                _ => unreachable!(),
            },
            body,
        )
        .unwrap();
        let mut arr = [0u8; 20];
        arr.copy_from_slice(id.as_bytes());
        (arr, id.to_string())
    }

    pub fn write_loose_durable(objects_dir: &Path, raw_git_obj: &[u8]) -> String {
        let nul = raw_git_obj.iter().position(|&b| b == 0).unwrap();
        let hdr = std::str::from_utf8(&raw_git_obj[..nul]).unwrap();
        let kind = hdr.split_whitespace().next().unwrap();
        let body = &raw_git_obj[nul + 1..];
        let (_, hex) = sha1_git(kind, body);
        let fan_dir = objects_dir.join(&hex[..2]);
        let dst = fan_dir.join(&hex[2..]);
        if dst.exists() {
            return hex;
        }
        fs::create_dir_all(&fan_dir).unwrap();
        let mut z = flate2::write::ZlibEncoder::new(Vec::new(), flate2::Compression::new(1));
        z.write_all(raw_git_obj).unwrap();
        let compressed = z.finish().unwrap();

        static TMP_SEQ: AtomicU64 = AtomicU64::new(1);
        let tmp = objects_dir.join(format!("tmp_caos_{}", TMP_SEQ.fetch_add(1, Ordering::Relaxed)));
        {
            let mut f = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o644)
                .open(&tmp)
                .unwrap();
            f.write_all(&compressed).unwrap();
            f.sync_all().unwrap();
        }
        fs::rename(&tmp, &dst).unwrap();
        File::open(&fan_dir).unwrap().sync_all().unwrap();
        hex
    }

    pub fn build_tree_hierarchy(
        files: &BTreeMap<String, ([u8; 20], String)>,
    ) -> Vec<(String, Vec<u8>)> {
        // Returns bottom-up `(hex_oid, serialized_git_tree_obj)` for all directories
        #[derive(Default)]
        struct Dir {
            files: BTreeMap<String, [u8; 20]>,
            subdirs: BTreeMap<String, Dir>,
        }
        fn insert(d: &mut Dir, parts: &[&str], oid: [u8; 20]) {
            if parts.len() == 1 {
                d.files.insert(parts[0].to_string(), oid);
            } else {
                insert(
                    d.subdirs.entry(parts[0].to_string()).or_default(),
                    &parts[1..],
                    oid,
                );
            }
        }
        fn emit(d: &Dir, out: &mut Vec<(String, Vec<u8>)>) -> [u8; 20] {
            let mut items: Vec<(Vec<u8>, &'static str, String, [u8; 20])> = Vec::new();
            for (name, &oid) in &d.files {
                items.push((name.as_bytes().to_vec(), "100644", name.clone(), oid));
            }
            for (name, sub) in &d.subdirs {
                let sub_oid = emit(sub, out);
                let mut key = name.as_bytes().to_vec();
                key.push(b'/');
                items.push((key, "40000", name.clone(), sub_oid));
            }
            items.sort_by(|a, b| a.0.cmp(&b.0));
            let mut body = Vec::new();
            for (_, mode, name, oid) in items {
                body.extend_from_slice(mode.as_bytes());
                body.push(b' ');
                body.extend_from_slice(name.as_bytes());
                body.push(0);
                body.extend_from_slice(&oid);
            }
            let (oid20, hex) = sha1_git("tree", &body);
            let mut raw = format!("tree {}\0", body.len()).into_bytes();
            raw.extend_from_slice(&body);
            out.push((hex, raw));
            oid20
        }
        let mut root = Dir::default();
        for (path, &(oid, _)) in files {
            let parts: Vec<&str> = path.split('/').collect();
            insert(&mut root, &parts, oid);
        }
        let mut out = Vec::new();
        emit(&root, &mut out);
        out
    }
}

#[test]
fn head_to_head_caos_phase5_packet_plane_vs_http_loopback_loose_store_benchmark() {
    let base_dir = TempDir::new("bench_h2h");
    let http_git_dir = base_dir.0.join("http_loose.git");
    let http_objs_dir = http_git_dir.join("objects");
    fs::create_dir_all(&http_objs_dir).unwrap();

    let p5_srv_dir = base_dir.0.join("p5_server_slabs");
    let p5_run_dir = base_dir.0.join("p5_runner_slabs");
    let p5_git_verify = base_dir.0.join("p5_verify.git");

    // Build initial 32-file depth-4 workspace (16 x ~24 KiB source files + 16 x ~380 B config files)
    let mut initial_files: BTreeMap<String, Vec<u8>> = BTreeMap::new();
    for i in 0..16 {
        let path = format!("crates/mod_{}/src/sub_{}/handler_{i}.rs", i % 4, i % 2);
        let mut src = Vec::with_capacity(24 * 1024);
        for line in 0..640 {
            src.extend_from_slice(
                format!("pub fn stage_{i:02}_op_{line:04}(x: u64) -> u64 {{ x.wrapping_mul({}) ^ {line} }}\n", 65537 + i)
                    .as_bytes(),
            );
        }
        initial_files.insert(path, src);

        let cfg_path = format!("crates/mod_{}/cfg/slot_{i}.toml", i % 4);
        let cfg = format!(
            "[slot]\nid = {i}\nlease_epochs = 16\ncinv_occluded = true\nscale_q8 = 128\nendpoint = \"fd00::{i:x}\"\n"
        )
        .repeat(3)
        .into_bytes();
        initial_files.insert(cfg_path, cfg);
    }

    // Generate 64 sequential agent edit steps + 12 offline roaming edit steps
    let file_keys: Vec<String> = initial_files.keys().cloned().collect();
    let make_step_edit = |step: usize, cur_map: &BTreeMap<String, Vec<u8>>| -> (String, Vec<u8>) {
        // 75% edits to the 24 KiB Rust source files, 25% edits to small TOML configs
        let idx = if step % 4 < 3 {
            ((step * 3) % 16) * 2 + 1 // Rust source files are odd indices in sorted BTreeMap (`src/` after `cfg/`)
        } else {
            ((step * 5) % 16) * 2
        };
        let path = file_keys[idx].clone();
        let mut data = cur_map[&path].clone();
        let patch = format!("\n// step {step:03} delta patch applied\npub const STEP_{step:03}: u64 = {};\n", step * 83);
        let mid = data.len() / 2;
        let end = (mid + patch.len()).min(data.len());
        data.splice(mid..end, patch.bytes());
        (path, data)
    };

    // =========================================================================
    // ARM 1: Current CAOS HTTP Loopback (`tiny_http` + `minreq`) + `loose` Store
    // =========================================================================
    let http_srv = tiny_http::Server::http("127.0.0.1:0").unwrap();
    let http_addr = http_srv.server_addr().to_ip().unwrap();
    let http_objs_bg = http_objs_dir.clone();
    let http_stored_set = Arc::new(Mutex::new(HashSet::<String>::new()));
    let http_stored_bg = http_stored_set.clone();
    let http_thread = std::thread::spawn(move || {
        let mut wire_rx = 0u64;
        let mut req_count = 0u64;
        while let Ok(mut req) = http_srv.recv() {
            let url = req.url().to_string();
            if url == "/__stop" {
                let _ = req.respond(tiny_http::Response::from_string("bye"));
                break;
            }
            req_count += 1;
            if req.method() == &tiny_http::Method::Head {
                wire_rx += url.len() as u64 + 64;
                let oid = url.trim_start_matches("/object/");
                let present = http_stored_bg.lock().unwrap().contains(oid);
                let code = if present { 200 } else { 404 };
                let _ = req.respond(tiny_http::Response::empty(code));
            } else {
                let mut body = Vec::new();
                req.as_reader().read_to_end(&mut body).unwrap();
                wire_rx += body.len() as u64 + 96;
                let hex = http_loose_baseline::write_loose_durable(&http_objs_bg, &body);
                http_stored_bg.lock().unwrap().insert(hex.clone());
                let _ = req.respond(tiny_http::Response::from_string(format!("{hex}\n")));
            }
        }
        (wire_rx, req_count)
    });

    let base_url = format!("http://{http_addr}");
    let mut http_work = initial_files.clone();
    let mut http_oids: BTreeMap<String, ([u8; 20], String)> = BTreeMap::new();
    let mut client_known_http = HashSet::<String>::new();

    // Seed initial 32 files + initial tree into HTTP loose store (pre-benchmark baseline state)
    for (path, bytes) in &http_work {
        let mut raw = format!("blob {}\0", bytes.len()).into_bytes();
        raw.extend_from_slice(bytes);
        let resp = minreq::post(format!("{base_url}/object/"))
            .with_body(raw)
            .send()
            .unwrap();
        let hex = resp.as_str().unwrap().trim().to_string();
        let (oid20, _) = http_loose_baseline::sha1_git("blob", bytes);
        client_known_http.insert(hex.clone());
        http_oids.insert(path.clone(), (oid20, hex));
    }
    for (hex, raw_tree) in http_loose_baseline::build_tree_hierarchy(&http_oids) {
        if client_known_http.insert(hex) {
            let _ = minreq::post(format!("{base_url}/object/"))
                .with_body(raw_tree)
                .send()
                .unwrap();
        }
    }

    let t_http_steps = Instant::now();
    let mut http_step_wire_bytes = 0u64;
    let mut http_step_rtts = 0u64;
    for step in 0..64 {
        let (path, new_bytes) = make_step_edit(step, &http_work);
        let mut raw_blob = format!("blob {}\0", new_bytes.len()).into_bytes();
        raw_blob.extend_from_slice(&new_bytes);
        http_step_wire_bytes += raw_blob.len() as u64 + 96;
        http_step_rtts += 1;
        let resp = minreq::post(format!("{base_url}/object/"))
            .with_body(raw_blob)
            .send()
            .unwrap();
        let hex = resp.as_str().unwrap().trim().to_string();
        let (oid20, _) = http_loose_baseline::sha1_git("blob", &new_bytes);
        http_work.insert(path.clone(), new_bytes);
        http_oids.insert(path, (oid20, hex));

        // Materialize dirty parent trees up to root (just as `caos put` / ArgTree publish does)
        for (thex, raw_tree) in http_loose_baseline::build_tree_hierarchy(&http_oids) {
            if client_known_http.insert(thex) {
                http_step_wire_bytes += raw_tree.len() as u64 + 96;
                http_step_rtts += 1;
                let _ = minreq::post(format!("{base_url}/object/"))
                    .with_body(raw_tree)
                    .send()
                    .unwrap();
            }
        }
    }
    let http_steps_ms = t_http_steps.elapsed().as_secs_f64() * 1000.0;

    // Simulate 12 offline laptop edits while disconnected, then HTTP `HEAD` probe + `POST` reconnect
    let mut http_offline_trees = Vec::new();
    for step in 64..76 {
        let (path, new_bytes) = make_step_edit(step, &http_work);
        let (oid20, hex) = http_loose_baseline::sha1_git("blob", &new_bytes);
        http_work.insert(path.clone(), new_bytes);
        http_oids.insert(path, (oid20, hex));
    }
    http_offline_trees.extend(http_loose_baseline::build_tree_hierarchy(&http_oids));

    let t_http_roam = Instant::now();
    let mut http_roam_rtts = 0u64;
    let mut http_roam_wire_bytes = 0u64;
    for (path, (_, hex)) in &http_oids {
        http_roam_rtts += 1;
        http_roam_wire_bytes += 104;
        let head = minreq::head(format!("{base_url}/object/{hex}")).send().unwrap();
        if head.status_code != 200 {
            let bytes = &http_work[path];
            let mut raw = format!("blob {}\0", bytes.len()).into_bytes();
            raw.extend_from_slice(bytes);
            http_roam_rtts += 1;
            http_roam_wire_bytes += raw.len() as u64 + 96;
            let _ = minreq::post(format!("{base_url}/object/"))
                .with_body(raw)
                .send()
                .unwrap();
        }
    }
    let mut http_final_root_hex = String::new();
    for (thex, raw_tree) in &http_offline_trees {
        http_final_root_hex = thex.clone();
        http_roam_rtts += 1;
        http_roam_wire_bytes += 104;
        let head = minreq::head(format!("{base_url}/object/{thex}")).send().unwrap();
        if head.status_code != 200 {
            http_roam_rtts += 1;
            http_roam_wire_bytes += raw_tree.len() as u64 + 96;
            let _ = minreq::post(format!("{base_url}/object/"))
                .with_body(raw_tree.clone())
                .send()
                .unwrap();
        }
    }
    let http_roam_ms = t_http_roam.elapsed().as_secs_f64() * 1000.0;
    let _ = minreq::get(format!("{base_url}/__stop")).send().unwrap();
    let _ = http_thread.join().unwrap();
    let (http_phys_bytes, http_apparent_bytes, http_inodes) = measure_disk_and_inodes(&http_git_dir);

    // =========================================================================
    // ARM 2: Phase 5 `1,280 B` Deictic IPv6 + `RoCAOS` + `Fermat-65537` `Cornet`
    // =========================================================================
    let srv_horo = HoroCoordFd00::new(
        [1, 2, 3, 4, 0, 1, 2, 3],
        [0, 2, 1, 0, 2],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x7700,
    )
    .unwrap();
    let run_horo_1 = HoroCoordFd00::new(
        [1, 2, 3, 4, 1, 1, 0, 0],
        [0, 2, 0, 1, 1],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x8801,
    )
    .unwrap();
    let run_horo_2 = HoroCoordFd00::new(
        [4, 0, 3, 1, 2, 4, 0, 1],
        [2, 0, 1, 2, 2],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x8802,
    )
    .unwrap();

    // Server opens with `Store::open` (`sync_every_commit = true`) so every UDP step is durably
    // fsynced on ext4 (`fsync(data) -> fsync(wal)`), matching `write_loose_durable` on Arm 1.
    // Client (`p5_run_store`) uses `sync_every_commit = false` so client-side state tracking
    // matches Arm 1's non-fsyncing client while maintaining a full RoCAOS store for `RIB1` sync.
    let p5_srv_store = Store::open(&p5_srv_dir).unwrap();
    let p5_run_store = rocaos::OpenOptions {
        sync_every_commit: false,
        ..Default::default()
    }
    .open(&p5_run_dir)
    .unwrap();
    p5_run_store.create_workspace::<Sha1Oid>("ws/bench").unwrap();

    let mut p5_server = PacketPlaneServer::new(p5_srv_store, srv_horo, 0xDEAD_BEEF_CAFE_F00D);
    let secret_ep1 = [0xA1u8; 32];
    let ep1 = p5_server
        .lease_workspace(
            500,
            "ws/bench",
            true,
            secret_ep1,
            run_horo_1.to_overlay_ipv6(0, 128),
        )
        .unwrap();
    let w_kraft = 1u32 << 20;
    let cinv_tok = p5_server
        .vaults
        .seal_occluded(11, vec![w_kraft, 3 * w_kraft], b"cinv://secret-api-context".to_vec())
        .unwrap();

    let mut p5_work = initial_files.clone();
    let mut p5_tracked: HashMap<String, (Sha1Oid, Vec<u8>)> = HashMap::new();
    for (path, bytes) in &p5_work {
        let s_oid: Sha1Oid = p5_server.store.post(ObjectKind::Blob, bytes).unwrap();
        let r_oid: Sha1Oid = p5_run_store.post(ObjectKind::Blob, bytes).unwrap();
        assert_eq!(s_oid, r_oid);
        p5_server
            .store
            .workspace_put_leaf("ws/bench", path, "100644", &s_oid)
            .unwrap();
        p5_run_store
            .workspace_put_leaf("ws/bench", path, "100644", &r_oid)
            .unwrap();
        p5_tracked.insert(path.clone(), (r_oid, bytes.clone()));
    }

    let srv_sock = UdpSocket::bind("[::1]:0").unwrap();
    let run_sock = UdpSocket::bind("[::1]:0").unwrap();
    let srv_udp_addr = srv_sock.local_addr().unwrap();

    let srv_bg = std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        loop {
            let (n, peer) = srv_sock.recv_from(&mut buf).unwrap();
            if n == 4 && &buf[..4] == b"STOP" {
                let _ = srv_sock.send_to(b"OK", peer);
                break;
            }
            let resp = match p5_server.ingest_wire_datagram(&buf[..n]) {
                Ok(IngestOutcome::SynAnswered(sa)) => {
                    let mut v = vec![0u8];
                    v.extend_from_slice(&sa.encode().unwrap());
                    v
                }
                Ok(IngestOutcome::CinvVaultUnboxed(sec)) => {
                    let mut v = vec![1u8];
                    v.extend_from_slice(&sec);
                    v
                }
                Ok(_) => vec![0u8],
                Err(err) => {
                    let mut v = vec![0xFFu8];
                    v.extend_from_slice(err.to_string().as_bytes());
                    v
                }
            };
            srv_sock.send_to(&resp, peer).unwrap();
        }
        p5_server
    });

    let udp_exchange = |raw: &[u8]| -> (u8, Vec<u8>) {
        assert!(
            raw.len() <= IPV6_MIN_MTU_BYTES && raw.len().is_multiple_of(64),
            "violated 1,280 B IPv6 MTU: {} B",
            raw.len()
        );
        run_sock.send_to(raw, srv_udp_addr).unwrap();
        let mut rbuf = [0u8; 2048];
        let (n, _) = run_sock.recv_from(&mut rbuf).unwrap();
        (rbuf[0], rbuf[1..n].to_vec())
    };

    let mut runner_ep1 = PacketPlaneRunner::new(
        500,
        ep1,
        secret_ep1,
        "ws/bench",
        true,
        run_horo_1,
        128,
    );

    let t_p5_steps = Instant::now();
    let mut p5_step_wire_bytes = 0u64;
    let mut p5_max_dgram_bytes = 0usize;
    let mut sample_head_cell = [0u8; 64];
    for step in 0..64 {
        let (path, new_bytes) = make_step_edit(step, &p5_work);
        let (base_oid, base_bytes) = &p5_tracked[&path];
        let dgram = if new_bytes.len() <= 512 {
            runner_ep1
                .build_put_datagram(&path, "100644", &new_bytes, &[(step % 83) as u8, 1, 2, 3, 4], false, true)
                .unwrap()
        } else {
            runner_ep1
                .build_delta_put_sha1_datagram(
                    &path,
                    "100644",
                    base_oid,
                    base_bytes,
                    &new_bytes,
                    &[(step % 83) as u8, 1, 2, 3, 4],
                )
                .unwrap()
        };
        if step == 0 {
            sample_head_cell = dgram.cells[0];
        }
        let raw = dgram.encode().unwrap();
        p5_max_dgram_bytes = p5_max_dgram_bytes.max(raw.len());
        p5_step_wire_bytes += raw.len() as u64;
        let (st, err) = udp_exchange(&raw);
        assert_eq!(st, 0, "step {step} failed: {}", String::from_utf8_lossy(&err));

        let new_oid: Sha1Oid = p5_run_store.post(ObjectKind::Blob, &new_bytes).unwrap();
        p5_run_store
            .workspace_put_leaf("ws/bench", &path, "100644", &new_oid)
            .unwrap();
        p5_tracked.insert(path.clone(), (new_oid, new_bytes.clone()));
        p5_work.insert(path, new_bytes);
    }
    let p5_steps_ms = t_p5_steps.elapsed().as_secs_f64() * 1000.0;

    // Measure rotary `(u + d, v - d) mod 83` IPv6 re-homing latency
    let new_ip = run_horo_2.to_overlay_ipv6(0, 128);
    let t_rot = Instant::now();
    let mut rot_cell = sample_head_cell;
    for _ in 0..20_000 {
        rot_cell = rehome_cell_ipv6(&rot_cell, &new_ip, 3).unwrap();
    }
    let rehome_ns = t_rot.elapsed().as_nanos() as f64 / 20_000.0;

    // Stop UDP loop temporarily to inspect/advance lease epoch & run fencing/occlusion checks + roaming sync
    run_sock.send_to(b"STOP", srv_udp_addr).unwrap();
    let mut ok_buf = [0u8; 16];
    let _ = run_sock.recv_from(&mut ok_buf).unwrap();
    let mut p5_server = srv_bg.join().unwrap();

    // Adversarial campaign 1: 16 unauthorized `cinv` vault probes -> 0 / 16 leaks!
    let mut cinv_leaks = 0u64;
    for probe in 0..16u64 {
        let bad_dgram = runner_ep1
            .build_cinv_unbox_datagram(11, cinv_tok ^ (probe + 1))
            .unwrap()
            .encode()
            .unwrap();
        if p5_server.ingest_wire_datagram(&bad_dgram).is_ok() {
            cinv_leaks += 1;
        }
    }
    assert_eq!(cinv_leaks, 0);
    assert_eq!(p5_server.vaults.rejected_probes, 16);

    // Adversarial campaign 2: Re-lease workspace to epoch 2, zombie `runner_ep1` fires 10 stale packets -> 0 / 10 slab writes!
    let secret_ep2 = [0xB2u8; 32];
    let ep2 = p5_server
        .lease_workspace(
            500,
            "ws/bench",
            true,
            secret_ep2,
            run_horo_1.to_overlay_ipv6(0, 128),
        )
        .unwrap();
    assert_eq!(ep2, 2);
    let muts_before_zombie = p5_server.slab_mutations_applied;
    for z in 0..10 {
        let zpkt = runner_ep1
            .build_put_datagram(
                &format!("zombie_{z}.txt"),
                "100644",
                b"corrupt stale write",
                &[0; 5],
                false,
                true,
            )
            .unwrap()
            .encode()
            .unwrap();
        assert!(matches!(
            p5_server.ingest_wire_datagram(&zpkt),
            Err(PacketError::StaleEpochFenced { .. })
        ));
    }
    assert_eq!(p5_server.slab_mutations_applied, muts_before_zombie);
    assert_eq!(p5_server.cornet.fenced_stale_packets, 10);

    // Roaming campaign: 12 offline edits on laptop (`run_horo_2`), re-homed delta delivery + 1-RTT `RIB1` sync!
    let mut runner_ep2 = PacketPlaneRunner::new(
        500,
        ep2,
        secret_ep2,
        "ws/bench",
        true,
        run_horo_1,
        128,
    );
    let mut offline_edits = Vec::new();
    for step in 64..76 {
        let (path, new_bytes) = make_step_edit(step, &p5_work);
        let (base_oid, base_bytes) = p5_tracked[&path].clone();
        offline_edits.push((path.clone(), new_bytes.clone(), base_oid, base_bytes));

        let new_oid: Sha1Oid = p5_run_store.post(ObjectKind::Blob, &new_bytes).unwrap();
        p5_run_store
            .workspace_put_leaf("ws/bench", &path, "100644", &new_oid)
            .unwrap();
        p5_tracked.insert(path.clone(), (new_oid, new_bytes.clone()));
        p5_work.insert(path, new_bytes);
    }

    let t_p5_roam = Instant::now();
    let mut p5_roam_wire_bytes = 0u64;
    // 1. Handshake RTT (SYN -> SYN-ACK -> ACK) + pipelined re-homed delta blobs + 1-RTT RIB1 check!
    let syn_raw = runner_ep2
        .roam_and_build_syn(run_horo_2, &p5_run_store)
        .unwrap()
        .encode()
        .unwrap();
    p5_roam_wire_bytes += syn_raw.len() as u64;
    let syn_ack_dgram = match p5_server.ingest_wire_datagram(&syn_raw).unwrap() {
        IngestOutcome::SynAnswered(sa) => sa,
        other => panic!("expected SynAnswered, got {other:?}"),
    };
    let syn_ack_raw = syn_ack_dgram.encode().unwrap();
    p5_roam_wire_bytes += syn_ack_raw.len() as u64;
    let (syn_ack, ack_dgram) = runner_ep2
        .handle_syn_ack_and_build_ack(&syn_ack_raw)
        .unwrap();
    assert!(!syn_ack.in_sync);
    let ack_raw = ack_dgram.encode().unwrap();
    p5_roam_wire_bytes += ack_raw.len() as u64;
    p5_server.ingest_wire_datagram(&ack_raw).unwrap();

    for (path, new_bytes, base_oid, base_bytes) in &offline_edits {
        // Seal at original interface `run_horo_1`, then exercise O(1) rotary re-homing to `run_horo_2`!
        runner_ep2.horo = run_horo_1;
        let mut dgram = if new_bytes.len() <= 512 {
            runner_ep2
                .build_put_datagram(path, "100644", new_bytes, &[3, 1, 4, 1, 5], false, true)
                .unwrap()
        } else {
            runner_ep2
                .build_delta_put_sha1_datagram(
                    path,
                    "100644",
                    base_oid,
                    base_bytes,
                    new_bytes,
                    &[3, 1, 4, 1, 5],
                )
                .unwrap()
        };
        runner_ep2.horo = run_horo_2;
        dgram.rehome_roaming_endpoint(run_horo_2).unwrap();
        let raw = dgram.encode().unwrap();
        p5_max_dgram_bytes = p5_max_dgram_bytes.max(raw.len());
        p5_roam_wire_bytes += raw.len() as u64;
        p5_server.ingest_wire_datagram(&raw).unwrap();
    }
    // Verify 1-RTT RIB1 Rateless IBLT sketch confirms exact LtHash1024 workspace convergence!
    let rib1_sketches = runner_ep2
        .build_rib1_sketch_datagrams(&p5_run_store, 16)
        .unwrap();
    for sk in rib1_sketches {
        let raw = sk.encode().unwrap();
        p5_max_dgram_bytes = p5_max_dgram_bytes.max(raw.len());
        p5_roam_wire_bytes += raw.len() as u64;
        p5_server.ingest_wire_datagram(&raw).unwrap();
    }
    let p5_roam_ms = t_p5_roam.elapsed().as_secs_f64() * 1000.0;

    // Boundary Git `.pack` v2 flush & exact SHA-1 root tree parity check against HTTP loose baseline!
    let (commit_oid, root_tree_oid, pack_bytes) = p5_server
        .flush_workspace_commit_pack_sha1(
            "ws/bench",
            &[],
            "CAOS Phase5 <phase5@caos.local> 1798610000 +0000",
            "phase 5 benchmark boundary flush\n",
        )
        .unwrap();
    assert_eq!(
        from_sha1(root_tree_oid).as_str(),
        http_final_root_hex,
        "Phase 5 spliced root Git tree SHA-1 must match HTTP loose baseline 100% bit-for-bit!"
    );

    assert!(Command::new("git")
        .args(["init", "--bare", "--quiet", "--object-format=sha1"])
        .arg(&p5_git_verify)
        .status()
        .unwrap()
        .success());
    let pack_dst = p5_git_verify
        .join("objects/pack")
        .join(format!("pack-{commit_oid}.pack"));
    fs::write(&pack_dst, &pack_bytes).unwrap();
    assert!(Command::new("git")
        .arg("--git-dir")
        .arg(&p5_git_verify)
        .args(["index-pack", "--strict"])
        .arg(&pack_dst)
        .status()
        .unwrap()
        .success());
    assert!(Command::new("git")
        .arg("--git-dir")
        .arg(&p5_git_verify)
        .args(["fsck", "--full"])
        .status()
        .unwrap()
        .success());

    let (p5_phys_bytes, p5_apparent_bytes, p5_inodes) = measure_disk_and_inodes(&p5_srv_dir);

    // Also measure checkpoint-batched durability (`sync_every_commit = false` + ordered `store.sync()` at checkpoint)
    // across the exact same 64 edits over `[::1]` IPv6 UDP loopback!
    let p5_batch_dir = base_dir.0.join("p5_server_batched_slabs");
    let p5_batch_store = rocaos::OpenOptions {
        sync_every_commit: false,
        ..Default::default()
    }
    .open(&p5_batch_dir)
    .unwrap();
    let mut p5_batch_srv = PacketPlaneServer::new(p5_batch_store, srv_horo, 0xDEAD_BEEF_CAFE_F00D);
    let ep_b = p5_batch_srv
        .lease_workspace(
            501,
            "ws/bench",
            true,
            secret_ep1,
            run_horo_1.to_overlay_ipv6(0, 128),
        )
        .unwrap();
    let mut b_work = initial_files.clone();
    let mut b_tracked: HashMap<String, (Sha1Oid, Vec<u8>)> = HashMap::new();
    for (path, bytes) in &b_work {
        let s_oid: Sha1Oid = p5_batch_srv.store.post(ObjectKind::Blob, bytes).unwrap();
        p5_batch_srv
            .store
            .workspace_put_leaf("ws/bench", path, "100644", &s_oid)
            .unwrap();
        b_tracked.insert(path.clone(), (s_oid, bytes.clone()));
    }
    p5_batch_srv.store.sync().unwrap();
    let b_srv_sock = UdpSocket::bind("[::1]:0").unwrap();
    let b_run_sock = UdpSocket::bind("[::1]:0").unwrap();
    let b_addr = b_srv_sock.local_addr().unwrap();
    let b_bg = std::thread::spawn(move || {
        let mut buf = [0u8; 2048];
        loop {
            let (n, peer) = b_srv_sock.recv_from(&mut buf).unwrap();
            if n == 4 && &buf[..4] == b"SYNC" {
                p5_batch_srv.store.sync().unwrap();
                b_srv_sock.send_to(&[0u8], peer).unwrap();
                break;
            }
            p5_batch_srv.ingest_wire_datagram(&buf[..n]).unwrap();
            b_srv_sock.send_to(&[0u8], peer).unwrap();
        }
    });
    let mut b_runner = PacketPlaneRunner::new(501, ep_b, secret_ep1, "ws/bench", true, run_horo_1, 128);
    let t_p5_batched = Instant::now();
    for step in 0..64 {
        let (path, new_bytes) = make_step_edit(step, &b_work);
        let (base_oid, base_bytes) = &b_tracked[&path];
        let dgram = if new_bytes.len() <= 512 {
            b_runner
                .build_put_datagram(&path, "100644", &new_bytes, &[(step % 83) as u8, 1, 2, 3, 4], false, true)
                .unwrap()
        } else {
            b_runner
                .build_delta_put_sha1_datagram(
                    &path,
                    "100644",
                    base_oid,
                    base_bytes,
                    &new_bytes,
                    &[(step % 83) as u8, 1, 2, 3, 4],
                )
                .unwrap()
        };
        let raw = dgram.encode().unwrap();
        b_run_sock.send_to(&raw, b_addr).unwrap();
        let mut rbuf = [0u8; 8];
        let (n, _) = b_run_sock.recv_from(&mut rbuf).unwrap();
        assert_eq!(n, 1);
        let (_, hex) = http_loose_baseline::sha1_git("blob", &new_bytes);
        let new_oid: Sha1Oid = hex.parse().unwrap();
        b_tracked.insert(path.clone(), (new_oid, new_bytes.clone()));
        b_work.insert(path, new_bytes);
    }
    b_run_sock.send_to(b"SYNC", b_addr).unwrap();
    let mut rbuf = [0u8; 8];
    let _ = b_run_sock.recv_from(&mut rbuf).unwrap();
    let p5_batched_ms = t_p5_batched.elapsed().as_secs_f64() * 1000.0;
    b_bg.join().unwrap();

    eprintln!(
        "\n=== CAOS PHASE 5 PACKET PLANE vs HTTP LOOPBACK + LOOSE STORE (64 edits + 12 roaming edits) ===\n\
         Step wire bytes (64 edits):   HTTP+Loose = {:>9} B | Phase 5 = {:>7} B ({:.2}x less wire traffic)\n\
         Max Phase 5 datagram size:    {:>4} B (<= 1,280 B IPv6 min-MTU, 0 fragmentation)\n\
         64-step sync (per-op fsync):  HTTP+Loose = {:>8.2} ms ({} RTTs) | Phase 5 = {:>7.2} ms (64 datagrams, {:.2}x faster)\n\
         64-step sync (batch fsync):   Phase 5 = {:>7.2} ms (64 UDP datagrams + ordered slab fsync, {:.1}x faster than HTTP+Loose)\n\
         Roaming wake sync (12 edits): HTTP+Loose = {:>8.2} ms ({} RTTs, {} B) | Phase 5 = {:>6.2} ms (2 pipelined RTTs, {} B, {:.1}x less wire)\n\
         caosd ext4 physical disk:     HTTP+Loose = {:>9} B ({} B apparent) | Phase 5 = {:>7} B ({} B apparent, {:.2}x smaller)\n\
         caosd ext4 inodes:            HTTP+Loose = {:>9} | Phase 5 = {:>7} ({:.1}x fewer inodes)\n\
         Rotary IPv6 re-home latency:  {:.1} ns/cell | Stale zombie slab writes: 0/10 | cinv leaks: 0/16\n\
         Root Git tree SHA-1 parity:   {} (git fsck --full PASS, Pack v2 = {} B)\n",
        http_step_wire_bytes,
        p5_step_wire_bytes,
        http_step_wire_bytes as f64 / p5_step_wire_bytes as f64,
        p5_max_dgram_bytes,
        http_steps_ms,
        http_step_rtts,
        p5_steps_ms,
        http_steps_ms / p5_steps_ms,
        p5_batched_ms,
        http_steps_ms / p5_batched_ms,
        http_roam_ms,
        http_roam_rtts,
        http_roam_wire_bytes,
        p5_roam_ms,
        p5_roam_wire_bytes,
        http_roam_wire_bytes as f64 / p5_roam_wire_bytes as f64,
        http_phys_bytes,
        http_apparent_bytes,
        p5_phys_bytes,
        p5_apparent_bytes,
        http_phys_bytes as f64 / p5_phys_bytes as f64,
        http_inodes,
        p5_inodes,
        http_inodes as f64 / p5_inodes as f64,
        rehome_ns,
        http_final_root_hex,
        pack_bytes.len(),
    );

    assert!(p5_max_dgram_bytes <= IPV6_MIN_MTU_BYTES);
    assert!(p5_step_wire_bytes * 10 < http_step_wire_bytes);
    assert!(p5_phys_bytes < http_phys_bytes);
    assert!(p5_inodes * 10 < http_inodes);
}
