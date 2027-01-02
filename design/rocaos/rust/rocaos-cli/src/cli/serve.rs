//! Standalone HTTP and reliable rotary UDP daemon. No process execution in this module.
mod admin;
mod archive;
mod git_http;
mod http;
mod inspect;
mod search;
mod udp;
mod ui;
pub use udp::{parse_leases, secret_from_hex, Lease};

use super::{path, read_token, Args};
use http::{Request, Response};
use rocaos::HeadStatus;
use rocaos_cli::{
    object::{self, Algo, Kind, Oid},
    replicate::{proto::Request as ReplicaRequest, serve as replication},
    repo::{Objects, Repo, Snapshot},
    sync::rpc,
    Error, Result,
};
use rocaos_packet::ReliableServerEndpoint;
use std::{
    io::Write,
    net::TcpListener,
    sync::{
        atomic::{AtomicU64, AtomicUsize, Ordering},
        Arc, Mutex, RwLock,
    },
    thread,
    time::Duration,
};

/// Writes between two index snapshots.
const SNAPSHOT_EVERY: u64 = 256;
/// Connections served at once; more are answered `503`.
const MAX_CONNECTIONS: usize = 64;

type Hosted = Repo<ReliableServerEndpoint>;
struct View {
    snapshot: Snapshot,
    refs: Vec<(String, Oid)>,
    head: Option<String>,
    /// The SHA-256 refs and `HEAD`, which Git over HTTP does not serve.
    refs256: Vec<(String, Oid)>,
    head256: Option<String>,
}
struct Daemon {
    repo: Mutex<Hosted>,
    current: RwLock<Arc<View>>,
    writes: AtomicU64,
    admin: admin::State,
}
impl Daemon {
    fn capture(repo: &Hosted) -> Result<Arc<View>> {
        Ok(Arc::new(View {
            snapshot: repo.snapshot()?,
            refs: repo.refs(Algo::Sha1)?,
            head: repo.head_ref(Algo::Sha1)?,
            refs256: repo.refs(Algo::Sha256)?,
            head256: repo.head_ref(Algo::Sha256)?,
        }))
    }
    fn view(&self) -> Result<Arc<View>> {
        Ok(self.current.read().map_err(|_| Error::io("snapshot lock"))?.clone())
    }
    fn write<T>(&self, f: impl FnOnce(&mut Hosted) -> Result<T>) -> Result<T> {
        let mut repo = self.repo.lock().map_err(|_| Error::io("writer lock"))?;
        let result = f(&mut repo);
        // Even a partially failed import may have written valid objects. Publish a fresh view.
        let published = self.publish(&mut repo);
        // After a commit whose maintenance failed, what fails next must not refuse the update.
        let committed = repo.take_post_commit();
        match published {
            Err(e) if committed => eprintln!("rocaos serve: warning: committed, but: {e}"),
            other => other?,
        }
        result
    }
    fn publish(&self, repo: &mut Hosted) -> Result<()> {
        repo.flush()?;
        // An index snapshot lets the engine unlink the WAL segments it supersedes.
        if self.writes.fetch_add(1, Ordering::Relaxed) % SNAPSHOT_EVERY == SNAPSHOT_EVERY - 1 {
            repo.store().write_snapshot()?;
        }
        *self.current.write().map_err(|_| Error::io("snapshot lock"))? = Self::capture(repo)?;
        Ok(())
    }
    fn update_ref(
        &self,
        repo: &mut Hosted,
        name: &str,
        new: Option<Oid>,
        expected: Option<Option<Oid>>,
    ) -> Result<()> {
        if let Some(new) = new {
            if name.starts_with("refs/heads/") && repo.get(&new)?.0 != Kind::Commit {
                return Err(Error::usage("branch target must be a commit"));
            }
            let clashes = |other: &str, prefix: &str| {
                other.strip_prefix(prefix).is_some_and(|r| r.starts_with('/'))
            };
            if repo.refs(Algo::Sha1)?.iter().any(|(n, _)| clashes(n, name) || clashes(name, n)) {
                return Err(Error::new(
                    rocaos_cli::EXIT_CONFLICT,
                    "directory/file conflict with another ref",
                ));
            }
            repo.set_ref(name, new, expected)
        } else {
            let old = repo.get_ref(Algo::Sha1, name)?;
            if expected.is_some_and(|e| e != old) {
                return Err(Error::new(rocaos_cli::EXIT_CONFLICT, "stale ref"));
            }
            match old {
                Some(old) => repo.delete_ref(Algo::Sha1, name, Some(old)),
                None => Ok(()),
            }
        }
    }
}

