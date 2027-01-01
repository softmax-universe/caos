//! Online admin and metrics endpoints. The daemon is the store's only writer, so what would
//! otherwise be `rocaos stats`, `scrub`, `backup` and `gc` runs inside it.

use std::{
    fs, io,
    path::{Component, Path, PathBuf},
    sync::{
        atomic::{AtomicU64, Ordering},
        Mutex,
    },
    time::{SystemTime, UNIX_EPOCH},
};

use rocaos_cli::{
    doctor,
    json::Json,
    object::Algo,
    repo::Usage,
    Error, Result,
};

use super::{
    super::{json_string, scrub},
    http::{Request, Response},
    Daemon,
};

const OPENMETRICS: &str = "application/openmetrics-text; version=1.0.0; charset=utf-8";
/// The HTTP services that are counted.
const SERVICES: [&str; 3] = ["git", "object", "sync"];

/// Traffic of one service: request bodies after decompression, response bodies as sent.
#[derive(Default)]
pub struct Traffic {
    requests: AtomicU64,
    request_bytes: AtomicU64,
    response_bytes: AtomicU64,
}

/// The pending count of one request.
pub struct Count<'a> {
    traffic: Option<&'a Traffic>,
    head_only: bool,
}

impl Count<'_> {
    pub fn response(&self, response: &Response) {
        if let Some(t) = self.traffic.filter(|_| !self.head_only) {
            t.response_bytes.fetch_add(response.body.len() as u64, Ordering::Relaxed);
        }
    }
}

#[derive(Clone, Copy)]
struct LastScrub {
    timestamp: u64,
    status: &'static str,
    findings: usize,
}

pub struct State {
    /// Without a bearer token the admin endpoints are off.
    authenticated: bool,
    /// Canonical; backups go below it and nowhere else.
    backup_root: Option<PathBuf>,
    traffic: [Traffic; 3],
    last_scrub: Mutex<LastScrub>,
    /// Unix time and result of the last `/admin/doctor`, for `/ui`.
    last_doctor: Mutex<Option<(u64, doctor::Report)>>,
}

impl State {
    pub fn new(authenticated: bool, backup_root: Option<&Path>) -> Result<State> {
        let backup_root = backup_root
            .map(|root| {
                if !authenticated {
                    return Err(Error::usage("--backup-root needs --bearer-token-file"));
                }
                fs::create_dir_all(root)
                    .and_then(|()| fs::canonicalize(root))
                    .map_err(|e| Error::io(format!("--backup-root {}: {e}", root.display())))
            })
            .transpose()?;
        let last_scrub = Mutex::new(LastScrub { timestamp: 0, status: "never", findings: 0 });
        let traffic = Default::default();
        let last_doctor = Mutex::new(None);
        Ok(State { authenticated, backup_root, traffic, last_scrub, last_doctor })
    }

    pub fn last_doctor(&self) -> Option<(u64, doctor::Report)> {
        self.last_doctor.lock().ok().and_then(|last| last.clone())
    }

    /// `never`, `ok`, `corrupt` or `error`.
    pub fn scrub_status(&self) -> &'static str {
        self.last_scrub.lock().map_or("error", |last| last.status)
    }

    /// Whether requests need the bearer token.
    pub fn authenticated(&self) -> bool {
        self.authenticated
    }

    /// Counts a request that passed authentication.
    pub fn count(&self, r: &Request) -> Count<'_> {
        let git = ["/info/refs", "/git-upload-pack", "/git-receive-pack"];
        let service = if git.iter().any(|end| r.path.ends_with(end)) {
            Some(0)
        } else if r.path == "/object" || r.path.starts_with("/object/") {
            Some(1)
        } else {
            (r.path == "/sync").then_some(2)
        };
        let traffic = service.map(|i| &self.traffic[i]);
        if let Some(t) = traffic {
            t.requests.fetch_add(1, Ordering::Relaxed);
            t.request_bytes.fetch_add(r.body.len() as u64, Ordering::Relaxed);
        }
        Count { traffic, head_only: r.method == "HEAD" }
    }
}

pub fn handle(d: &Daemon, r: &Request) -> Result<Response> {
    if !d.admin.authenticated {
        let why = "admin endpoints are off: start rocaos serve with --bearer-token-file";
        return Ok(Response::text(403, why));
    }
    match (r.method.as_str(), r.path.as_str()) {
        ("GET", "/metrics") => Ok(Response::new(200, OPENMETRICS, Stats::of(d)?.openmetrics())),
        ("GET", "/admin/stats") => Ok(Response::json(Stats::of(d)?.json())),
        ("GET", "/admin/doctor") => examine(d),
        ("POST", "/admin/scrub") => online_scrub(d),
        ("POST", "/admin/backup") => backup(d, &r.body),
        ("POST", "/admin/gc") => gc(d, &r.body),
        (
            _,
            "/metrics" | "/admin/stats" | "/admin/doctor" | "/admin/scrub" | "/admin/backup"
            | "/admin/gc",
        ) => Ok(Response::text(405, "method not allowed")),
        _ => Ok(Response::text(404, "not found")),
    }
}

