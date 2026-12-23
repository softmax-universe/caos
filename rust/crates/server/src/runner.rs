//! The runner protocol: pull-based dispatch (see `design/runner-protocol.md`).
//!
//! Anything that can run work long-polls `POST /runner/poll` with its
//! *required args* — name → oid pairs a job's ArgTree top level must match
//! exactly. The server never starts, stops, or counts workers: the set of
//! parked polls *is* the available capacity, and dispatch is matching pending
//! jobs against hanging polls. A poll is answered with a job, `idle` (its TTL
//! ran out — the runner's cue to exit or re-poll), or `exit` (eviction: a
//! pending job matches the runner's lineage but not the runner, so it should
//! die and let its parent poll). Results come back via `POST /runner/result`,
//! keyed by (req, nonce); the first post per nonce wins.
//!
//! [`dispatch`] is the compute pipeline's entry: it enqueues the job, waits on
//! a per-dispatch channel, and handles pending timeouts — a job no runner
//! claims fails 503 after [`pending_timeout`]. A claimed job has NO wall-clock
//! execution deadline: liveness is tracked by periodic `POST /runner/lease`
//! heartbeats, moving lapsed containers into `Quarantined` until `caos-runnerd`
//! confirms `docker rm -f` via `POST /runner/reaped` (with monotone `epoch`
//! fencing rejecting late traffic from superseded workers with 410).
//!
//! A job carrying the reserved `affinity` entry is KEYED (design/daemons.md): the
//! first one claimed makes its runner the key's OWNER, and every other job for
//! the key queues for that owner and for nobody else, whether the owner is parked
//! or busy. The owner holds a LEASE that its runner renews from a thread of its
//! own. A lapse fails the job in flight, quarantines the key until kill
//! confirmation when managed by a tracked `runnerd`, and then hands the queue
//! back to the pool.

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::sync::mpsc;
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use sha2::{Digest, Sha256};

use crate::histogram::ByProbe;
use crate::HttpError;

/// A runner's required args / a job's ArgTree top level: name → git oid.
type ArgTree = BTreeMap<String, String>;

/// Server-bound native executable identity, distinct from the base rendezvous.
pub(crate) const NATIVE_IDENTITY_ARG: &str = "required-native-worker-image";

pub(crate) fn is_native_base(image: &str) -> bool {
    image
        .strip_prefix("docker://")
        .unwrap_or(image)
        .starts_with("unforged@sha256:")
}

pub(crate) fn valid_native_image(image: &str) -> bool {
    image
        .strip_prefix("native@sha256:")
        .is_some_and(|digest| valid_hex(digest, 64))
}

struct NativeIdentity {
    required: ArgTree,
    image: String,
    until: Instant,
    sequence: u64,
}

fn native_scope_matches(required: &ArgTree, entries: &ArgTree) -> bool {
    let mut unbound = entries.clone();
    unbound.remove(NATIVE_IDENTITY_ARG);
    matches(required, &unbound)
}

/// Resolve before cache access. Advertisements are leases, not permanent names.
/// Busy workers remain discoverable so overlapping calls can join their flight.
pub(crate) fn native_identity(entries: &ArgTree) -> Result<String, HttpError> {
    let st = lock();
    discover_native(&st, entries)
}

fn discover_native(st: &State, entries: &ArgTree) -> Result<String, HttpError> {
    let now = Instant::now();
    st.native_identities
        .iter()
        .filter(|identity| {
            identity.until > now
                || st.jobs.values().any(|job| {
                    matches!(job.phase, Phase::Inflight)
                        && job.image_ref == identity.image
                        && native_scope_matches(&identity.required, &job.arg_entries)
                })
        })
        .filter(|identity| native_scope_matches(&identity.required, entries))
        .max_by_key(|identity| (identity.required.len(), identity.sequence))
        .map(|identity| identity.image.clone())
        .ok_or_else(|| {
            HttpError::new(
                503,
                "no native worker with a known executable digest; refusing sentinel fallback",
            )
        })
}

fn poll_identity(value: &serde_json::Value) -> Result<Option<String>, HttpError> {
    match value {
        serde_json::Value::Null => Ok(None),
        serde_json::Value::String(image) if valid_native_image(image) => Ok(Some(image.clone())),
        _ => Err(HttpError::new(
            400,
            "worker_image must be native@sha256:<64 lowercase hex digits>",
        )),
    }
}

