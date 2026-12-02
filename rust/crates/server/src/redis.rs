//! The server's redis client: RESP over a small pool of persistent connections.
//!
//! Every command used to dial a fresh `TcpStream` with no connect timeout, so a
//! `/status?all=1` walk paid up to 10,000 handshakes and a dead redis address
//! (which swallows SYNs rather than refusing them, see AGENTS.md) could hold a
//! request for a whole TCP retransmit cycle. Now:
//!
//! - connections are kept, per address, in a pool of at most
//!   `CAOS_REDIS_POOL_MAX_IDLE` idle ones (default 16). A connection that saw
//!   ANY error — I/O, protocol, or a redis error reply — is dropped, never
//!   returned, so the pool only ever holds streams positioned at a reply
//!   boundary;
//! - a pooled connection the peer has closed is noticed before use (a
//!   non-blocking peek) and, if it closes under us before the first reply byte,
//!   the command is sent once more on a FRESH connection. Nothing was answered
//!   on the stale one, so this is not a retry of an answered command;
//! - dialing is bounded by `CAOS_REDIS_CONNECT_TIMEOUT_MS` (default 2000) and
//!   every read and write by `CAOS_REDIS_IO_TIMEOUT_MS` (default 5000, the
//!   timeout the per-command connections had).
//!
//! Errors are still plain `String`s, and a redis that is down still answers
//! every call with an `Err` — callers treat redis as best-effort exactly as
//! they did, so their degradation is unchanged; it only arrives faster.

use std::collections::HashMap;
use std::io::{BufRead, BufReader, Read, Write};
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

/// The largest bulk string a reply may declare. The header's length is read off
/// the wire and used to size a buffer, so without a bound a corrupt or hostile
/// stream could make the server allocate whatever it says. What this server
/// stores is small — `<kind> <hash>` results, ticket states (whose failure
/// messages are the longest values, kilobytes at most), trace events and secret
/// grant records — so 64 MiB is orders of magnitude above any real value and
/// still far below redis's own 512 MiB ceiling.
pub(crate) const MAX_BULK_BYTES: usize = 64 * 1024 * 1024;

/// The longest reply HEADER line (`$<len>`, `*<n>`, `:<n>`, `+OK`, `-ERR …`).
/// Error replies are the long ones and are a sentence; this only stops a
/// stream with no newline from growing a `String` without end.
const MAX_LINE_BYTES: u64 = 64 * 1024;

/// How many commands one pipelined exchange carries before the next one starts.
/// Keeps a single write (and the reply buffer redis builds for it) bounded.
const PIPELINE_CHUNK: usize = 256;

struct Settings {
    connect_timeout: Duration,
    io_timeout: Duration,
    max_idle: usize,
}

fn settings() -> &'static Settings {
    static SETTINGS: OnceLock<Settings> = OnceLock::new();
    SETTINGS.get_or_init(|| {
        let number = |name: &str, default: u64| {
            std::env::var(name)
                .ok()
                .and_then(|v| v.trim().parse::<u64>().ok())
                .unwrap_or(default)
        };
        Settings {
            // Zero would be "no timeout" to some APIs and an error to others.
            connect_timeout: Duration::from_millis(
                number("CAOS_REDIS_CONNECT_TIMEOUT_MS", 2_000).max(1),
            ),
            io_timeout: Duration::from_millis(number("CAOS_REDIS_IO_TIMEOUT_MS", 5_000).max(1)),
            max_idle: number("CAOS_REDIS_POOL_MAX_IDLE", 16) as usize,
        }
    })
}

/// One connection: the stream, behind the reader that consumes its replies.
/// Writes go to `reader.get_mut()`.
struct Conn {
    reader: BufReader<TcpStream>,
}

/// Idle connections, by address. Keyed because callers pass the address on
/// every call (the config's, or a test's fake), not once at startup.
fn pool() -> &'static Mutex<HashMap<String, Vec<Conn>>> {
    static POOL: OnceLock<Mutex<HashMap<String, Vec<Conn>>>> = OnceLock::new();
    POOL.get_or_init(|| Mutex::new(HashMap::new()))
}

