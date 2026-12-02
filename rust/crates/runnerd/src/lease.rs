//! Runner leases (design/runner-protocol.md, "Holders").
//!
//! Every poll a slot makes names a HOLDER: an id this runnerd mints, which the
//! server holds every job that poll claims under — and, because the job's
//! payload echoes it, every job the container's own follow-up polls claim too.
//! While a container runs, one thread here renews its holder every
//! `CAOS_LEASE_RENEW_MS`; when the container exits the slot RELEASES it. So:
//!
//! - runnerd dies (crash, restart, OOM): renewals stop, the server lapses the
//!   holder after `CAOS_LEASE_SECS` and FAILS what it held. Callers retry,
//!   instead of waiting forever on a result nobody will post.
//! - a container dies without posting: the release fails what it still held
//!   at once, without waiting out the lease.
//! - runnerd is asked to stop (SIGTERM): it DRAINS each holder — the server
//!   answers polls naming it `exit` but keeps renewing it — so containers
//!   finish the job in hand, take no more, and exit; then runnerd exits.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

/// Set by the first SIGTERM/SIGINT: stop taking work, finish what is in hand.
pub static DRAINING: AtomicBool = AtomicBool::new(false);

pub fn draining() -> bool {
    DRAINING.load(Ordering::SeqCst)
}

/// Mint a holder id: 32 lowercase hex digits from the OS's randomness.
pub fn new_holder() -> String {
    let mut bytes = [0u8; 16];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        use std::io::Read;
        let _ = f.read_exact(&mut bytes);
    }
    if bytes == [0u8; 16] {
        // No /dev/urandom: unique is all a holder has to be, so fall back to
        // something no other runnerd or slot will produce.
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_nanos())
            .unwrap_or_default();
        let seq = SEQ.fetch_add(1, Ordering::SeqCst);
        bytes = (nanos ^ (u128::from(std::process::id()) << 64) ^ (u128::from(seq) << 96))
            .to_le_bytes();
    }
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

static SEQ: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);

/// Talks to the server's `/runner/lease`.
pub struct Leases {
    url: String,
    token: Option<String>,
    renew: Duration,
    /// Holder → the container running under it, for every holder being
    /// renewed (a container is running).
    live: Mutex<HashMap<String, String>>,
    /// Slot → the holder its current poll (or container) uses, so a drain can
    /// reach a slot that is parked in a poll as well as one that is running.
    slots: Mutex<HashMap<u32, String>>,
    /// Stops a container whose lease the server says is gone.
    stop: Box<dyn Fn(&str) + Send + Sync>,
    renewer: std::sync::Once,
}

impl Leases {
    pub fn new(
        server_url: &str,
        token: Option<String>,
        stop: Box<dyn Fn(&str) + Send + Sync>,
    ) -> Arc<Leases> {
        let renew_ms: u64 = std::env::var("CAOS_LEASE_RENEW_MS")
            .ok()
            .and_then(|v| v.parse().ok())
            .filter(|&ms| ms > 0)
            .unwrap_or(5000);
        Self::with_renew(server_url, token, stop, Duration::from_millis(renew_ms))
    }

    fn with_renew(
        server_url: &str,
        token: Option<String>,
        stop: Box<dyn Fn(&str) + Send + Sync>,
        renew: Duration,
    ) -> Arc<Leases> {
        Arc::new(Leases {
            url: format!("{}/runner/lease", server_url.trim_end_matches('/')),
            token,
            renew,
            renewer: std::sync::Once::new(),
            live: Mutex::new(HashMap::new()),
            slots: Mutex::new(HashMap::new()),
            stop,
        })
    }

    /// The holder slot `slot` polls under now.
    pub fn set_slot(&self, slot: u32, holder: &str) {
        lock(&self.slots).insert(slot, holder.to_string());
    }