fn failure(e: Error) -> Response {
    Response::text(
        match e.code {
            1 => 404,
            2 => 400,
            4 => 409,
            6 => 422,
            _ => 500,
        },
        e,
    )
}
fn decode(s: &str) -> Result<String> {
    String::from_utf8(decode_bytes(s)?).map_err(|_| Error::usage("invalid UTF-8"))
}
/// Percent and `+` decoding; Git paths need not be UTF-8.
fn decode_bytes(s: &str) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    let mut b = s.as_bytes().iter().copied();
    while let Some(c) = b.next() {
        out.push(match c {
            b'+' => b' ',
            b'%' => {
                let mut digit = || b.next().and_then(|c| (c as char).to_digit(16));
                let (hi, lo) = digit().zip(digit()).ok_or_else(|| Error::usage("bad escape"))?;
                (hi * 16 + lo) as u8
            }
            _ => c,
        });
    }
    Ok(out)
}
fn form(s: &str) -> Result<Vec<(String, String)>> {
    s.split('&')
        .filter(|s| !s.is_empty())
        .map(|s| {
            let (k, v) = s.split_once('=').unwrap_or((s, ""));
            Ok((decode(k)?, decode(v)?))
        })
        .collect()
}
fn field<'a>(fields: &'a [(String, String)], key: &str) -> Option<&'a str> {
    fields.iter().find(|(k, _)| k == key).map(|(_, v)| v.as_str())
}
fn optional_oid(s: &str) -> Result<Option<Oid>> {
    if s.is_empty() || (s.len() == 40 && s.bytes().all(|b| b == b'0')) {
        Ok(None)
    } else {
        Ok(Some(Oid::parse(s)?))
    }
}
fn handle(d: &Daemon, r: Request) -> Result<Response> {
    // Git remotes may carry any path prefix: the daemon serves one store.
    let route = ["/info/refs", "/git-upload-pack", "/git-receive-pack"]
        .into_iter()
        .find(|end| r.path.ends_with(end))
        .unwrap_or(&r.path);
    if ui::serves(route) {
        return Ok(ui::handle(d, &r));
    }
    match (r.method.as_str(), route) {
        ("GET", "/healthz") => Ok(Response::json("{\"ok\":true}".into())),
        ("GET", "/stats") => stats(d),
        (_, p) if p == "/metrics" || p.starts_with("/admin/") => admin::handle(d, &r),
        ("GET" | "HEAD", "/archive") => archive::handle(d, &r.query),
        ("GET" | "HEAD", "/log") => inspect::log(d, &r.query),
        ("GET" | "HEAD", "/blame") => inspect::blame(d, &r.query),
        ("GET" | "HEAD", "/tree") => inspect::tree(d, &r.query),
        ("GET" | "HEAD", "/diff") => inspect::diff(d, &r.query),
        ("GET" | "HEAD", "/grep") => search::handle(d, &r.query),
        ("POST", "/sync") => Ok(Response::new(
            200,
            "application/octet-stream",
            rpc::encode_reply(sync(d, &r.body)),
        )),
        ("POST", "/replicate") => Ok(Response::new(
            200,
            "application/octet-stream",
            rpc::encode_reply(replicate(d, &r.body)),
        )),
        ("GET", "/info/refs") => {
            let f = form(&r.query)?;
            git_http::info_refs(&*d.view()?, field(&f, "service").unwrap_or(""))
        }
        ("POST", "/git-upload-pack") => git_http::upload_pack(&*d.view()?, &r.body),
        ("POST", "/git-receive-pack") => git_http::receive_pack(d, &r.body),
        ("GET" | "HEAD", p) if p.starts_with("/object/") && p.len() > 8 => {
            let oid = Oid::parse(&p[8..])?;
            let v = d.view()?;
            match v.snapshot.head(&oid)? {
                HeadStatus::Live => {
                    let (k, b) = v.snapshot.get(&oid)?;
                    Ok(Response::new(200, "application/octet-stream", object::frame(k, &b)))
                }
                HeadStatus::Tombstoned => Ok(Response::text(410, "tombstoned")),
                HeadStatus::Missing => Ok(Response::text(404, "missing")),
            }
        }
        ("POST", "/object/" | "/object") => {
            let nul = r
                .body
                .iter()
                .position(|&b| b == 0)
                .ok_or_else(|| Error::usage("expected framed Git object"))?;
            let header = std::str::from_utf8(&r.body[..nul])
                .map_err(|_| Error::usage("bad object header"))?;
            let (kind, size) =
                header.split_once(' ').ok_or_else(|| Error::usage("bad object header"))?;
            let body = &r.body[nul + 1..];
            if size.parse::<usize>().ok() != Some(body.len()) {
                return Err(Error::usage("object size mismatch"));
            }
            let kind = Kind::parse(kind)?;
            let fields = form(&r.query)?;
            let algo =
                if field(&fields, "format") == Some("sha256") { Algo::Sha256 } else { Algo::Sha1 };
            let oid = d.write(|repo| repo.put(algo, kind, body))?;
            Ok(Response::text(200, oid))
        }
        ("GET", "/ref") => {
            let f = form(&r.query)?;
            let name = field(&f, "name").ok_or_else(|| Error::usage("name required"))?;
            let v = d.view()?;
            let (_, oid) = v
                .refs
                .iter()
                .find(|(n, _)| n == name)
                .ok_or_else(|| Error::not_found("ref missing"))?;
            Ok(Response::text(200, oid))
        }
        ("POST", "/ref") => {
            let text = std::str::from_utf8(&r.body).map_err(|_| Error::usage("bad ref request"))?;
            let fields = if text.trim_start().starts_with('{') {
                use rocaos_cli::json::Json;
                let json = Json::parse(text).ok_or_else(|| Error::usage("bad JSON"))?;
                ["name", "new", "old"]
                    .iter()
                    .filter_map(|key| {
                        json.get(key).map(|v| {
                            let value = if matches!(v, Json::Null) {
                                Ok("")
                            } else {
                                v.str().ok_or_else(|| {
                                    Error::usage("ref fields must be strings or null")
                                })
                            };
                            value.map(|s| (key.to_string(), s.to_string()))
                        })
                    })
                    .collect::<Result<Vec<_>>>()?
            } else {
                form(text)?
            };
            let name = field(&fields, "name").ok_or_else(|| Error::usage("name required"))?;
            let new =
                optional_oid(field(&fields, "new").ok_or_else(|| Error::usage("new required"))?)?;
            let old = field(&fields, "old").map(optional_oid).transpose()?;
            d.write(|repo| d.update_ref(repo, name, new, old))?;
            Ok(Response::text(200, "ok"))
        }
        _ => Ok(Response::text(404, "not found")),
    }
}