/// A pooled connection that still looks usable, if there is one.
fn checkout(addr: &str) -> Option<Conn> {
    loop {
        let conn = pool()
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get_mut(addr)?
            .pop()?;
        if open(&conn) {
            return Some(conn);
        }
    }
}

/// Whether an idle connection is still open with nothing unread on it. A peer
/// that closed it has left an EOF to read; a desynchronised one, bytes. Either
/// way it is not at a reply boundary and is dropped.
fn open(conn: &Conn) -> bool {
    if !conn.reader.buffer().is_empty() {
        return false;
    }
    let stream = conn.reader.get_ref();
    if stream.set_nonblocking(true).is_err() {
        return false;
    }
    let mut byte = [0u8; 1];
    let peeked = stream.peek(&mut byte);
    let restored = stream.set_nonblocking(false).is_ok();
    restored && matches!(peeked, Err(e) if e.kind() == std::io::ErrorKind::WouldBlock)
}

/// Return a connection after a clean exchange, unless the pool is full or the
/// exchange left bytes behind (which would be read as the next call's reply).
fn checkin(addr: &str, conn: Conn) {
    if !conn.reader.buffer().is_empty() {
        return;
    }
    let mut pool = pool().lock().unwrap_or_else(|p| p.into_inner());
    let idle = pool.entry(addr.to_string()).or_default();
    if idle.len() < settings().max_idle {
        idle.push(conn);
    }
}

/// Dial `addr` with a bounded connect, trying each address it resolves to.
fn connect(addr: &str) -> Result<Conn, String> {
    let settings = settings();
    let resolved = addr
        .to_socket_addrs()
        .map_err(|e| format!("connect {addr}: {e}"))?;
    let mut last = None;
    for socket in resolved {
        match TcpStream::connect_timeout(&socket, settings.connect_timeout) {
            Ok(stream) => {
                let _ = stream.set_read_timeout(Some(settings.io_timeout));
                let _ = stream.set_write_timeout(Some(settings.io_timeout));
                let _ = stream.set_nodelay(true);
                return Ok(Conn {
                    reader: BufReader::new(stream),
                });
            }
            Err(e) => last = Some(e),
        }
    }
    Err(match last {
        Some(e) => format!("connect {addr}: {e}"),
        None => format!("connect {addr}: resolves to no address"),
    })
}

/// How one exchange on one connection went wrong.
enum Failure {
    /// The connection was already closed: nothing was answered on it, so the
    /// request may be sent again on another.
    Stale(String),
    /// Anything else. The connection is dropped and the error returned.
    Broken(String),
}

fn disconnected(e: &std::io::Error) -> bool {
    use std::io::ErrorKind::*;
    matches!(
        e.kind(),
        ConnectionReset | ConnectionAborted | BrokenPipe | UnexpectedEof | NotConnected
    )
}

fn attempt<T>(
    conn: &mut Conn,
    request: &[u8],
    read: &mut impl FnMut(&mut BufReader<TcpStream>) -> Result<T, String>,
) -> Result<T, Failure> {
    if let Err(e) = conn.reader.get_mut().write_all(request) {
        let message = format!("write: {e}");
        return Err(if disconnected(&e) {
            Failure::Stale(message)
        } else {
            Failure::Broken(message)
        });
    }
    // Wait for the first reply byte before parsing anything, so a connection
    // that closed under us is told apart from one that answered and broke.
    match conn.reader.fill_buf() {
        Ok([]) => return Err(Failure::Stale("redis closed the connection".into())),
        Ok(_) => {}
        Err(e) if disconnected(&e) => return Err(Failure::Stale(format!("read: {e}"))),
        Err(e) => return Err(Failure::Broken(format!("read: {e}"))),
    }
    read(&mut conn.reader).map_err(Failure::Broken)
}

/// Send `request` — one or more encoded commands — and parse every reply with
/// `read`, on a pooled connection when there is one.
pub(crate) fn exchange<T>(
    addr: &str,
    request: &[u8],
    mut read: impl FnMut(&mut BufReader<TcpStream>) -> Result<T, String>,
) -> Result<T, String> {
    if let Some(mut conn) = checkout(addr) {
        match attempt(&mut conn, request, &mut read) {
            Ok(value) => {
                checkin(addr, conn);
                return Ok(value);
            }
            Err(Failure::Broken(e)) => return Err(e),
            // Closed while idle: fall through to a fresh connection.
            Err(Failure::Stale(_)) => {}
        }
    }
    let mut conn = connect(addr)?;
    match attempt(&mut conn, request, &mut read) {
        Ok(value) => {
            checkin(addr, conn);
            Ok(value)
        }
        Err(Failure::Broken(e) | Failure::Stale(e)) => Err(e),
    }
}