    /// Start renewing `holder` (a container named `container` now runs under
    /// it), on the shared renewal thread.
    pub fn start(self: &Arc<Self>, holder: &str, container: &str) {
        lock(&self.live).insert(holder.to_string(), container.to_string());
        self.renewer.call_once(|| {
            let me = Arc::clone(self);
            std::thread::spawn(move || me.renew_loop());
        });
        // Renew at once: a drain that has already started must cover this one.
        if draining() {
            self.drain_one(holder);
        }
    }

    /// The container under `holder` exited: stop renewing, and release the
    /// lease so the server fails at once anything it still held, with `error`
    /// as the reason when the container failed.
    pub fn finish(&self, holder: &str, error: Option<&str>) {
        lock(&self.live).remove(holder);
        let mut body = serde_json::json!({ "holder": holder, "release": true });
        if let Some(error) = error {
            body["error"] = serde_json::Value::String(error.to_string());
        }
        if let Err(e) = self.post(&body) {
            // Not fatal: the lease lapses on its own a few seconds from now.
            eprintln!("caos-runnerd: releasing lease {holder}: {e}");
        }
    }

    /// Release every holder still renewed, failing what each holds. The last
    /// thing a runnerd that has given up on draining does before it exits.
    pub fn release_all(&self) {
        let holders: Vec<String> = lock(&self.live).keys().cloned().collect();
        for holder in holders {
            self.finish(
                &holder,
                Some("the runner was stopped before this job finished; retry"),
            );
        }
    }

    /// Ask the server to drain every holder a slot uses: polls naming one are
    /// answered `exit` (a parked one at once), while jobs already held run on.
    pub fn drain_all(&self) {
        let holders: Vec<String> = lock(&self.slots).values().cloned().collect();
        for holder in holders {
            self.drain_one(&holder);
        }
    }

    fn drain_one(&self, holder: &str) {
        if let Err(e) = self.post(&serde_json::json!({ "holder": holder, "drain": true })) {
            eprintln!("caos-runnerd: draining lease {holder}: {e}");
        }
    }

    fn renew_loop(&self) {
        loop {
            std::thread::sleep(self.renew);
            let live: Vec<(String, String)> = lock(&self.live)
                .iter()
                .map(|(h, c)| (h.clone(), c.clone()))
                .collect();
            for (holder, container) in live {
                let mut body = serde_json::json!({ "holder": holder });
                if draining() {
                    body["drain"] = serde_json::Value::Bool(true);
                }
                match self.post(&body) {
                    Ok(200) => {}
                    Ok(410) => {
                        // The server already failed what this container held
                        // (the lease lapsed while we could not reach it, or it
                        // was released). Its result would be refused, so stop
                        // it rather than let it run on for nothing.
                        eprintln!(
                            "caos-runnerd: lease {holder} is gone on the server; \
                             stopping {container}"
                        );
                        lock(&self.live).remove(&holder);
                        (self.stop)(&container);
                    }
                    Ok(code) => eprintln!("caos-runnerd: renewing lease {holder}: HTTP {code}"),
                    // A server that is down or restarting: keep trying. If it
                    // stays away past the lease, it fails the job itself.
                    Err(e) => eprintln!("caos-runnerd: renewing lease {holder}: {e}"),
                }
            }
        }
    }

    fn post(&self, body: &serde_json::Value) -> Result<i32, String> {
        let mut req = minreq::post(&self.url)
            .with_header("content-type", "application/json")
            .with_header(caos_world::WORLD_HEADER, caos_world::WORLD)
            .with_timeout(10)
            .with_body(body.to_string());
        if let Some(token) = &self.token {
            req = req.with_header("Authorization", format!("Bearer {token}"));
        }
        let resp = req.send().map_err(|e| format!("POST {}: {e}", self.url))?;
        match resp.status_code {
            200 | 410 => Ok(resp.status_code),
            code => Err(format!("HTTP {code}: {}", resp.as_str().unwrap_or(""))),
        }
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|p| p.into_inner())
}

#[cfg(test)]
mod tests {
    use super::{new_holder, Leases};
    use std::io::{Read, Write};
    use std::sync::{Arc, Mutex};