/// `POST /sync`: one request of `rocaos sync`.
fn sync(d: &Daemon, body: &[u8]) -> Result<Vec<u8>> {
    let request = rpc::Request::decode(body)?;
    match &request {
        // As for `POST /ref`: branches and tags only.
        rpc::Request::Checkpoint { name, .. }
            if !(name.starts_with("refs/heads/") || name.starts_with("refs/tags/")) =>
        {
            Err(Error::usage("only heads and tags may be written over HTTP"))
        }
        rpc::Request::Apply { .. } | rpc::Request::Checkpoint { .. } => {
            d.write(|repo| rpc::handle(repo, &request))
        }
        _ => {
            let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
            rpc::handle(&mut repo, &request)
        }
    }
}

/// `POST /replicate`: one request of `rocaos replicate`.
fn replicate(d: &Daemon, body: &[u8]) -> Result<Vec<u8>> {
    let request = ReplicaRequest::decode(body)?;
    match &request {
        // As for `POST /ref`: without a token, branches and tags only.
        ReplicaRequest::Update { updates, .. }
            if !d.admin.authenticated()
                && !updates.iter().all(|u| {
                    u.name.starts_with("refs/heads/") || u.name.starts_with("refs/tags/")
                }) =>
        {
            Err(Error::usage(
                "without --bearer-token-file only heads and tags may be written over HTTP",
            ))
        }
        // Objects are read from the published view, so that pushes go on meanwhile. Unsealed
        // UDP writes are not in it yet: those are read under the writer lock.
        ReplicaRequest::Plan { .. } | ReplicaRequest::Fetch { .. } => {
            match replication::read(&d.view()?.snapshot, &request) {
                Some(Ok(answer)) => Ok(answer),
                _ => {
                    let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
                    replication::handle(&mut repo, &request)
                }
            }
        }
        ReplicaRequest::State { .. } | ReplicaRequest::Missing { .. } => {
            let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
            replication::handle(&mut repo, &request)
        }
        _ => d.write(|repo| replication::handle(repo, &request)),
    }
}

