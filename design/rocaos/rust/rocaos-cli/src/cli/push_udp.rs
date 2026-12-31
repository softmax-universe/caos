//! `workspace push-udp`: the client of `rocaos serve --udp`.
//!
//! The root of the last successful push is kept in `refs/udp-pushed/<ws>`. While the server's
//! workspace still matches it, only changed files travel, as deltas. The server's `LtHash1024`
//! step id has to equal the local one before the seal is sent.

use std::{
    collections::BTreeMap,
    fs,
    net::{SocketAddr, ToSocketAddrs, UdpSocket},
    path::{Path, PathBuf},
    sync::atomic::{AtomicU64, Ordering},
    thread,
    time::{Duration, Instant},
};

use rocaos::{ObjectKind, ObjectStore, Sha1Oid, Store};
use rocaos_cli::{
    object::{self, Algo, Kind, Oid},
    repo::{Objects, Repo},
    Error, Result,
};
use rocaos_packet::{
    CinvVaultState, HoroCoordFd00, PacketError, PacketPlaneRunner, Phase5Datagram,
    ReliableRunnerTransport, T2_ROOT_SENTINEL,
};

use super::{line, path, serve::secret_from_hex, Args};

/// Give up after this long without any acknowledgement.
const SILENCE: Duration = Duration::from_secs(10);
/// Sketch size used to drop leaves that the server has and the client does not.
const BUCKETS: usize = 256;

struct File {
    mode: String,
    oid: Sha1Oid,
    body: Vec<u8>,
}

type Files = BTreeMap<String, File>;

/// Flattens the tree `root` into its files.
fn files(repo: &Repo, root: Oid, prefix: &str, out: &mut Files) -> Result<()> {
    let (kind, body) = repo.get(&root)?;
    if kind != Kind::Tree {
        return Err(Error::corruption(format!("{root} is not a tree")));
    }
    for e in object::tree_entries(Algo::Sha1, &body)? {
        let name =
            std::str::from_utf8(e.name).map_err(|_| Error::usage("push-udp needs UTF-8 paths"))?;
        let path = format!("{prefix}{name}");
        match e.mode {
            "40000" => files(repo, e.oid, &format!("{path}/"), out)?,
            "160000" => return Err(Error::usage(format!("push-udp cannot send gitlink {path}"))),
            mode => {
                let Oid::Sha1(oid) = e.oid else {
                    return Err(Error::usage("push-udp serves SHA-1 workspaces"));
                };
                let body = repo.get(&e.oid)?.1;
                out.insert(path, File { mode: mode.into(), oid, body });
            }
        }
    }
    Ok(())
}

/// A throw-away store holding a flat workspace of `files`, for its step id.
struct Scratch {
    store: Option<Store>,
    dir: PathBuf,
}

impl Scratch {
    /// Made inside the local store, so that file contents do not leave it.
    fn new(parent: &Path, workspace: &str, files: &Files) -> Result<Scratch> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let dir = parent.join(format!(
            "push-tmp-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        let options = rocaos::OpenOptions { sync_every_commit: false, ..Default::default() };
        let scratch = Scratch { store: Some(options.open(&dir)?), dir };
        let store = scratch.store();
        store.create_workspace::<Sha1Oid>(workspace)?;
        for (path, file) in files {
            let oid: Sha1Oid = store.post(ObjectKind::Blob, &file.body)?;
            store.workspace_put_leaf(workspace, path, &file.mode, &oid)?;
        }
        Ok(scratch)
    }

    fn store(&self) -> &Store {
        self.store.as_ref().expect("open until drop")
    }
}

impl Drop for Scratch {
    fn drop(&mut self) {
        self.store.take();
        let _ = fs::remove_dir_all(&self.dir);
    }
}

fn packet(e: PacketError) -> Error {
    Error::io(e.to_string())
}

struct Session {
    runner: PacketPlaneRunner,
    tx: ReliableRunnerTransport,
    socket: UdpSocket,
    horo: HoroCoordFd00,
    started: Instant,
}

impl Session {
    fn connect(
        peer: SocketAddr,
        ws: &str,
        grant: u64,
        epoch: u16,
        secret: [u8; 32],
    ) -> Result<Self> {
        let local = if peer.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" };
        let socket = UdpSocket::bind(local)?;
        socket.connect(peer)?;
        socket.set_nonblocking(true)?;
        let horo = HoroCoordFd00::new(
            [1, 2, 3, 4, 0, 1, 2, 3],
            [1, 0, 2, 1, 0],
            T2_ROOT_SENTINEL,
            CinvVaultState::Free,
            2,
        )
        .map_err(packet)?;
        Ok(Session {
            runner: PacketPlaneRunner::new(grant, epoch, secret, ws, true, horo, 128),
            tx: ReliableRunnerTransport::new(grant, epoch, secret),
            socket,
            horo,
            started: Instant::now(),
        })
    }

