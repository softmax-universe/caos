//! The three ways to reach the store: in process, `POST /sync`, and UDP (`RSQ1` requests for
//! everything that reads, the reliable rotary session for writes).

use std::{
    fs,
    io::{Read, Write},
    net::{TcpStream, ToSocketAddrs, UdpSocket},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

use rocaos_cli::{
    repo::Repo,
    sync::rpc::{self, Change, Frame, Request},
    Error, Result,
};
use rocaos_packet::{
    CinvVaultState, HoroCoordFd00, PacketError, PacketPlaneRunner, Phase5Datagram,
    ReliableRunnerTransport, T2_ROOT_SENTINEL,
};

use super::super::{
    serve::{parse_leases, Lease},
    Args,
};

const HTTP_TIMEOUT: Duration = Duration::from_secs(120);
/// Give up after this long without an answer.
const SILENCE: Duration = Duration::from_secs(10);
const RESEND: Duration = Duration::from_millis(200);
/// Reply chunks asked for at once.
const WINDOW: usize = 16;
const MAX_REPLY: u32 = 1 << 28;
const NO_ANSWER: &str =
    "no answer: check the address, grant, secret, ref permissions and that the lease epoch is new";

pub enum Target {
    Local(Box<Repo>),
    Http { address: String, token: Option<String> },
    Udp(Box<Udp>),
}

pub struct Udp {
    socket: UdpSocket,
    lease: Lease,
    nonce: u64,
    /// The write session, once something was written.
    session: Option<Session>,
}

struct Session {
    runner: PacketPlaneRunner,
    tx: ReliableRunnerTransport,
    started: Instant,
}

fn packet(e: PacketError) -> Error {
    Error::io(e.to_string())
}

impl Target {
    pub fn open(url: &str, handle: &str, create: bool, args: &Args) -> Result<Target> {
        let token = args.value::<String>("--bearer-token-file")?;
        let lease_file = args.value::<String>("--lease-file")?;
        if let Some(address) = url.strip_prefix("udp://") {
            let file = lease_file.ok_or_else(|| Error::usage("udp:// needs --lease-file"))?;
            let lease = parse_leases(&fs::read_to_string(file)?)?
                .into_iter()
                .find(|l| l.workspace_id == handle)
                .ok_or_else(|| Error::usage(format!("no lease for workspace {handle}")))?;
            let peer = address
                .trim_end_matches('/')
                .to_socket_addrs()?
                .next()
                .ok_or_else(|| Error::usage(format!("cannot resolve {address}")))?;
            let socket = UdpSocket::bind(if peer.is_ipv6() { "[::]:0" } else { "0.0.0.0:0" })?;
            socket.connect(peer)?;
            let nonce = SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(1, |d| d.as_nanos() as u64);
            return Ok(Target::Udp(Box::new(Udp { socket, lease, nonce, session: None })));
        }
        if let Some(address) = url.strip_prefix("http://") {
            let token = token
                .map(fs::read_to_string)
                .transpose()?
                .map(|t| t.trim_end_matches(['\r', '\n']).to_string());
            if token.as_ref().is_some_and(|t| t.is_empty() || t.contains(['\r', '\n'])) {
                return Err(Error::usage("token file must hold one nonempty line"));
            }
            let address = address.trim_end_matches('/').to_string();
            return Ok(Target::Http { address, token });
        }
        let dir = url
            .strip_prefix("rocaos://")
            .filter(|d| d.starts_with('/'))
            .ok_or_else(|| Error::usage("target: rocaos:///path, http://h:p or udp://h:p"))?;
        // Only a push creates a store.
        let open = if create { Repo::open_or_create } else { Repo::open };
        Ok(Target::Local(Box::new(open(dir.as_ref())?)))
    }

    pub fn call(&mut self, request: &Request) -> Result<Vec<u8>> {
        match self {
            Target::Local(repo) => rpc::handle(repo, request),
            Target::Http { address, token } => {
                http(address, token.as_deref(), &request.encode()?)
            }
            Target::Udp(udp) => udp.call(&request.encode()?),
        }
    }

    /// Applies changes to a workspace, deletions first, creating it if needed.
    pub fn apply(&mut self, handle: &str, changes: Vec<Change>, batch: usize) -> Result<()> {
        if let Target::Udp(udp) = self {
            return udp.apply(&changes);
        }
        let mut pending = Vec::new();
        let mut size = 0;
        let mut rest = changes.into_iter().peekable();
        loop {
            while size < batch {
                let Some(c) = rest.next() else { break };
                size += c.path.len() + c.file.as_ref().map_or(0, |f| f.1.len());
                pending.push(c);
            }
            let changes = std::mem::take(&mut pending);
            size = 0;
            self.call(&Request::Apply { handle: handle.into(), changes })?;
            if rest.peek().is_none() {
                return Ok(());
            }
        }
    }

    /// Ends a write session: over UDP the seal publishes `refs/heads/workspaces/<handle>`.
    pub fn seal(&mut self) -> Result<()> {
        let Target::Udp(udp) = self else { return Ok(()) };
        let Some(session) = udp.session.as_mut() else { return Ok(()) };
        let seal = session.runner.build_seal_checkpoint_datagram().map_err(packet)?;
        session.send(&udp.socket, &[seal])
    }
}

fn http(address: &str, token: Option<&str>, body: &[u8]) -> Result<Vec<u8>> {
    let mut stream = TcpStream::connect(address)?;
    stream.set_read_timeout(Some(HTTP_TIMEOUT))?;
    stream.set_write_timeout(Some(HTTP_TIMEOUT))?;
    let auth = token.map(|t| format!("Authorization: Bearer {t}\r\n")).unwrap_or_default();
    let head = format!(
        "POST /sync HTTP/1.1\r\nHost: {address}\r\n{auth}Content-Length: {}\r\n\
         Connection: close\r\n\r\n",
        body.len()
    );
    stream.write_all(head.as_bytes())?;
    stream.write_all(body)?;
    let mut reply = Vec::new();
    stream.read_to_end(&mut reply)?;
    let end = reply
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| Error::io("bad HTTP response"))?;
    let head = String::from_utf8_lossy(&reply[..end]).into_owned();
    let body = reply.split_off(end + 4);
    let status = head.split(' ').nth(1).unwrap_or_default();
    if status != "200" {
        return Err(Error::io(format!(
            "server answered {status}: {}",
            String::from_utf8_lossy(&body).trim()
        )));
    }
    let length = head
        .lines()
        .find_map(|l| l.strip_prefix("Content-Length: "))
        .and_then(|n| n.parse::<usize>().ok());
    if length != Some(body.len()) {
        return Err(Error::io("truncated HTTP response"));
    }
    rpc::decode_reply(body)
}