fn stats(d: &Daemon) -> Result<Response> {
    let refs = d.view()?.refs.len();
    let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
    let info = repo.store().recovery_info()?;
    let udp = repo.host().stats;
    Ok(Response::json(format!(
        "{{\"ok\":true,\"sha1_refs\":{refs},\"had_truncation\":{},\"active_segment_count\":{},\
         \"wal_records_replayed\":{},\"udp_frames_applied\":{},\"udp_datagrams_rejected\":{}}}",
        info.had_truncation,
        info.active_segment_count,
        info.wal_records_replayed,
        udp.applied,
        udp.rejected,
    )))
}

fn base64(s: &str) -> Option<Vec<u8>> {
    let mut acc = 0u32;
    let mut bits = 0;
    let mut out = Vec::new();
    for c in s.bytes().take_while(|&c| c != b'=') {
        let v = match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        };
        acc = (acc << 6) | u32::from(v);
        bits += 6;
        if bits >= 8 {
            bits -= 8;
            out.push((acc >> bits) as u8);
        }
    }
    Some(out)
}
/// Compares without stopping at the first difference.
fn same(a: &str, b: &str) -> bool {
    a.len() == b.len() && a.bytes().zip(b.bytes()).fold(0, |d, (x, y)| d | (x ^ y)) == 0
}
fn authorized(r: &Request, token: &Option<String>) -> bool {
    let Some(token) = token else { return true };
    let Some(auth) = r.header("authorization") else { return false };
    if let Some(bearer) = auth.strip_prefix("Bearer ") {
        return same(bearer, token);
    }
    auth.strip_prefix("Basic ")
        .and_then(base64)
        .and_then(|s| String::from_utf8(s).ok())
        .and_then(|s| s.split_once(':').map(|(_, p)| p.to_string()))
        .is_some_and(|p| same(&p, token))
}

pub fn run(args: &Args) -> Result<()> {
    args.allow(&["--http", "--udp", "--lease-file", "--bearer-token-file", "--backup-root"])?;
    let [dir] = args.exactly(1)?;
    let addr = args.value::<String>("--http")?.ok_or_else(|| Error::usage("--http required"))?;
    let token = read_token(args)?;
    let backup_root = args.value::<String>("--backup-root")?;
    let admin = admin::State::new(token.is_some(), backup_root.as_deref().map(path))?;
    let listener = TcpListener::bind(&addr)?;
    let (repo, socket) = udp::open(path(dir), args)?;
    let current = RwLock::new(Daemon::capture(&repo)?);
    let d = Arc::new(Daemon { repo: Mutex::new(repo), current, writes: AtomicU64::new(0), admin });
    eprintln!("rocaos serve HTTP {}", listener.local_addr()?);
    if let Some(socket) = socket {
        eprintln!("rocaos serve UDP {}", socket.local_addr()?);
        let d = d.clone();
        thread::spawn(move || udp::serve(d, socket));
    }
    let sessions = Arc::new(ui::Sessions::new(token)?);
    let open = Arc::new(AtomicUsize::new(0));
    for stream in listener.incoming() {
        let Ok(mut stream) = stream else {
            // Out of descriptors: do not spin.
            thread::sleep(Duration::from_millis(50));
            continue;
        };
        if open.fetch_add(1, Ordering::SeqCst) >= MAX_CONNECTIONS {
            open.fetch_sub(1, Ordering::SeqCst);
            let _ = stream.write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n");
            continue;
        }
        let (d, sessions, slot) = (d.clone(), sessions.clone(), Slot(open.clone()));
        thread::spawn(move || {
            let _slot = slot;
            let gate = |r: &Request| sessions.gate(r);
            let _ = http::connection(stream, gate, |r| {
                let count = d.admin.count(&r);
                let response = match ui::login(&sessions, &r) {
                    Some(response) => response,
                    None => handle(&d, r).unwrap_or_else(failure),
                };
                count.response(&response);
                response
            });
        });
    }
    Ok(())
}

/// Gives a connection slot back, also when its thread panics.
struct Slot(Arc<AtomicUsize>);
impl Drop for Slot {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}