    /// Sends the datagrams and waits until every one is applied.
    fn send(&mut self, datagrams: &[Phase5Datagram]) -> Result<()> {
        for d in datagrams {
            self.tx.submit(d).map_err(packet)?;
        }
        let (mut heard, mut at) = (self.tx.stats.sacks_received, Instant::now());
        while !self.tx.is_idle() {
            let now = self.started.elapsed().as_millis() as u64;
            self.tx.poll(now, &mut self.socket).map_err(packet)?;
            if self.tx.stats.sacks_received != heard {
                (heard, at) = (self.tx.stats.sacks_received, Instant::now());
            } else if at.elapsed() > SILENCE {
                return Err(Error::io(
                    "no answer: check the address, grant, secret, and that the lease epoch is new",
                ));
            }
            thread::sleep(Duration::from_micros(200));
        }
        Ok(())
    }

    /// Whether the server's workspace equals the one in `local`.
    fn in_sync(&mut self, local: &Scratch) -> Result<bool> {
        let syn = self.runner.roam_and_build_syn(self.horo, local.store()).map_err(packet)?;
        self.send(&[syn])?;
        let reply = self.tx.syn_ack().ok_or_else(|| Error::io("no SYN-ACK from the server"))?;
        Ok(reply.in_sync)
    }
}

pub fn run(args: &Args) -> Result<()> {
    args.allow(&["--grant", "--epoch", "--secret-hex"])?;
    let [dir, ws, addr] = args.exactly(2)?;
    let missing = || Error::usage("push-udp needs --grant, --epoch and --secret-hex");
    let grant: u64 = args.value("--grant")?.ok_or_else(missing)?;
    let epoch: u16 = args.value("--epoch")?.ok_or_else(missing)?;
    let secret = secret_from_hex(&args.value::<String>("--secret-hex")?.ok_or_else(missing)?)?;
    let peer = addr
        .to_socket_addrs()?
        .next()
        .ok_or_else(|| Error::usage(format!("cannot resolve {addr}")))?;

    let memory = format!("refs/udp-pushed/{ws}");
    let repo = Repo::open(path(dir))?;
    let root = Oid::Sha1(repo.store().workspace_checkpoint_tree::<Sha1Oid>(ws)?);
    repo.store().sync()?;
    let mut target = Files::new();
    files(&repo, root, "", &mut target)?;
    let base = match repo.get_ref(Algo::Sha1, &memory)? {
        Some(tree) => {
            let mut base = Files::new();
            files(&repo, tree, "", &mut base)?;
            Some(base)
        }
        None => None,
    };
    // Other commands need not wait for the network.
    drop(repo);

    let mut session = Session::connect(peer, ws, grant, epoch, secret)?;
    let base = match base {
        Some(base) if session.in_sync(&Scratch::new(path(dir), ws, &base)?)? => base,
        _ => Files::new(),
    };
    // One window carries every change. Deletions first: a file may turn into a directory.
    let mut changes = Vec::new();
    for path in base.keys().filter(|p| !target.contains_key(*p)) {
        changes.push(session.runner.build_delete_datagram(path, &[0; 5]).map_err(packet)?);
    }
    let (mut sent, mut deltas) = (0, 0);
    for (path, file) in &target {
        let old = base.get(path);
        if old.is_some_and(|o| o.oid == file.oid && o.mode == file.mode) {
            continue;
        }
        let runner = &mut session.runner;
        let datagrams = match old.filter(|o| !o.body.is_empty() && file.body.len() > 32) {
            Some(old) => {
                deltas += 1;
                runner.build_delta_put_or_chunked_sha1_datagrams(
                    path, &file.mode, &old.oid, &old.body, &file.body, &[0; 5],
                )
            }
            None => runner.build_put_or_chunked_datagrams(path, &file.mode, &file.body, &[0; 5]),
        }
        .map_err(packet)?;
        changes.extend(datagrams);
        sent += 1;
    }
    session.send(&changes)?;
    let wanted = Scratch::new(path(dir), ws, &target)?;
    if !session.in_sync(&wanted)? {
        let sketch =
            session.runner.build_rib1_sketch_datagrams(wanted.store(), BUCKETS).map_err(packet)?;
        session.send(&sketch)?;
        if !session.in_sync(&wanted)? {
            return Err(Error::new(
                rocaos_cli::EXIT_CONFLICT,
                "the server workspace differs from the local one; nothing was sealed",
            ));
        }
    }
    let seal = session.runner.build_seal_checkpoint_datagram().map_err(packet)?;
    session.send(&[seal])?;

    let mut repo = Repo::open(path(dir))?;
    repo.set_ref(&memory, root, None)?;
    repo.close(false)?;
    eprintln!(
        "pushed {ws}: {sent} of {} files ({deltas} as deltas), {} datagrams",
        target.len(),
        session.tx.stats.data_sends
    );
    line(root)
}