    /// A one-endpoint HTTP server that records each request body and answers
    /// `status`.
    fn fake_server(status: u16) -> (String, Arc<Mutex<Vec<serde_json::Value>>>) {
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let seen = Arc::new(Mutex::new(Vec::new()));
        let record = Arc::clone(&seen);
        std::thread::spawn(move || {
            for stream in listener.incoming() {
                let Ok(mut stream) = stream else { continue };
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                // Read the head, then the body its Content-Length names.
                let body = loop {
                    let n = stream.read(&mut chunk).unwrap_or(0);
                    if n == 0 {
                        break None;
                    }
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).to_string();
                    let Some(end) = text.find("\r\n\r\n") else {
                        continue;
                    };
                    let len: usize = text[..end]
                        .lines()
                        .find_map(|l| {
                            let (k, v) = l.split_once(':')?;
                            k.eq_ignore_ascii_case("content-length")
                                .then(|| v.trim().parse().ok())?
                        })
                        .unwrap_or(0);
                    if buf.len() >= end + 4 + len {
                        break Some(buf[end + 4..end + 4 + len].to_vec());
                    }
                };
                if let Some(body) = body {
                    if let Ok(v) = serde_json::from_slice(&body) {
                        record.lock().unwrap().push(v);
                    }
                }
                let _ = write!(
                    stream,
                    "HTTP/1.1 {status} X\r\ncontent-length: 2\r\nconnection: close\r\n\r\n{{}}"
                );
            }
        });
        (url, seen)
    }

    #[test]
    fn holders_are_distinct_hex() {
        let a = new_holder();
        let b = new_holder();
        assert_eq!(a.len(), 32);
        assert!(a
            .bytes()
            .all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c)));
        assert_ne!(a, b);
    }

    /// A container's exit releases its holder, carrying the failure so the
    /// server fails what the holder still held with the runner's reason.
    #[test]
    fn finishing_releases_with_the_failure() {
        let (url, seen) = fake_server(200);
        let leases = Leases::new(&url, None, Box::new(|_| {}));
        leases.start("a".repeat(32).as_str(), "caos-worker-x");
        leases.finish(&"a".repeat(32), Some("worker container exited with 137"));
        let seen = seen.lock().unwrap();
        let release = seen.last().expect("a release was posted");
        assert_eq!(release["holder"], "a".repeat(32));
        assert_eq!(release["release"], true);
        assert_eq!(release["error"], "worker container exited with 137");
    }

    /// Draining reaches every slot's holder — a parked one as well as one
    /// whose container is running.
    #[test]
    fn draining_reaches_every_slot() {
        let (url, seen) = fake_server(200);
        let leases = Leases::new(&url, None, Box::new(|_| {}));
        leases.set_slot(0, &"b".repeat(32));
        leases.set_slot(1, &"c".repeat(32));
        leases.drain_all();
        let seen = seen.lock().unwrap();
        let mut drained: Vec<String> = seen
            .iter()
            .filter(|v| v["drain"] == true)
            .map(|v| v["holder"].as_str().unwrap().to_string())
            .collect();
        drained.sort();
        assert_eq!(drained, ["b".repeat(32), "c".repeat(32)]);
    }

    /// A renewal the server answers 410 (it already failed what the holder
    /// held) stops the container, whose result would be refused anyway.
    #[test]
    fn a_gone_lease_stops_its_container() {
        let (url, _seen) = fake_server(410);
        let stopped = Arc::new(Mutex::new(Vec::<String>::new()));
        let record = Arc::clone(&stopped);
        let leases = Leases::with_renew(
            &url,
            None,
            Box::new(move |name| record.lock().unwrap().push(name.to_string())),
            std::time::Duration::from_millis(50),
        );
        leases.start(&"d".repeat(32), "caos-worker-d");
        for _ in 0..100 {
            if !stopped.lock().unwrap().is_empty() {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        assert_eq!(*stopped.lock().unwrap(), ["caos-worker-d"]);
    }
}