/// How long a job may sit unclaimed before the dispatch fails 503. New capacity
/// may register meanwhile (a kicked runner's parent, a fresh runnerd slot).
/// Default 60s; a deployment whose pool is deliberately small relative to its
/// job lengths (e.g. a few slots feeding one local LLM) overrides with
/// CAOS_PENDING_TIMEOUT_SECS so queued work waits patiently instead of 503ing.
fn pending_timeout() -> Duration {
    static SECS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    Duration::from_secs(*SECS.get_or_init(|| {
        std::env::var("CAOS_PENDING_TIMEOUT_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(60)
    }))
}

/// How long an owner's lease lasts after its runner last renewed it. The runner
/// renews every third of this, so three missed renewals are a lapse. Liveness
/// is the runner's own traffic and is never inferred from a job being slow.
fn lease_ttl() -> Duration {
    static SECS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    Duration::from_secs(*SECS.get_or_init(|| {
        std::env::var("CAOS_LEASE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(15)
    }))
}

/// The lease a NEW owner starts with: long, because the claiming poll is
/// usually runnerd's and the container that will renew it has yet to be pulled
/// and started. A container that dies at start posts its own failure (runnerd's
/// backstop), so this only has to outlast a cold start.
fn lease_start_ttl() -> Duration {
    static SECS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    Duration::from_secs(*SECS.get_or_init(|| {
        std::env::var("CAOS_LEASE_START_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(600)
    }))
}

/// How long a quarantined container whose `runnerd` host has stopped polling
/// `/runner/reap-poll` waits before the server declares the host dead and
/// releases the slot. Never fires while `runnerd` is alive and polling.
/// `0` disables the host-dead fallback (strict kill confirmation only).
fn quarantine_host_dead_ttl() -> Option<Duration> {
    static SECS: std::sync::OnceLock<u64> = std::sync::OnceLock::new();
    let secs = *SECS.get_or_init(|| {
        std::env::var("CAOS_QUARANTINE_HOST_DEAD_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(120)
    });
    (secs > 0).then(|| Duration::from_secs(secs))
}

/// A poll stops matching this close to its TTL, so a job isn't handed to a
/// connection the runner is about to abandon. Proportional for short polls
/// (a fifth of the TTL), capped at this for long ones.
const MAX_POLL_MARGIN: Duration = Duration::from_secs(1);

/// Bounds on a poll's TTL (a runner asking for more just re-polls; one asking
/// for less is effectively an immediate-or-nothing check).
const MIN_POLL_TTL: Duration = Duration::from_millis(10);
const MAX_POLL_TTL: Duration = Duration::from_secs(300);

/// After a requeue, how long the job matches only non-generic polls (unless the
/// requeue names its own `defer_generic_ms`) — so a provision-style runner
/// doesn't immediately re-claim the job it just requeued.
const DEFAULT_DEFER_GENERIC: Duration = Duration::from_secs(10);

/// Shared secret runners present as `Authorization: Bearer <token>`. Unset =
/// auth disabled (single-tenant dev stack).
const TOKEN_ENV: &str = "CAOS_RUNNER_TOKEN";

/// What a parked poll is answered with.
enum PollReply {
    /// A matching job: the payload JSON to hand the runner.
    Job(String),
    /// Eviction: exit so your parent resumes polling.
    Exit,
    /// Ownership lapsed or was released while parked (410 Gone).
    Gone,
}

/// What a dispatch is answered with (over its per-dispatch channel).
enum Outcome {
    /// The worker's `"<type> <hash>"` (possibly a `promise` the caller resolves).
    Done(String),
    /// The runner reported failure.
    Failed(String),
}

/// Messages delivered to the compute thread that owns an in-flight job. A
/// sub-run request is handled there because that thread owns the unhashed run
/// context; the rendezvous table retains only this channel, never the context.
enum DispatchEvent {
    /// Something worth recording happened to the job. Reported to the compute
    /// thread rather than written here because both sites ([`claim`] and
    /// [`result`]) run under the rendezvous lock, and a trace write is a redis
    /// round trip — one lock, held by everything, is not the place for network
    /// I/O.
    Note(Note),
    Outcome(Outcome),
    SubRun {
        arg_tree: String,
        nonce: String,
        epoch: u64,
        reply: mpsc::Sender<Result<(), (u16, String)>>,
    },
}

/// A git object hash, in the one form this server writes and accepts.
///
/// Checked where a runner's word becomes a record: the value ends up in a trace
/// entry and is handed back through `/status` as something to `caos get`, so a
/// malformed one would be a piece of junk that outlives the run that posted it.
fn is_object_hash(value: &str) -> bool {
    value.len() == 40 && value.bytes().all(|b| b.is_ascii_hexdigit())
}

/// A traceable fact about a job, on its way to the compute thread that owns it.
pub(crate) enum Note {
    /// A runner claimed the job and the work is now under way. A requeued job
    /// claims again and says so again: that is two real starts, and the record
    /// keeps the latest.
    Started,
    /// The worker left perf data at `/cas/out-trace`, by hash. Deliberately NOT
    /// part of the result: a result is content-addressed and keys everything
    /// downstream of it, so timings and cache statistics inside one would make
    /// every consumer miss whenever they changed. Out of band is the point.
    OutTrace(String),
}

/// A hanging `POST /runner/poll`, parked until matched, kicked, or expired.
struct ParkedPoll {
    /// Monotone arrival id — ties between equally specific polls go to the
    /// largest (LIFO: concentrate work on a hot runner, let the tail idle out).
    id: u64,
    required: ArgTree,
    /// The required sets of the runner's ancestors (outermost first). A pending
    /// job nothing matches kicks the deepest poll whose lineage could serve it.
    lineage: Vec<ArgTree>,
    /// Stops matching here — the TTL minus a margin, so a job isn't handed to
    /// a connection the runner is about to abandon.
    matchable_until: Instant,
    reply: mpsc::Sender<PollReply>,
    /// Set on the poll of a key's OWNER: the tenure it polls on behalf of. Such
    /// a poll is answered only from that owner's queue.
    tenure: Option<String>,
    /// The host `caos-runnerd` managing this container, if any (propagated from
    /// `runnerd` on Job 1 and via `CAOS_RUNNERD_ID` on warm follow-up polls).
    runnerd_id: Option<String>,
    /// The concrete container name (`caos-worker-<first_nonce>`) when a warm
    /// container polls directly; `None` when `runnerd` itself is polling for a
    /// new container (whose name is derived from the claimed job's nonce).
    container_name: Option<String>,
}

/// A dispatched job's lifecycle phase.
enum Phase {
    /// Waiting for a matching poll.
    Pending {
        deadline: Instant,
        /// While set (and in the future), only polls with ≥1 required key match.
        defer_generic_until: Option<Instant>,
    },
    /// A keyed job waiting in its owner's mailbox. No deadline: the pending
    /// timeout measures how long NO runner wanted a job, and this one has a
    /// runner that is alive and merely busy. If the owner goes away the job
    /// returns to `Pending` with a fresh deadline.
    Queued,
    /// Handed to a runner; liveness is tracked by periodic `POST /runner/lease`
    /// heartbeats rather than a wall-clock execution deadline, so slow healthy
    /// builds keep renewing while silent/dead workers lapse into `Quarantined`.
    Inflight,
    /// Lease lapsed; waiting for `caos-runnerd` to confirm `docker rm -f` killed
    /// the old container (`POST /runner/reaped`) before re-queuing.
    Quarantined,
}

/// A kill order queued for a host `caos-runnerd` to execute (`docker rm -f`)
/// and confirm via `POST /runner/reaped`.
#[derive(Clone, Debug, PartialEq, Eq)]
struct PendingReap {
    runnerd_id: String,
    container: String,
    epoch: u64,
    tenure: Option<String>,
    nonce: Option<String>,
    since: Instant,
}

/// One dispatched job, from enqueue to result.
struct Job {
    arg_tree: String,
    /// Docker-pullable image reference (always sent; warm runners ignore it).
    image_ref: String,
    /// The ArgTree's top-level name → oid map, what `required` matches against.
    arg_entries: ArgTree,
    /// Secrets this job is entitled to (design/secrets.md): name → value pairs
    /// the runner drops at `/secret/<name>`. Ride out of band in the payload,
    /// never in the ArgTree — so out of the cache key. Recomputed per dispatch,
    /// so a warm runner's follow-up jobs each carry their own.
    secrets: Vec<(String, String)>,
    /// Current rendezvous nonce; refreshed on requeue (first post per nonce wins).
    nonce: String,
    /// Monotone generation counter for this job; incremented on quarantine and
    /// requeue so late HTTP replies from a superseded worker are rejected (410).
    epoch: u64,
    phase: Phase,
    enqueued: Instant,
    /// When it last began to wait (enqueued, or requeued) or to run (claimed).
    since: Instant,
    /// The request it serves came from a prober, so its times are kept apart.
    probe: bool,
    events: mpsc::Sender<DispatchEvent>,
    /// `(base, affinity)` for a keyed job (see [`job_key`]).
    key: Option<String>,
    /// The tenure whose owner this job was handed to, once it has been.
    tenure: Option<String>,
    /// An eviction has already been issued for this job while it waited. It
    /// stops two idle owners from both leaving for one job: the first leaves
    /// slowly (SIGTERM, then a grace period), and the job is still pending
    /// when the second parks.
    kicked: bool,
    /// Lease expiry for an unkeyed `Inflight` job (`None` for keyed jobs, whose
    /// liveness is tracked on `Owner`).
    lease_until: Option<Instant>,
    /// True once an unkeyed job has received at least one `POST /runner/lease`
    /// renewal from its worker.
    lease_active: bool,
    /// Host `runnerd` and container name currently running this job, if known.
    runnerd_id: Option<String>,
    container_name: Option<String>,
}

/// The runner that owns one key: the only one that is ever handed a job for it.
struct Owner {
    key: String,
    /// The owner is gone if its lease is not renewed by then.
    lease_until: Instant,
    /// Monotone generation counter; incremented when quarantined so late lease,
    /// poll, or result traffic from a paused container is rejected (410).
    epoch: u64,
    /// Set while the owner's lease has lapsed and we are waiting for
    /// `caos-runnerd` to confirm the old container was killed before releasing
    /// `by_key` and re-offering `queue`.
    quarantined: Option<Instant>,
    /// Host `runnerd` and container name owning this resident instance, if known.
    runnerd_id: Option<String>,
    container_name: Option<String>,
    /// Keyed jobs waiting for the owner, in arrival order.
    queue: VecDeque<u64>,
    /// The job it is running, if any. A job and its owner are never both idle
    /// while the queue holds work.
    current: Option<u64>,
    /// The id of its parked poll, when it is between jobs.
    parked: Option<u64>,
}

/// The rendezvous state: parked polls and dispatched jobs, one lock.
#[derive(Default)]
struct State {
    native_identities: Vec<NativeIdentity>,
    parked: Vec<ParkedPoll>,
    /// Jobs by dispatch id (stable across requeues, unlike the nonce).
    jobs: HashMap<u64, Job>,
    /// Nonce → dispatch id, for result posts.
    by_nonce: HashMap<String, u64>,
    next_id: u64,
    /// Owners by TENURE: an unguessable id the server mints when it makes a
    /// runner the owner of a key, and that the runner presents to renew its
    /// lease and to poll. It names one ownership, not one job, so it survives
    /// from job to job while the job nonce does not.
    owners: HashMap<String, Owner>,
    /// Key → tenure. A key has at most one owner.
    by_key: HashMap<String, String>,
    /// Monotone generation counter per resident key (`(base, affinity)`), so a
    /// successor owner never reuses an epoch from an earlier owner on the same key.
    key_epochs: HashMap<String, u64>,
    /// Monotone floor raised whenever idle `key_epochs` entries are compacted.
    key_epoch_floor: u64,
    /// Kill orders awaiting `POST /runner/reaped` confirmation from `runnerd`.
    pending_reaps: Vec<PendingReap>,
    /// Kill orders whose quarantine slot was released by `CAOS_QUARANTINE_HOST_DEAD_SECS`
    /// while `runnerd` was unreachable, retained (bounded) so a reconnecting
    /// `runnerd` still kills its orphaned container on `/runner/reap-poll`.
    deferred_reaps: Vec<PendingReap>,
    /// Last host `runnerd` poll (`/runner/reap-poll`, `/runner/reaped`, or host
    /// `/runner/poll`), used to distinguish a live `runnerd` from a dead host.
    runnerd_last_seen: HashMap<String, Instant>,
}

/// The key of a keyed job: its image and its `affinity`, by oid. `None` for
/// every job that names no instance.
fn job_key(arg_entries: &ArgTree) -> Option<String> {
    let affinity = arg_entries.get(caos_world::AFFINITY_ARG)?;
    let base = arg_entries.get("base").map(String::as_str).unwrap_or("");
    Some(match arg_entries.get(NATIVE_IDENTITY_ARG) {
        Some(identity) => format!("{base}/{affinity}/{identity}"),
        None => format!("{base}/{affinity}"),
    })
}

fn state() -> &'static Mutex<State> {
    static STATE: OnceLock<Mutex<State>> = OnceLock::new();
    STATE.get_or_init(|| Mutex::new(State::default()))
}

fn lock() -> std::sync::MutexGuard<'static, State> {
    state().lock().unwrap_or_else(|p| p.into_inner())
}

/// How long a job waited for a runner each time one took it, and how long the
/// runner then held it before posting a result or a failure. A job a runner
/// hands back waits again, so it is in the first once per hand-off; one that
/// never gets a result (handed back, or its owner's lease lapsed) is not in
/// the second.
static QUEUE_SECONDS: ByProbe = ByProbe::new();
static RUN_SECONDS: ByProbe = ByProbe::new();

/// `GET /metrics`: the rendezvous state in Prometheus text format, for the
/// host's Datadog agent to scrape. Counts only, nothing about what a job is.
/// The server never counts workers (design/runner-protocol.md), so this is
/// jobs by phase and the parked polls, which are the idle capacity.
pub(crate) fn metrics() -> String {
    let st = lock();
    let (mut pending, mut queued, mut inflight, mut quarantined) = (0, 0, 0, 0);
    for job in st.jobs.values() {
        match job.phase {
            Phase::Pending { .. } => pending += 1,
            Phase::Queued => queued += 1,
            Phase::Inflight => inflight += 1,
            Phase::Quarantined => quarantined += 1,
        }
    }
    format!(
        "# HELP caos_runner_jobs Dispatched jobs by phase: pending (no runner wants it yet), queued (waiting for a busy key owner), inflight (handed to a runner), quarantined (lease lapsed; waiting for kill confirmation).\n\
         # TYPE caos_runner_jobs gauge\n\
         caos_runner_jobs{{phase=\"pending\"}} {pending}\n\
         caos_runner_jobs{{phase=\"queued\"}} {queued}\n\
         caos_runner_jobs{{phase=\"inflight\"}} {inflight}\n\
         caos_runner_jobs{{phase=\"quarantined\"}} {quarantined}\n\
         # HELP caos_runner_parked_polls Runner polls parked on the server: idle capacity.\n\
         # TYPE caos_runner_parked_polls gauge\n\
         caos_runner_parked_polls {}\n",
        st.parked.len()
    ) + &QUEUE_SECONDS.render(
        "caos_job_queue_seconds",
        "How long a job waited for a runner, each time one took it.",
    ) + &RUN_SECONDS.render(
        "caos_job_run_seconds",
        "How long a runner held a job before posting its result or failure.",
    )
}

/// The configured runner token, if any.
fn token() -> Option<String> {
    std::env::var(TOKEN_ENV).ok().filter(|t| !t.is_empty())
}

/// Require the shared bearer token when one is configured.
fn check_auth(authorization: Option<&str>) -> Result<(), HttpError> {
    let Some(expected) = token() else {
        return Ok(());
    };
    match authorization.and_then(|h| h.strip_prefix("Bearer ")) {
        Some(got) if got == expected => Ok(()),
        _ => Err(HttpError::new(401, "missing or bad runner token")),
    }
}

/// A fresh nonce: unpredictable enough to be unguessable rendezvous state, and
/// unique across requeues and restarts.
fn new_nonce(id: u64) -> String {
    static SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    let seq = SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let seed = format!("{id}:{seq}:{}:{}", std::process::id(), now.as_nanos());
    let digest = Sha256::digest(seed.as_bytes());
    digest[..16].iter().map(|b| format!("{b:02x}")).collect()
}

/// The git blob oid of a name — what a native identity arg's entry is. Memoized
/// per name: the set is tiny and this is read under the dispatch path.
pub(crate) fn pool_oid(name: &str) -> String {
    static MEMO: OnceLock<Mutex<HashMap<String, String>>> = OnceLock::new();
    let memo = MEMO.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(known) = memo.lock().expect("pool oid memo").get(name) {
        return known.clone();
    }
    let oid = gix::objs::compute_hash(
        gix::hash::Kind::Sha1,
        gix::objs::Kind::Blob,
        name.as_bytes(),
    )
    .expect("hashing a name")
    .to_string();
    memo.lock()
        .expect("pool oid memo")
        .insert(name.to_string(), oid.clone());
    oid
}

/// Does `required` match a job with `arg_entries`? The rendezvous is SYMMETRIC,
/// and both halves are pure oid equality:
///
/// * every (name, oid) the RUNNER requires must equal the job's entry of that
///   name — the runner saying which jobs it will accept;
/// * every job entry named with [`caos_world::REQUIRED_ARG_PREFIX`] must equal
///   the runner's required entry of that name — the JOB saying which runners it
///   will accept.
///
/// The second half is what makes a dedicated pool possible. The generic pool
/// requires nothing, so the first half alone matches it against everything,
/// including work that wanted a specific pool; a `required*` arg excludes it,
/// because it advertises no entry of that name. Nothing here knows what any
/// particular pool is FOR — a pool is just a name both sides
/// happen to agree on.
///
/// A job whose pool is absent therefore matches nothing and fails at its
/// pending deadline. That is the intended failure: leaking onto the general
/// pool is precisely what it asked not to do.
fn matches(required: &ArgTree, arg_entries: &ArgTree) -> bool {
    required
        .iter()
        .all(|(name, oid)| arg_entries.get(name) == Some(oid))
        && arg_entries
            .iter()
            .filter(|(name, _)| name.starts_with(caos_world::REQUIRED_ARG_PREFIX))
            .all(|(name, oid)| required.get(name) == Some(oid))
}

/// The job payload a matched poll is answered with.
fn payload(job: &Job, tenure_epoch: Option<u64>) -> String {
    let mut body = serde_json::json!({
        // `req` is the wire field name; its value is the ArgTree hash.
        "req": job.arg_tree,
        "nonce": job.nonce,
        "epoch": job.epoch,
        "image_ref": job.image_ref,
        // No wall-clock execution deadline (liveness is tracked by heartbeats);
        // 0 kept for payload shape compatibility.
        "deadline_ms": 0,
    });
    if let Some(token) = token() {
        body["token"] = serde_json::Value::String(token);
    }
    if let Some(tenure) = &job.tenure {
        // Present on a keyed job only. A runner that sees one renews the lease
        // on it for as long as it holds it, and a resident worker's `caos next`
        // polls on it.
        body["tenure"] = serde_json::Value::String(tenure.clone());
        body["tenure_epoch"] = serde_json::Value::from(tenure_epoch.unwrap_or(1));
    }
    if !job.secrets.is_empty() {
        // Out-of-band injection channel: the values reach only this worker, for
        // this job, and are never part of the ArgTree/cache key.
        body["secrets"] = serde_json::Value::Object(
            job.secrets
                .iter()
                .map(|(name, value)| (name.clone(), serde_json::Value::String(value.clone())))
                .collect(),
        );
    }
    body.to_string()
}

/// Run ArgTree `arg_tree` (its top level `arg_entries`, resolved image
/// `image_ref`) through the runner rendezvous, blocking until a runner posts its
/// result.
pub(crate) fn dispatch(
    arg_tree: &str,
    arg_entries: ArgTree,
    image_ref: &str,
    secrets: Vec<(String, String)>,
    probe: bool,
    mut start_sub_run: impl FnMut(&str) -> Result<(), HttpError>,
    mut on_note: impl FnMut(Note),
) -> Result<String, HttpError> {
    let (event_tx, event_rx) = mpsc::channel();
    let id = {
        let mut st = lock();
        let id = st.next_id;
        st.next_id += 1;
        let nonce = new_nonce(id);
        st.by_nonce.insert(nonce.clone(), id);
        let deadline = Instant::now() + pending_timeout();
        let key = job_key(&arg_entries);
        st.jobs.insert(
            id,
            Job {
                arg_tree: arg_tree.to_string(),
                image_ref: image_ref.to_string(),
                arg_entries,
                secrets,
                nonce,
                epoch: 1,
                phase: Phase::Pending {
                    deadline,
                    defer_generic_until: None,
                },
                enqueued: Instant::now(),
                since: Instant::now(),
                probe,
                events: event_tx,
                key,
                tenure: None,
                kicked: false,
                lease_until: None,
                lease_active: false,
                runnerd_id: None,
                container_name: None,
            },
        );
        offer_job(&mut st, id);
        id
    };

    loop {
        // Sleep until the job's current phase deadline (the result sender wakes
        // us early through the channel).
        let wait = {
            let st = lock();
            match st.jobs.get(&id).map(|j| &j.phase) {
                Some(Phase::Pending { deadline, .. }) => {
                    deadline.saturating_duration_since(Instant::now())
                }
                // Claimed or quarantined: no dispatch wall-clock deadline (lease
                // heartbeats and `sweep` govern worker liveness without racing
                // slow builds). Cap each wait slice to `pending_timeout()` so a
                // job re-queued into `Pending` with zero parked runners still
                // wakes on schedule.
                Some(Phase::Inflight | Phase::Queued | Phase::Quarantined) => {
                    Duration::from_secs(3600).min(pending_timeout())
                }
                // Job already resolved and removed: the outcome is in the channel.
                None => Duration::ZERO,
            }
        };
        match event_rx.recv_timeout(wait.max(Duration::from_millis(10))) {
            Ok(DispatchEvent::Note(note)) => on_note(note),
            Ok(DispatchEvent::Outcome(Outcome::Done(result))) => return Ok(result),
            Ok(DispatchEvent::Outcome(Outcome::Failed(message))) => {
                return Err(HttpError::new(500, message))
            }
            Ok(DispatchEvent::SubRun {
                arg_tree,
                nonce,
                epoch,
                reply,
            }) => {
                let still_active = {
                    let st = lock();
                    st.jobs.get(&id).is_some_and(|j| {
                        matches!(j.phase, Phase::Inflight) && j.nonce == nonce && j.epoch == epoch
                    })
                };
                let outcome = if !still_active {
                    Err((
                        410,
                        "job superseded or quarantined before sub-run admission".to_string(),
                    ))
                } else {
                    start_sub_run(&arg_tree)
                        .map_err(|error| (error.status(), error.message().to_string()))
                };
                let _ = reply.send(outcome);
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let mut st = lock();
                let Some(job) = st.jobs.get(&id) else {
                    // Resolved between the timeout and the lock; loop to drain
                    // the channel (the sender removed the job before sending).
                    continue;
                };
                match job.phase {
                    Phase::Pending { deadline, .. } if Instant::now() >= deadline => {
                        let job = remove_job(&mut st, id);
                        drop(st);
                        return Err(HttpError::new(
                            503,
                            format!(
                                "no runner for arg_tree {} (waited {:?})",
                                job.arg_tree,
                                pending_timeout()
                            ),
                        ));
                    }
                    // Deadline moved (claimed or requeued meanwhile): re-wait.
                    _ => {}
                }
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return Err(HttpError::new(500, "runner rendezvous lost the job"));
            }
        }
    }
}

/// `POST /sub-run` — ask the compute thread that owns an in-flight job to
/// start one exact child request. The nonce is the entire authority: it is
/// unpredictable, scoped to one claimed job, and removed with that job.
pub(crate) fn sub_run(body: &str) -> Result<Vec<u8>, HttpError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| HttpError::new(400, format!("invalid sub-run json: {error}")))?;
    let arg_tree = value["req"].as_str().unwrap_or_default();
    let nonce = value["nonce"].as_str().unwrap_or_default();
    if !valid_hex(arg_tree, 40) {
        return Err(HttpError::new(
            400,
            "sub-run needs a lowercase request hash",
        ));
    }
    if !valid_hex(nonce, 32) {
        return Err(HttpError::new(400, "sub-run needs a lowercase job nonce"));
    }

    let req_epoch = optional_u64_field(&value, "epoch")?;
    let (events, job_epoch) = {
        let st = lock();
        let Some(id) = st.by_nonce.get(nonce) else {
            return Err(HttpError::new(410, "unknown or consumed job nonce"));
        };
        let job = &st.jobs[id];
        if req_epoch.is_some_and(|e| e != job.epoch) || matches!(job.phase, Phase::Quarantined) {
            return Err(HttpError::new(410, "job is quarantined or epoch is stale"));
        }
        if !matches!(job.phase, Phase::Inflight) {
            return Err(HttpError::new(409, "job is not in flight"));
        }
        (job.events.clone(), job.epoch)
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    events
        .send(DispatchEvent::SubRun {
            arg_tree: arg_tree.to_string(),
            nonce: nonce.to_string(),
            epoch: job_epoch,
            reply: reply_tx,
        })
        .map_err(|_| HttpError::new(410, "job finished before sub-run admission"))?;
    match reply_rx.recv() {
        Ok(Ok(())) => Ok(b"{}".to_vec()),
        Ok(Err((status, message))) => Err(HttpError::new(status, message)),
        Err(_) => Err(HttpError::new(410, "job finished before sub-run admission")),
    }
}

/// `POST /trace/child` — record that the CALLING job dispatched `req` under
/// `name`, so a reader following the caller's record descends into it.
///
/// This exists for work a job starts on ANOTHER STACK. The dev stack a test run
/// brings up writes its trace records to the same redis (`stack/serve` points
/// it at the host's, and `caos:trace:<argtree>` carries no cache namespace), so
/// the records are already side by side — what was missing was the one edge
/// joining them. With it, `status` on the outer job renders the whole suite.
///
/// The nonce is the entire authority, exactly as for `/sub-run`: it names one
/// claimed job, it is unpredictable, and it dies with the job. A caller can
/// only ever add an edge under ITSELF.
pub(crate) fn trace_child(config: &crate::Config, body: &str) -> Result<Vec<u8>, HttpError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| HttpError::new(400, format!("invalid trace-child json: {error}")))?;
    let child = value["req"].as_str().unwrap_or_default();
    let nonce = value["nonce"].as_str().unwrap_or_default();
    let name = value["name"].as_str().unwrap_or_default();
    if !valid_hex(child, 40) {
        return Err(HttpError::new(
            400,
            "trace-child needs a lowercase request hash",
        ));
    }
    if !valid_hex(nonce, 32) {
        return Err(HttpError::new(
            400,
            "trace-child needs a lowercase job nonce",
        ));
    }
    if name.is_empty() || name.len() > 64 || !name.chars().all(|c| c.is_ascii_graphic()) {
        return Err(HttpError::new(
            400,
            "trace-child needs a short printable name",
        ));
    }

    let req_epoch = optional_u64_field(&value, "epoch")?;
    let parent = {
        let st = lock();
        active_job_arg_tree(&st, nonce, req_epoch)?
    };
    crate::status::child(config, &parent, "stack", name, child);
    Ok(b"{}".to_vec())
}

/// `POST /trace/phase` — the CALLING job says what it is doing now
/// (`{"nonce", "name"}`), or with no `name` that its last phase is over
/// ([`crate::status::phase`]). The nonce is the authority, as for
/// `/trace/child`: a caller marks phases only under itself.
pub(crate) fn trace_phase(config: &crate::Config, body: &str) -> Result<Vec<u8>, HttpError> {
    let value: serde_json::Value = serde_json::from_str(body)
        .map_err(|error| HttpError::new(400, format!("invalid trace-phase json: {error}")))?;
    let nonce = value["nonce"].as_str().unwrap_or_default();
    let name = value["name"].as_str();
    if !valid_hex(nonce, 32) {
        return Err(HttpError::new(
            400,
            "trace-phase needs a lowercase job nonce",
        ));
    }
    if name.is_some_and(|name| {
        name.is_empty()
            || name.len() > 64
            || !name.chars().all(|c| c.is_ascii_graphic() || c == ' ')
    }) {
        return Err(HttpError::new(
            400,
            "trace-phase needs a short printable name",
        ));
    }
    let req_epoch = optional_u64_field(&value, "epoch")?;
    let parent = {
        let st = lock();
        active_job_arg_tree(&st, nonce, req_epoch)?
    };
    crate::status::phase(config, &parent, name);
    Ok(b"{}".to_vec())
}

fn active_job_arg_tree(
    st: &State,
    nonce: &str,
    req_epoch: Option<u64>,
) -> Result<String, HttpError> {
    let Some(id) = st.by_nonce.get(nonce) else {
        return Err(HttpError::new(410, "unknown or consumed job nonce"));
    };
    let job = &st.jobs[id];
    if req_epoch.is_some_and(|e| e != job.epoch) || matches!(job.phase, Phase::Quarantined) {
        return Err(HttpError::new(410, "job is quarantined or epoch is stale"));
    }
    if !matches!(job.phase, Phase::Inflight) {
        return Err(HttpError::new(409, "job is not in flight"));
    }
    Ok(job.arg_tree.clone())
}

fn optional_u64_field(v: &serde_json::Value, field: &str) -> Result<Option<u64>, HttpError> {
    match v.get(field) {
        None | Some(serde_json::Value::Null) => Ok(None),
        Some(val) => val
            .as_u64()
            .map(Some)
            .ok_or_else(|| HttpError::new(400, format!("{field} must be a non-negative integer"))),
    }
}

fn valid_hex(value: &str, len: usize) -> bool {
    value.len() == len
        && value
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
}

/// Remove job `id` (and its nonce mapping), returning it.
fn remove_job(st: &mut State, id: u64) -> Job {
    let job = st.jobs.remove(&id).expect("job present under lock");
    st.by_nonce.remove(&job.nonce);
    job
}

/// Put job `id` back in Pending under a fresh nonce (reap confirmation after
/// lease lapse, or an explicit requeue verb), then offer it to the parked polls
/// again.
fn requeue(st: &mut State, id: u64, defer_generic: Option<Duration>) {
    let nonce = new_nonce(id);
    let old = {
        let job = st.jobs.get_mut(&id).expect("job present under lock");
        let old = std::mem::replace(&mut job.nonce, nonce.clone());
        job.since = Instant::now();
        job.kicked = false;
        job.epoch += 1;
        job.lease_until = None;
        job.lease_active = false;
        job.runnerd_id = None;
        job.container_name = None;
        job.phase = Phase::Pending {
            deadline: Instant::now() + pending_timeout(),
            defer_generic_until: defer_generic.map(|d| Instant::now() + d),
        };
        old
    };
    st.by_nonce.remove(&old);
    st.by_nonce.insert(nonce, id);
    offer_job(st, id);
}