struct Stats {
    usage: Usage,
    ridx: u64,
    sha1_refs: usize,
    sha256_refs: usize,
    commit_horizon: u32,
    udp: rocaos_packet::ServerStats,
    /// Requests, request bytes and response bytes of each of [`SERVICES`].
    http: [[u64; 3]; 3],
    scrub: LastScrub,
}

impl Stats {
    fn of(d: &Daemon) -> Result<Stats> {
        // Under the writer lock no file comes or goes while the directory is walked.
        let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
        let usage = Usage::of(repo.dir())?;
        let mut ridx = 0;
        for entry in fs::read_dir(repo.dir())? {
            ridx += u64::from(entry?.path().extension().is_some_and(|e| e == "ridx"));
        }
        let load = |n: &AtomicU64| n.load(Ordering::Relaxed);
        Ok(Stats {
            usage,
            ridx,
            sha1_refs: repo.refs(Algo::Sha1)?.len(),
            sha256_refs: repo.refs(Algo::Sha256)?.len(),
            commit_horizon: repo.store().commit_horizon()?.0,
            udp: repo.host().stats,
            http: d.admin.traffic.each_ref().map(|t| {
                [load(&t.requests), load(&t.request_bytes), load(&t.response_bytes)]
            }),
            scrub: *d.admin.last_scrub.lock().map_err(|_| Error::io("scrub lock"))?,
        })
    }

    /// Datagrams the reliable endpoint has seen.
    fn udp_packets(&self) -> u64 {
        self.udp.frames_accepted + self.udp.fenced_stale + self.udp.rejected
    }

    fn json(&self) -> String {
        let mut fields: Vec<(String, u64)> = [
            ("segments", self.usage.segments),
            ("ridx", self.ridx),
            ("physical_bytes", self.usage.physical),
            ("apparent_bytes", self.usage.apparent),
            ("inodes", self.usage.inodes),
            ("sha1_refs", self.sha1_refs as u64),
            ("sha256_refs", self.sha256_refs as u64),
            ("commit_horizon", u64::from(self.commit_horizon)),
            ("udp_packets", self.udp_packets()),
            ("udp_ops_applied", self.udp.applied),
            ("udp_retransmissions", self.udp.duplicates),
            ("udp_out_of_order", self.udp.out_of_order),
            ("udp_fenced_stale_epoch", self.udp.fenced_stale),
            ("udp_rejected", self.udp.rejected),
            ("udp_sacks_sent", self.udp.sacks_sent),
            ("udp_sack_bytes", self.udp.sack_bytes),
            ("last_scrub_timestamp", self.scrub.timestamp),
            ("last_scrub_findings", self.scrub.findings as u64),
        ]
        .map(|(k, v)| (k.to_string(), v))
        .into();
        for (service, [requests, received, sent]) in SERVICES.iter().zip(self.http) {
            fields.push((format!("http_{service}_requests"), requests));
            fields.push((format!("http_{service}_request_bytes"), received));
            fields.push((format!("http_{service}_response_bytes"), sent));
        }
        let fields: String = fields.iter().map(|(k, v)| format!(",\"{k}\":{v}")).collect();
        format!("{{\"ok\":true,\"last_scrub_status\":{}{fields}}}", json_string(self.scrub.status))
    }