impl Udp {
    fn call(&mut self, body: &[u8]) -> Result<Vec<u8>> {
        self.socket.set_nonblocking(false)?;
        self.socket.set_read_timeout(Some(RESEND))?;
        self.nonce = self.nonce.wrapping_add(1);
        let frame = |chunk: u32| {
            Frame {
                grant: self.lease.grant_id,
                epoch: self.lease.epoch,
                nonce: self.nonce,
                chunk,
                total: body.len() as u32,
                body: body.to_vec(),
            }
            .seal(rpc::REQUEST_MAGIC, &self.lease.secret)
        };
        // Chunk 0 tells the length of the reply.
        let mut chunks: Vec<Option<Vec<u8>>> = vec![None];
        let mut total = 0;
        let mut heard = Instant::now();
        let mut buf = [0u8; 2048];
        while chunks.iter().any(Option::is_none) {
            let wanted: Vec<usize> =
                (0..chunks.len()).filter(|&i| chunks[i].is_none()).take(WINDOW).collect();
            for &i in &wanted {
                // A refused port is silence.
                let _ = self.socket.send(&frame(i as u32)?);
            }
            let mut missing = wanted.len();
            while missing > 0 {
                let Ok(n) = self.socket.recv(&mut buf) else { break };
                let Ok(reply) = Frame::open(rpc::REPLY_MAGIC, &self.lease.secret, &buf[..n])
                else {
                    continue;
                };
                if reply.nonce != self.nonce || reply.total > MAX_REPLY {
                    continue;
                }
                if chunks.len() == 1 && chunks[0].is_none() {
                    total = reply.total as usize;
                    chunks.resize(total.div_ceil(rpc::REPLY_CHUNK).max(1), None);
                }
                if let Some(slot @ None) = chunks.get_mut(reply.chunk as usize) {
                    *slot = Some(reply.body);
                    heard = Instant::now();
                    missing = missing.saturating_sub(1);
                }
            }
            if heard.elapsed() > SILENCE {
                return Err(Error::io(NO_ANSWER));
            }
        }
        let data: Vec<u8> = chunks.into_iter().flatten().flatten().collect();
        if data.len() != total {
            return Err(Error::io("the reply changed while it was read; try again"));
        }
        rpc::decode_reply(data)
    }

    fn apply(&mut self, changes: &[Change]) -> Result<()> {
        let horo = HoroCoordFd00::new(
            [1, 2, 3, 4, 0, 1, 2, 3],
            [1, 0, 2, 1, 0],
            T2_ROOT_SENTINEL,
            CinvVaultState::Free,
            2,
        )
        .map_err(packet)?;
        let l = &self.lease;
        let mut session = Session {
            runner: PacketPlaneRunner::new(
                l.grant_id, l.epoch, l.secret, &l.workspace_id, true, horo, 128,
            ),
            tx: ReliableRunnerTransport::new(l.grant_id, l.epoch, l.secret),
            started: Instant::now(),
        };
        let mut datagrams = Vec::new();
        for c in changes {
            match &c.file {
                None => datagrams
                    .push(session.runner.build_delete_datagram(&c.path, &[0; 5]).map_err(packet)?),
                Some((mode, body)) => datagrams.extend(
                    session
                        .runner
                        .build_put_or_chunked_datagrams(&c.path, mode, body, &[0; 5])
                        .map_err(packet)?,
                ),
            }
        }
        session.send(&self.socket, &datagrams)?;
        self.session = Some(session);
        Ok(())
    }
}

impl Session {
    /// Sends the datagrams and waits until every one is applied.
    fn send(&mut self, socket: &UdpSocket, datagrams: &[Phase5Datagram]) -> Result<()> {
        socket.set_nonblocking(true)?;
        let mut link = socket.try_clone()?;
        for d in datagrams {
            self.tx.submit(d).map_err(packet)?;
        }
        let (mut heard, mut at) = (self.tx.stats.sacks_received, Instant::now());
        while !self.tx.is_idle() {
            let now = self.started.elapsed().as_millis() as u64;
            self.tx.poll(now, &mut link).map_err(packet)?;
            if self.tx.stats.sacks_received != heard {
                (heard, at) = (self.tx.stats.sacks_received, Instant::now());
            } else if at.elapsed() > SILENCE {
                return Err(Error::io(NO_ANSWER));
            }
            std::thread::sleep(Duration::from_micros(200));
        }
        Ok(())
    }
}