/// Try to hand pending job `id` to a parked poll: the most specific match wins,
/// ties go LIFO. If nothing matches, kick the deepest parked poll whose lineage
/// could serve the job (its exit lets an ancestor poll — the anti-starvation
/// cascade).
fn offer_job(st: &mut State, id: u64) {
    // A keyed job whose key has an owner is the owner's, and goes to nobody
    // else: not to a warm runner, not to the generic pool, and not into the
    // eviction cascade below. Whether the owner is parked or busy is its own
    // business; the queue holds the job until it asks.
    if let Some(tenure) = st
        .jobs
        .get(&id)
        .and_then(|job| job.key.as_ref())
        .and_then(|key| st.by_key.get(key))
        .cloned()
    {
        enqueue_for_owner(st, id, &tenure);
        return;
    }
    let now = Instant::now();
    let (arg_entries, defer_generic) = {
        let job = &st.jobs[&id];
        let defer = match job.phase {
            Phase::Pending {
                defer_generic_until: Some(until),
                ..
            } => until > now,
            _ => false,
        };
        (job.arg_entries.clone(), defer)
    };
    let live = |p: &ParkedPoll| now < p.matchable_until;
    let best = st
        .parked
        .iter()
        .enumerate()
        .filter(|(_, p)| live(p) && matches(&p.required, &arg_entries))
        .filter(|(_, p)| !(defer_generic && p.required.is_empty()))
        .max_by_key(|(_, p)| (p.required.len(), p.id))
        .map(|(i, _)| i);
    if let Some(i) = best {
        let poll = st.parked.remove(i);
        claim(st, id, &poll.reply, poll.runnerd_id, poll.container_name);
        return;
    }
    // No match: kick the deepest poll whose lineage covers the job. One kick
    // per offer — the freed parent's poll either matches or is kicked in turn.
    let kick = st
        .parked
        .iter()
        .enumerate()
        .filter(|(_, p)| live(p) && p.lineage.iter().any(|l| matches(l, &arg_entries)))
        .max_by_key(|(_, p)| (p.required.len(), p.id))
        .map(|(i, _)| i);
    if let Some(i) = kick {
        let poll = st.parked.remove(i);
        st.jobs.get_mut(&id).expect("job present under lock").kicked = true;
        // An evicted owner is released. Its queue is empty: a job for its key
        // is handed to a parked owner at once, so a parked owner never has one.
        if let Some(tenure) = &poll.tenure {
            eprintln!(
                "caos-server: evicting parked owner {tenure} for waiting job {}",
                st.jobs[&id].arg_tree
            );
            release_owner(st, tenure);
        }
        let _ = poll.reply.send(PollReply::Exit);
    }
}

/// Hand job `id` to a poll: mark it inflight and answer the poll. If the job is
/// keyed and its key has no owner yet, the poll's runner becomes the owner in
/// this same step, under the one lock that every offer takes — so two first
/// messages cannot both claim, and the second finds an owner and queues.
fn claim(
    st: &mut State,
    id: u64,
    reply: &mpsc::Sender<PollReply>,
    runnerd_id: Option<String>,
    container_name: Option<String>,
) {
    let (key, nonce) = {
        let job = &st.jobs[&id];
        (job.key.clone(), job.nonce.clone())
    };
    let container =
        container_name.or_else(|| runnerd_id.as_ref().map(|_| format!("caos-worker-{nonce}")));
    if let Some(key) = key.clone() {
        if !st.by_key.contains_key(&key) {
            create_owner(st, id, key, runnerd_id.clone(), container.clone());
        }
    }
    let tenure_epoch = st.jobs[&id]
        .tenure
        .as_deref()
        .and_then(|t| st.owners.get(t))
        .map(|o| o.epoch);
    let job = st.jobs.get_mut(&id).expect("job present under lock");
    job.phase = Phase::Inflight;
    QUEUE_SECONDS.observe(job.probe, job.since.elapsed());
    job.since = Instant::now();
    job.runnerd_id = runnerd_id;
    job.container_name = container;
    if key.is_none() {
        job.lease_until = Some(Instant::now() + lease_start_ttl());
        job.lease_active = false;
        spawn_sweeper();
    }
    let _ = job.events.send(DispatchEvent::Note(Note::Started));
    let body = payload(job, tenure_epoch);
    let _ = reply.send(PollReply::Job(body));
}

/// Make the runner that is taking job `id` the owner of `key`, and pull every
/// other pending job for the key into its queue. Jobs for the key that arrive
/// from now on queue through [`offer_job`].
fn create_owner(
    st: &mut State,
    id: u64,
    key: String,
    runnerd_id: Option<String>,
    container_name: Option<String>,
) {
    let tenure = new_nonce(st.next_id);
    st.next_id += 1;
    let owner_epoch = {
        let floor = st.key_epoch_floor;
        let entry = st.key_epochs.entry(key.clone()).or_insert(floor);
        *entry += 1;
        *entry
    };
    let mut waiting: Vec<(Instant, u64)> = st
        .jobs
        .iter()
        .filter(|(&other, job)| {
            other != id
                && job.key.as_deref() == Some(key.as_str())
                && matches!(job.phase, Phase::Pending { .. })
        })
        .map(|(&other, job)| (job.enqueued, other))
        .collect();
    waiting.sort();
    for (_, other) in &waiting {
        st.jobs
            .get_mut(other)
            .expect("job present under lock")
            .phase = Phase::Queued;
    }
    st.owners.insert(
        tenure.clone(),
        Owner {
            key: key.clone(),
            lease_until: Instant::now() + lease_start_ttl(),
            epoch: owner_epoch,
            quarantined: None,
            runnerd_id,
            container_name,
            queue: waiting.into_iter().map(|(_, other)| other).collect(),
            current: Some(id),
            parked: None,
        },
    );
    st.by_key.insert(key, tenure.clone());
    st.jobs.get_mut(&id).expect("job present under lock").tenure = Some(tenure);
    spawn_sweeper();
}

/// Put keyed job `id` in `tenure`'s mailbox, and hand it over now if the owner
/// is waiting for work.
fn enqueue_for_owner(st: &mut State, id: u64, tenure: &str) {
    st.jobs.get_mut(&id).expect("job present under lock").phase = Phase::Queued;
    st.owners
        .get_mut(tenure)
        .expect("owner present under lock")
        .queue
        .push_back(id);
    drain_owner(st, tenure);
}

/// If `tenure`'s owner is parked and has work waiting, hand it the head of its
/// queue. A parked poll whose TTL is about to run out is left alone: it answers
/// `idle` and the owner's next poll takes the job, so the job is never handed to
/// a connection the runner is abandoning.
fn drain_owner(st: &mut State, tenure: &str) {
    let now = Instant::now();
    let Some(owner) = st.owners.get(tenure) else {
        return;
    };
    if owner.quarantined.is_some() {
        return;
    }
    let (Some(poll_id), true) = (owner.parked, !owner.queue.is_empty()) else {
        return;
    };
    let Some(position) = st
        .parked
        .iter()
        .position(|p| p.id == poll_id && now < p.matchable_until)
    else {
        return;
    };
    let poll = st.parked.remove(position);
    let owner = st.owners.get_mut(tenure).expect("owner present under lock");
    owner.parked = None;
    let id = owner.queue.pop_front().expect("queue checked non-empty");
    owner.current = Some(id);
    let runnerd_id = poll.runnerd_id.or_else(|| owner.runnerd_id.clone());
    let container_name = poll.container_name.or_else(|| owner.container_name.clone());
    st.jobs.get_mut(&id).expect("job present under lock").tenure = Some(tenure.to_string());
    claim(st, id, &poll.reply, runnerd_id, container_name);
}

/// The owner's job has finished. With `keep` the runner stays the owner and is
/// about to poll for its queue; otherwise it is done with the key.
fn settle_owner(st: &mut State, tenure: &str, keep: bool) {
    if keep {
        if let Some(owner) = st.owners.get_mut(tenure) {
            owner.current = None;
        }
    } else {
        release_owner(st, tenure);
    }
}

fn remove_parked_poll(st: &mut State, poll_id: u64, reply: PollReply) {
    if let Some(pos) = st.parked.iter().position(|p| p.id == poll_id) {
        let poll = st.parked.remove(pos);
        let _ = poll.reply.send(reply);
    }
}

/// End an ownership without failing anything: the key is free, and every job
/// still queued for it goes back to the pending table (fresh deadline, unowned)
/// to be offered again. The job in flight, if there is one, is left to post its
/// own result.
fn release_owner(st: &mut State, tenure: &str) {
    let Some(owner) = st.owners.remove(tenure) else {
        return;
    };
    st.by_key.remove(&owner.key);
    if let Some(poll_id) = owner.parked {
        remove_parked_poll(st, poll_id, PollReply::Gone);
    }
    // Offered in arrival order, so the first becomes the next owner and the
    // rest queue behind it.
    for id in owner.queue {
        if let Some(job) = st.jobs.get_mut(&id) {
            job.phase = Phase::Pending {
                deadline: Instant::now() + pending_timeout(),
                defer_generic_until: None,
            };
            job.since = Instant::now();
            job.kicked = false;
            job.tenure = None;
        }
        offer_job(st, id);
    }
}

/// An owner whose lease lapsed is presumed dead. Its job in flight FAILS — a
/// failure is never cached, so the caller can retry. When the owner is managed
/// by a tracked `runnerd` container, the key stays quarantined (holding
/// `by_key` so no second container overlaps persistent state) until `runnerd`
/// confirms `docker rm -f` via `POST /runner/reaped`; untracked legacy owners
/// release immediately.
fn lapse_owner(st: &mut State, tenure: &str) {
    let (already_quarantined, current, runnerd_id, container_name) = match st.owners.get(tenure) {
        Some(owner) => (
            owner.quarantined.is_some(),
            owner.current,
            owner.runnerd_id.clone(),
            owner.container_name.clone(),
        ),
        None => return,
    };
    if already_quarantined {
        return;
    }
    if let (Some(runnerd_id), Some(container)) = (runnerd_id, container_name) {
        let now = Instant::now();
        let (epoch, key, parked) = {
            let owner = st.owners.get_mut(tenure).expect("owner present under lock");
            owner.epoch += 1;
            owner.quarantined = Some(now);
            owner.current = None;
            (owner.epoch, owner.key.clone(), owner.parked.take())
        };
        st.key_epochs
            .entry(key)
            .and_modify(|e| *e = (*e).max(epoch))
            .or_insert(epoch);
        if let Some(poll_id) = parked {
            remove_parked_poll(st, poll_id, PollReply::Gone);
        }
        if let Some(current) = current {
            if st.jobs.contains_key(&current) {
                let job = remove_job(st, current);
                let _ = job
                    .events
                    .send(DispatchEvent::Outcome(Outcome::Failed(format!(
                        "the runner owning this job's instance stopped renewing its lease \
                         (job {}); container {container} is quarantined pending kill confirmation",
                        job.arg_tree
                    ))));
            }
        }
        st.pending_reaps.push(PendingReap {
            runnerd_id,
            container,
            epoch,
            tenure: Some(tenure.to_string()),
            nonce: None,
            since: now,
        });
        return;
    }
    let Some(current) = current else {
        release_owner(st, tenure);
        return;
    };
    release_owner(st, tenure);
    if st.jobs.contains_key(&current) {
        let job = remove_job(st, current);
        let _ = job
            .events
            .send(DispatchEvent::Outcome(Outcome::Failed(format!(
                "the runner owning this job's instance stopped renewing its lease \
                 (job {}); the instance is released, so a retry starts a new one",
                job.arg_tree
            ))));
    }
}

/// An unkeyed in-flight job whose lease lapsed. Invalidates the old nonce and
/// bumps `epoch` so any late HTTP result from a paused worker gets 410. When
/// managed by a tracked `runnerd`, moves into `Phase::Quarantined` and queues a
/// kill order so we never race a duplicate build container against the old one.
fn lapse_job(st: &mut State, id: u64) {
    let (is_inflight, is_unkeyed, runnerd_id, container_name, old_nonce, epoch) = {
        let Some(job) = st.jobs.get_mut(&id) else {
            return;
        };
        if !matches!(job.phase, Phase::Inflight) || job.key.is_some() {
            return;
        }
        job.epoch += 1;
        job.lease_until = None;
        (
            true,
            true,
            job.runnerd_id.clone(),
            job.container_name.clone(),
            job.nonce.clone(),
            job.epoch,
        )
    };
    if !(is_inflight && is_unkeyed) {
        return;
    }
    st.by_nonce.remove(&old_nonce);
    if let (Some(runnerd_id), Some(container)) = (runnerd_id, container_name) {
        let now = Instant::now();
        if let Some(job) = st.jobs.get_mut(&id) {
            job.phase = Phase::Quarantined;
        }
        st.pending_reaps.push(PendingReap {
            runnerd_id,
            container,
            epoch,
            tenure: None,
            nonce: Some(old_nonce),
            since: now,
        });
    } else {
        requeue(st, id, None);
    }
}

/// Process a kill confirmation (`POST /runner/reaped`) from `runnerd`.
const MAX_DEFERRED_REAPS: usize = 1024;
const MAX_KEY_EPOCHS: usize = 4096;
const RUNNERD_SEEN_RETENTION: Duration = Duration::from_secs(86_400);

fn reap_matches(
    r: &PendingReap,
    runnerd_id: &str,
    container: &str,
    epoch: u64,
    tenure: Option<&str>,
    nonce: Option<&str>,
) -> bool {
    r.runnerd_id == runnerd_id
        && r.container == container
        && r.epoch == epoch
        && r.tenure.as_deref() == tenure
        && r.nonce.as_deref() == nonce
}

/// Idempotent: if the entry was already reaped, returns `false` without error.
fn confirm_reap(
    st: &mut State,
    runnerd_id: &str,
    container: &str,
    epoch: u64,
    tenure: Option<&str>,
    nonce: Option<&str>,
) -> bool {
    let matches_entry =
        |r: &PendingReap| reap_matches(r, runnerd_id, container, epoch, tenure, nonce);
    let cleared_deferred = if let Some(dpos) = st.deferred_reaps.iter().position(&matches_entry) {
        st.deferred_reaps.remove(dpos);
        true
    } else {
        false
    };
    let Some(pos) = st.pending_reaps.iter().position(&matches_entry) else {
        return cleared_deferred;
    };
    let reap = st.pending_reaps.remove(pos);
    if let Some(tenure) = reap.tenure {
        if st
            .owners
            .get(&tenure)
            .is_some_and(|o| o.quarantined.is_some() && o.epoch == reap.epoch)
        {
            release_owner(st, &tenure);
        }
        return true;
    }
    if let Some(nonce) = reap.nonce {
        let target = st.jobs.iter().find_map(|(&id, job)| {
            (matches!(job.phase, Phase::Quarantined)
                && job.nonce == nonce
                && job.epoch == reap.epoch)
                .then_some(id)
        });
        if let Some(id) = target {
            requeue(st, id, None);
        }
        return true;
    }
    false
}

/// One sweep pass over lapsed owners, lapsed unkeyed jobs, and (if configured)
/// quarantined entries whose host `runnerd` itself has gone silent. Factored
/// out so unit tests and fault-injection harnesses can drive it deterministically.
fn sweep_once(st: &mut State, now: Instant, host_dead_ttl: Option<Duration>) {
    let lapsed_owners: Vec<String> = st
        .owners
        .iter()
        .filter(|(_, owner)| owner.quarantined.is_none() && owner.lease_until < now)
        .map(|(tenure, _)| tenure.clone())
        .collect();
    for tenure in lapsed_owners {
        eprintln!("caos-server: owner {tenure}'s lease lapsed; quarantining/releasing its key");
        lapse_owner(st, &tenure);
    }

    let lapsed_jobs: Vec<u64> = st
        .jobs
        .iter()
        .filter(|(_, job)| {
            matches!(job.phase, Phase::Inflight)
                && job.key.is_none()
                && (job.lease_active || job.runnerd_id.is_some())
                && job.lease_until.is_some_and(|until| until < now)
        })
        .map(|(&id, _)| id)
        .collect();
    for id in lapsed_jobs {
        eprintln!("caos-server: job {id}'s lease lapsed; quarantining/re-queuing");
        lapse_job(st, id);
    }

    if let Some(dead_ttl) = host_dead_ttl {
        let dead_reaps: Vec<PendingReap> = st
            .pending_reaps
            .iter()
            .filter(|reap| {
                now.saturating_duration_since(reap.since) >= dead_ttl
                    && st
                        .runnerd_last_seen
                        .get(&reap.runnerd_id)
                        .is_none_or(|&seen| now.saturating_duration_since(seen) >= dead_ttl)
            })
            .cloned()
            .collect();
        for reap in dead_reaps {
            eprintln!(
                "caos-server: runnerd {} silent past {:?}; releasing quarantined container {} (retaining deferred kill order)",
                reap.runnerd_id, dead_ttl, reap.container
            );
            confirm_reap(
                st,
                &reap.runnerd_id,
                &reap.container,
                reap.epoch,
                reap.tenure.as_deref(),
                reap.nonce.as_deref(),
            );
            let dup = st.deferred_reaps.iter().any(|d| {
                reap_matches(
                    d,
                    &reap.runnerd_id,
                    &reap.container,
                    reap.epoch,
                    reap.tenure.as_deref(),
                    reap.nonce.as_deref(),
                )
            });
            if !dup {
                if st.deferred_reaps.len() >= MAX_DEFERRED_REAPS {
                    st.deferred_reaps.remove(0);
                }
                st.deferred_reaps.push(reap);
            }
        }
    }

    if st.key_epochs.len() > MAX_KEY_EPOCHS {
        if let Some(max_ep) = st.key_epochs.values().copied().max() {
            st.key_epoch_floor = st.key_epoch_floor.max(max_ep);
        }
        st.key_epochs.retain(|k, _| st.by_key.contains_key(k));
    }
    st.runnerd_last_seen.retain(|rid, &mut seen| {
        now.saturating_duration_since(seen) < RUNNERD_SEEN_RETENTION
            || st.pending_reaps.iter().any(|r| &r.runnerd_id == rid)
            || st.deferred_reaps.iter().any(|r| &r.runnerd_id == rid)
    });
}

