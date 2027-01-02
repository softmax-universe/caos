//! The reliable rotary UDP endpoint: leases from `--lease-file`, datagrams applied to the
//! daemon's own store, and every seal published as a branch.

use std::{
    collections::{HashMap, HashSet},
    fs,
    io::Write,
    net::UdpSocket,
    path::{Path, PathBuf},
    sync::Arc,
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rocaos_cli::{
    json::Json,
    object::{Algo, Kind, Oid},
    repo::{self, Objects, Repo},
    sync::rpc::{self, Frame, Request},
    Error, Result,
};
use rocaos_packet::{
    CinvVaultState, HoroCoordFd00, IngestOutcome, PacketPlaneServer, ReliableServerEndpoint,
    T2_ROOT_SENTINEL,
};

use super::{super::Args, Daemon, Hosted};

/// The branch a sealed workspace is published on.
pub const BRANCH_PREFIX: &str = "refs/heads/workspaces/";
/// How often the lease file is checked.
const RELOAD: Duration = Duration::from_millis(100);
/// `<grant_id> <epoch>` per sealed lease, kept in the store so that a restarted daemon does not
/// issue a sealed epoch again (its datagrams could be replayed).
const SPENT_FILE: &str = "rocaos-serve.spent";

pub struct Lease {
    pub grant_id: u64,
    pub epoch: u16,
    pub secret: [u8; 32],
    pub workspace_id: String,
    /// Refs that `rocaos sync` may read and checkpoint to with this lease, besides the
    /// workspace's own branch.
    pub refs: Vec<String>,
}

pub fn secret_from_hex(hex: &str) -> Result<[u8; 32]> {
    hex.parse::<rocaos::Sha256Oid>()
        .map(|id| id.0)
        .map_err(|_| Error::usage("a lease secret is 64 hex digits"))
}

/// `{"leases":[{"grant_id":7,"epoch":1,"workspace_id":"w","secret_hex":"<64 hex>"}]}`, each
/// optionally with `"refs":["refs/heads/x"]`.
pub fn parse_leases(text: &str) -> Result<Vec<Lease>> {
    let bad = || Error::usage("bad lease file (see docs/ROCAOS_SERVE_AND_NETWORK_GIT.md)");
    let json = Json::parse(text).ok_or_else(bad)?;
    let entries = json.get("leases").and_then(Json::array).ok_or_else(bad)?;
    let leases = entries
        .iter()
        .map(|e| {
            let number = |key| e.get(key).and_then(Json::u64).ok_or_else(bad);
            let string = |key| e.get(key).and_then(Json::str).ok_or_else(bad);
            let lease = Lease {
                grant_id: number("grant_id")?,
                epoch: u16::try_from(number("epoch")?).ok().filter(|&e| e > 0).ok_or_else(bad)?,
                secret: secret_from_hex(string("secret_hex")?)?,
                workspace_id: string("workspace_id")?.into(),
                refs: match e.get("refs") {
                    None => Vec::new(),
                    Some(refs) => refs
                        .array()
                        .ok_or_else(bad)?
                        .iter()
                        .map(|r| r.str().map(str::to_string).ok_or_else(bad))
                        .collect::<Result<_>>()?,
                },
            };
            lease.refs.iter().try_for_each(|r| repo::check_ref_name(r))?;
            repo::check_ref_name(&format!("{BRANCH_PREFIX}{}", lease.workspace_id))?;
            Ok(lease)
        })
        .collect::<Result<Vec<_>>>()?;
    // `a` and `a/b` cannot both be branches.
    let nested = |a: &Lease, b: &Lease| {
        a.workspace_id.strip_prefix(&b.workspace_id).is_some_and(|rest| rest.starts_with('/'))
    };
    if leases.iter().any(|a| leases.iter().any(|b| nested(a, b))) {
        return Err(Error::usage("one leased workspace_id is a directory of another"));
    }
    Ok(leases)
}

pub struct Udp {
    socket: UdpSocket,
    lease_file: PathBuf,
    /// The lease file as last applied.
    loaded: String,
    /// The `rocaos sync` side of the port.
    sync: SyncState,
}

#[derive(Default)]
struct SyncState {
    /// The leases in force, by grant.
    leases: HashMap<u64, Lease>,
    /// The last answered request of each grant, for its further chunks and repeats.
    replies: HashMap<u64, (u64, Vec<u8>)>,
    /// Checkpoints done: a repeated datagram must not commit again.
    done: HashSet<(u64, u64)>,
}

/// Opens the store under its final owner and, with `--udp`, binds the socket and leases.
pub fn open(dir: &Path, args: &Args) -> Result<(Hosted, Option<Udp>)> {
    let udp = match (args.value::<String>("--udp")?, args.value::<String>("--lease-file")?) {
        (None, None) => None,
        (Some(addr), Some(file)) => {
            let socket = UdpSocket::bind(addr.as_str())?;
            socket.set_read_timeout(Some(RELOAD))?;
            Some(Udp { socket, lease_file: file.into(), loaded: String::new(), sync: SyncState::default() })
        }
        _ => return Err(Error::usage("--udp and --lease-file go together")),
    };
    let salt = SystemTime::now().duration_since(UNIX_EPOCH).map_or(1, |d| d.as_nanos() as u64);
    let horo = HoroCoordFd00::new(
        [1, 2, 3, 4, 0, 1, 2, 3],
        [1, 0, 2, 1, 0],
        T2_ROOT_SENTINEL,
        CinvVaultState::Free,
        1,
    )
    .map_err(|e| Error::io(e.to_string()))?;
    let repo = Repo::open_hosted(dir, |store| {
        ReliableServerEndpoint::new(PacketPlaneServer::new(store, horo, salt))
    })?;
    Ok((repo, udp))
}

impl Udp {
    pub fn local_addr(&self) -> std::io::Result<std::net::SocketAddr> {
        self.socket.local_addr()
    }

    /// Issues the leases of a changed lease file. An epoch only ever moves forward.
    fn reload(
        &mut self,
        daemon: &Daemon,
        leased: &mut HashMap<u64, u16>,
        blocked: &mut HashSet<u64>,
    ) -> Result<()> {
        let text = fs::read_to_string(&self.lease_file)?;
        if self.loaded == text {
            return Ok(());
        }
        // Recorded only on success: a half-written file is read again.
        let leases = parse_leases(&text)?;
        self.loaded = text;
        let sync_leases = &mut self.sync.leases;
        daemon.write(|repo| {
            repo.register_workspaces(leases.iter().map(|l| l.workspace_id.as_str()))?;
            let spent = spent_epochs(repo.dir())?;
            let server = &mut repo.host().server;
            for l in leases {
                let active = leased.get(&l.grant_id).copied().unwrap_or(0);
                if l.epoch <= active {
                    continue;
                }
                if spent.get(&l.grant_id).is_some_and(|&e| l.epoch <= e) {
                    eprintln!(
                        "rocaos serve: grant {} epoch {} is already sealed",
                        l.grant_id, l.epoch
                    );
                    continue;
                }
                let fail = |e: rocaos_packet::PacketError| Error::io(e.to_string());
                // The ledger counts epochs up one at a time.
                for _ in active + 1..l.epoch {
                    server.cornet.issue_lease(l.grant_id, l.secret, [0; 16]).map_err(fail)?;
                }
                server
                    .lease_workspace(l.grant_id, &l.workspace_id, true, l.secret, [0; 16])
                    .map_err(fail)?;
                leased.insert(l.grant_id, l.epoch);
                blocked.remove(&l.grant_id);
                sync_leases.insert(l.grant_id, l);
            }
            Ok(())
        })
    }
}

fn spent_epochs(dir: &Path) -> Result<HashMap<u64, u16>> {
    let text = match fs::read_to_string(dir.join(SPENT_FILE)) {
        Ok(text) => text,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let mut spent = HashMap::new();
    for line in text.lines() {
        let entry =
            line.split_once(' ').and_then(|(g, e)| Some((g.parse().ok()?, e.parse().ok()?)));
        let (grant, epoch): (u64, u16) =
            entry.ok_or_else(|| Error::corruption(format!("bad line in {SPENT_FILE}")))?;
        let highest = spent.entry(grant).or_insert(epoch);
        *highest = epoch.max(*highest);
    }
    Ok(spent)
}

fn record_spent(dir: &Path, grant: u64, epoch: u16) -> Result<()> {
    let mut file = fs::File::options().create(true).append(true).open(dir.join(SPENT_FILE))?;
    file.write_all(format!("{grant} {epoch}\n").as_bytes())?;
    file.sync_all()?;
    Ok(fs::File::open(dir)?.sync_all()?)
}

/// Commits a sealed tree on the workspace's branch, so that `git clone` carries it.
fn publish(daemon: &Daemon, repo: &mut Hosted, workspace: &str, tree: &str) -> Result<()> {
    let name = format!("{BRANCH_PREFIX}{workspace}");
    let old = repo.get_ref(Algo::Sha1, &name)?;
    if let Some(old) = old {
        let (_, body) = repo.get(&old)?;
        if body.starts_with(format!("tree {tree}\n").as_bytes()) {
            return Ok(());
        }
    }
    let parent = old.map(|p| format!("parent {p}\n")).unwrap_or_default();
    let now = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_secs());
    let who = format!("rocaos serve <rocaos@localhost> {now} +0000");
    let body = format!("tree {tree}\n{parent}author {who}\ncommitter {who}\n\nSeal {workspace}\n");
    let commit: Oid = repo.put(Algo::Sha1, Kind::Commit, body.as_bytes())?;
    daemon.update_ref(repo, &name, Some(commit), Some(old))
}

pub fn serve(daemon: Arc<Daemon>, mut udp: Udp) {
    let mut leased = HashMap::new();
    // Grants whose seal could not be published: silent until a newer lease, so that a
    // retransmission is not acknowledged as if it had worked.
    let mut blocked = HashSet::new();
    let mut checked: Option<Instant> = None;
    let mut buf = [0u8; 2048];
    let mut reported = String::new();
    loop {
        if checked.is_none_or(|at| at.elapsed() >= RELOAD) {
            checked = Some(Instant::now());
            match udp.reload(&daemon, &mut leased, &mut blocked) {
                Ok(()) => reported.clear(),
                Err(e) if e.message != reported => {
                    eprintln!("rocaos serve: lease file: {e}");
                    reported = e.message;
                }
                Err(_) => {}
            }
        }
        let Ok((len, peer)) = udp.socket.recv_from(&mut buf) else { continue };
        // Bytes 24..32 of a datagram are its grant id.
        let grant = buf[..len].get(24..32).and_then(|b| b.try_into().ok()).map(u64::from_be_bytes);
        let Some(grant) = grant.filter(|g| !blocked.contains(g)) else { continue };
        if let Some(grant) = Frame::grant_of(rpc::REQUEST_MAGIC, &buf[..len]) {
            if let Some(reply) = udp.sync.answer(&daemon, grant, &buf[..len]) {
                let _ = udp.socket.send_to(&reply, peer);
            }
            continue;
        }
        // Rejected datagrams get no answer and change nothing.
        let Ok(handled) = daemon.receive(&buf[..len], grant, &leased) else { continue };
        match handled {
            Ok(sack) => {
                let _ = udp.socket.send_to(&sack, peer);
            }
            Err(e) => {
                blocked.insert(grant);
                eprintln!("rocaos serve: udp: {e}");
            }
        }
    }
}

/// Whether a lease may make a request: its own workspace and refs, and blobs by id.
fn permitted(lease: &Lease, request: &Request) -> bool {
    let own = format!("{BRANCH_PREFIX}{}", lease.workspace_id);
    let listed = |name: &String| *name == own || lease.refs.contains(name);
    match request {
        Request::Sketch { handle } => *handle == lease.workspace_id,
        Request::Manifest { source } if source.is_ref => listed(&source.name),
        Request::Manifest { source } => source.name == lease.workspace_id,
        Request::Blob { .. } => true,
        // Writes go through the reliable session.
        Request::Apply { .. } => false,
        Request::Checkpoint { handle, name } => *handle == lease.workspace_id && listed(name),
    }
}

impl SyncState {
    /// The reply datagram to an `RSQ1` request; unauthenticated ones get none.
    fn answer(&mut self, daemon: &Daemon, grant: u64, wire: &[u8]) -> Option<Vec<u8>> {
        let lease = self.leases.get(&grant)?;
        let frame = Frame::open(rpc::REQUEST_MAGIC, &lease.secret, wire).ok()?;
        if frame.epoch != lease.epoch {
            return None;
        }
        if self.replies.get(&grant).is_none_or(|(nonce, _)| *nonce != frame.nonce) {
            let result = Request::decode(&frame.body).and_then(|request| {
                if !permitted(lease, &request) {
                    return Err(Error::usage("the lease does not permit this (see its \"refs\")"));
                }
                if matches!(request, Request::Checkpoint { .. }) {
                    if !self.done.insert((grant, frame.nonce)) {
                        return Err(Error::usage("repeated checkpoint request"));
                    }
                    daemon.write(|repo| rpc::handle(repo, &request))
                } else {
                    let mut repo = daemon.repo.lock().map_err(|_| Error::io("writer lock"))?;
                    rpc::handle(&mut repo, &request)
                }
            });
            self.replies.insert(grant, (frame.nonce, rpc::encode_reply(result)));
        }
        let data = &self.replies[&grant].1;
        let start = (frame.chunk as usize).checked_mul(rpc::REPLY_CHUNK)?;
        let end = data.len().min(start.checked_add(rpc::REPLY_CHUNK)?);
        Frame {
            total: u32::try_from(data.len()).ok()?,
            body: data.get(start..end)?.to_vec(),
            ..frame
        }
        .seal(rpc::REPLY_MAGIC, &lease.secret)
        .ok()
    }
}

impl Daemon {
    /// Applies one datagram. What it wrote is durable before the returned SACK is sent. The
    /// read view is only refreshed when a seal publishes a branch.
    fn receive(
        &self,
        wire: &[u8],
        grant: u64,
        leased: &HashMap<u64, u16>,
    ) -> Result<Result<Vec<u8>>> {
        let mut repo = self.repo.lock().map_err(|_| Error::io("writer lock"))?;
        let handled = repo.host().handle(wire).map_err(|e| Error::io(e.to_string()))?;
        if handled.applied.is_empty() {
            return Ok(Ok(handled.sack));
        }
        let mut sealed = false;
        let mut done = repo.flush();
        for outcome in &handled.applied {
            if let IngestOutcome::WorkspaceCheckpointed { workspace_id, root_tree_hex } = outcome {
                sealed = true;
                done = done
                    .and_then(|()| publish(self, &mut repo, workspace_id, root_tree_hex))
                    .and_then(|()| repo.flush())
                    .and_then(|()| match leased.get(&grant) {
                        Some(&epoch) => record_spent(repo.dir(), grant, epoch),
                        None => Ok(()),
                    });
            }
        }
        drop(repo);
        if sealed {
            self.write(|_| Ok(()))?;
        }
        Ok(done.map(|()| handled.sack))
    }
}