    fn openmetrics(&self) -> String {
        let mut out = String::new();
        let mut family = |name: &str, kind: &str, help: &str, samples: &[(String, u64)]| {
            out += &format!("# TYPE rocaos_{name} {kind}\n# HELP rocaos_{name} {help}\n");
            let suffix = if kind == "counter" { "_total" } else { "" };
            for (labels, value) in samples {
                out += &format!("rocaos_{name}{suffix}{labels} {value}\n");
            }
        };
        let one = |value| [(String::new(), value)];
        for (name, help, value) in [
            ("segments", "Pack segments.", self.usage.segments),
            ("ridx_files", "Sealed segment indexes.", self.ridx),
            ("physical_bytes", "Allocated bytes of the store.", self.usage.physical),
            ("apparent_bytes", "Sum of file lengths.", self.usage.apparent),
            ("inodes", "Inodes of the store.", self.usage.inodes),
            ("commit_horizon", "Parent commits kept, 0 if unlimited.", self.commit_horizon.into()),
            ("last_scrub_timestamp_seconds", "Unix time, 0 if never.", self.scrub.timestamp),
            ("last_scrub_findings", "Damaged locations.", self.scrub.findings as u64),
        ] {
            family(name, "gauge", help, &one(value));
        }
        let refs = [("sha1", self.sha1_refs), ("sha256", self.sha256_refs)]
            .map(|(algo, n)| (format!("{{algo=\"{algo}\"}}"), n as u64));
        family("refs", "gauge", "Refs per object id namespace.", &refs);
        let status = ["never", "ok", "corrupt", "error"]
            .map(|s| (format!("{{status=\"{s}\"}}"), u64::from(s == self.scrub.status)));
        family("last_scrub_status", "gauge", "1 for the outcome of the last scrub.", &status);
        for (i, (name, help)) in [
            ("http_requests", "Authenticated HTTP requests."),
            ("http_request_bytes", "Request body bytes, decompressed."),
            ("http_response_bytes", "Response body bytes."),
        ]
        .into_iter()
        .enumerate()
        {
            let samples: Vec<_> = SERVICES
                .iter()
                .zip(self.http)
                .map(|(service, counts)| (format!("{{service=\"{service}\"}}"), counts[i]))
                .collect();
            family(name, "counter", help, &samples);
        }
        for (name, help, value) in [
            ("udp_packets", "Rotary data datagrams received.", self.udp_packets()),
            ("udp_ops_applied", "Operations applied.", self.udp.applied),
            ("udp_retransmissions", "Data frames received again.", self.udp.duplicates),
            ("udp_out_of_order", "Frames received ahead of order.", self.udp.out_of_order),
            ("udp_fenced_stale_epoch", "Frames of a fenced epoch.", self.udp.fenced_stale),
            ("udp_rejected", "Other rejected datagrams.", self.udp.rejected),
            ("udp_sacks_sent", "SACK frames sent.", self.udp.sacks_sent),
            ("udp_sack_bytes", "Bytes of SACK frames sent.", self.udp.sack_bytes),
        ] {
            family(name, "counter", help, &one(value));
        }
        out + "# EOF\n"
    }
}

/// `GET /admin/doctor`: writers wait while the store is copied, not while the copy is examined.
fn examine(d: &Daemon) -> Result<Response> {
    let copy = {
        let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
        repo.flush()?;
        doctor::Scratch::copy(repo.dir())?
    };
    let report = doctor::examine(copy)?;
    let response = Response::json(report.json());
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
    *d.admin.last_doctor.lock().map_err(|_| Error::io("doctor lock"))? = Some((timestamp, report));
    Ok(response)
}

/// Verifies a snapshot of the live store. The writer lock is only held to pin it.
fn online_scrub(d: &Daemon) -> Result<Response> {
    let reader = d.repo.lock().map_err(|_| Error::io("writer lock"))?.store().reader();
    let report = reader.and_then(|r| r.scrub());
    let timestamp = SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |t| t.as_secs());
    let (status, findings) = match &report {
        Ok(r) if r.is_clean() => ("ok", 0),
        Ok(r) => ("corrupt", r.findings.len()),
        Err(_) => ("error", 0),
    };
    *d.admin.last_scrub.lock().map_err(|_| Error::io("scrub lock"))? =
        LastScrub { timestamp, status, findings };
    Ok(Response::json(scrub::json(&report?)))
}

/// The JSON object of a request body with no key outside `allowed`; an empty body is `{}`.
fn object(body: &[u8], allowed: &[&str]) -> Result<Json> {
    let text = std::str::from_utf8(body).map_err(|_| Error::usage("bad JSON"))?;
    let text = if text.trim().is_empty() { "{}" } else { text };
    match Json::parse(text) {
        Some(Json::Object(map)) => match map.keys().find(|k| !allowed.contains(&k.as_str())) {
            Some(key) => Err(Error::usage(format!("unknown field {key:?}"))),
            None => Ok(Json::Object(map)),
        },
        _ => Err(Error::usage("expected a JSON object")),
    }
}

