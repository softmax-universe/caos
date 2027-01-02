use std::{
    net::UdpSocket,
    path::PathBuf,
    process::Command,
    sync::{
        atomic::{AtomicBool, AtomicU64, Ordering},
        Arc,
    },
    thread,
    time::{Duration, Instant},
};

use rocaos::{ObjectKind, ObjectStore, Sha1Oid, Sha256Oid, Store};
use rocaos_packet::*;

const GRANT: u64 = 7;
const WS: &str = "ws/lossy";

struct TempDir(PathBuf);

impl TempDir {
    fn new(tag: &str) -> Self {
        static NEXT: AtomicU64 = AtomicU64::new(1);
        let p = std::env::temp_dir().join(format!(
            "rocaos_rel_{tag}_{}_{}",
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

fn horo(salt: u32) -> HoroCoordFd00 {
    HoroCoordFd00::new(
        [1, 2, 3, 4, 0, 1, 2, 3],
        [1, 0, 2, 1, 0],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        salt,
    )
    .unwrap()
}

/// Server endpoint, the runner's packet builder and transport, and the runner's mirror store.
struct Rig {
    ep: ReliableServerEndpoint,
    runner: PacketPlaneRunner,
    tx: ReliableRunnerTransport,
    local: Store,
    outcomes: Vec<IngestOutcome>,
    _dirs: (TempDir, TempDir),
}

impl Rig {
    fn new() -> Self {
        let dirs = (TempDir::new("srv"), TempDir::new("run"));
        let store = Store::open(&dirs.0 .0).unwrap();
        let local = Store::open(&dirs.1 .0).unwrap();
        local.create_workspace::<Sha1Oid>(WS).unwrap();
        let mut server = PacketPlaneServer::new(store, horo(1), 42);
        let secret = [3u8; 32];
        let epoch = server
            .lease_workspace(GRANT, WS, true, secret, horo(2).to_overlay_ipv6(0, 128))
            .unwrap();
        Self {
            ep: ReliableServerEndpoint::new(server),
            runner: PacketPlaneRunner::new(GRANT, epoch, secret, WS, true, horo(2), 128),
            tx: ReliableRunnerTransport::new(GRANT, epoch, secret),
            local,
            outcomes: Vec::new(),
            _dirs: dirs,
        }
    }

    fn submit(&mut self, dgrams: &[Phase5Datagram]) {
        for d in dgrams {
            self.tx.submit(d).unwrap();
        }
    }

    fn step(&mut self, sim: &mut FaultyLinkSimulator) -> Result<Vec<PacketError>> {
        self.tx.poll(sim.now(), &mut sim.client())?;
        let (applied, rejected) = self.ep.poll(&mut sim.server())?;
        self.outcomes.extend(applied);
        sim.advance(1);
        Ok(rejected)
    }

    fn drain(&mut self, sim: &mut FaultyLinkSimulator) {
        let limit = sim.now() + 200_000;
        while !self.tx.is_idle() {
            for e in self.step(sim).unwrap() {
                // Only wire corruption may be rejected on a healthy lease.
                assert!(sim.stats.bitflipped > 0, "unexpected rejection: {e}");
            }
            assert!(sim.now() < limit, "transfer did not converge");
        }
    }

    fn server_step_id(&self) -> Sha256Oid {
        self.ep.server.store.workspace_step_id(WS).unwrap()
    }
}

fn text(seed: usize, len: usize) -> Vec<u8> {
    let mut out = Vec::with_capacity(len + 64);
    let mut line = 0;
    while out.len() < len {
        out.extend_from_slice(format!("fn f{seed}_{line}() -> u64 {{ {line} }}\n").as_bytes());
        line += 1;
    }
    out.truncate(len);
    out
}

/// What one applied operation must report, in submission order.
#[derive(Debug, PartialEq)]
enum Expect {
    Step(Sha256Oid),
    Tree(String),
    Raw(String),
    Mounted(String),
}

fn observed(outcomes: &[IngestOutcome]) -> Vec<Expect> {
    outcomes
        .iter()
        .filter_map(|o| match o {
            IngestOutcome::PutApplied { step_id, .. }
            | IngestOutcome::DeltaApplied { step_id, .. }
            | IngestOutcome::DeleteApplied { step_id, .. }
            | IngestOutcome::Rib1Reconciled { step_id, .. } => Some(Expect::Step(*step_id)),
            IngestOutcome::WorkspaceCheckpointed { root_tree_hex, .. } => {
                Some(Expect::Tree(root_tree_hex.clone()))
            }
            IngestOutcome::RawObjectStored { oid_hex } => Some(Expect::Raw(oid_hex.clone())),
            IngestOutcome::TreeMounted { tree_oid_hex } => {
                Some(Expect::Mounted(tree_oid_hex.clone()))
            }
            _ => None,
        })
        .collect()
}

fn local_put(local: &Store, path: &str, body: &[u8]) -> (Sha1Oid, Expect) {
    let oid: Sha1Oid = local.post(ObjectKind::Blob, body).unwrap();
    local.workspace_put_leaf(WS, path, "100644", &oid).unwrap();
    (oid, Expect::Step(local.workspace_step_id(WS).unwrap()))
}

fn git_verify(commit: Sha1Oid, pack: &[u8], files: &[(String, Vec<u8>)]) {
    let dir = TempDir::new("git");
    let git = if std::path::Path::new("/usr/bin/git").exists() {
        "/usr/bin/git"
    } else {
        "git"
    };
    let run = |args: &[&str]| {
        let out = Command::new(git)
            .arg("--git-dir")
            .arg(&dir.0)
            .args(args)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        out.stdout
    };
    run(&["init", "--bare", "--quiet", "--object-format=sha1"]);
    let path = dir.0.join("objects/pack/pack-rocaos.pack");
    std::fs::write(&path, pack).unwrap();
    run(&["index-pack", "--strict", path.to_str().unwrap()]);
    run(&["fsck", "--full"]);
    for (name, body) in files {
        let got = run(&["cat-file", "-p", &format!("{commit}:{name}")]);
        assert_eq!(&got, body, "{name}");
    }
}

/// The 32-step session over a link with the given loss rate. Returns (sender, server, link) stats.
fn run_session(seed: u64, drop_per_mille: u32) -> (ReliableStats, ServerStats, FaultStats) {
    let mut rig = Rig::new();
    let mut sim = FaultyLinkSimulator::new(
        seed,
        FaultConfig {
            drop_per_mille,
            reorder_per_mille: 150,
            reorder_window: 12,
            duplicate_per_mille: 100,
            bitflip_per_mille: 10,
            delay: 3,
        },
    );
    let mut expect = Vec::new();
    let mut files = std::collections::BTreeMap::new();

    let mut big = text(1, 24 * 1024);
    let d = rig
        .runner
        .build_put_or_chunked_datagrams("src/big.rs", "100644", &big, &[0; 5])
        .unwrap();
    rig.submit(&d);
    let (mut big_oid, e) = local_put(&rig.local, "src/big.rs", &big);
    expect.push(e);
    files.insert("src/big.rs".to_string(), big.clone());

    for step in 0..32usize {
        if step == 13 {
            // The laptop roams while frames are in flight: its own queue and a relay re-home.
            rig.tx.poll(sim.now(), &mut sim.client()).unwrap();
            rig.runner.horo = horo(900);
            rig.tx.rehome(horo(900)).unwrap();
            sim.relay_rehome(horo(901));
        }
        let dgrams = match step % 8 {
            // 24 KiB uvDeltaPut
            1 | 5 => {
                let mut next = big.clone();
                let at = (step * 613) % (next.len() - 64);
                next.splice(at..at + 16, format!("// step {step:02} edit\n").into_bytes());
                let d = rig
                    .runner
                    .build_delta_put_or_chunked_sha1_datagrams(
                        "src/big.rs",
                        "100644",
                        &big_oid,
                        &big,
                        &next,
                        &[0; 5],
                    )
                    .unwrap();
                let (oid, e) = local_put(&rig.local, "src/big.rs", &next);
                expect.push(e);
                (big, big_oid) = (next, oid);
                files.insert("src/big.rs".to_string(), big.clone());
                d
            }
            // 64 KiB multi-chunk uvCurry blob
            2 => {
                let path = format!("assets/blob{step}.txt");
                let body = text(100 + step, 64 * 1024);
                let d = rig
                    .runner
                    .build_put_or_chunked_datagrams(&path, "100644", &body, &[0; 5])
                    .unwrap();
                assert!(d.len() > 64, "must span more than one window");
                expect.push(local_put(&rig.local, &path, &body).1);
                files.insert(path, body);
                d
            }
            // uvSeal checkpoint
            3 => {
                let d = rig.runner.build_seal_checkpoint_datagram().unwrap();
                let tree: Sha1Oid = rig.local.workspace_checkpoint_tree(WS).unwrap();
                expect.push(Expect::Tree(tree.to_string()));
                vec![d]
            }
            // SYN -> SYN-ACK -> ACK, then a 1-RTT RIB1 reconciliation of an offline leaf
            4 => {
                let path = format!("docs/copy{step}.rs");
                rig.local
                    .workspace_put_leaf(WS, &path, "100644", &big_oid)
                    .unwrap();
                files.insert(path, big.clone());
                let syn = rig.runner.roam_and_build_syn(rig.runner.horo, &rig.local).unwrap();
                rig.submit(&[syn]);
                rig.drain(&mut sim);
                let syn_ack = rig.tx.syn_ack().expect("SYN-ACK in the SACK");
                assert!(!syn_ack.in_sync);
                let mut d = vec![rig.runner.build_ack_datagram(&syn_ack).unwrap()];
                d.extend(
                    rig.runner
                        .build_rib1_sketch_datagrams(&rig.local, 64)
                        .unwrap(),
                );
                expect.push(Expect::Step(rig.local.workspace_step_id(WS).unwrap()));
                d
            }
            // uvMount of a raw tree, and a multi-chunk raw Git object
            6 => {
                let mut tree = b"100644 m\0".to_vec();
                tree.extend_from_slice(&big_oid.0);
                let mut d = rig.runner.build_mount_tree_datagram(&tree).unwrap();
                let oid: Sha1Oid = rig.local.post(ObjectKind::Tree, &tree).unwrap();
                expect.push(Expect::Mounted(oid.to_string()));
                let body = text(200 + step, 3000);
                let mut raw = format!("blob {}\0", body.len()).into_bytes();
                raw.extend_from_slice(&body);
                d.extend(
                    rig.runner
                        .build_curry_chunk_datagrams(2, &raw, &[0; 5])
                        .unwrap(),
                );
                let oid: Sha1Oid = rig.local.post(ObjectKind::Blob, &body).unwrap();
                expect.push(Expect::Raw(oid.to_string()));
                d
            }
            // inline uvPut
            _ => {
                let path = format!("notes/n{step}.txt");
                let body = text(step, 200);
                let d = rig
                    .runner
                    .build_put_datagram(&path, "100644", &body, &[0; 5], false, true)
                    .unwrap();
                expect.push(local_put(&rig.local, &path, &body).1);
                files.insert(path, body);
                vec![d]
            }
        };
        rig.submit(&dgrams);
    }
    rig.drain(&mut sim);

    assert_eq!(observed(&rig.outcomes), expect, "exact step-by-step parity");
    assert_eq!(rig.server_step_id(), rig.local.workspace_step_id(WS).unwrap());
    assert_eq!(rig.ep.stats.applied, rig.tx.stats.frames, "exactly once");
    assert_eq!(rig.ep.server.pending_transfers(GRANT), 0);
    assert_eq!(sim.stats.bad_length, 0);
    assert!(sim.stats.max_datagram_len <= IPV6_MIN_MTU_BYTES);
    assert!(sim.stats.relayed_rehomed > 0);
    assert_eq!(rig.ep.stats.fenced_stale, 0);

    let (commit, _, pack) = rig
        .ep
        .server
        .flush_workspace_commit_pack_sha1(WS, &[], "R <r@caos.local> 1798610000 +0000", "lossy\n")
        .unwrap();
    git_verify(commit, &pack, &files.into_iter().collect::<Vec<_>>());
    (rig.tx.stats, rig.ep.stats, sim.stats)
}

#[test]
fn lossy_reordering_duplicating_roaming_sessions_converge() {
    for drop in [10u32, 50, 100] {
        let mut total = (0u64, 0u64, 0u64, 0u64, 0u64, 0u64);
        for seed in [1u64, 2, 3] {
            let (tx, rx, link) = run_session(seed, drop);
            assert!(link.dropped > 0 && link.duplicated > 0 && link.reordered > 0);
            assert!(rx.duplicates > 0 && rx.out_of_order > 0);
            total.0 += tx.frames;
            total.1 += tx.fast_retransmits;
            total.2 += tx.rto_retransmits;
            total.3 += tx.first_send_bytes;
            total.4 += tx.retransmit_bytes;
            total.5 += rx.sack_bytes;
        }
        println!(
            "drop {:>4.1}%: frames {} fast {} rto {} data {} B retransmit {:.1}% sack {:.1}%",
            f64::from(drop) / 10.0,
            total.0,
            total.1,
            total.2,
            total.3,
            100.0 * total.4 as f64 / total.3 as f64,
            100.0 * total.5 as f64 / total.3 as f64,
        );
    }
}

#[test]
fn same_seed_replays_identically() {
    assert_eq!(run_session(11, 100), run_session(11, 100));
}

#[test]
fn retransmitted_and_corrupted_frames_never_mutate() {
    let mut rig = Rig::new();
    let mut sim = FaultyLinkSimulator::new(5, FaultConfig::default());
    let put = rig
        .runner
        .build_put_datagram("a.txt", "100644", &text(1, 100), &[0; 5], false, true)
        .unwrap();
    rig.submit(&[put]);
    rig.tx.poll(0, &mut sim.client()).unwrap();
    sim.advance(10);
    let wire = sim.server().recv().unwrap().unwrap();

    // Every single-bit flip of the ticket and cells is dropped with nothing applied or buffered.
    for bit in 24 * 8..wire.len() * 8 {
        let mut bad = wire.clone();
        bad[bit / 8] ^= 1 << (bit % 8);
        assert!(rig.ep.handle(&bad).is_err(), "bit {bit} accepted");
    }
    assert_eq!(rig.ep.server.slab_mutations_applied, 0);
    assert_eq!(rig.ep.buffered_frames(GRANT), 0);
    let mut bad = wire.clone();
    bad[40] ^= 1;
    assert_eq!(rig.ep.handle(&bad).unwrap_err(), PacketError::TicketAuthFailed);

    // The unsequenced ingest path refuses session frames.
    assert!(rig.ep.server.ingest_wire_datagram(&wire).is_err());

    // The retransmission recovers. Its ACK is lost, so it arrives again and again.
    assert_eq!(rig.ep.handle(&wire).unwrap().applied.len(), 1);
    let step = rig.server_step_id();
    for _ in 0..20 {
        let again = rig.ep.handle(&wire).unwrap();
        assert!(again.applied.is_empty());
        assert!(!again.sack.is_empty());
    }
    assert_eq!(rig.ep.server.slab_mutations_applied, 1);
    assert_eq!(rig.ep.stats.duplicates, 20);
    assert_eq!(rig.server_step_id(), step);
}

#[test]
fn preemption_mid_transfer_fences_every_stale_frame() {
    let mut rig = Rig::new();
    let mut sim = FaultyLinkSimulator::new(
        9,
        FaultConfig {
            drop_per_mille: 100,
            reorder_per_mille: 150,
            duplicate_per_mille: 100,
            ..FaultConfig::default()
        },
    );
    let chunks = rig
        .runner
        .build_put_or_chunked_datagrams("big.bin", "100644", &text(3, 64 * 1024), &[0; 5])
        .unwrap();
    rig.submit(&chunks);
    while rig.ep.stats.applied < 30 || rig.ep.buffered_frames(GRANT) == 0 {
        rig.step(&mut sim).unwrap();
    }
    assert_eq!(rig.ep.server.pending_transfers(GRANT), 1);
    let step = rig.server_step_id();
    let applied = rig.ep.stats.applied;

    let secret2 = [4u8; 32];
    let epoch2 = rig
        .ep
        .server
        .lease_workspace(GRANT, WS, true, secret2, horo(2).to_overlay_ipv6(0, 128))
        .unwrap();
    assert_eq!(epoch2, 2);
    assert_eq!(rig.ep.server.pending_transfers(GRANT), 0);

    // Keep the preempted sender running until it gives up.
    let mut fenced = 0;
    loop {
        match rig.step(&mut sim) {
            Ok(rejected) => {
                for e in rejected {
                    assert!(matches!(e, PacketError::StaleEpochFenced { packet_epoch: 1, .. }));
                    fenced += 1;
                }
            }
            Err(_) => break,
        }
        assert!(sim.now() < 500_000);
    }
    assert!(fenced > 0);
    assert_eq!(rig.ep.stats.fenced_stale, fenced);
    assert_eq!(rig.ep.stats.applied, applied);
    assert_eq!(rig.ep.server.slab_mutations_applied, 0);
    assert_eq!(rig.ep.buffered_frames(GRANT), 0);
    assert_eq!(rig.server_step_id(), step);

    // The new epoch starts clean at sequence 0.
    let mut runner = PacketPlaneRunner::new(GRANT, epoch2, secret2, WS, true, horo(2), 128);
    rig.tx = ReliableRunnerTransport::new(GRANT, epoch2, secret2);
    let body = text(4, 3000);
    let d = runner
        .build_put_or_chunked_datagrams("new.bin", "100644", &body, &[0; 5])
        .unwrap();
    rig.submit(&d);
    rig.drain(&mut sim);
    assert_eq!(rig.ep.server.slab_mutations_applied, 1);
    assert_eq!(rig.server_step_id(), local_put(&rig.local, "new.bin", &body).1.step());
}

impl Expect {
    fn step(&self) -> Sha256Oid {
        match self {
            Expect::Step(s) => *s,
            other => panic!("not a step: {other:?}"),
        }
    }
}

#[test]
fn unappliable_operation_stops_the_session_without_skipping() {
    let mut rig = Rig::new();
    let mut sim = FaultyLinkSimulator::new(1, FaultConfig::default());
    let base = text(1, 2000);
    let mut next = base.clone();
    next[10] = b'!';
    // The server never received `base`.
    let mut d = rig
        .runner
        .build_delta_put_or_chunked_sha1_datagrams(
            "x",
            "100644",
            &Sha1Oid([9; 20]),
            &base,
            &next,
            &[0; 5],
        )
        .unwrap();
    d.push(rig.runner.build_put_datagram("y", "100644", b"y", &[0; 5], false, true).unwrap());
    rig.submit(&d);
    let error = loop {
        if let Err(e) = rig.step(&mut sim) {
            break e;
        }
        assert!(sim.now() < 10_000);
    };
    assert!(error.to_string().contains("could not apply sequence 0"), "{error}");
    assert_eq!(rig.ep.server.slab_mutations_applied, 0);
    assert!(!rig.tx.is_idle());
}

#[test]
fn udp_ipv6_loopback_dropping_every_seventh_datagram() {
    let mut rig = Rig::new();
    let bind = || {
        let s = UdpSocket::bind("[::1]:0").unwrap();
        s.set_nonblocking(true).unwrap();
        s
    };
    let (mut client, server, front, back) = (bind(), bind(), bind(), bind());
    client.connect(front.local_addr().unwrap()).unwrap();
    back.connect(server.local_addr().unwrap()).unwrap();

    let stop = Arc::new(AtomicBool::new(false));
    let dropped = Arc::new(AtomicU64::new(0));
    let proxy = {
        let (stop, dropped) = (stop.clone(), dropped.clone());
        thread::spawn(move || {
            let mut buf = [0u8; 2048];
            let mut client_addr = None;
            let mut count = 0u64;
            let mut forward = |dropped: &AtomicU64| {
                count += 1;
                if count % 7 == 0 {
                    dropped.fetch_add(1, Ordering::Relaxed);
                    return false;
                }
                true
            };
            while !stop.load(Ordering::Relaxed) {
                let mut idle = true;
                if let Ok((n, from)) = front.recv_from(&mut buf) {
                    idle = false;
                    client_addr = Some(from);
                    if forward(&dropped) {
                        back.send(&buf[..n]).unwrap();
                    }
                }
                if let Ok(n) = back.recv(&mut buf) {
                    idle = false;
                    if let (true, Some(to)) = (forward(&dropped), client_addr) {
                        front.send_to(&buf[..n], to).unwrap();
                    }
                }
                if idle {
                    thread::sleep(Duration::from_micros(100));
                }
            }
        })
    };

    let body = text(8, 64 * 1024);
    let mut d = rig
        .runner
        .build_put_or_chunked_datagrams("big.bin", "100644", &body, &[0; 5])
        .unwrap();
    local_put(&rig.local, "big.bin", &body);
    for i in 0..8 {
        let small = text(i, 100);
        let path = format!("s{i}");
        d.push(
            rig.runner
                .build_put_datagram(&path, "100644", &small, &[0; 5], false, true)
                .unwrap(),
        );
        local_put(&rig.local, &path, &small);
    }
    d.push(rig.runner.build_seal_checkpoint_datagram().unwrap());

    let started = Instant::now();
    rig.submit(&d);
    let mut ep = rig.ep;
    let server_thread = {
        let stop = stop.clone();
        thread::spawn(move || {
            let mut link = UdpReplyLink::new(server);
            while !stop.load(Ordering::Relaxed) {
                ep.poll(&mut link).unwrap();
                thread::sleep(Duration::from_micros(100));
            }
            ep
        })
    };
    while !rig.tx.is_idle() && started.elapsed() < Duration::from_secs(2) {
        rig.tx
            .poll(started.elapsed().as_millis() as u64, &mut client)
            .unwrap();
        thread::sleep(Duration::from_micros(100));
    }
    let elapsed = started.elapsed();
    stop.store(true, Ordering::Relaxed);
    let ep = server_thread.join().unwrap();
    proxy.join().unwrap();

    assert!(rig.tx.is_idle() && elapsed < Duration::from_secs(2), "{elapsed:?}");
    assert!(dropped.load(Ordering::Relaxed) > 0);
    assert_eq!(ep.stats.applied, rig.tx.stats.frames);
    assert_eq!(
        ep.server.store.workspace_step_id(WS).unwrap(),
        rig.local.workspace_step_id(WS).unwrap()
    );
    println!("udp: {elapsed:?}, {:?}", rig.tx.stats);
}