// ---- commands ---------------------------------------------------------------

/// `GET key` from Redis, returning the value or None if the key is absent.
pub(crate) fn cache_get(addr: &str, key: &str) -> Result<Option<String>, String> {
    exchange(addr, &resp_command(&["GET", key]), read_bulk_reply)
}

/// `SET key value` in Redis.
pub(crate) fn cache_set(addr: &str, key: &str, value: &str) -> Result<(), String> {
    exchange(addr, &resp_command(&["SET", key, value]), read_status_reply)
}

/// `SET key value EX secs` in Redis: a value that expires unless set again.
pub(crate) fn cache_set_ex(addr: &str, key: &str, value: &str, secs: u64) -> Result<(), String> {
    let secs = secs.to_string();
    exchange(
        addr,
        &resp_command(&["SET", key, value, "EX", &secs]),
        read_status_reply,
    )
}

/// Compare-and-set, for the script `claim` runs: replace `KEYS[1]` with
/// `ARGV[1]` only while it still holds exactly `ARGV[2]`.
const CAS_SCRIPT: &str = "if redis.call('GET', KEYS[1]) == ARGV[2] then \
     redis.call('SET', KEYS[1], ARGV[1]) return 1 end return 0";

/// Set `key` to `value` only if it is still what the caller last read:
/// absent when `expected` is None (`SET key value NX`), else exactly
/// `expected` (a compare-and-set script, atomic in redis). True when this call
/// wrote it.
///
/// This is how two server processes sharing a redis cannot both claim one
/// ticket: whichever writes second finds the value changed under it.
pub(crate) fn claim(
    addr: &str,
    key: &str,
    value: &str,
    expected: Option<&str>,
) -> Result<bool, String> {
    match expected {
        None => exchange(
            addr,
            &resp_command(&["SET", key, value, "NX"]),
            read_set_nx_reply,
        ),
        Some(expected) => exchange(
            addr,
            &resp_command(&["EVAL", CAS_SCRIPT, "1", key, value, expected]),
            |reader| read_integer_reply(reader).map(|n| n == 1),
        ),
    }
}

/// `RPUSH key value` — append one element to a Redis list.
///
/// The trace record ([`crate::status`]) is a list rather than a rewritten blob
/// precisely so this is an APPEND: a read-modify-write of a growing JSON value
/// would be check-then-act across the threads a map fans out onto, and would
/// re-serialize the whole record once per child. Redis serializes concurrent
/// pushes to one key itself, so the map's threads need no coordination — and
/// since every event carries its own timestamp, list order is not load-bearing.
pub(crate) fn list_append(addr: &str, key: &str, value: &str) -> Result<(), String> {
    exchange(addr, &resp_command(&["RPUSH", key, value]), |reader| {
        read_integer_reply(reader).map(|_| ())
    })
}

/// `RPUSH key value` for every pair, pipelined: one write, then every reply.
/// Indexing a tree appends thousands, and a round trip each would cost more
/// than the walk.
pub(crate) fn list_append_many(addr: &str, pairs: &[(String, String)]) -> Result<(), String> {
    for chunk in pairs.chunks(PIPELINE_CHUNK) {
        let mut buf = Vec::new();
        for (key, value) in chunk {
            buf.extend_from_slice(&resp_command(&["RPUSH", key, value]));
        }
        exchange(addr, &buf, |reader| {
            for _ in chunk {
                read_integer_reply(reader)?;
            }
            Ok(())
        })?;
    }
    Ok(())
}

/// `HVALS key` — every value of a hash, in no particular order.
pub(crate) fn hash_values(addr: &str, key: &str) -> Result<Vec<String>, String> {
    exchange(addr, &resp_command(&["HVALS", key]), read_array_reply)
}

