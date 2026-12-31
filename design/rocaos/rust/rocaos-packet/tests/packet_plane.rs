use std::{
    net::UdpSocket,
    path::PathBuf,
    process::Command,
    sync::atomic::{AtomicU64, Ordering},
    time::Instant,
};

use rocaos::{ObjectKind, ObjectRead, ObjectStore, Sha1Oid, Store};
use rocaos_packet::*;
use rocaos_sys as sys;

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let p = std::env::temp_dir().join(format!(
            "rocaos_p5_{tag}_{}_{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&p);
        std::fs::create_dir_all(&p).unwrap();
        Self(p)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

#[test]
fn deictic_horo_kraft_and_camoptmag_round_trip() {
    let horo = HoroCoordFd00::new(
        [1, 4, 0, 2, 3, 1, 4, 2],
        [2, 0, 1, 2, 1],
        T2_ROOT_SENTINEL,
        CinvVaultState::Occluded,
        0xCAFE_BABE,
    )
    .unwrap();
    let enc = horo.encode12();
    assert_eq!(enc[0], 0xFD);
    let dec = HoroCoordFd00::decode12(&enc).unwrap();
    assert_eq!(dec, horo);

    // Closed-form camoptmag zoom law (`0` schedule constants)
    let zoom_low_snr = solve_camoptmag_scale_q8(0.15, 0.25, 2.0).unwrap();
    let zoom_high_snr = solve_camoptmag_scale_q8(0.15, 8.0, 2.0).unwrap();
    assert!(zoom_low_snr > zoom_high_snr, "higher noise widens zoom shell");

    // Balanced 4-leaf T_2 dyadic partition of [0, 2^22): half-width = 2^19, centers at (2k+1)*2^19 => sum = 4*2^19 = 2^21!
    let w = 1u32 << 19;
    let leaves = vec![w, 3 * w, 5 * w, 7 * w];
    verify_t2_kraft_homing(&leaves).unwrap();
    // Broken Kraft sum (missing 1 leaf) -> rejected
    assert!(matches!(
        verify_t2_kraft_homing(&leaves[..3]),
        Err(PacketError::KraftHomingViolation(_))
    ));
    // Overlapping prefix- violating intervals (same sum 2^21, overlapping dyadic balls) -> rejected
    let overlapping = vec![1u32 << 20, (1u32 << 19), 3 * (1u32 << 19)];
    assert!(matches!(
        verify_t2_kraft_homing(&overlapping),
        Err(PacketError::KraftHomingViolation(_))
    ));
}

#[test]
fn rotary_ipv6_rehome_matches_nim_ffi_bit_for_bit_and_preserves_cornet_mac() {
    let ip_a = [0xFD, 1, 2, 3, 4, 5, 6, 7, 8, 9, 10, 11, 12, 13, 14, 15];
    let ip_b = [0xFD, 99, 88, 77, 66, 55, 44, 33, 22, 11, 0, 1, 2, 3, 4, 0x53];
    let cells = encode_commit_cells(
        Verb::Put,
        42,
        &[0xAB; 120], // Mode 0 Head + 3 Mode 3 continuation cells
        &ip_a,
        &[3, 14, 15, 9, 26],
        7,
        false,
    )
    .unwrap();
    assert_eq!(cells.len(), 4);

    let c_before = canonical_c32(&cells[0]).unwrap();
    let rust_rotated = rehome_cell_ipv6(&cells[0], &ip_b, 19).unwrap();
    let c_after = canonical_c32(&rust_rotated).unwrap();
    assert_eq!(c_before, c_after, "all 32 content sums c_j must stay invariant");

    // Cross-check bit-for-bit against Nim `rocaos_cell_rehome_ipv6`
    let mut nim_rotated = [0i8; 64];
    let rc = unsafe {
        sys::rocaos_cell_rehome_ipv6(
            cells[0].as_ptr().cast(),
            ip_b.as_ptr(),
            19,
            nim_rotated.as_mut_ptr(),
        )
    };
    assert_eq!(rc, sys::ROCAOS_OK);
    assert_eq!(rust_rotated, nim_rotated.map(|b| b as u8));

    // Measure pure-Rust O(1) rotary IPv6 re-homing latency
    let t0 = Instant::now();
    let mut cur = cells[0];
    for _ in 0..10_000 {
        cur = rehome_cell_ipv6(&cur, &ip_b, 5).unwrap();
    }
    let ns_per_op = t0.elapsed().as_nanos() as f64 / 10_000.0;
    let max_ns = if cfg!(debug_assertions) { 20_000.0 } else { 1_500.0 };
    assert!(
        ns_per_op < max_ns,
        "expected fast O(1) rotary re-homing (< {max_ns} ns), got {ns_per_op:.1} ns"
    );
}

#[test]
fn end_to_end_udp_ipv6_packet_plane_delta_put_fencing_occlusion_roam_and_git_fsck() {
    let srv_dir = TempDir::new("srv");
    let run_dir = TempDir::new("runner");
    let git_dir = TempDir::new("git_verify");

    let srv_store = Store::open(&srv_dir.0).unwrap();
    let run_store = Store::open(&run_dir.0).unwrap();

    let srv_horo = HoroCoordFd00::new(
        [0, 1, 2, 3, 4, 0, 1, 2],
        [1, 0, 2, 1, 0],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x1000,
    )
    .unwrap();
    let run_horo_1 = HoroCoordFd00::new(
        [0, 1, 2, 3, 1, 1, 0, 0],
        [1, 1, 0, 0, 2],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x2001,
    )
    .unwrap();

    let mut server = PacketPlaneServer::new(srv_store, srv_horo, 0xA5A5_5A5A_F00D_CAFE);
    let secret_ep1 = [0x11u8; 32];
    let epoch1 = server
        .lease_workspace(
            77,
            "ws/agent-42",
            true,
            secret_ep1,
            run_horo_1.to_overlay_ipv6(0, 128),
        )
        .unwrap();
    assert_eq!(epoch1, 1);

    // Seed an identical 32 KiB base file on both runner and server (e.g. initial checkout)
    run_store.create_workspace::<Sha1Oid>("ws/agent-42").unwrap();
    let mut base_src = Vec::with_capacity(32 * 1024);
    for line in 0..1024 {
        base_src.extend_from_slice(format!("pub fn helper_{line:04}() -> u64 {{ {line} }}\n").as_bytes());
    }
    let base_oid_srv: Sha1Oid = server.store.post(ObjectKind::Blob, &base_src).unwrap();
    let base_oid_run: Sha1Oid = run_store.post(ObjectKind::Blob, &base_src).unwrap();
    assert_eq!(base_oid_srv, base_oid_run);
    server
        .store
        .workspace_put_leaf("ws/agent-42", "src/lib.rs", "100644", &base_oid_srv)
        .unwrap();
    run_store
        .workspace_put_leaf("ws/agent-42", "src/lib.rs", "100644", &base_oid_run)
        .unwrap();

    let mut runner1 = PacketPlaneRunner::new(
        77,
        epoch1,
        secret_ep1,
        "ws/agent-42",
        true,
        run_horo_1,
        128,
    );

    // Real IPv6 `[::1]` UDP datagram sockets enforcing `<= 1,280 B` unfragmented delivery!
    let sock_srv = UdpSocket::bind("[::1]:0").unwrap();
    let sock_run = UdpSocket::bind("[::1]:0").unwrap();
    let srv_addr = sock_srv.local_addr().unwrap();

    // 1. Small localized edit inside the 32.7 KiB file -> single 3-cell (256 B total!) uvDeltaPut packet!
    let mut edited_src = base_src.clone();
    let needle = b"pub fn helper_0512() -> u64 { 512 }";
    let pos = edited_src
        .windows(needle.len())
        .position(|w| w == needle)
        .unwrap();
    edited_src.splice(
        pos..pos + needle.len(),
        b"pub fn helper_0512() -> u64 { 512_999 /* patched over 1280B packet plane */ }".iter().copied(),
    );

    let delta_dgram = runner1
        .build_delta_put_sha1_datagram(
            "src/lib.rs",
            "100644",
            &base_oid_run,
            &base_src,
            &edited_src,
            &[1, 2, 3, 4, 5],
        )
        .unwrap();
    let wire_delta = delta_dgram.encode().unwrap();
    assert!(
        wire_delta.len() <= 320 && wire_delta.len() <= IPV6_MIN_MTU_BYTES && wire_delta.len() % 64 == 0,
        "32 KiB file edit packed into {} B unfragmented datagram!",
        wire_delta.len()
    );

    sock_run.send_to(&wire_delta, srv_addr).unwrap();
    let mut recv_buf = [0u8; 2048];
    let (n, _) = sock_srv.recv_from(&mut recv_buf).unwrap();
    let outcome = server.ingest_wire_datagram(&recv_buf[..n]).unwrap();
    let expected_edited_oid: Sha1Oid = run_store.post(ObjectKind::Blob, &edited_src).unwrap();
    run_store
        .workspace_put_leaf("ws/agent-42", "src/lib.rs", "100644", &expected_edited_oid)
        .unwrap();
    match outcome {
        IngestOutcome::DeltaApplied {
            blob_oid_hex,
            step_id,
            ..
        } => {
            assert_eq!(blob_oid_hex, expected_edited_oid.to_string());
            assert_eq!(step_id, run_store.workspace_step_id("ws/agent-42").unwrap());
        }
        other => panic!("expected DeltaApplied, got {other:?}"),
    }

    // 2. Duplicate replay inside the 8-packet cage -> dropped with 0 extra slab mutations!
    let muts_before = server.slab_mutations_applied;
    assert!(matches!(
        server.ingest_wire_datagram(&wire_delta),
        Err(PacketError::ReplayCageDuplicate { .. })
    ));
    assert_eq!(server.slab_mutations_applied, muts_before);

    // 3. `¡F -> !F` Collar Firewall: unpromoted scratch (`collar_public=true, promoted_ok=false`) -> blocked!
    let bad_collar = runner1
        .build_put_datagram("scratch.tmp", "100644", b"secret scratch", &[0; 5], true, false)
        .unwrap()
        .encode()
        .unwrap();
    assert!(matches!(
        server.ingest_wire_datagram(&bad_collar),
        Err(PacketError::CollarFirewall(_))
    ));
    assert_eq!(server.slab_mutations_applied, muts_before);

    // 4. `48`-bit `cinv` Vault Occlusion: untokened/wrong-token probes rejected with 0 leaks; valid token unboxes!
    let w = 1u32 << 20;
    let tok48 = server
        .vaults
        .seal_occluded(9, vec![w, 3 * w], b"cinv://context-window-secret".to_vec())
        .unwrap();
    let bad_probe = runner1
        .build_cinv_unbox_datagram(9, tok48 ^ 0x1234)
        .unwrap()
        .encode()
        .unwrap();
    assert!(matches!(
        server.ingest_wire_datagram(&bad_probe),
        Err(PacketError::CinvOccluded(_))
    ));
    assert_eq!(server.vaults.rejected_probes, 1);

    let good_probe = runner1
        .build_cinv_unbox_datagram(9, tok48)
        .unwrap()
        .encode()
        .unwrap();
    assert_eq!(
        server.ingest_wire_datagram(&good_probe).unwrap(),
        IngestOutcome::CinvVaultUnboxed(b"cinv://context-window-secret".to_vec())
    );

    // 5. Lease Re-Issue (`epoch 1 -> epoch 2`): stale zombie `runner1` packet is FENCED with 0 slab writes!
    let secret_ep2 = [0x22u8; 32];
    let epoch2 = server
        .lease_workspace(
            77,
            "ws/agent-42",
            true,
            secret_ep2,
            run_horo_1.to_overlay_ipv6(0, 128),
        )
        .unwrap();
    assert_eq!(epoch2, 2);
    let zombie_pkt = runner1
        .build_put_datagram("zombie.txt", "100644", b"stale write", &[0; 5], false, true)
        .unwrap()
        .encode()
        .unwrap();
    assert_eq!(
        server.ingest_wire_datagram(&zombie_pkt),
        Err(PacketError::StaleEpochFenced {
            grant_id: 77,
            packet_epoch: 1,
            active_epoch: 2,
        })
    );
    assert_eq!(server.slab_mutations_applied, muts_before);
    assert_eq!(server.cornet.fenced_stale_packets, 1);

    // 6. Laptop/Runner Roaming (`run_horo_1 -> run_horo_2`): offline workspace edit + `SYN -> SYN-ACK -> ACK` + 1-RTT `RIB1` IBLT!
    let run_horo_2 = HoroCoordFd00::new(
        [4, 3, 2, 1, 0, 4, 3, 2],
        [2, 2, 1, 0, 1],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        0x9999,
    )
    .unwrap();
    let mut runner2 = PacketPlaneRunner::new(
        77,
        epoch2,
        secret_ep2,
        "ws/agent-42",
        true,
        run_horo_1,
        128,
    );

    // Runner makes offline edits while roaming (upload blob first, then reconcile workspace tree via 1-RTT RIB1!)
    let readme_bytes = b"# Phase 5 RoCAOS Packet Plane\nZero HTTP loopback daemon.\n";
    let readme_oid: Sha1Oid = run_store.post(ObjectKind::Blob, readme_bytes).unwrap();
    run_store
        .workspace_put_leaf("ws/agent-42", "README.md", "100644", &readme_oid)
        .unwrap();
    // Upload missing blob via re-homed in-flight packet (`rehome_roaming_endpoint` preserves Cornet MAC!)
    let mut put_readme = runner2
        .build_put_datagram("README.md", "100644", readme_bytes, &[2, 0, 0, 0, 1], false, true)
        .unwrap();
    put_readme.rehome_roaming_endpoint(run_horo_2).unwrap();
    // Also add an extra offline leaf on runner_store (referencing an existing blob) to test pure RIB1 tree reconciliation!
    run_store
        .workspace_put_leaf("ws/agent-42", "docs/COPY_README.md", "100644", &readme_oid)
        .unwrap();

    // Deliver the re-homed blob packet first, then run SYN -> SYN-ACK -> ACK + 1-RTT RIB1 for the diverged workspace!
    server
        .ingest_wire_datagram(&put_readme.encode().unwrap())
        .unwrap();

    let syn = runner2
        .roam_and_build_syn(run_horo_2, &run_store)
        .unwrap()
        .encode()
        .unwrap();
    assert!(syn.len() <= IPV6_MIN_MTU_BYTES);
    let syn_ack_dgram = match server.ingest_wire_datagram(&syn).unwrap() {
        IngestOutcome::SynAnswered(d) => d,
        other => panic!("expected SynAnswered, got {other:?}"),
    };
    let (syn_ack, ack_dgram) = runner2
        .handle_syn_ack_and_build_ack(&syn_ack_dgram.encode().unwrap())
        .unwrap();
    assert!(!syn_ack.in_sync, "offline roaming leaf should trigger 1-RTT RIB1 sync");
    server
        .ingest_wire_datagram(&ack_dgram.encode().unwrap())
        .unwrap();

    let rib1_dgrams = runner2
        .build_rib1_sketch_datagrams(&run_store, syn_ack.suggested_iblt_buckets as usize)
        .unwrap();
    let mut reconciled = false;
    for d in rib1_dgrams {
        let raw = d.encode().unwrap();
        assert!(raw.len() <= IPV6_MIN_MTU_BYTES && raw.len() % 64 == 0);
        if let IngestOutcome::Rib1Reconciled {
            outcome,
            step_id,
            ..
        } = server.ingest_wire_datagram(&raw).unwrap()
        {
            assert_eq!(outcome.added_count, 1);
            assert_eq!(outcome.removed_count, 0);
            assert_eq!(step_id, run_store.workspace_step_id("ws/agent-42").unwrap());
            reconciled = true;
        }
    }
    assert!(reconciled);

    // 7. Boundary Git `.pack` v2 flush verified by `/usr/bin/git --object-format=sha1 index-pack --strict` & `git fsck --full`!
    let (commit_oid, root_tree_oid, pack_bytes) = server
        .flush_workspace_commit_pack_sha1(
            "ws/agent-42",
            &[],
            "CAOS Runner <runner@caos.local> 1798610000 +0000",
            "phase 5 packet plane commit\n",
        )
        .unwrap();
    if std::path::Path::new("/usr/bin/git").exists() {
        assert!(Command::new("/usr/bin/git")
            .args(["init", "--bare", "--quiet", "--object-format=sha1"])
            .arg(&git_dir.0)
            .status()
            .unwrap()
            .success());
        let pack_path = git_dir.0.join("objects/pack/pack-rocaos.pack");
        std::fs::write(&pack_path, &pack_bytes).unwrap();
        assert!(Command::new("/usr/bin/git")
            .arg("--git-dir")
            .arg(&git_dir.0)
            .args(["index-pack", "--strict"])
            .arg(&pack_path)
            .status()
            .unwrap()
            .success());
        assert!(Command::new("/usr/bin/git")
            .arg("--git-dir")
            .arg(&git_dir.0)
            .args(["fsck", "--full"])
            .status()
            .unwrap()
            .success());
        let cat = Command::new("/usr/bin/git")
            .arg("--git-dir")
            .arg(&git_dir.0)
            .args(["cat-file", "-p", &format!("{commit_oid}:src/lib.rs")])
            .output()
            .unwrap();
        assert!(cat.status.success());
        assert_eq!(cat.stdout, edited_src);
        let tree_cat = Command::new("/usr/bin/git")
            .arg("--git-dir")
            .arg(&git_dir.0)
            .args(["rev-parse", &format!("{commit_oid}^{{tree}}")])
            .output()
            .unwrap();
        assert_eq!(String::from_utf8_lossy(&tree_cat.stdout).trim(), root_tree_oid.to_string());
    }

    let reader = server.store.reader().unwrap();
    assert_eq!(reader.get(&expected_edited_oid).unwrap().body(), edited_src.as_slice());
}