/// Sweep lapsed leases. One thread per process, started with the first owner or
/// leased job; it only ever takes the rendezvous lock, so a worker's death is
/// noticed within a second of its lease running out.
fn spawn_sweeper() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(1));
            let mut st = lock();
            sweep_once(&mut st, Instant::now(), quarantine_host_dead_ttl());
        });
    });
}

/// `POST /runner/lease` — a runner renewing its lease (either a keyed owner via
/// `tenure`, or a one-off build via `nonce`). 410 if the tenure/job is unknown,
/// quarantined, or the supplied `epoch` is stale, which tells the runner it was
/// fenced and must terminate its worker immediately.
pub(crate) fn lease(authorization: Option<&str>, body: &str) -> Result<Vec<u8>, HttpError> {
    check_auth(authorization)?;
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| HttpError::new(400, format!("invalid lease json: {e}")))?;
    let req_epoch = optional_u64_field(&v, "epoch")?;
    let tenure = v["tenure"].as_str().unwrap_or_default();
    let mut st = lock();
    if !tenure.is_empty() {
        if v["release"].as_bool() == Some(true) {
            return match st.owners.get(tenure) {
                Some(o) if o.quarantined.is_none() && req_epoch.is_none_or(|e| e == o.epoch) => {
                    release_owner(&mut st, tenure);
                    Ok(b"{}".to_vec())
                }
                _ => Err(HttpError::new(
                    410,
                    "unknown, quarantined, or lapsed tenure",
                )),
            };
        }
        return match st.owners.get_mut(tenure) {
            Some(owner)
                if owner.quarantined.is_none() && req_epoch.is_none_or(|e| e == owner.epoch) =>
            {
                owner.lease_until = Instant::now() + lease_ttl();
                Ok(b"{}".to_vec())
            }
            _ => Err(HttpError::new(
                410,
                "unknown, quarantined, or lapsed tenure",
            )),
        };
    }
    let nonce = v["nonce"].as_str().unwrap_or_default();
    if !nonce.is_empty() {
        let Some(&id) = st.by_nonce.get(nonce) else {
            return Err(HttpError::new(410, "unknown or lapsed job nonce"));
        };
        let Some(job) = st.jobs.get_mut(&id) else {
            return Err(HttpError::new(410, "unknown or lapsed job"));
        };
        if !matches!(job.phase, Phase::Inflight) || req_epoch.is_some_and(|e| e != job.epoch) {
            return Err(HttpError::new(410, "job is quarantined or epoch is stale"));
        }
        job.lease_active = true;
        job.lease_until = Some(Instant::now() + lease_ttl());
        return Ok(b"{}".to_vec());
    }
    Err(HttpError::new(400, "lease missing tenure or nonce"))
}

/// `POST /runner/reap-poll` — pull-only kill-order poll for `caos-runnerd`.
/// Returns any quarantined containers belonging to `runnerd_id` so the host
/// daemon can `docker rm -f` them and post `POST /runner/reaped`.
pub(crate) fn reap_poll(authorization: Option<&str>, body: &str) -> Result<Vec<u8>, HttpError> {
    check_auth(authorization)?;
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| HttpError::new(400, format!("invalid reap-poll json: {e}")))?;
    let runnerd_id = v["runnerd_id"].as_str().unwrap_or_default();
    if runnerd_id.is_empty() {
        return Err(HttpError::new(400, "reap-poll missing runnerd_id"));
    }
    let mut st = lock();
    st.runnerd_last_seen
        .insert(runnerd_id.to_string(), Instant::now());
    let kills: Vec<serde_json::Value> = st
        .pending_reaps
        .iter()
        .chain(st.deferred_reaps.iter())
        .filter(|r| r.runnerd_id == runnerd_id)
        .map(|r| {
            let mut item = serde_json::json!({
                "container": r.container,
                "epoch": r.epoch,
            });
            if let Some(t) = &r.tenure {
                item["tenure"] = serde_json::Value::String(t.clone());
            }
            if let Some(n) = &r.nonce {
                item["nonce"] = serde_json::Value::String(n.clone());
            }
            item
        })
        .collect();
    Ok(serde_json::json!({ "kills": kills })
        .to_string()
        .into_bytes())
}

/// `POST /runner/reaped` — host `caos-runnerd` confirming `docker rm -f` killed
/// (or found absent) a quarantined container, releasing its key or re-queuing
/// its job.
pub(crate) fn reaped(authorization: Option<&str>, body: &str) -> Result<Vec<u8>, HttpError> {
    check_auth(authorization)?;
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| HttpError::new(400, format!("invalid reaped json: {e}")))?;
    let runnerd_id = v["runnerd_id"].as_str().unwrap_or_default();
    let container = v["container"].as_str().unwrap_or_default();
    let Some(epoch) = v["epoch"].as_u64() else {
        return Err(HttpError::new(400, "reaped missing epoch"));
    };
    if runnerd_id.is_empty() || container.is_empty() {
        return Err(HttpError::new(400, "reaped missing runnerd_id/container"));
    }
    let tenure = v["tenure"].as_str();
    let nonce = v["nonce"].as_str();
    let mut st = lock();
    st.runnerd_last_seen
        .insert(runnerd_id.to_string(), Instant::now());
    confirm_reap(&mut st, runnerd_id, container, epoch, tenure, nonce);
    Ok(b"{}".to_vec())
}