/// `HGET key field` — one field of a hash, or None when the key or the field
/// is absent.
pub(crate) fn hash_get(addr: &str, key: &str, field: &str) -> Result<Option<String>, String> {
    exchange(addr, &resp_command(&["HGET", key, field]), read_bulk_reply)
}

/// `HSET key field value` — set one field of a hash, creating the hash.
pub(crate) fn hash_set(addr: &str, key: &str, field: &str, value: &str) -> Result<(), String> {
    exchange(
        addr,
        &resp_command(&["HSET", key, field, value]),
        |reader| read_integer_reply(reader).map(|_| ()),
    )
}

/// `LRANGE key 0 -1` — the whole list, in insertion order.
pub(crate) fn list_read(addr: &str, key: &str) -> Result<Vec<String>, String> {
    exchange(
        addr,
        &resp_command(&["LRANGE", key, "0", "-1"]),
        read_array_reply,
    )
}

/// [`list_read`] for every key, pipelined: one round trip per
/// [`PIPELINE_CHUNK`] keys rather than one per key. The lists come back in the
/// order of `keys`.
pub(crate) fn list_read_many(addr: &str, keys: &[String]) -> Result<Vec<Vec<String>>, String> {
    let mut out = Vec::with_capacity(keys.len());
    for chunk in keys.chunks(PIPELINE_CHUNK) {
        let mut buf = Vec::new();
        for key in chunk {
            buf.extend_from_slice(&resp_command(&["LRANGE", key, "0", "-1"]));
        }
        exchange(addr, &buf, |reader| {
            for _ in chunk {
                out.push(read_array_reply(reader)?);
            }
            Ok(())
        })?;
    }
    Ok(out)
}

// ---- RESP -------------------------------------------------------------------