/// `name` as a path below `root`. Anything that could leave it is refused: `..`, an absolute
/// path elsewhere and symlinks on the way.
fn destination(root: &Path, name: &str) -> std::result::Result<PathBuf, Response> {
    let path = Path::new(name);
    let outside = || Response::text(403, "dst_dir must stay inside --backup-root");
    let relative = if path.is_absolute() {
        path.strip_prefix(root).map_err(|_| outside())?
    } else {
        path
    };
    let mut out = root.to_path_buf();
    for part in relative.components() {
        let Component::Normal(part) = part else { return Err(outside()) };
        // The engine builds a backup in `<dst>.partial-<pid>` and clears that name first.
        if part.to_string_lossy().contains(".partial-") {
            return Err(Response::text(400, "\".partial-\" names are reserved"));
        }
        out.push(part);
        match fs::symlink_metadata(&out) {
            Ok(meta) if meta.is_symlink() => return Err(outside()),
            Ok(meta) if !meta.is_dir() => {
                return Err(Response::text(400, "dst_dir crosses or names a file"))
            }
            Ok(_) => {}
            Err(e) if e.kind() == io::ErrorKind::NotFound => {}
            Err(e) => return Err(Response::text(400, format!("dst_dir: {e}"))),
        }
    }
    if out == root || name.contains('\0') {
        return Err(Response::text(400, "dst_dir must name a directory below --backup-root"));
    }
    Ok(out)
}

fn backup(d: &Daemon, body: &[u8]) -> Result<Response> {
    let Some(root) = &d.admin.backup_root else {
        return Ok(Response::text(403, "backups are off: start rocaos serve with --backup-root"));
    };
    let json = object(body, &["dst_dir"])?;
    let name = json.get("dst_dir").and_then(Json::str);
    let name = name.ok_or_else(|| Error::usage("dst_dir (a string) is required"))?;
    let dst = match destination(root, name) {
        Ok(dst) => dst,
        Err(refusal) => return Ok(refusal),
    };
    let st = {
        let mut repo = d.repo.lock().map_err(|_| Error::io("writer lock"))?;
        // Checked under the lock, so that of two requests for one name the second sees it.
        if fs::read_dir(&dst).is_ok_and(|mut entries| entries.next().is_some()) {
            return Ok(Response::text(409, "dst_dir exists and is not empty"));
        }
        repo.flush()?;
        repo.store().hot_backup(&dst)?
    };
    // Writers go on while the clone is verified.
    let report = rocaos::scrub_dir(&dst)?;
    Ok(Response::json(format!(
        "{{\"ok\":{},\"dst_dir\":{},\"files_linked\":{},\"files_copied\":{},\"bytes_linked\":{},\
         \"bytes_copied\":{},\"records\":{},\"cells\":{},\"findings\":[{}]}}",
        report.is_clean(),
        json_string(&dst.to_string_lossy()),
        st.files_linked,
        st.files_copied,
        st.bytes_linked,
        st.bytes_copied,
        report.records_verified,
        report.cells_verified,
        scrub::findings(&report)
    )))
}

fn gc(d: &Daemon, body: &[u8]) -> Result<Response> {
    let json = object(body, &["advance_epoch", "horizon", "compact_max_live_ratio"])?;
    let advance = match json.get("advance_epoch") {
        None => false,
        Some(Json::Bool(b)) => *b,
        Some(_) => return Err(Error::usage("advance_epoch is a boolean")),
    };
    let horizon = json
        .get("horizon")
        .map(|v| {
            v.u64()
                .and_then(|n| u32::try_from(n).ok())
                .ok_or_else(|| Error::usage("horizon is an integer from 0 to 4294967295"))
        })
        .transpose()?;
    let ratio = json
        .get("compact_max_live_ratio")
        .map(|v| match v {
            Json::Number(n) => n.parse::<f64>().ok().filter(|r| (0.0..=1.0).contains(r)),
            _ => None,
        })
        .map(|r| r.ok_or_else(|| Error::usage("compact_max_live_ratio is between 0 and 1")))
        .transpose()?;
    let report = d.write(|repo| {
        let store = repo.store();
        if let Some(depth) = horizon {
            store.set_commit_horizon(depth)?;
        }
        if advance {
            store.advance_epoch()?;
        }
        let tombstoned = store.gc_stage1()?;
        let reclaimed = store.gc_stage2()?;
        let compaction = match ratio {
            None => "null".into(),
            Some(ratio) => {
                let st = store.compact_segments(ratio)?;
                format!(
                    "{{\"segments_evaluated\":{},\"segments_compacted\":{},\
                     \"records_evacuated\":{},\"bytes_reclaimed_on_disk\":{}}}",
                    st.segments_evaluated,
                    st.segments_compacted,
                    st.records_evacuated,
                    st.bytes_reclaimed_on_disk
                )
            }
        };
        store.sync()?;
        store.write_snapshot()?;
        Ok(format!(
            "{{\"ok\":true,\"advanced_epoch\":{advance},\"horizon\":{},\"tombstoned\":{tombstoned},\
             \"reclaimed\":{reclaimed},\"compaction\":{compaction}}}",
            store.commit_horizon()?.0
        ))
    })?;
    Ok(Response::json(report))
}