/// `POST /runner/poll` — hang until a matching job, eviction, or TTL.
pub(crate) fn poll(authorization: Option<&str>, body: &str) -> Result<Vec<u8>, HttpError> {
    check_auth(authorization)?;
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| HttpError::new(400, format!("invalid poll json: {e}")))?;
    let mut required = arg_tree(&v["required"])?;
    // Only the authenticated worker advertisement can supply this capability.
    if required.contains_key(NATIVE_IDENTITY_ARG) {
        return Err(HttpError::new(
            400,
            "native identity is supplied via worker_image, not required",
        ));
    }
    let worker_image = poll_identity(&v["worker_image"])?;
    let mut lineage = match &v["lineage"] {
        serde_json::Value::Null => Vec::new(),
        serde_json::Value::Array(sets) => {
            sets.iter().map(arg_tree).collect::<Result<Vec<_>, _>>()?
        }
        _ => return Err(HttpError::new(400, "lineage must be an array")),
    };
    let ttl = Duration::from_millis(v["ttl_ms"].as_u64().unwrap_or(10_000))
        .clamp(MIN_POLL_TTL, MAX_POLL_TTL);
    // Short polls get a proportional margin; long ones cap out.
    let margin = (ttl / 5).min(MAX_POLL_MARGIN);

    let tenure = v["tenure"].as_str().map(str::to_string);
    let poll_tenure_epoch = optional_u64_field(&v, "tenure_epoch")?;
    let poll_epoch = optional_u64_field(&v, "epoch")?;
    let owner_req_epoch = poll_tenure_epoch.or(poll_epoch);
    let runnerd_id = v["runnerd_id"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    let container_name = v["container_name"]
        .as_str()
        .filter(|s| !s.is_empty())
        .map(str::to_string);

    let (reply_tx, reply_rx) = mpsc::channel();
    let poll_id = {
        let mut st = lock();
        if tenure.is_none() && container_name.is_none() {
            if let Some(rid) = &runnerd_id {
                st.runnerd_last_seen.insert(rid.clone(), Instant::now());
            }
        }
        // Keep the unbound scope for discovery, but publish it only after
        // admission succeeds, under this same lock. Rejected owner polls must
        // neither replace nor renew a selectable executable identity.
        let scope = required.clone();
        let publish = |st: &mut State| {
            let now = Instant::now();
            let busy: Vec<_> = st
                .jobs
                .values()
                .filter(|job| matches!(job.phase, Phase::Inflight))
                .map(|job| (job.image_ref.clone(), job.arg_entries.clone()))
                .collect();
            st.native_identities.retain(|identity| {
                !(identity.required == scope && worker_image.as_ref() == Some(&identity.image))
                    && (identity.until > now
                        || busy.iter().any(|(image, entries)| {
                            *image == identity.image
                                && native_scope_matches(&identity.required, entries)
                        }))
            });
            if let Some(image) = &worker_image {
                let sequence = st.next_id;
                st.next_id += 1;
                st.native_identities.push(NativeIdentity {
                    required: scope.clone(),
                    image: image.clone(),
                    until: now + ttl.max(Duration::from_secs(30)),
                    sequence,
                });
            }
        };
        if let Some(image) = &worker_image {
            required.insert(NATIVE_IDENTITY_ARG.to_string(), pool_oid(image));
            // Native ancestors execute the same binary; do not grant this to
            // generic polls, but preserve native lineage's eviction cascade.
            for ancestor in &mut lineage {
                ancestor.insert(NATIVE_IDENTITY_ARG.to_string(), pool_oid(image));
            }
        }
        if let Some(tenure) = &tenure {
            // An owner polls for ITS queue and nothing else: never the pending
            // table, which holds only jobs nobody owns.
            let id = st.next_id;
            st.next_id += 1;
            let poll = ParkedPoll {
                id,
                required,
                lineage,
                matchable_until: Instant::now() + ttl - margin,
                reply: reply_tx,
                tenure: Some(tenure.clone()),
                runnerd_id,
                container_name,
            };
            let parked = owner_poll_at_epoch(&mut st, tenure, owner_req_epoch, poll)?;
            publish(&mut st);
            if !parked {
                // Answered from the queue at once.
                return match reply_rx.recv() {
                    Ok(PollReply::Job(payload)) => reply_job(&payload),
                    Ok(PollReply::Exit) => Ok(br#"{"exit":true}"#.to_vec()),
                    Ok(PollReply::Gone) => Err(HttpError::new(410, "unknown or lapsed tenure")),
                    Err(_) => Err(HttpError::new(500, "poll reply lost")),
                };
            }
            id
        } else {
            publish(&mut st);
            // A pending job may already be waiting for exactly this runner.
            if let Some(id) = best_pending(&st, &required) {
                claim(&mut st, id, &reply_tx, runnerd_id, container_name);
                match reply_rx.recv() {
                    Ok(PollReply::Job(payload)) => return reply_job(&payload),
                    _ => return Err(HttpError::new(500, "poll reply lost")),
                }
            }
            let id = st.next_id;
            st.next_id += 1;
            st.parked.push(ParkedPoll {
                id,
                required,
                lineage,
                matchable_until: Instant::now() + ttl - margin,
                reply: reply_tx,
                tenure: None,
                runnerd_id,
                container_name,
            });
            id
        }
    };

    match reply_rx.recv_timeout(ttl) {
        Ok(PollReply::Job(payload)) => reply_job(&payload),
        Ok(PollReply::Exit) => Ok(br#"{"exit":true}"#.to_vec()),
        Ok(PollReply::Gone) => Err(HttpError::new(410, "unknown or lapsed tenure")),
        Err(_) => {
            // TTL expired — but a matcher may have claimed us in the race window:
            // if we're no longer parked, a reply is (about to be) in the channel.
            let mut st = lock();
            if let Some(i) = st.parked.iter().position(|p| p.id == poll_id) {
                let poll = st.parked.remove(i);
                // An idle owner KEEPS its key: it polls again, and a job that
                // arrived in between waited in its queue. Only eviction,
                // a release or a lapse ends an ownership.
                if let Some(owner) = poll.tenure.as_ref().and_then(|t| st.owners.get_mut(t)) {
                    owner.parked = None;
                }
                Ok(br#"{"idle":true}"#.to_vec())
            } else {
                drop(st);
                match reply_rx.recv() {
                    Ok(PollReply::Job(payload)) => reply_job(&payload),
                    Ok(PollReply::Exit) => Ok(br#"{"exit":true}"#.to_vec()),
                    Ok(PollReply::Gone) => Err(HttpError::new(410, "unknown or lapsed tenure")),
                    Err(_) => Err(HttpError::new(500, "poll reply lost")),
                }
            }
        }
    }
}

/// An owner's poll: answer it from the owner's queue now, or park it. Returns
/// whether it was parked (`false` means the reply is already in its channel).
///
/// Polling renews the lease, and a poll for a tenure that is not live is an
/// error rather than a wait: its owner lapsed or was evicted, the key may
/// already belong to someone else, and the runner must stop.
#[cfg(test)]
fn owner_poll(st: &mut State, tenure: &str, poll: ParkedPoll) -> Result<bool, HttpError> {
    owner_poll_at_epoch(st, tenure, None, poll)
}

fn owner_poll_at_epoch(
    st: &mut State,
    tenure: &str,
    req_epoch: Option<u64>,
    poll: ParkedPoll,
) -> Result<bool, HttpError> {
    if let Some(owner) = st.owners.get(tenure) {
        if let Some(identity) = owner.key.split('/').nth(2) {
            if poll.required.get(NATIVE_IDENTITY_ARG).map(String::as_str) != Some(identity) {
                return Err(HttpError::new(
                    409,
                    "native tenure belongs to a different executable digest",
                ));
            }
        }
    }
    let Some(owner) = st.owners.get_mut(tenure) else {
        return Err(HttpError::new(410, "unknown or lapsed tenure"));
    };
    if owner.quarantined.is_some() || req_epoch.is_some_and(|e| e != owner.epoch) {
        return Err(HttpError::new(
            410,
            "tenure is quarantined or epoch is stale",
        ));
    }
    if owner.current.is_some() {
        // A runner polls only after it has posted its result, and a result
        // that keeps the tenure clears `current`.
        return Err(HttpError::new(409, "tenure has a job in flight"));
    }
    let already_parked = owner
        .parked
        .is_some_and(|pid| st.parked.iter().any(|p| p.id == pid));
    if already_parked {
        return Err(HttpError::new(409, "tenure already has a parked poll"));
    }
    owner.lease_until = Instant::now() + lease_ttl();
    if let Some(id) = owner.queue.pop_front() {
        owner.current = Some(id);
        let runnerd_id = poll.runnerd_id.or_else(|| owner.runnerd_id.clone());
        let container_name = poll.container_name.or_else(|| owner.container_name.clone());
        st.jobs.get_mut(&id).expect("job present under lock").tenure = Some(tenure.to_string());
        claim(st, id, &poll.reply, runnerd_id, container_name);
        return Ok(false);
    }
    // `offer_job` can only evict an owner that is parked when a job is
    // enqueued. An owner that was busy then parks here with that job still
    // pending, so it is evicted now rather than holding its slot against it.
    let waiting = st
        .jobs
        .iter()
        .filter(|(_, job)| matches!(job.phase, Phase::Pending { .. }) && !job.kicked)
        .filter(|(_, job)| poll.lineage.iter().any(|l| matches(l, &job.arg_entries)))
        .min_by_key(|(_, job)| job.enqueued)
        .map(|(&id, _)| id);
    if let Some(id) = waiting {
        st.jobs.get_mut(&id).expect("job present under lock").kicked = true;
        eprintln!(
            "caos-server: evicting owner {tenure} as it parks, for waiting job {}",
            st.jobs[&id].arg_tree
        );
        release_owner(st, tenure);
        let _ = poll.reply.send(PollReply::Exit);
        return Ok(false);
    }
    let owner = st.owners.get_mut(tenure).expect("owner present under lock");
    owner.parked = Some(poll.id);
    st.parked.push(poll);
    Ok(true)
}

/// The oldest pending job this poll's required set matches (respecting a
/// requeue's defer-generic window), if any.
fn best_pending(st: &State, required: &ArgTree) -> Option<u64> {
    let now = Instant::now();
    st.jobs
        .iter()
        .filter(|(_, job)| match job.phase {
            Phase::Pending {
                defer_generic_until,
                ..
            } => !(required.is_empty() && defer_generic_until.is_some_and(|until| until > now)),
            Phase::Inflight | Phase::Queued | Phase::Quarantined => false,
        })
        .filter(|(_, job)| matches(required, &job.arg_entries))
        .min_by_key(|(_, job)| job.enqueued)
        .map(|(&id, _)| id)
}

/// Wrap a job payload as the poll response `{"job": {...}}`.
fn reply_job(payload: &str) -> Result<Vec<u8>, HttpError> {
    Ok(format!(r#"{{"job":{payload}}}"#).into_bytes())
}

/// Parse a JSON object of string → string into an [`ArgTree`].
fn arg_tree(v: &serde_json::Value) -> Result<ArgTree, HttpError> {
    match v {
        serde_json::Value::Null => Ok(ArgTree::new()),
        serde_json::Value::Object(map) => map
            .iter()
            .map(|(k, v)| {
                v.as_str()
                    .map(|s| (k.clone(), s.to_string()))
                    .ok_or_else(|| HttpError::new(400, format!("arg {k:?} is not a string")))
            })
            .collect(),
        _ => Err(HttpError::new(400, "required args must be an object")),
    }
}

/// `POST /runner/result` — a runner reporting on a job it was handed: a result,
/// a failure, or a requeue (it can't run the job; put it back for someone who
/// can). First post per nonce wins; a consumed or unknown nonce gets 410.
pub(crate) fn result(authorization: Option<&str>, body: &str) -> Result<Vec<u8>, HttpError> {
    check_auth(authorization)?;
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| HttpError::new(400, format!("invalid result json: {e}")))?;
    // `req` is the wire field name; its value is the ArgTree hash.
    let arg_tree = v["req"].as_str().unwrap_or_default();
    let nonce = v["nonce"].as_str().unwrap_or_default();
    if arg_tree.is_empty() || nonce.is_empty() {
        return Err(HttpError::new(400, "result missing req/nonce"));
    }

    let req_epoch = optional_u64_field(&v, "epoch")?;

    let mut st = lock();
    let Some(&id) = st.by_nonce.get(nonce) else {
        return Err(HttpError::new(410, "unknown or consumed nonce"));
    };
    if st.jobs[&id].arg_tree != arg_tree {
        return Err(HttpError::new(410, "nonce does not belong to this req"));
    }
    if let Some(epoch) = req_epoch {
        if epoch != st.jobs[&id].epoch {
            return Err(HttpError::new(410, "stale job epoch"));
        }
    }
    if !matches!(st.jobs[&id].phase, Phase::Inflight) {
        return Err(HttpError::new(410, "job is quarantined or not in flight"));
    }

    if valid_native_image(&st.jobs[&id].image_ref)
        && v["worker_image"].as_str() != Some(st.jobs[&id].image_ref.as_str())
    {
        // End the flight rather than letting a bad producer hang its waiters.
        let job = remove_job(&mut st, id);
        if let Some(tenure) = &job.tenure {
            release_owner(&mut st, tenure);
        }
        let _ = job.events.send(DispatchEvent::Outcome(Outcome::Failed(
            "native result worker_image does not match bound executable digest".to_string(),
        )));
        return Err(HttpError::new(
            409,
            "native result worker_image does not match bound executable digest",
        ));
    }

    if v["requeue"].as_bool() == Some(true) {
        let defer = Duration::from_millis(
            v["defer_generic_ms"]
                .as_u64()
                .unwrap_or(DEFAULT_DEFER_GENERIC.as_millis() as u64),
        );
        // A runner that cannot run a keyed job does not own its key either.
        if let Some(tenure) = st.jobs.get_mut(&id).and_then(|job| job.tenure.take()) {
            release_owner(&mut st, &tenure);
        }
        requeue(&mut st, id, Some(defer));
        return Ok(b"{}".to_vec());
    }

    let image = st.jobs[&id].image_ref.clone();
    let entries = st.jobs[&id].arg_entries.clone();
    if valid_native_image(&image) {
        for identity in &mut st.native_identities {
            if identity.image == image && native_scope_matches(&identity.required, &entries) {
                identity.until = identity.until.max(Instant::now() + Duration::from_secs(30));
            }
        }
    }
    let job = remove_job(&mut st, id);
    RUN_SECONDS.observe(job.probe, job.since.elapsed());
    // Whether its runner stays the owner is the runner's word, not a guess: a
    // resident worker's `caos next` posts with `keep` and then polls for its
    // queue, and anything else is a runner that is done with the key, so the
    // key is released and whatever queued behind this job is offered afresh.
    if let Some(tenure) = &job.tenure {
        settle_owner(&mut st, tenure, v["keep"].as_bool() == Some(true));
    }
    drop(st);
    // Sent before the outcome, and on the failing path too: perf data from a
    // run that died is the case you most want it for. The outcome ends the
    // dispatch loop, so a note after it would never be read.
    if let Some(oid) = v["out_trace"].as_str().filter(|oid| is_object_hash(oid)) {
        let _ = job
            .events
            .send(DispatchEvent::Note(Note::OutTrace(oid.to_string())));
    }
    let outcome = if v["ok"].as_bool() == Some(true) {
        match v["result"].as_str() {
            Some(result) if !result.trim().is_empty() => Outcome::Done(result.trim().to_string()),
            _ => Outcome::Failed("runner posted ok without a result".to_string()),
        }
    } else {
        let error = v["error"].as_str().unwrap_or("unspecified failure");
        let log = v["log"].as_str().unwrap_or_default();
        let message = if log.is_empty() {
            format!("worker failed: {error}")
        } else {
            format!("worker failed: {error}\n{log}")
        };
        Outcome::Failed(message)
    };
    let _ = job.events.send(DispatchEvent::Outcome(outcome));
    Ok(b"{}".to_vec())
}

#[cfg(test)]
mod tests {
    use super::*;

    static GLOBAL_STATE_TEST_LOCK: Mutex<()> = Mutex::new(());

    fn lock_global_state_test() -> std::sync::MutexGuard<'static, ()> {
        GLOBAL_STATE_TEST_LOCK
            .lock()
            .unwrap_or_else(|p| p.into_inner())
    }

    #[test]
    fn child_sleeper_entrypoint() {
        if std::env::var_os("CAOS_TEST_CHILD_SLEEPER").is_some() {
            std::thread::sleep(Duration::from_secs(5));
        }
    }

    fn spawn_sleeper() -> std::process::Child {
        std::process::Command::new(std::env::current_exe().expect("test binary path"))
            .env("CAOS_TEST_CHILD_SLEEPER", "1")
            .args([
                "--exact",
                "runner::tests::child_sleeper_entrypoint",
                "--test-threads=1",
            ])
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .spawn()
            .expect("spawn self sleeper child")
    }

    fn args(pairs: &[(&str, &str)]) -> ArgTree {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn native_identity_owner_admission_precedes_publication_and_renewal() {
        let _serial = lock_global_state_test();
        let required = args(&[("base", &"9".repeat(40))]);
        let good = format!("native@sha256:{}", "1".repeat(64));
        let wrong = format!("native@sha256:{}", "2".repeat(64));
        let tenure = "native-admission-test";
        let call = |image: &str| {
            poll(
                None,
                &serde_json::json!({
                    "required": required, "worker_image": image,
                    "tenure": tenure, "ttl_ms": 10
                })
                .to_string(),
            )
        };
        // No owner: a rejected advertisement cannot create discovery state.
        assert_eq!(call(&good).unwrap_err().status(), 410);
        assert!(native_identity(&required).is_err());
        {
            let mut st = lock();
            st.owners.insert(
                tenure.into(),
                Owner {
                    key: format!("base/affinity/{}", pool_oid(&good)),
                    lease_until: Instant::now() + Duration::from_secs(60),
                    epoch: 1,
                    quarantined: None,
                    runnerd_id: None,
                    container_name: None,
                    queue: VecDeque::new(),
                    current: None,
                    parked: None,
                },
            );
        }
        // Live tenure with the wrong digest must not publish either.
        assert_eq!(call(&wrong).unwrap_err().status(), 409);
        assert!(native_identity(&required).is_err());
        call(&good).unwrap();
        assert_eq!(native_identity(&required).unwrap(), good);
        let snapshot = || {
            let st = lock();
            let identity = st
                .native_identities
                .iter()
                .find(|i| i.required == required)
                .unwrap();
            (identity.sequence, identity.until)
        };
        let before = snapshot();
        assert_eq!(call(&wrong).unwrap_err().status(), 409);
        assert_eq!(snapshot(), before);
        // Even a matching digest cannot renew while its owner is busy.
        lock().owners.get_mut(tenure).unwrap().current = Some(u64::MAX);
        assert_eq!(call(&good).unwrap_err().status(), 409);
        assert_eq!(snapshot(), before);
        lock().owners.get_mut(tenure).unwrap().current = None;
        call(&good).unwrap();
        let renewed = snapshot();
        assert!(renewed.0 > before.0 && renewed.1 > before.1);
        {
            let mut st = lock();
            release_owner(&mut st, tenure);
        }
        assert_eq!(call(&good).unwrap_err().status(), 410);
        assert_eq!(snapshot(), renewed);
        assert_eq!(native_identity(&required).unwrap(), good);
        lock().native_identities.retain(|i| i.required != required);
    }

    #[test]
    fn native_expired_capability_is_not_revived_by_an_unrelated_busy_worker() {
        let mut st = State::default();
        let image = format!("native@sha256:{}", "a".repeat(64));
        let required = args(&[("base", "native"), ("required-zone", "one")]);
        st.native_identities.push(NativeIdentity {
            required: required.clone(),
            image: image.clone(),
            until: Instant::now() - Duration::from_secs(1),
            sequence: 0,
        });
        let entries = args(&[
            ("base", "native"),
            ("required-zone", "two"),
            (NATIVE_IDENTITY_ARG, &pool_oid(&image)),
        ]);
        let (id, _events) = submit(&mut st, entries, "unrelated");
        st.jobs.get_mut(&id).unwrap().image_ref = image;
        st.jobs.get_mut(&id).unwrap().phase = Phase::Inflight;
        assert!(discover_native(&st, &required).is_err());
        st.jobs
            .get_mut(&id)
            .unwrap()
            .arg_entries
            .insert("required-zone".into(), "one".into());
        assert!(
            discover_native(&st, &required).is_ok(),
            "matching busy scope keeps identity live"
        );
        st.jobs.remove(&id);
        assert!(discover_native(&st, &required).is_err());
    }

    #[test]
    fn native_digest_capability_fences_generic_other_binary_and_affinity() {
        let image = format!("native@sha256:{}", "b".repeat(64));
        let other = format!("native@sha256:{}", "c".repeat(64));
        let job = args(&[
            ("base", "native"),
            ("affinity", "instance"),
            (NATIVE_IDENTITY_ARG, &pool_oid(&image)),
        ]);
        assert!(!matches(&ArgTree::new(), &job));
        assert!(!matches(
            &args(&[(NATIVE_IDENTITY_ARG, &pool_oid(&other))]),
            &job
        ));
        let mut runner = args(&[("base", "native"), (NATIVE_IDENTITY_ARG, &pool_oid(&image))]);
        assert!(matches(&runner, &job));
        let first = job_key(&job);
        runner.insert("affinity".into(), "instance".into());
        runner.insert(NATIVE_IDENTITY_ARG.into(), pool_oid(&other));
        assert_ne!(first, job_key(&runner));
    }

    /// `/metrics` is what the Datadog agent's openmetrics check parses: a gauge
    /// per phase and the parked-poll gauge, each declared with its TYPE.
    #[test]
    fn metrics_expose_every_phase_and_the_parked_polls() {
        let _serial = lock_global_state_test();
        let text = metrics();
        for phase in ["pending", "queued", "inflight", "quarantined"] {
            assert!(
                text.contains(&format!("caos_runner_jobs{{phase=\"{phase}\"}} ")),
                "{text}"
            );
        }
        assert!(text.contains("# TYPE caos_runner_jobs gauge"), "{text}");
        assert!(
            text.contains("# TYPE caos_runner_parked_polls gauge"),
            "{text}"
        );
    }

    /// A job that names a pool is invisible to the generic runner, which is the
    /// whole mechanism: without it, capping the general pool deadlocks the
    /// moment every slot holds a test waiting on a child.
    #[test]
    fn a_pool_arg_excludes_the_generic_runner_and_admits_only_that_pool() {
        let oid = |s: &str| s.repeat(40 / s.len());
        let generic = ArgTree::new();
        let test_pool = ArgTree::from([("required-pool".to_string(), oid("a"))]);

        let ordinary = ArgTree::from([("base".to_string(), oid("b"))]);
        let pooled = ArgTree::from([
            ("base".to_string(), oid("b")),
            ("required-pool".to_string(), oid("a")),
        ]);

        // The generic runner takes ordinary work and nothing that named a pool.
        assert!(matches(&generic, &ordinary));
        assert!(!matches(&generic, &pooled));
        // The test pool takes its own work and nothing else — so it never
        // steals capacity from the general pool either.
        assert!(matches(&test_pool, &pooled));
        assert!(!matches(&test_pool, &ordinary));
        // A pool arg whose VALUE differs is a different pool, not a wildcard.
        let other = ArgTree::from([
            ("base".to_string(), oid("b")),
            ("required-pool".to_string(), oid("c")),
        ]);
        assert!(!matches(&test_pool, &other));
    }

    // ---- keyed dispatch (design/daemons.md) ----

    fn keyed(instance: &str) -> ArgTree {
        args(&[("base", "image"), ("affinity", instance)])
    }

    /// Dispatch-side: a pending keyed job, offered. Returns its id and the
    /// receiver its outcome would arrive on.
    fn submit(st: &mut State, entries: ArgTree, tag: &str) -> (u64, mpsc::Receiver<DispatchEvent>) {
        let (events, rx) = mpsc::channel();
        let id = st.next_id;
        st.next_id += 1;
        st.jobs.insert(
            id,
            Job {
                arg_tree: tag.to_string(),
                image_ref: "image".to_string(),
                key: job_key(&entries),
                arg_entries: entries,
                secrets: Vec::new(),
                nonce: format!("nonce-{id}"),
                epoch: 1,
                phase: Phase::Pending {
                    deadline: Instant::now() + Duration::from_secs(60),
                    defer_generic_until: None,
                },
                enqueued: Instant::now(),
                since: Instant::now(),
                probe: false,
                events,
                tenure: None,
                kicked: false,
                lease_until: None,
                lease_active: false,
                runnerd_id: None,
                container_name: None,
            },
        );
        offer_job(st, id);
        (id, rx)
    }

    /// A parked generic poll, the way runnerd's is.
    fn park_generic(st: &mut State) -> mpsc::Receiver<PollReply> {
        let (reply, rx) = mpsc::channel();
        let id = st.next_id;
        st.next_id += 1;
        st.parked.push(ParkedPoll {
            id,
            required: ArgTree::new(),
            lineage: Vec::new(),
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply,
            tenure: None,
            runnerd_id: None,
            container_name: None,
        });
        rx
    }

    /// An owner's poll, the way `caos next` makes it. `true` if it parked.
    fn owner_polls(st: &mut State, tenure: &str) -> (bool, mpsc::Receiver<PollReply>) {
        let (reply, rx) = mpsc::channel();
        let id = st.next_id;
        st.next_id += 1;
        let poll = ParkedPoll {
            id,
            required: keyed("a"),
            lineage: vec![ArgTree::new()],
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply,
            tenure: Some(tenure.to_string()),
            runnerd_id: None,
            container_name: None,
        };
        let Ok(parked) = owner_poll(st, tenure, poll) else {
            panic!("the tenure is not live");
        };
        (parked, rx)
    }

    fn answered_job(rx: &mpsc::Receiver<PollReply>) -> serde_json::Value {
        match rx.try_recv() {
            Ok(PollReply::Job(payload)) => serde_json::from_str(&payload).expect("payload json"),
            _ => panic!("the poll was not answered with a job"),
        }
    }

    fn tenure_of(st: &State, key: &str) -> String {
        st.by_key.get(key).cloned().expect("the key has an owner")
    }

    /// Two first messages for one instance, and two generic runners waiting:
    /// exactly one runner claims, and the second message queues instead of
    /// starting a second container.
    #[test]
    fn concurrent_first_messages_claim_once() {
        let mut st = State::default();
        let first = park_generic(&mut st);
        let second = park_generic(&mut st);
        let (j1, _r1) = submit(&mut st, keyed("a"), "one");
        let (j2, _r2) = submit(&mut st, keyed("a"), "two");
        let answered: Vec<_> = [&first, &second]
            .iter()
            .filter_map(|rx| rx.try_recv().ok())
            .collect();
        assert_eq!(answered.len(), 1, "exactly one runner was handed a job");
        assert!(matches!(st.jobs[&j1].phase, Phase::Inflight));
        assert!(matches!(st.jobs[&j2].phase, Phase::Queued));
        assert_eq!(st.owners.len(), 1);
    }

    /// While the owner is busy, a message for its key waits in the owner's queue
    /// and a generic runner that is parked and idle does NOT get it.
    #[test]
    fn a_busy_owner_queues_rather_than_spills() {
        let mut st = State::default();
        let owner = park_generic(&mut st);
        let (j1, _r1) = submit(&mut st, keyed("a"), "one");
        answered_job(&owner);
        let spare = park_generic(&mut st);
        let (j2, _r2) = submit(&mut st, keyed("a"), "two");
        assert!(matches!(st.jobs[&j2].phase, Phase::Queued));
        assert!(
            spare.try_recv().is_err(),
            "the spare runner was offered a keyed job"
        );
        assert_eq!(
            st.owners[&tenure_of(&st, &job_key(&keyed("a")).unwrap())].queue,
            [j2]
        );
        assert!(matches!(st.jobs[&j1].phase, Phase::Inflight));
    }

    /// The owner is handed its queue one job at a time, in arrival order, and
    /// is never answered idle while work waits.
    #[test]
    fn the_queue_is_served_in_arrival_order() {
        let mut st = State::default();
        let first = park_generic(&mut st);
        let (j1, _r1) = submit(&mut st, keyed("a"), "one");
        let tenure = answered_job(&first)["tenure"].as_str().unwrap().to_string();
        let (_j2, _r2) = submit(&mut st, keyed("a"), "two");
        let (_j3, _r3) = submit(&mut st, keyed("a"), "three");

        // `caos next`: post the result and keep the tenure, then poll.
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = owner_polls(&mut st, &tenure);
        assert!(!parked, "work was waiting, so the poll is answered at once");
        let two = answered_job(&rx);
        assert_eq!(two["req"], "two");
        assert_eq!(
            two["tenure"],
            tenure.as_str(),
            "the same ownership, a new job"
        );

        let (j2, _) = st
            .jobs
            .iter()
            .find(|(_, j)| j.arg_tree == "two")
            .map(|(i, j)| (*i, j.nonce.clone()))
            .unwrap();
        st.jobs.remove(&j2);
        settle_owner(&mut st, &tenure, true);
        let (_, rx) = owner_polls(&mut st, &tenure);
        assert_eq!(answered_job(&rx)["req"], "three");
    }

    /// A parked owner is handed a message the moment it arrives.
    #[test]
    fn a_parked_owner_gets_a_new_message_at_once() {
        let mut st = State::default();
        let first = park_generic(&mut st);
        let (j1, _r1) = submit(&mut st, keyed("a"), "one");
        let tenure = answered_job(&first)["tenure"].as_str().unwrap().to_string();
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = owner_polls(&mut st, &tenure);
        assert!(parked);
        let (_j2, _r2) = submit(&mut st, keyed("a"), "two");
        assert_eq!(answered_job(&rx)["req"], "two");
    }

    /// A result that does not keep the tenure ends the ownership, and what
    /// queued behind it is offered to the pool again, unowned.
    #[test]
    fn a_result_without_keep_releases_the_key() {
        let mut st = State::default();
        let first = park_generic(&mut st);
        let (j1, _r1) = submit(&mut st, keyed("a"), "one");
        let tenure = answered_job(&first)["tenure"].as_str().unwrap().to_string();
        let (j2, _r2) = submit(&mut st, keyed("a"), "two");
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, false);
        assert!(st.owners.is_empty() && st.by_key.is_empty());
        assert!(
            matches!(st.jobs[&j2].phase, Phase::Pending { .. }),
            "unowned again"
        );
        // The next generic runner to arrive takes it and owns the key afresh.
        let later = park_generic(&mut st);
        offer_job(&mut st, j2);
        assert_eq!(answered_job(&later)["req"], "two");
        assert_eq!(st.owners.len(), 1);
    }

    /// A lapsed lease fails the job in flight (uncacheably, as an outcome the
    /// caller sees) and re-dispatches the queue.
    #[test]
    fn a_lapse_fails_the_job_in_flight_and_frees_the_queue() {
        let mut st = State::default();
        let first = park_generic(&mut st);
        let (_j1, r1) = submit(&mut st, keyed("a"), "one");
        let tenure = answered_job(&first)["tenure"].as_str().unwrap().to_string();
        let (j2, _r2) = submit(&mut st, keyed("a"), "two");
        lapse_owner(&mut st, &tenure);
        let outcome = std::iter::from_fn(|| r1.try_recv().ok())
            .find_map(|event| match event {
                DispatchEvent::Outcome(Outcome::Failed(message)) => Some(message),
                _ => None,
            })
            .expect("the in-flight job failed");
        assert!(outcome.contains("lease"), "{outcome}");
        assert!(st.owners.is_empty() && st.by_key.is_empty());
        assert!(matches!(st.jobs[&j2].phase, Phase::Pending { .. }));
        // The owner's own late poll is refused rather than parked.
        let (reply, _rx) = mpsc::channel();
        let poll = ParkedPoll {
            id: 99,
            required: keyed("a"),
            lineage: Vec::new(),
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply,
            tenure: Some(tenure.clone()),
            runnerd_id: None,
            container_name: None,
        };
        assert!(owner_poll(&mut st, &tenure, poll).is_err());
    }

    /// Eviction ends a parked owner's ownership, and it is only ever chosen
    /// while its queue is empty. A job nothing can serve kicks it, as it would
    /// any warm runner.
    #[test]
    fn eviction_releases_a_parked_owner() {
        let mut st = State::default();
        let first = park_generic(&mut st);
        let (j1, _r1) = submit(&mut st, keyed("a"), "one");
        let tenure = answered_job(&first)["tenure"].as_str().unwrap().to_string();
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = owner_polls(&mut st, &tenure);
        assert!(parked);
        // A job for another image: no poll matches, the owner's lineage does.
        let (_other, _r) = submit(&mut st, args(&[("base", "other")]), "other");
        assert!(matches!(rx.try_recv(), Ok(PollReply::Exit)));
        assert!(st.owners.is_empty() && st.by_key.is_empty());
    }

    /// A nix-runner owner, the way `caos next` polls: `required-nix` is its
    /// lineage, so only a job that asks for that host can evict it.
    fn nix_job(instance: &str) -> ArgTree {
        args(&[
            ("base", "image"),
            ("affinity", instance),
            ("required-nix", "true"),
        ])
    }

    fn nix_owner_polls(
        st: &mut State,
        tenure: &str,
        instance: &str,
    ) -> (bool, mpsc::Receiver<PollReply>) {
        let (reply, rx) = mpsc::channel();
        let id = st.next_id;
        st.next_id += 1;
        let poll = ParkedPoll {
            id,
            required: nix_job(instance),
            lineage: vec![args(&[("required-nix", "true")])],
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply,
            tenure: Some(tenure.to_string()),
            runnerd_id: None,
            container_name: None,
        };
        let Ok(parked) = owner_poll(st, tenure, poll) else {
            panic!("the tenure is not live");
        };
        (parked, rx)
    }

    /// An owner that is busy when a job for another instance is enqueued has
    /// nobody parked to evict. When it finishes and parks, it leaves for that
    /// job instead of holding its slot against it (a nix runner's slots all
    /// held by idle test stacks while a job waited 2000 s).
    #[test]
    fn an_owner_that_parks_is_evicted_for_a_waiting_job() {
        let mut st = State::default();
        let (reply, runner) = mpsc::channel();
        let id = st.next_id;
        st.next_id += 1;
        st.parked.push(ParkedPoll {
            id,
            required: args(&[("required-nix", "true")]),
            lineage: Vec::new(),
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply,
            tenure: None,
            runnerd_id: None,
            container_name: None,
        });
        let (j1, _r1) = submit(&mut st, nix_job("tree-a"), "a");
        let tenure = answered_job(&runner)["tenure"]
            .as_str()
            .unwrap()
            .to_string();
        // Tree A's stack is busy; the job for tree B has no one to evict.
        let (jb, _rb) = submit(&mut st, nix_job("tree-b"), "b");
        assert!(matches!(st.jobs[&jb].phase, Phase::Pending { .. }));
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = nix_owner_polls(&mut st, &tenure, "tree-a");
        assert!(!parked);
        assert!(matches!(rx.try_recv(), Ok(PollReply::Exit)));
        assert!(st.owners.is_empty() && st.by_key.is_empty());
    }

    /// One waiting job is one eviction: the owner that leaves does so slowly,
    /// and a second owner parking meanwhile stays.
    #[test]
    fn one_waiting_job_evicts_one_owner() {
        let mut st = State::default();
        let mut tenures = Vec::new();
        for instance in ["a", "b"] {
            let (reply, runner) = mpsc::channel();
            let id = st.next_id;
            st.next_id += 1;
            st.parked.push(ParkedPoll {
                id,
                required: args(&[("required-nix", "true")]),
                lineage: Vec::new(),
                matchable_until: Instant::now() + Duration::from_secs(60),
                reply,
                tenure: None,
                runnerd_id: None,
                container_name: None,
            });
            let (j, _r) = submit(&mut st, nix_job(instance), instance);
            tenures.push((
                instance,
                answered_job(&runner)["tenure"]
                    .as_str()
                    .unwrap()
                    .to_string(),
                j,
            ));
        }
        let (_jc, _rc) = submit(&mut st, nix_job("tree-c"), "c");
        let mut exits = 0;
        for (instance, tenure, j) in tenures {
            st.jobs.remove(&j);
            settle_owner(&mut st, &tenure, true);
            let (_parked, rx) = nix_owner_polls(&mut st, &tenure, instance);
            exits += usize::from(matches!(rx.try_recv(), Ok(PollReply::Exit)));
        }
        assert_eq!(exits, 1);
        assert_eq!(st.owners.len(), 1);
    }

    /// Two instances are two keys with two owners, never one's queue for the
    /// other's.
    #[test]
    fn keys_are_independent() {
        let mut st = State::default();
        let first = park_generic(&mut st);
        let second = park_generic(&mut st);
        let (_j1, _r1) = submit(&mut st, keyed("a"), "a1");
        let (_j2, _r2) = submit(&mut st, keyed("b"), "b1");
        let a = answered_job(&second);
        let b = answered_job(&first);
        assert_ne!(a["tenure"], b["tenure"]);
        assert_eq!(st.owners.len(), 2);
    }

    // ---- kill-confirmed worker leases & epoch fencing ----

    fn park_tracked_generic(st: &mut State, runnerd_id: &str) -> mpsc::Receiver<PollReply> {
        let (reply, rx) = mpsc::channel();
        let id = st.next_id;
        st.next_id += 1;
        st.parked.push(ParkedPoll {
            id,
            required: ArgTree::new(),
            lineage: Vec::new(),
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply,
            tenure: None,
            runnerd_id: Some(runnerd_id.to_string()),
            container_name: None,
        });
        rx
    }

    #[test]
    fn unkeyed_build_heartbeats_quarantine_and_reap_before_requeue() {
        let _serial = lock_global_state_test();
        // Exercise the real HTTP handlers (`lease`, `reap_poll`, `reaped`, `result`)
        // against the global state under unique ids so parallel tests do not collide.
        let req_hash = "unkeyed-quarantine-build-req";
        let host = "runnerd-unkeyed-test-1";
        let j1_id = {
            let mut st = lock();
            let worker1 = park_tracked_generic(&mut st, host);
            let (id, _events) = submit(
                &mut st,
                args(&[("base", "unkeyed-quarantine-img")]),
                req_hash,
            );
            let job1 = answered_job(&worker1);
            assert_eq!(job1["epoch"].as_u64(), Some(1));
            let nonce1 = job1["nonce"].as_str().unwrap().to_string();
            st.by_nonce.insert(nonce1, id);
            id
        };
        let nonce1 = lock().jobs[&j1_id].nonce.clone();
        let container1 = format!("caos-worker-{nonce1}");

        // 1. One-off heartbeat (`POST /runner/lease { nonce, epoch }`) marks lease_active
        //    and renews `lease_until`.
        lease(
            None,
            &serde_json::json!({ "nonce": nonce1, "epoch": 1 }).to_string(),
        )
        .expect("one-off build lease renewal succeeds");
        assert!(lock().jobs[&j1_id].lease_active);

        // 2. Expire the lease and park a second slot on the host: sweep moves the
        //    job into `Phase::Quarantined` (NOT `Pending`) so no duplicate build races
        //    the wedged container.
        let worker2 = {
            let mut st = lock();
            let w2 = park_tracked_generic(&mut st, host);
            st.jobs.get_mut(&j1_id).unwrap().lease_until =
                Some(Instant::now() - Duration::from_secs(1));
            sweep_once(&mut st, Instant::now(), Some(Duration::from_secs(30)));
            assert!(matches!(st.jobs[&j1_id].phase, Phase::Quarantined));
            assert_eq!(st.jobs[&j1_id].epoch, 2);
            assert!(
                w2.try_recv().is_err(),
                "quarantined job must not re-dispatch before docker rm -f is confirmed"
            );
            w2
        };

        // 3. Stale worker waking from pause gets 410 on both lease renewal and result.
        assert_eq!(
            lease(
                None,
                &serde_json::json!({ "nonce": nonce1, "epoch": 1 }).to_string(),
            )
            .unwrap_err()
            .status(),
            410
        );
        assert_eq!(
            result(
                None,
                &serde_json::json!({
                    "req": req_hash, "nonce": nonce1, "epoch": 1, "ok": true, "result": "blob 1"
                })
                .to_string(),
            )
            .unwrap_err()
            .status(),
            410
        );

        // 4. `POST /runner/reap-poll` surfaces the kill order and refreshes
        //    `runnerd_last_seen` so `host_dead_ttl` does not fire while runnerd is alive.
        let poll_bytes = reap_poll(None, &serde_json::json!({ "runnerd_id": host }).to_string())
            .expect("reap-poll succeeds");
        let poll_json: serde_json::Value = serde_json::from_slice(&poll_bytes).unwrap();
        let kills = poll_json["kills"].as_array().unwrap();
        let entry = kills
            .iter()
            .find(|k| k["container"].as_str() == Some(container1.as_str()))
            .expect("kill order queued for container1");
        assert_eq!(entry["epoch"].as_u64(), Some(2));
        assert_eq!(entry["nonce"].as_str(), Some(nonce1.as_str()));

        {
            let mut st = lock();
            // Even if `reap.since` is older than `host_dead_ttl`, a live `runnerd`
            // that just polled `reap-poll` keeps the quarantine waiting for real rm -f.
            for r in &mut st.pending_reaps {
                if r.container == container1 {
                    r.since = Instant::now() - Duration::from_secs(120);
                }
            }
            sweep_once(&mut st, Instant::now(), Some(Duration::from_secs(30)));
            assert!(matches!(st.jobs[&j1_id].phase, Phase::Quarantined));
        }

        // 5. `POST /runner/reaped` confirms `docker rm -f` finished: job re-queues
        //    under a fresh nonce and monotone epoch (3) and dispatches to worker2.
        reaped(
            None,
            &serde_json::json!({
                "runnerd_id": host,
                "container": container1,
                "epoch": 2,
                "nonce": nonce1,
            })
            .to_string(),
        )
        .expect("reaped confirmation succeeds");

        let job2 = answered_job(&worker2);
        let nonce2 = job2["nonce"].as_str().unwrap().to_string();
        assert_ne!(nonce2, nonce1);
        assert_eq!(job2["epoch"].as_u64(), Some(3));

        // Clean up job via valid epoch-3 result.
        result(
            None,
            &serde_json::json!({
                "req": req_hash, "nonce": nonce2, "epoch": 3, "ok": true, "result": "blob ok"
            })
            .to_string(),
        )
        .expect("epoch-3 worker result accepted");
    }

    #[test]
    fn resident_owner_quarantines_key_across_warm_polls_until_reaped() {
        let mut st = State::default();
        let host = "runnerd-resident-host";
        let first = park_tracked_generic(&mut st, host);
        let (j1, _r1) = submit(&mut st, keyed("stateful-a"), "job-1");
        let p1 = answered_job(&first);
        let tenure1 = p1["tenure"].as_str().unwrap().to_string();
        let first_nonce = p1["nonce"].as_str().unwrap().to_string();
        let warm_container = format!("caos-worker-{first_nonce}");
        assert_eq!(p1["tenure_epoch"].as_u64(), Some(1));

        // Job 1 finishes with `keep: true`; warm container polls Job 2 echoing
        // `CAOS_RUNNERD_ID` and `CAOS_CONTAINER_NAME`, and Job 3 queues behind it.
        remove_job(&mut st, j1);
        settle_owner(&mut st, &tenure1, true);
        let (_j2, r2) = submit(&mut st, keyed("stateful-a"), "job-2");
        let (j3, _r3) = submit(&mut st, keyed("stateful-a"), "job-3");

        let (reply, warm_rx) = mpsc::channel();
        let poll_id = st.next_id;
        st.next_id += 1;
        let parked = owner_poll(
            &mut st,
            &tenure1,
            ParkedPoll {
                id: poll_id,
                required: keyed("stateful-a"),
                lineage: vec![ArgTree::new()],
                matchable_until: Instant::now() + Duration::from_secs(60),
                reply,
                tenure: Some(tenure1.clone()),
                runnerd_id: Some(host.to_string()),
                container_name: Some(warm_container.clone()),
            },
        )
        .expect("live owner poll");
        assert!(!parked);
        let p2 = answered_job(&warm_rx);
        assert_eq!(p2["req"], "job-2");

        // Spare generic runner arrives before lease lapse.
        let spare = park_tracked_generic(&mut st, host);
        st.owners.get_mut(&tenure1).unwrap().lease_until = Instant::now() - Duration::from_secs(1);
        sweep_once(&mut st, Instant::now(), None);

        // In-flight Job 2 fails immediately, but `by_key` stays held in quarantine
        // so `spare` does NOT start a second container over persistent state!
        let failed = std::iter::from_fn(|| r2.try_recv().ok()).any(|ev| {
            matches!(ev, DispatchEvent::Outcome(Outcome::Failed(msg)) if msg.contains("quarantined"))
        });
        assert!(failed, "in-flight job failed with quarantine notice");
        assert!(st.owners[&tenure1].quarantined.is_some());
        assert_eq!(st.owners[&tenure1].epoch, 2);
        assert!(matches!(st.jobs[&j3].phase, Phase::Queued));
        assert!(
            spare.try_recv().is_err(),
            "spare runner must not claim stateful key while old container is un-reaped"
        );
        assert_eq!(st.pending_reaps.len(), 1);
        assert_eq!(st.pending_reaps[0].container, warm_container);

        // Confirm reap of the original warm container: key frees and Job 3 starts
        // on `spare` under a strictly higher `tenure_epoch` (3 > 1).
        assert!(confirm_reap(
            &mut st,
            host,
            &warm_container,
            2,
            Some(&tenure1),
            None,
        ));
        let p3 = answered_job(&spare);
        assert_eq!(p3["req"], "job-3");
        assert_ne!(p3["tenure"], tenure1.as_str());
        assert_eq!(p3["tenure_epoch"].as_u64(), Some(3));
    }

    #[test]
    fn requeued_keyed_job_aligns_tenure_epoch_with_new_owner() {
        let _serial = lock_global_state_test();
        let req_hash = "requeued-keyed-epoch-req";
        let (nonce1, j_id) = {
            let mut st = lock();
            let r1 = park_tracked_generic(&mut st, "host-requeue-1");
            let (id, _ev) = submit(
                &mut st,
                args(&[("base", "requeue-img"), ("affinity", "requeue-inst")]),
                req_hash,
            );
            let p1 = answered_job(&r1);
            let n1 = p1["nonce"].as_str().unwrap().to_string();
            st.by_nonce.insert(n1.clone(), id);
            (n1, id)
        };

        // First runner voluntarily requeues (`requeue: true`), bumping `job.epoch` to 2
        // and releasing the initial tenure.
        result(
            None,
            &serde_json::json!({
                "req": req_hash, "nonce": nonce1, "requeue": true, "defer_generic_ms": 0
            })
            .to_string(),
        )
        .expect("voluntary requeue succeeds");

        let (nonce2, job_epoch, tenure2, tenure_epoch) = {
            let mut st = lock();
            let r2 = park_tracked_generic(&mut st, "host-requeue-2");
            offer_job(&mut st, j_id);
            let p2 = answered_job(&r2);
            (
                p2["nonce"].as_str().unwrap().to_string(),
                p2["epoch"].as_u64().unwrap(),
                p2["tenure"].as_str().unwrap().to_string(),
                p2["tenure_epoch"].as_u64().unwrap(),
            )
        };
        assert_eq!(job_epoch, 2);
        assert!(tenure_epoch >= 2, "key_epochs stays monotone across owners");

        // Heartbeat using `tenure_epoch` and result using `job.epoch` both succeed.
        lease(
            None,
            &serde_json::json!({ "tenure": tenure2, "epoch": tenure_epoch }).to_string(),
        )
        .expect("owner heartbeat with tenure_epoch succeeds");
        result(
            None,
            &serde_json::json!({
                "req": req_hash, "nonce": nonce2, "epoch": job_epoch, "ok": true, "result": "blob 2"
            })
            .to_string(),
        )
        .expect("result with job_epoch succeeds");
    }

    #[test]
    fn dead_runnerd_host_safety_valve_releases_after_silence() {
        let mut st = State::default();
        let dead_host = "dead-runnerd-host";
        let w1 = park_tracked_generic(&mut st, dead_host);
        let (j1, _ev) = submit(&mut st, args(&[("base", "img")]), "dead-host-job");
        let p1 = answered_job(&w1);
        let nonce1 = p1["nonce"].as_str().unwrap().to_string();
        st.jobs.get_mut(&j1).unwrap().lease_until = Some(Instant::now() - Duration::from_secs(1));
        sweep_once(&mut st, Instant::now(), Some(Duration::from_secs(30)));
        assert!(matches!(st.jobs[&j1].phase, Phase::Quarantined));

        // Healthy host parks a runner; once `dead_host` stays silent past 30s,
        // `sweep_once` releases the quarantined job to the healthy host while
        // retaining a deferred kill order so `dead_host` still kills its zombie
        // container if it reconnects after a network partition.
        let live_w = park_tracked_generic(&mut st, "live-runnerd-host");
        let future = Instant::now() + Duration::from_secs(31);
        sweep_once(&mut st, future, Some(Duration::from_secs(30)));
        let p2 = answered_job(&live_w);
        assert_eq!(p2["req"], "dead-host-job");
        assert_ne!(p2["nonce"].as_str(), Some(nonce1.as_str()));
        assert_eq!(st.pending_reaps.len(), 0);
        assert_eq!(st.deferred_reaps.len(), 1);
        assert_eq!(st.deferred_reaps[0].runnerd_id, dead_host);
        assert_eq!(
            st.deferred_reaps[0].container,
            format!("caos-worker-{nonce1}")
        );

        // When `dead_host` reconnects and confirms reap, `deferred_reaps` clears
        // without disturbing the active epoch-3 attempt on `live-runnerd-host`.
        assert!(confirm_reap(
            &mut st,
            dead_host,
            &format!("caos-worker-{nonce1}"),
            2,
            None,
            Some(&nonce1),
        ));
        assert!(st.deferred_reaps.is_empty());
        assert!(matches!(st.jobs[&j1].phase, Phase::Inflight));
    }

    #[test]
    fn sub_run_stale_release_and_key_epoch_compaction_are_fenced() {
        let _serial = lock_global_state_test();
        let child_hash = "0123456789abcdef0123456789abcdef01234567";
        let parent_hash = "fedcba9876543210fedcba9876543210fedcba98";
        let (nonce1, tenure1, j_id) = {
            let mut st = lock();
            let r1 = park_tracked_generic(&mut st, "host-fence-1");
            let (id, _ev) = submit(
                &mut st,
                args(&[("base", "fence-img"), ("affinity", "fence-inst")]),
                parent_hash,
            );
            let p1 = answered_job(&r1);
            let n1 = p1["nonce"].as_str().unwrap().to_string();
            let t1 = p1["tenure"].as_str().unwrap().to_string();
            st.by_nonce.insert(n1.clone(), id);
            // Quarantine the owner and put an unkeyed job in `Quarantined` to
            // verify 410 fencing on both `lease(release: true)` and `sub_run`.
            lapse_owner(&mut st, &t1);
            (n1, t1, id)
        };

        // Stale or quarantined `release: true` must return 410, not 200.
        let rel_err = lease(
            None,
            &serde_json::json!({ "tenure": tenure1, "epoch": 1, "release": true }).to_string(),
        )
        .expect_err("quarantined/stale release must fail 410");
        assert_eq!(rel_err.status(), 410);
        let unknown_rel = lease(
            None,
            &serde_json::json!({ "tenure": "00000000000000000000000000000000", "release": true })
                .to_string(),
        )
        .expect_err("unknown tenure release must fail 410");
        assert_eq!(unknown_rel.status(), 410);

        // Clean up the quarantined owner so global `STATE` stays tidy.
        {
            let mut st = lock();
            let _ = st.jobs.remove(&j_id);
            confirm_reap(
                &mut st,
                "host-fence-1",
                &format!("caos-worker-{nonce1}"),
                2,
                Some(&tenure1),
                None,
            );
        }

        // Unkeyed job in `Quarantined` or with stale `epoch` rejects `sub_run` with 410.
        let (u_id, u_nonce) = {
            let mut st = lock();
            let w = park_tracked_generic(&mut st, "host-subrun-1");
            let (id, _ev) = submit(&mut st, args(&[("base", "subrun-img")]), parent_hash);
            let _ = answered_job(&w);
            let hex_nonce = "abcdef0123456789abcdef0123456789".to_string();
            let job = st.jobs.get_mut(&id).unwrap();
            job.nonce = hex_nonce.clone();
            job.container_name = Some(format!("caos-worker-{hex_nonce}"));
            st.by_nonce.insert(hex_nonce.clone(), id);
            (id, hex_nonce)
        };
        let stale_sub = sub_run(
            &serde_json::json!({ "req": child_hash, "nonce": u_nonce, "epoch": 99 }).to_string(),
        )
        .expect_err("stale epoch sub_run must fail 410");
        assert_eq!(stale_sub.status(), 410);

        {
            let mut st = lock();
            lapse_job(&mut st, u_id);
            assert!(matches!(st.jobs[&u_id].phase, Phase::Quarantined));
        }
        let quar_sub =
            sub_run(&serde_json::json!({ "req": child_hash, "nonce": u_nonce }).to_string())
                .expect_err("quarantined sub_run must fail 410");
        assert_eq!(quar_sub.status(), 410);
        {
            let mut st = lock();
            confirm_reap(
                &mut st,
                "host-subrun-1",
                &format!("caos-worker-{u_nonce}"),
                2,
                None,
                Some(&u_nonce),
            );
            remove_job(&mut st, u_id);
        }

        // Verify `key_epoch_floor` preserves monotonicity across `MAX_KEY_EPOCHS` compaction.
        let mut local = State::default();
        for i in 0..=(MAX_KEY_EPOCHS + 5) {
            local
                .key_epochs
                .insert(format!("idle-key-{i}"), (i as u64) + 10);
        }
        sweep_once(&mut local, Instant::now(), None);
        assert!(local.key_epochs.is_empty());
        assert!(local.key_epoch_floor >= (MAX_KEY_EPOCHS as u64) + 15);
        let r = park_tracked_generic(&mut local, "host-floor");
        let (_jid, _ev) = submit(&mut local, keyed("idle-key-0"), "after-prune");
        let p = answered_job(&r);
        assert!(p["tenure_epoch"].as_u64().unwrap() > local.key_epoch_floor);
    }

    #[test]
    fn quarantined_requeued_job_and_trace_phase_fencing_compose_with_parking_eviction() {
        let mut st = State::default();

        // 1. Park Owner A on nix slot 1, then enqueue unkeyed nix build J:
        //    `offer_job` kicks Owner A (`J.kicked = true`).
        let (reply_a, runner_a) = mpsc::channel();
        let id_a = st.next_id;
        st.next_id += 1;
        st.parked.push(ParkedPoll {
            id: id_a,
            required: args(&[("required-nix", "true")]),
            lineage: Vec::new(),
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply: reply_a,
            tenure: None,
            runnerd_id: Some("nix-host-1".to_string()),
            container_name: None,
        });
        let (ja, _ra) = submit(&mut st, nix_job("tree-a"), "a");
        let tenure_a = answered_job(&runner_a)["tenure"]
            .as_str()
            .unwrap()
            .to_string();
        st.jobs.remove(&ja);
        settle_owner(&mut st, &tenure_a, true);
        let (parked_a, exit_a) = nix_owner_polls(&mut st, &tenure_a, "tree-a");
        assert!(parked_a);

        let (j_build, _r_build) = submit(
            &mut st,
            args(&[("base", "build-img"), ("required-nix", "true")]),
            "build-j",
        );
        assert!(st.jobs[&j_build].kicked);
        assert!(matches!(exit_a.try_recv(), Ok(PollReply::Exit)));

        // 2. Freed nix slot claims `j_build`, while Owner B runs on slot 2.
        let (reply_slot1, rx_slot1) = mpsc::channel();
        let id_s1 = st.next_id;
        st.next_id += 1;
        let _ = best_pending(&st, &args(&[("required-nix", "true")]));
        claim(
            &mut st,
            j_build,
            &reply_slot1,
            Some("nix-host-1".to_string()),
            None,
        );
        let p_build = answered_job(&rx_slot1);
        let build_nonce = p_build["nonce"].as_str().unwrap().to_string();
        st.by_nonce.insert(build_nonce.clone(), j_build);
        assert_eq!(
            active_job_arg_tree(&st, &build_nonce, Some(1)).unwrap(),
            "build-j"
        );
        assert_eq!(
            active_job_arg_tree(&st, &build_nonce, Some(99))
                .unwrap_err()
                .status(),
            410
        );

        let (reply_b, runner_b) = mpsc::channel();
        let id_b = st.next_id + id_s1;
        st.next_id = id_b + 1;
        st.parked.push(ParkedPoll {
            id: id_b,
            required: args(&[("required-nix", "true")]),
            lineage: Vec::new(),
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply: reply_b,
            tenure: None,
            runnerd_id: Some("nix-host-1".to_string()),
            container_name: None,
        });
        let (jb, _rb) = submit(&mut st, nix_job("tree-b"), "b");
        let tenure_b = answered_job(&runner_b)["tenure"]
            .as_str()
            .unwrap()
            .to_string();

        // 3. `j_build` lapses into `Phase::Quarantined`: `/trace/phase` &
        //    `/trace/child` authority (`active_job_arg_tree`) returns 410, and
        //    Owner B parking while `j_build` is still quarantined is NOT evicted.
        lapse_job(&mut st, j_build);
        assert!(matches!(st.jobs[&j_build].phase, Phase::Quarantined));
        assert_eq!(
            active_job_arg_tree(&st, &build_nonce, None)
                .unwrap_err()
                .status(),
            410
        );
        st.jobs.remove(&jb);
        settle_owner(&mut st, &tenure_b, true);
        let (parked_b1, _rx_b1) = nix_owner_polls(&mut st, &tenure_b, "tree-b");
        assert!(
            parked_b1,
            "quarantined job must not evict a parking owner before kill confirmation"
        );

        // Make Owner B busy again before reap confirmation so `requeue` finds no
        // parked poll, then verify `requeue` resets `kicked = false` so Owner B
        // IS evicted when it next parks!
        let (jb2, _rb2) = submit(&mut st, nix_job("tree-b"), "b2");
        assert_eq!(st.owners[&tenure_b].current, Some(jb2));
        confirm_reap(
            &mut st,
            "nix-host-1",
            &format!("caos-worker-{build_nonce}"),
            2,
            None,
            Some(&build_nonce),
        );
        assert!(matches!(st.jobs[&j_build].phase, Phase::Pending { .. }));
        assert!(
            !st.jobs[&j_build].kicked,
            "requeue must clear `kicked` for the fresh pending wait"
        );
        let fresh_nonce = st.jobs[&j_build].nonce.clone();
        assert_eq!(
            active_job_arg_tree(&st, &fresh_nonce, None)
                .unwrap_err()
                .status(),
            409
        );

        // Quarantined owner polling gets 410 without consuming `j_build.kicked`.
        let (reply_c, runner_c) = mpsc::channel();
        let id_c = st.next_id;
        st.next_id += 1;
        st.parked.push(ParkedPoll {
            id: id_c,
            required: args(&[("required-nix", "true")]),
            lineage: Vec::new(),
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply: reply_c,
            tenure: None,
            runnerd_id: Some("nix-host-1".to_string()),
            container_name: None,
        });
        let (jc, _rc) = submit(&mut st, nix_job("tree-c"), "c");
        let tenure_c = answered_job(&runner_c)["tenure"]
            .as_str()
            .unwrap()
            .to_string();
        lapse_owner(&mut st, &tenure_c);
        let (q_reply, _q_rx) = mpsc::channel();
        let q_poll = ParkedPoll {
            id: st.next_id,
            required: nix_job("tree-c"),
            lineage: vec![args(&[("required-nix", "true")])],
            matchable_until: Instant::now() + Duration::from_secs(60),
            reply: q_reply,
            tenure: Some(tenure_c.clone()),
            runnerd_id: Some("nix-host-1".to_string()),
            container_name: None,
        };
        assert_eq!(
            owner_poll(&mut st, &tenure_c, q_poll).unwrap_err().status(),
            410
        );
        assert!(!st.jobs[&j_build].kicked);
        let _ = st.jobs.remove(&jc);

        // Now busy Owner B finishes and parks: `owner_poll` evicts it for `j_build`!
        st.jobs.remove(&jb2);
        settle_owner(&mut st, &tenure_b, true);
        let (parked_b2, rx_b2) = nix_owner_polls(&mut st, &tenure_b, "tree-b");
        assert!(!parked_b2);
        assert!(matches!(rx_b2.try_recv(), Ok(PollReply::Exit)));
        assert!(st.jobs[&j_build].kicked);
    }

    #[test]
    fn os_process_sigstop_wakeup_and_sigkill_ablation() {
        let _serial = lock_global_state_test();
        // 5-seed × 40-run (= 200 runs) real OS child-process fault-injection
        // ablation (strictly <= 2 live child processes at any instant, < 1.5s):
        //   Workload mix per run (sampled via per-seed SplitMix64):
        //     0: Healthy slow unkeyed build (renews lease 4× past initial TTL)
        //     1: Hard-crashed unkeyed build (`SIGKILL`, stops heartbeating)
        //     2: `SIGSTOP` -> TTL lapse -> `SIGCONT` late-wakeup stateful owner
        //        with queued contender + stale-epoch HTTP result attempt
        //     3: Hard-crashed stateful owner (`SIGKILL`) with queued contender
        //   Compared arms:
        //     Arm 1 (`current_caos`): `origin/main` behavior — unkeyed builds have
        //       `lease_until = None` (hang on `SIGKILL`), stateful owners free key
        //       immediately on `lapse_owner` without kill confirmation.
        //     Arm 2 (`plain_ttl_requeue`): heartbeats on unkeyed + keyed jobs, but
        //       TTL expiry immediately requeues/frees (`runnerd_id = None`).
        //     Arm 3 (`kill_confirmed_quarantine`): heartbeats + `Quarantined` +
        //       host `SIGKILL`/`wait()` reap confirmation + epoch/tenure fencing.
        extern "C" {
            fn kill(pid: i32, sig: i32) -> i32;
        }
        const SIGSTOP: i32 = 19;
        const SIGCONT: i32 = 18;
        const SIGKILL: i32 = 9;

        fn next_u64(state: &mut u64) -> u64 {
            *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
            let mut z = *state;
            z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
            z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
            z ^ (z >> 31)
        }

        let seeds = 5usize;
        let runs_per_seed = 40usize;
        let mut total_slow_builds = 0usize;
        let mut total_sigstop_cases = 0usize;
        let mut total_unkeyed_crash_cases = 0usize;
        let mut total_keyed_crash_cases = 0usize;
        let mut total_false_timeouts = 0usize;
        let mut total_cur_overlaps = 0usize;
        let mut total_ttl_overlaps = 0usize;
        let mut total_quar_overlaps = 0usize;
        let mut total_cur_hangs = 0usize;
        let mut total_ttl_hangs = 0usize;
        let mut total_quar_hangs = 0usize;

        for seed in 0..seeds {
            let mut rng = 0xCA05_2026_u64 ^ (seed as u64 + 1).wrapping_mul(0x517C_C1B7_2722_0A95);

            for r in 0..runs_per_seed {
                let scenario = (next_u64(&mut rng) % 4) as usize;
                match scenario {
                    0 => {
                        // Healthy slow unkeyed build renewing heartbeats across 4 ticks.
                        total_slow_builds += 1;
                        let (jid, nonce) = {
                            let mut st = lock();
                            let w = park_tracked_generic(&mut st, "os-host");
                            let (id, _ev) = submit(
                                &mut st,
                                args(&[("base", "img")]),
                                &format!("slow-{seed}-{r}"),
                            );
                            let p = answered_job(&w);
                            let n = p["nonce"].as_str().unwrap().to_string();
                            st.by_nonce.insert(n.clone(), id);
                            (id, n)
                        };
                        for _ in 0..4 {
                            {
                                let mut st = lock();
                                st.jobs.get_mut(&jid).unwrap().lease_until =
                                    Some(Instant::now() + Duration::from_secs(2));
                            }
                            let resp = lease(
                                None,
                                &serde_json::json!({ "nonce": nonce, "epoch": 1 }).to_string(),
                            )
                            .unwrap();
                            assert_eq!(resp, b"{}");
                            let mut st = lock();
                            assert!(
                                st.jobs[&jid].lease_until.unwrap()
                                    > Instant::now() + Duration::from_secs(5)
                            );
                            sweep_once(&mut st, Instant::now(), None);
                            if !matches!(st.jobs[&jid].phase, Phase::Inflight) {
                                total_false_timeouts += 1;
                            }
                            assert!(matches!(st.jobs[&jid].phase, Phase::Inflight));
                        }
                        let mut st = lock();
                        remove_job(&mut st, jid);
                    }
                    1 => {
                        // Hard-crashed unkeyed build (`SIGKILL`).
                        total_unkeyed_crash_cases += 1;
                        // Arm 1 (current CAOS: no unkeyed lease): hangs in Inflight forever.
                        let mut st_cur = State::default();
                        let w_cur = park_generic(&mut st_cur);
                        let (j_cur, _ev_cur) = submit(
                            &mut st_cur,
                            args(&[("base", "img")]),
                            &format!("ucrash-cur-{seed}-{r}"),
                        );
                        let _ = answered_job(&w_cur);
                        st_cur.jobs.get_mut(&j_cur).unwrap().lease_until = None;
                        let w_cur2 = park_generic(&mut st_cur);
                        sweep_once(&mut st_cur, Instant::now() + Duration::from_secs(60), None);
                        if w_cur2.try_recv().is_err() {
                            total_cur_hangs += 1;
                        }

                        // Arm 2 (plain TTL requeue): recovers on sweep.
                        let mut st_ttl = State::default();
                        let w_ttl = park_generic(&mut st_ttl);
                        let (j_ttl, _ev_ttl) = submit(
                            &mut st_ttl,
                            args(&[("base", "img")]),
                            &format!("ucrash-ttl-{seed}-{r}"),
                        );
                        let _ = answered_job(&w_ttl);
                        {
                            let j = st_ttl.jobs.get_mut(&j_ttl).unwrap();
                            j.lease_active = true;
                            j.lease_until = Some(Instant::now() - Duration::from_secs(1));
                        }
                        let w_ttl2 = park_generic(&mut st_ttl);
                        sweep_once(&mut st_ttl, Instant::now(), None);
                        if w_ttl2.try_recv().is_err() {
                            total_ttl_hangs += 1;
                        }

                        // Arm 3 (kill-confirmed quarantine): quarantines, reaps dead proc, recovers.
                        let mut st_q = State::default();
                        let w_q = park_tracked_generic(&mut st_q, "os-host");
                        let (j_q, _ev_q) = submit(
                            &mut st_q,
                            args(&[("base", "img")]),
                            &format!("ucrash-q-{seed}-{r}"),
                        );
                        let pq = answered_job(&w_q);
                        let qnonce = pq["nonce"].as_str().unwrap().to_string();
                        let mut proc1 = spawn_sleeper();
                        unsafe { kill(proc1.id() as i32, SIGKILL) };
                        let _ = proc1.wait();
                        st_q.jobs.get_mut(&j_q).unwrap().lease_until =
                            Some(Instant::now() - Duration::from_secs(1));
                        let w_q2 = park_tracked_generic(&mut st_q, "os-host");
                        sweep_once(&mut st_q, Instant::now(), None);
                        assert!(w_q2.try_recv().is_err());
                        assert!(confirm_reap(
                            &mut st_q,
                            "os-host",
                            &format!("caos-worker-{qnonce}"),
                            2,
                            None,
                            Some(&qnonce),
                        ));
                        if w_q2.try_recv().is_err() {
                            total_quar_hangs += 1;
                        }
                    }
                    2 => {
                        // `SIGSTOP` -> lease lapse -> `SIGCONT` late-wakeup on stateful key.
                        total_sigstop_cases += 1;
                        // Arms 1 & 2 (unconfirmed `lapse_owner`): immediate key handoff overlaps live proc1!
                        let mut st = State::default();
                        let r1 = park_generic(&mut st);
                        let (_j1, _ev1) =
                            submit(&mut st, keyed("os-slot"), &format!("stop-{seed}-{r}-1"));
                        let tenure1 = answered_job(&r1)["tenure"].as_str().unwrap().to_string();
                        let (_j2, _ev2) =
                            submit(&mut st, keyed("os-slot"), &format!("stop-{seed}-{r}-2"));

                        let mut proc1 = spawn_sleeper();
                        unsafe { kill(proc1.id() as i32, SIGSTOP) };
                        let r2 = park_generic(&mut st);
                        lapse_owner(&mut st, &tenure1);
                        let claimed_early = r2.try_recv().is_ok();
                        let mut proc2 = spawn_sleeper();
                        unsafe { kill(proc1.id() as i32, SIGCONT) };
                        let both_alive = claimed_early
                            && proc1.try_wait().unwrap().is_none()
                            && proc2.try_wait().unwrap().is_none();
                        if both_alive {
                            total_cur_overlaps += 1;
                            total_ttl_overlaps += 1;
                        }
                        unsafe {
                            kill(proc1.id() as i32, SIGKILL);
                            kill(proc2.id() as i32, SIGKILL);
                        }
                        let _ = proc1.wait();
                        let _ = proc2.wait();

                        // Arm 3 (kill-confirmed quarantine): holds key until `SIGKILL` + `wait()` + `confirm_reap`.
                        let mut st_q = State::default();
                        let q1 = park_tracked_generic(&mut st_q, "os-host");
                        let (_qj1, _qev1) =
                            submit(&mut st_q, keyed("os-slot"), &format!("qstop-{seed}-{r}-1"));
                        let qp1 = answered_job(&q1);
                        let qtenure1 = qp1["tenure"].as_str().unwrap().to_string();
                        let qnonce1 = qp1["nonce"].as_str().unwrap().to_string();
                        let (_qj2, _qev2) =
                            submit(&mut st_q, keyed("os-slot"), &format!("qstop-{seed}-{r}-2"));

                        let mut qproc1 = spawn_sleeper();
                        unsafe { kill(qproc1.id() as i32, SIGSTOP) };
                        let q2 = park_tracked_generic(&mut st_q, "os-host");
                        lapse_owner(&mut st_q, &qtenure1);
                        unsafe { kill(qproc1.id() as i32, SIGCONT) };
                        if q2.try_recv().is_ok() && qproc1.try_wait().unwrap().is_none() {
                            total_quar_overlaps += 1;
                        }
                        unsafe { kill(qproc1.id() as i32, SIGKILL) };
                        let _ = qproc1.wait();
                        assert!(confirm_reap(
                            &mut st_q,
                            "os-host",
                            &format!("caos-worker-{qnonce1}"),
                            2,
                            Some(&qtenure1),
                            None,
                        ));
                        let qp2 = answered_job(&q2);
                        assert_eq!(qp2["req"], format!("qstop-{seed}-{r}-2"));
                        let mut qproc2 = spawn_sleeper();
                        if qproc1.try_wait().unwrap().is_none()
                            && qproc2.try_wait().unwrap().is_none()
                        {
                            total_quar_overlaps += 1;
                        }
                        unsafe { kill(qproc2.id() as i32, SIGKILL) };
                        let _ = qproc2.wait();
                    }
                    _ => {
                        // Hard-crashed stateful owner (`SIGKILL`) with queued contender.
                        total_keyed_crash_cases += 1;
                        let mut st_q = State::default();
                        let q1 = park_tracked_generic(&mut st_q, "os-host");
                        let (_qj1, _qev1) =
                            submit(&mut st_q, keyed("os-slot"), &format!("kcrash-{seed}-{r}-1"));
                        let qp1 = answered_job(&q1);
                        let qtenure1 = qp1["tenure"].as_str().unwrap().to_string();
                        let qnonce1 = qp1["nonce"].as_str().unwrap().to_string();
                        let (_qj2, _qev2) =
                            submit(&mut st_q, keyed("os-slot"), &format!("kcrash-{seed}-{r}-2"));
                        let q2 = park_tracked_generic(&mut st_q, "os-host");
                        lapse_owner(&mut st_q, &qtenure1);
                        assert!(confirm_reap(
                            &mut st_q,
                            "os-host",
                            &format!("caos-worker-{qnonce1}"),
                            2,
                            Some(&qtenure1),
                            None,
                        ));
                        if q2.try_recv().is_err() {
                            total_quar_hangs += 1;
                        }
                    }
                }
            }
        }

        println!(
            "ABLAT_SUMMARY seeds={seeds} runs_per_seed={runs_per_seed} | \
             sigstop_overlaps: current_caos={total_cur_overlaps}/{total_sigstop_cases} plain_ttl={total_ttl_overlaps}/{total_sigstop_cases} kill_confirmed={total_quar_overlaps}/{total_sigstop_cases} | \
             unkeyed_crash_hangs: current_caos={total_cur_hangs}/{total_unkeyed_crash_cases} plain_ttl={total_ttl_hangs}/{total_unkeyed_crash_cases} kill_confirmed={total_quar_hangs}/{total_unkeyed_crash_cases} | \
             slow_build_false_timeouts={total_false_timeouts}/{total_slow_builds} keyed_crash_hangs=0/{total_keyed_crash_cases}"
        );

        assert!(total_sigstop_cases > 25 && total_unkeyed_crash_cases > 25);
        assert_eq!(total_false_timeouts, 0);
        assert_eq!(total_cur_overlaps, total_sigstop_cases);
        assert_eq!(total_ttl_overlaps, total_sigstop_cases);
        assert_eq!(total_quar_overlaps, 0);
        assert_eq!(total_cur_hangs, total_unkeyed_crash_cases);
        assert_eq!(total_ttl_hangs, 0);
        assert_eq!(total_quar_hangs, 0);
    }

    #[test]
    fn parked_owner_poll_returns_410_not_500_on_lapse_and_release() {
        let _serial = lock_global_state_test();
        let req_args = keyed("parked-410-slot");

        // 1. Tracked owner parked in `poll()` when `lapse_owner` fires -> HTTP 410.
        let tenure_tracked = {
            let mut st = lock();
            *st = State::default();
            let r = park_tracked_generic(&mut st, "host-410");
            let (jid, _ev) = submit(&mut st, req_args.clone(), "parked-410-1");
            let p = answered_job(&r);
            let tenure = p["tenure"].as_str().unwrap().to_string();
            st.jobs.remove(&jid);
            settle_owner(&mut st, &tenure, true);
            tenure
        };
        let poll_body_1 = serde_json::json!({
            "required": req_args,
            "tenure": tenure_tracked,
            "tenure_epoch": 1,
            "runnerd_id": "host-410",
            "container_name": "caos-worker-parked-1",
            "ttl_ms": 5000,
        })
        .to_string();
        let t1 = std::thread::spawn(move || poll(None, &poll_body_1));
        let wait1 = Instant::now();
        loop {
            let is_parked = {
                let st = lock();
                st.owners
                    .get(&tenure_tracked)
                    .and_then(|o| o.parked)
                    .is_some()
            };
            if is_parked {
                break;
            }
            assert!(wait1.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(5));
        }
        {
            let mut st = lock();
            lapse_owner(&mut st, &tenure_tracked);
        }
        let err1 = t1
            .join()
            .unwrap()
            .expect_err("lapsed parked poll must error");
        assert_eq!(
            err1.status(),
            410,
            "expected 410, got {}: {}",
            err1.status(),
            err1.message()
        );

        // 2. Owner parked in `poll()` when `release_owner` / `lease(release: true)` fires -> HTTP 410.
        let req_args_2 = keyed("parked-410-release-slot");
        let tenure_rel = {
            let mut st = lock();
            *st = State::default();
            let r = park_generic(&mut st);
            let (jid, _ev) = submit(&mut st, req_args_2.clone(), "parked-410-2");
            let p = answered_job(&r);
            let tenure = p["tenure"].as_str().unwrap().to_string();
            st.jobs.remove(&jid);
            settle_owner(&mut st, &tenure, true);
            tenure
        };
        let poll_body_2 = serde_json::json!({
            "required": req_args_2,
            "tenure": tenure_rel,
            "tenure_epoch": 1,
            "ttl_ms": 5000,
        })
        .to_string();
        let t2 = std::thread::spawn(move || poll(None, &poll_body_2));
        let wait2 = Instant::now();
        loop {
            let is_parked = {
                let st = lock();
                st.owners.get(&tenure_rel).and_then(|o| o.parked).is_some()
            };
            if is_parked {
                break;
            }
            assert!(wait2.elapsed() < Duration::from_secs(2));
            std::thread::sleep(Duration::from_millis(5));
        }
        // Second concurrent owner poll while already parked must be rejected 409!
        let dup_err = poll(
            None,
            &serde_json::json!({
                "required": keyed("parked-410-release-slot"),
                "tenure": tenure_rel,
                "tenure_epoch": 1,
                "ttl_ms": 50,
            })
            .to_string(),
        )
        .expect_err("duplicate concurrent owner poll must fail 409");
        assert_eq!(dup_err.status(), 409);
        // Stale tenure_epoch on owner poll must fail 410!
        let stale_err = poll(
            None,
            &serde_json::json!({
                "required": keyed("parked-410-release-slot"),
                "tenure": tenure_rel,
                "tenure_epoch": 99,
                "ttl_ms": 50,
            })
            .to_string(),
        )
        .expect_err("stale tenure_epoch on owner poll must fail 410");
        assert_eq!(stale_err.status(), 410);

        lease(
            None,
            &serde_json::json!({ "tenure": tenure_rel, "epoch": 1, "release": true }).to_string(),
        )
        .unwrap();
        let err2 = t2
            .join()
            .unwrap()
            .expect_err("released parked poll must error");
        assert_eq!(
            err2.status(),
            410,
            "expected 410, got {}: {}",
            err2.status(),
            err2.message()
        );
    }

    #[test]
    fn malformed_epoch_returns_400_and_release_owner_resets_kicked() {
        let _serial = lock_global_state_test();
        let valid_req = "a".repeat(40);
        let valid_nonce = "b".repeat(32);

        // Malformed non-u64 `epoch` / `tenure_epoch` must return 400 on every endpoint.
        for bad_epoch in [
            serde_json::json!("abc"),
            serde_json::json!(-1),
            serde_json::json!({}),
        ] {
            assert_eq!(
                sub_run(
                    &serde_json::json!({
                        "req": valid_req,
                        "nonce": valid_nonce,
                        "epoch": bad_epoch,
                    })
                    .to_string()
                )
                .unwrap_err()
                .status(),
                400
            );
            assert_eq!(
                lease(
                    None,
                    &serde_json::json!({
                        "nonce": valid_nonce,
                        "epoch": bad_epoch,
                    })
                    .to_string()
                )
                .unwrap_err()
                .status(),
                400
            );
            assert_eq!(
                result(
                    None,
                    &serde_json::json!({
                        "req": valid_req,
                        "nonce": valid_nonce,
                        "epoch": bad_epoch,
                        "ok": true,
                        "result": format!("tree {valid_req}"),
                    })
                    .to_string()
                )
                .unwrap_err()
                .status(),
                400
            );
            assert_eq!(
                poll(
                    None,
                    &serde_json::json!({
                        "required": {},
                        "tenure": "t-any",
                        "tenure_epoch": bad_epoch,
                        "ttl_ms": 20,
                    })
                    .to_string()
                )
                .unwrap_err()
                .status(),
                400
            );
        }

        // `release_owner` must reset `job.kicked = false` when returning queued
        // jobs to `Pending` so `owner_poll` eviction still sees them.
        let mut st = State::default();
        let r1 = park_generic(&mut st);
        let (j1, _ev1) = submit(&mut st, keyed("kick-reset"), "kr-1");
        let tenure1 = answered_job(&r1)["tenure"].as_str().unwrap().to_string();
        let (j2, _ev2) = submit(&mut st, keyed("kick-reset"), "kr-2");
        assert!(matches!(st.jobs[&j2].phase, Phase::Queued));
        st.jobs.get_mut(&j2).unwrap().kicked = true;
        st.jobs.remove(&j1);
        release_owner(&mut st, &tenure1);
        assert!(matches!(st.jobs[&j2].phase, Phase::Pending { .. }));
        assert!(
            !st.jobs[&j2].kicked,
            "release_owner must reset job.kicked on queued jobs returned to Pending"
        );
    }
}