/// Encode a Redis command as a RESP array of bulk strings (binary-safe, so the
/// NUL in our cache key is fine).
pub(crate) fn resp_command(args: &[&str]) -> Vec<u8> {
    let mut buf = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        buf.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        buf.extend_from_slice(arg.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    buf
}

/// Read a RESP bulk-string reply (`$<len>\r\n<data>\r\n`); a nil reply (`$-1`)
/// becomes None and an error reply (`-...`) becomes Err. A declared length over
/// [`MAX_BULK_BYTES`] is an error, read no further.
pub(crate) fn read_bulk_reply(reader: &mut impl BufRead) -> Result<Option<String>, String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b'$') => {
            let len: i64 = header[1..]
                .parse()
                .map_err(|e| format!("bad bulk length: {e}"))?;
            if len < 0 {
                return Ok(None); // nil
            }
            let len = usize::try_from(len).map_err(|e| format!("bad bulk length: {e}"))?;
            if len > MAX_BULK_BYTES {
                return Err(format!(
                    "bulk reply of {len} bytes is over the {MAX_BULK_BYTES}-byte limit"
                ));
            }
            let mut buf = vec![0u8; len + 2]; // data + trailing CRLF
            reader
                .read_exact(&mut buf)
                .map_err(|e| format!("read: {e}"))?;
            if &buf[len..] != b"\r\n" {
                return Err("bulk reply not terminated by CRLF".into());
            }
            buf.truncate(len);
            String::from_utf8(buf)
                .map(Some)
                .map_err(|e| format!("non-utf8 value: {e}"))
        }
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// Read a RESP integer reply (`:<n>\r\n`); an error reply becomes Err.
pub(crate) fn read_integer_reply(reader: &mut impl BufRead) -> Result<i64, String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b':') => header[1..]
            .parse()
            .map_err(|e| format!("bad integer reply: {e}")),
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// Read a RESP array reply (`*<n>\r\n` followed by `n` bulk strings). A nil
/// array (`*-1`) and an empty one both become an empty Vec — for a trace record
/// "no events" and "no such key" are the same answer, and neither is an error.
pub(crate) fn read_array_reply(reader: &mut impl BufRead) -> Result<Vec<String>, String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b'*') => {
            let count: i64 = header[1..]
                .parse()
                .map_err(|e| format!("bad array length: {e}"))?;
            let mut out = Vec::new();
            for _ in 0..count.max(0) {
                // Every element is read, nil or not: stopping early would leave
                // the rest on the connection as the next call's reply.
                if let Some(item) = read_bulk_reply(reader)? {
                    out.push(item);
                }
            }
            Ok(out)
        }
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// Read a RESP simple-status reply (`+OK\r\n`); an error reply becomes Err.
pub(crate) fn read_status_reply(reader: &mut impl BufRead) -> Result<(), String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b'+') => Ok(()),
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// `SET … NX`'s reply: `+OK` when it set the key, a nil bulk when the key
/// already existed.
fn read_set_nx_reply(reader: &mut impl BufRead) -> Result<bool, String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b'+') => Ok(true),
        Some(b'$') if header == "$-1" => Ok(false),
        Some(b'_') => Ok(false), // RESP3 null, should a server speak it
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// Read one CRLF-terminated reply line, without the trailing CRLF.
fn read_reply_line(reader: &mut impl BufRead) -> Result<String, String> {
    let mut line = String::new();
    let read = reader
        .take(MAX_LINE_BYTES)
        .read_line(&mut line)
        .map_err(|e| format!("read: {e}"))?;
    if read == 0 {
        return Err("redis closed the connection".to_string());
    }
    if !line.ends_with('\n') {
        return Err(if read as u64 >= MAX_LINE_BYTES {
            format!("reply line over {MAX_LINE_BYTES} bytes")
        } else {
            "redis closed the connection mid-reply".to_string()
        });
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

// ---- a fake redis, for tests --------------------------------------------------

/// A RESP server on a loopback port that speaks the handful of commands this
/// server sends, enough to test the pool, the pipelines and the ticket claim
/// without a real redis.
#[cfg(test)]
pub(crate) mod fake {
    use super::*;
    use std::net::TcpListener;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    #[derive(Default)]
    pub(crate) struct State {
        pub(crate) strings: HashMap<String, String>,
        pub(crate) lists: HashMap<String, Vec<String>>,
        pub(crate) hashes: HashMap<String, HashMap<String, String>>,
        /// Every command received, in order.
        pub(crate) log: Vec<Vec<String>>,
        /// Answer the next command with a malformed reply.
        pub(crate) garbage_next: bool,
        /// Close every connection after one reply, as a redis with an idle
        /// `timeout` (or a restart) would close a pooled one.
        pub(crate) one_shot: bool,
        /// Times a connection had nothing buffered and waited for a request:
        /// round trips, however many commands each carried.
        pub(crate) round_trips: usize,
    }

    pub(crate) struct Fake {
        pub(crate) addr: String,
        pub(crate) state: Arc<Mutex<State>>,
        pub(crate) accepted: Arc<AtomicUsize>,
    }

    impl Fake {
        /// A server [`Config`](crate::Config) whose redis is this fake, over a
        /// fresh empty git repository. The directory is left for the scratch
        /// pruner: tests in one process may still be reading it.
        pub(crate) fn config(&self, name: &str) -> crate::Config {
            let dir = std::env::temp_dir().join(format!(
                "caos-redis-fake-{name}-{}-{}",
                std::process::id(),
                self.addr.replace([':', '.'], "-")
            ));
            let repo = gix::init_bare(&dir).unwrap();
            crate::Config {
                registry_push_url: "http://127.0.0.1:1".into(),
                registry_pull_host: "unused".into(),
                redis_addr: self.addr.clone(),
                cache_namespace: name.into(),
                git_dir: dir.display().to_string(),
                secrets_git: dir.display().to_string(),
                repo: repo.into_sync(),
            }
        }

        pub(crate) fn start() -> Self {
            let listener = TcpListener::bind("127.0.0.1:0").unwrap();
            let addr = listener.local_addr().unwrap().to_string();
            let state = Arc::new(Mutex::new(State::default()));
            let accepted = Arc::new(AtomicUsize::new(0));
            let (shared, count) = (Arc::clone(&state), Arc::clone(&accepted));
            std::thread::spawn(move || {
                for stream in listener.incoming() {
                    let Ok(stream) = stream else { return };
                    count.fetch_add(1, Ordering::SeqCst);
                    let shared = Arc::clone(&shared);
                    std::thread::spawn(move || serve(stream, shared));
                }
            });
            Fake {
                addr,
                state,
                accepted,
            }
        }

        pub(crate) fn connections(&self) -> usize {
            self.accepted.load(Ordering::SeqCst)
        }

        pub(crate) fn with<T>(&self, f: impl FnOnce(&mut State) -> T) -> T {
            f(&mut self.state.lock().unwrap())
        }

        /// How many received commands start with `name` and name `key`.
        pub(crate) fn count(&self, name: &str, key: &str) -> usize {
            self.with(|s| {
                s.log
                    .iter()
                    .filter(|c| c[0] == name && c.get(1).map(String::as_str) == Some(key))
                    .count()
            })
        }
    }

    fn read_command(reader: &mut impl BufRead) -> Option<Vec<String>> {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        let count: usize = line.trim().strip_prefix('*')?.parse().ok()?;
        let mut args = Vec::with_capacity(count);
        for _ in 0..count {
            line.clear();
            reader.read_line(&mut line).ok()?;
            let len: usize = line.trim().strip_prefix('$')?.parse().ok()?;
            let mut bytes = vec![0; len + 2];
            reader.read_exact(&mut bytes).ok()?;
            args.push(String::from_utf8(bytes[..len].to_vec()).ok()?);
        }
        Some(args)
    }

    fn bulk(value: Option<&String>) -> String {
        match value {
            Some(v) => format!("${}\r\n{v}\r\n", v.len()),
            None => "$-1\r\n".into(),
        }
    }

    fn array(items: &[String]) -> String {
        let mut out = format!("*{}\r\n", items.len());
        for item in items {
            out.push_str(&bulk(Some(item)));
        }
        out
    }

    fn reply(state: &mut State, args: &[String]) -> String {
        let upper: Vec<String> = args.iter().map(|a| a.to_ascii_uppercase()).collect();
        match upper[0].as_str() {
            "GET" => bulk(state.strings.get(&args[1])),
            "SET" => {
                let nx = upper[3..].iter().any(|a| a == "NX");
                if nx && state.strings.contains_key(&args[1]) {
                    return "$-1\r\n".into();
                }
                state.strings.insert(args[1].clone(), args[2].clone());
                "+OK\r\n".into()
            }
            // Only the compare-and-set `claim` sends:
            // EVAL <script> 1 <key> <new> <expected>.
            "EVAL" => {
                assert_eq!(args[1], CAS_SCRIPT, "the fake only knows claim's script");
                let (key, new, expected) = (&args[3], &args[4], &args[5]);
                if state.strings.get(key) == Some(expected) {
                    state.strings.insert(key.clone(), new.clone());
                    ":1\r\n".into()
                } else {
                    ":0\r\n".into()
                }
            }
            "RPUSH" => {
                let list = state.lists.entry(args[1].clone()).or_default();
                list.extend(args[2..].iter().cloned());
                format!(":{}\r\n", list.len())
            }
            "LRANGE" => array(state.lists.get(&args[1]).map_or(&[][..], Vec::as_slice)),
            "HSET" => {
                state
                    .hashes
                    .entry(args[1].clone())
                    .or_default()
                    .insert(args[2].clone(), args[3].clone());
                ":1\r\n".into()
            }
            "HGET" => bulk(state.hashes.get(&args[1]).and_then(|h| h.get(&args[2]))),
            "HVALS" => {
                let values: Vec<String> = state
                    .hashes
                    .get(&args[1])
                    .map(|h| h.values().cloned().collect())
                    .unwrap_or_default();
                array(&values)
            }
            other => format!("-ERR unknown command {other}\r\n"),
        }
    }

    fn serve(stream: TcpStream, state: Arc<Mutex<State>>) {
        let mut reader = BufReader::new(stream);
        loop {
            // Nothing buffered means the client has had every reply it asked
            // for and must send again: one round trip.
            if reader.buffer().is_empty() {
                state.lock().unwrap().round_trips += 1;
            }
            let Some(args) = read_command(&mut reader) else {
                return;
            };
            let (answer, close) = {
                let mut state = state.lock().unwrap();
                state.log.push(args.clone());
                let answer = if std::mem::take(&mut state.garbage_next) {
                    "!nonsense\r\n".to_string()
                } else {
                    reply(&mut state, &args)
                };
                (answer, state.one_shot)
            };
            if reader.get_mut().write_all(answer.as_bytes()).is_err() {
                return;
            }
            if close {
                return;
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::Fake;
    use super::*;
    use std::io::Cursor;

    #[test]
    fn connections_are_reused() {
        let fake = Fake::start();
        cache_set(&fake.addr, "k", "v").unwrap();
        for _ in 0..20 {
            assert_eq!(cache_get(&fake.addr, "k").unwrap().as_deref(), Some("v"));
        }
        assert_eq!(fake.connections(), 1, "21 commands on one connection");
    }

    #[test]
    fn a_connection_that_errored_is_not_reused() {
        let fake = Fake::start();
        cache_set(&fake.addr, "k", "v").unwrap();
        fake.with(|s| s.garbage_next = true);
        assert!(cache_get(&fake.addr, "k").is_err());
        assert_eq!(cache_get(&fake.addr, "k").unwrap().as_deref(), Some("v"));
        assert_eq!(fake.connections(), 2, "the broken connection was dropped");
    }

    #[test]
    fn a_redis_error_reply_drops_the_connection_too() {
        let fake = Fake::start();
        let err = exchange(&fake.addr, &resp_command(&["NOPE"]), read_status_reply).unwrap_err();
        assert!(err.contains("unknown command"), "{err}");
        cache_get(&fake.addr, "k").unwrap();
        assert_eq!(fake.connections(), 2);
    }

    #[test]
    fn a_connection_closed_while_idle_is_replaced_not_failed() {
        let fake = Fake::start();
        fake.with(|s| s.one_shot = true);
        cache_set(&fake.addr, "k", "v").unwrap();
        // The peer closes each connection after its reply. Whether the pool
        // sees that before reuse (the peek) or only on the write/read (the
        // stale retry), the caller never sees it.
        for _ in 0..10 {
            assert_eq!(cache_get(&fake.addr, "k").unwrap().as_deref(), Some("v"));
        }
        assert_eq!(fake.connections(), 11);
        // Each command was received exactly once: a stale connection is
        // detected before anything is answered on it, so nothing ran twice.
        assert_eq!(fake.count("GET", "k"), 10);
    }

    #[test]
    fn a_dead_address_fails_within_the_connect_timeout() {
        // Nothing listens on a port we bound and dropped: refused, at once.
        let port = std::net::TcpListener::bind("127.0.0.1:0")
            .unwrap()
            .local_addr()
            .unwrap()
            .port();
        let start = std::time::Instant::now();
        let err = cache_get(&format!("127.0.0.1:{port}"), "k").unwrap_err();
        assert!(err.starts_with("connect "), "{err}");
        assert!(start.elapsed() < settings().connect_timeout + Duration::from_secs(1));
    }

    #[test]
    fn a_bulk_over_the_cap_is_refused_without_allocating_it() {
        let header = format!("${}\r\n", MAX_BULK_BYTES + 1);
        let err = read_bulk_reply(&mut Cursor::new(header.into_bytes())).unwrap_err();
        assert!(err.contains("limit"), "{err}");
        let err =
            read_bulk_reply(&mut Cursor::new(b"$99999999999999999\r\n".to_vec())).unwrap_err();
        assert!(err.contains("limit"), "{err}");
        // At the cap's scale but under it is still a length, not a refusal:
        // the read fails only for want of bytes.
        let err = read_bulk_reply(&mut Cursor::new(b"$5\r\nab".to_vec())).unwrap_err();
        assert!(err.starts_with("read:"), "{err}");
    }

    #[test]
    fn a_header_line_without_end_is_refused() {
        let long = vec![b'+'; (MAX_LINE_BYTES as usize) * 2];
        let err = read_status_reply(&mut Cursor::new(long)).unwrap_err();
        assert!(err.contains("reply line over"), "{err}");
    }

    #[test]
    fn pipelined_replies_parse_in_order() {
        let wire = b"*2\r\n$1\r\na\r\n$2\r\nbc\r\n*-1\r\n*0\r\n*1\r\n$0\r\n\r\n";
        let mut reader = Cursor::new(wire.to_vec());
        assert_eq!(read_array_reply(&mut reader).unwrap(), vec!["a", "bc"]);
        assert!(read_array_reply(&mut reader).unwrap().is_empty());
        assert!(read_array_reply(&mut reader).unwrap().is_empty());
        assert_eq!(read_array_reply(&mut reader).unwrap(), vec![""]);
    }

    #[test]
    fn list_read_many_is_one_round_trip_and_keeps_order() {
        let fake = Fake::start();
        let keys: Vec<String> = (0..40).map(|i| format!("list-{i}")).collect();
        let pairs: Vec<(String, String)> = keys
            .iter()
            .enumerate()
            .filter(|(i, _)| i % 3 != 0) // some keys stay absent
            .flat_map(|(i, k)| [(k.clone(), format!("{i}-a")), (k.clone(), format!("{i}-b"))])
            .collect();
        list_append_many(&fake.addr, &pairs).unwrap();
        let lists = list_read_many(&fake.addr, &keys).unwrap();
        assert_eq!(lists.len(), keys.len());
        for (i, list) in lists.iter().enumerate() {
            if i % 3 == 0 {
                assert!(list.is_empty());
            } else {
                assert_eq!(list, &vec![format!("{i}-a"), format!("{i}-b")]);
            }
        }
        assert_eq!(fake.connections(), 1);
        // Longer than a chunk still answers every key.
        let many: Vec<String> = (0..PIPELINE_CHUNK * 2 + 3)
            .map(|i| format!("x{i}"))
            .collect();
        assert_eq!(list_read_many(&fake.addr, &many).unwrap().len(), many.len());
    }

    #[test]
    fn claim_sets_only_what_the_caller_last_saw() {
        let fake = Fake::start();
        // Absent: SET NX, and only the first of two claimants wins.
        assert!(claim(&fake.addr, "t", "pending a", None).unwrap());
        assert!(!claim(&fake.addr, "t", "pending b", None).unwrap());
        assert_eq!(
            cache_get(&fake.addr, "t").unwrap().as_deref(),
            Some("pending a")
        );
        // Present: compare-and-set against the value read.
        assert!(!claim(&fake.addr, "t", "pending b", Some("failed 500 x")).unwrap());
        assert!(claim(&fake.addr, "t", "pending b", Some("pending a")).unwrap());
        assert!(!claim(&fake.addr, "t", "pending c", Some("pending a")).unwrap());
        assert_eq!(
            cache_get(&fake.addr, "t").unwrap().as_deref(),
            Some("pending b")
        );
    }

    #[test]
    fn set_nx_reply_forms() {
        assert!(read_set_nx_reply(&mut Cursor::new(b"+OK\r\n".to_vec())).unwrap());
        assert!(!read_set_nx_reply(&mut Cursor::new(b"$-1\r\n".to_vec())).unwrap());
        assert!(read_set_nx_reply(&mut Cursor::new(b"-ERR x\r\n".to_vec())).is_err());
    }

    /// The same claim and pipeline against a REAL redis, when one is named:
    /// `CAOS_TEST_REDIS_ADDR=127.0.0.1:6379 cargo test -p server real_redis`.
    /// The fake only checks what this client sends; this checks that redis
    /// runs the compare-and-set script the way the fake models it. Skipped
    /// (passes) when the variable is unset, as in CI.
    #[test]
    fn real_redis_agrees_with_the_fake() {
        let Ok(addr) = std::env::var("CAOS_TEST_REDIS_ADDR") else {
            return;
        };
        let nonce = format!("{}-{:?}", std::process::id(), std::time::Instant::now());
        let key = format!("caos:test:claim:{nonce}");
        assert!(claim(&addr, &key, "pending a", None).unwrap());
        assert!(!claim(&addr, &key, "pending b", None).unwrap());
        assert!(!claim(&addr, &key, "pending b", Some("failed 500 x")).unwrap());
        assert!(claim(&addr, &key, "pending b", Some("pending a")).unwrap());
        assert_eq!(
            cache_get(&addr, &key).unwrap().as_deref(),
            Some("pending b")
        );
        let lists: Vec<String> = (0..300)
            .map(|i| format!("caos:test:list:{nonce}:{i}"))
            .collect();
        let pairs: Vec<(String, String)> = lists.iter().map(|k| (k.clone(), k.clone())).collect();
        list_append_many(&addr, &pairs).unwrap();
        let read = list_read_many(&addr, &lists).unwrap();
        assert!(read
            .iter()
            .zip(&lists)
            .all(|(got, k)| got == &vec![k.clone()]));
    }
}
