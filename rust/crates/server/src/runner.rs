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
//! a per-dispatch channel, and handles the two timeouts — a job no runner
//! claims fails 503 after [`pending_timeout`]. A claimed job has NO execution
//! deadline: it runs until its result arrives (a forced requeue would race a
//! fresh worker against the still-running one; dead-worker detection is
//! future work).
//!
//! A job carrying the reserved `affinity` entry is KEYED (design/daemons.md): the
//! first one claimed makes its runner the key's OWNER, and every other job for
//! the key queues for that owner and for nobody else, whether the owner is parked
//! or busy. The owner holds a LEASE that its runner renews from a thread of its
//! own. A lapse is how a dead owner is noticed: it fails the job in flight and
//! hands the queue back to the pool.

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

/// Job/poll arg naming a macOS runner pool profile (opaque blob oid).
const REQUIRED_MAC_ARG: &str = "required-mac";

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

/// Bounds of a request's priority (design/runner-protocol.md, "Priority").
/// [`clamp_priority`], where a request's priority enters the server, is the
/// only place they are applied; everything after it holds an in-range value.
pub(crate) const MIN_PRIORITY: i32 = -100;
pub(crate) const MAX_PRIORITY: i32 = 100;

/// A requested priority, clamped into range.
pub(crate) fn clamp_priority(priority: i64) -> i32 {
    priority.clamp(MIN_PRIORITY as i64, MAX_PRIORITY as i64) as i32
}

/// Waiting this long earns a job one point of priority, so a low-priority job
/// is not starved forever by a stream of urgent ones: the whole range, -100 to
/// 100, is crossed in a little over three hours.
const PRIORITY_AGING: Duration = Duration::from_secs(60);

/// `priority + floor(wait / PRIORITY_AGING)`, the wait measured from the job's
/// original `enqueued` (a requeue keeps it).
fn effective_priority(job: &Job, now: Instant) -> i64 {
    let waited = now.saturating_duration_since(job.enqueued);
    let periods = waited.as_secs() / PRIORITY_AGING.as_secs();
    job.priority as i64 + periods as i64
}

/// The order every choice among waiting jobs uses: highest effective priority
/// first, then oldest. Sort ascending, or take the minimum.
fn dispatch_order(job: &Job, now: Instant) -> (std::cmp::Reverse<i64>, Instant) {
    (
        std::cmp::Reverse(effective_priority(job, now)),
        job.enqueued,
    )
}

/// The metric's priority bands, by index: `high` (>0), `normal` (0), `low` (<0).
const PRIORITY_BANDS: [&str; 3] = ["high", "normal", "low"];

fn priority_band(priority: i32) -> usize {
    match priority.signum() {
        1 => 0,
        0 => 1,
        _ => 2,
    }
}

/// The metric's pool labels, by index. Fixed set: `/metrics` carries no
/// tenant/profile names (`spec/metrics.md`).
const POOLS: [&str; 4] = ["linux", "linux-nix", "macos", "other"];

/// Classify a job's `arg_entries` or a parked poll's `required` map into a
/// fixed pool label. Both sides carry the same `required-*` entries because
/// [`matches()`] is symmetric on them, so a job and the poll that serves it
/// always agree.
fn classify_pool(entries: &ArgTree, nix_true_oid: &str) -> usize {
    if entries
        .get(caos_world::REQUIRED_NIX_ARG)
        .is_some_and(|v| v == nix_true_oid)
    {
        1
    } else if entries.contains_key(REQUIRED_MAC_ARG) {
        2
    } else if entries
        .keys()
        .any(|k| k.starts_with(caos_world::REQUIRED_ARG_PREFIX) && k != NATIVE_IDENTITY_ARG)
    {
        3
    } else {
        0
    }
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

/// How long a resident owner must have been idle before a waiting job may evict
/// it. Without it, under pressure every owner was evicted the moment it parked,
/// and its instance's next message paid a cold start: more load, so more
/// waiting jobs, so more evictions. The same trade as a warm container's idle
/// TTL in `caos runner` (keep it about as long as a restart costs), set longer
/// because a resident worker's restart also loses what it built up. A waiting
/// job still gets its slot, at most this much (plus the one-second sweep)
/// later. Override with CAOS_EVICT_AFTER_IDLE_SECS; 0 evicts at once.
fn evict_after_idle() -> Duration {
    Duration::from_secs(
        std::env::var("CAOS_EVICT_AFTER_IDLE_SECS")
            .ok()
            .and_then(|v| v.parse().ok())
            .unwrap_or(5),
    )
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
    /// Handed to a runner; runs until its result arrives. No execution
    /// deadline: a deadline + forced requeue races a fresh worker against the
    /// still-running one (nothing kills the old container), and duplicate
    /// 20-core bakes ground the machine — dead-worker detection is future
    /// work, likely leases.
    Inflight,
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
    phase: Phase,
    enqueued: Instant,
    /// Scheduling urgency, clamped to [`MIN_PRIORITY`]..=[`MAX_PRIORITY`]; higher
    /// is dispatched sooner (see [`effective_priority`]). Pure scheduling
    /// metadata: never in the ArgTree, the cache key or single-flight identity.
    /// A deduped request that joins this job raises it to the max of the two.
    priority: i32,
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
}

/// The runner that owns one key: the only one that is ever handed a job for it.
struct Owner {
    key: String,
    /// The owner is gone if its lease is not renewed by then.
    lease_until: Instant,
    /// Keyed jobs waiting for the owner, in arrival order. The next one handed
    /// out is chosen by [`dispatch_order`] when it is handed out, not kept in
    /// order here: aging moves effective priorities while jobs wait.
    queue: VecDeque<u64>,
    /// The job it is running, if any. A job and its owner are never both idle
    /// while the queue holds work.
    current: Option<u64>,
    /// The id of its parked poll, when it is between jobs.
    parked: Option<u64>,
    /// When it last finished a job and became idle; `None` while it has one.
    /// It may be evicted only once it has been idle for
    /// [`State::evict_after_idle`] (see [`evictable`]).
    idle_since: Option<Instant>,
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
    /// How long an owner must have been idle before a waiting job may evict
    /// it ([`evict_after_idle`] in the server; zero in a `State::default()`,
    /// which unit tests use to evict at once).
    evict_after_idle: Duration,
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
    STATE.get_or_init(|| {
        Mutex::new(State {
            evict_after_idle: evict_after_idle(),
            ..State::default()
        })
    })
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
    render_metrics(&st)
}

fn render_metrics(st: &State) -> String {
    let nix_true_oid = pool_oid(caos_world::REQUIRED_NIX_VALUE);
    // Jobs by (phase, priority band, pool).
    let mut job_counts = [[[0usize; POOLS.len()]; PRIORITY_BANDS.len()]; 3];
    for job in st.jobs.values() {
        let phase = match job.phase {
            Phase::Pending { .. } => 0,
            Phase::Queued => 1,
            Phase::Inflight => 2,
        };
        let pool = classify_pool(&job.arg_entries, &nix_true_oid);
        job_counts[phase][priority_band(job.priority)][pool] += 1;
    }
    let mut poll_counts = [0usize; POOLS.len()];
    for poll in &st.parked {
        poll_counts[classify_pool(&poll.required, &nix_true_oid)] += 1;
    }
    let mut text = String::from(
        "# HELP caos_runner_jobs Dispatched jobs by phase, priority band and pool: pending (no runner wants it yet), queued (waiting for a busy key owner), inflight (handed to a runner); priority is high (>0), normal (0) or low (<0); pool is linux, linux-nix, macos or other.\n\
         # TYPE caos_runner_jobs gauge\n",
    );
    for (phase, name) in ["pending", "queued", "inflight"].iter().enumerate() {
        for (band, band_name) in PRIORITY_BANDS.iter().enumerate() {
            for (pool, pool_name) in POOLS.iter().enumerate() {
                text.push_str(&format!(
                    "caos_runner_jobs{{phase=\"{name}\",priority=\"{band_name}\",pool=\"{pool_name}\"}} {}\n",
                    job_counts[phase][band][pool]
                ));
            }
        }
    }
    text.push_str(
        "# HELP caos_runner_parked_polls Runner polls parked on the server by pool: idle capacity.\n\
         # TYPE caos_runner_parked_polls gauge\n",
    );
    for (pool, pool_name) in POOLS.iter().enumerate() {
        text.push_str(&format!(
            "caos_runner_parked_polls{{pool=\"{pool_name}\"}} {}\n",
            poll_counts[pool]
        ));
    }
    text + &QUEUE_SECONDS.render(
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
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    let seed = format!("{id}:{}:{}", std::process::id(), now.as_nanos());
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
fn payload(job: &Job) -> String {
    let mut body = serde_json::json!({
        // `req` is the wire field name; its value is the ArgTree hash.
        "req": job.arg_tree,
        "nonce": job.nonce,
        "image_ref": job.image_ref,
        // No execution deadline (see Phase::Inflight); 0 kept for payload
        // shape compatibility.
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

/// What a request says about itself rather than about the work: neither is in
/// the ArgTree or the cache key.
#[derive(Clone, Copy, Debug, Default)]
pub(crate) struct RequestMeta {
    /// The request comes from a prober, so its times are kept apart.
    pub(crate) probe: bool,
    /// Scheduling priority, already in range ([`clamp_priority`]).
    pub(crate) priority: i32,
}

/// A deduped request joined the run of `arg_tree`: every live job for it takes
/// the max of its priority and `priority`. Every choice among waiting jobs reads
/// the priority when it chooses, so the raise takes effect at once. A claimed
/// job is never preempted.
pub(crate) fn raise_priority(arg_tree: &str, priority: i32) {
    raise_jobs(&mut lock(), arg_tree, priority);
}

fn raise_jobs(st: &mut State, arg_tree: &str, priority: i32) {
    for job in st.jobs.values_mut().filter(|job| job.arg_tree == arg_tree) {
        job.priority = job.priority.max(priority);
    }
}

/// Run ArgTree `arg_tree` (its top level `arg_entries`, resolved image
/// `image_ref`) through the runner rendezvous, blocking until a runner posts its
/// result.
pub(crate) fn dispatch(
    arg_tree: &str,
    arg_entries: ArgTree,
    image_ref: &str,
    secrets: Vec<(String, String)>,
    request: RequestMeta,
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
                phase: Phase::Pending {
                    deadline,
                    defer_generic_until: None,
                },
                enqueued: Instant::now(),
                priority: request.priority,
                since: Instant::now(),
                probe: request.probe,
                events: event_tx,
                key,
                tenure: None,
                kicked: false,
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
                // Claimed: no deadline — wait on the channel in long chunks.
                // A claimed job runs until its result arrives, however long
                // (an execution deadline + requeue spawns a RACER against the
                // still-running worker — duplicate 20-core bakes ground this
                // machine to a halt; dead-worker detection is future work,
                // likely leases).
                Some(Phase::Inflight | Phase::Queued) => Duration::from_secs(3600),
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
            Ok(DispatchEvent::SubRun { arg_tree, reply }) => {
                let outcome = start_sub_run(&arg_tree)
                    .map_err(|error| (error.status(), error.message().to_string()));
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

    let events = {
        let st = lock();
        let Some(id) = st.by_nonce.get(nonce) else {
            return Err(HttpError::new(410, "unknown or consumed job nonce"));
        };
        let job = &st.jobs[id];
        if !matches!(job.phase, Phase::Inflight) {
            return Err(HttpError::new(409, "job is not in flight"));
        }
        job.events.clone()
    };
    let (reply_tx, reply_rx) = mpsc::channel();
    events
        .send(DispatchEvent::SubRun {
            arg_tree: arg_tree.to_string(),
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

    let parent = {
        let st = lock();
        let Some(id) = st.by_nonce.get(nonce) else {
            return Err(HttpError::new(410, "unknown or consumed job nonce"));
        };
        let job = &st.jobs[id];
        if !matches!(job.phase, Phase::Inflight) {
            return Err(HttpError::new(409, "job is not in flight"));
        }
        job.arg_tree.clone()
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
    let parent = {
        let st = lock();
        let Some(id) = st.by_nonce.get(nonce) else {
            return Err(HttpError::new(410, "unknown or consumed job nonce"));
        };
        st.jobs[id].arg_tree.clone()
    };
    crate::status::phase(config, &parent, name);
    Ok(b"{}".to_vec())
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

/// Put job `id` back in Pending under a fresh nonce (result-deadline miss, or
/// an explicit requeue verb), then offer it to the parked polls again.
fn requeue(st: &mut State, id: u64, defer_generic: Option<Duration>) {
    let nonce = new_nonce(id);
    let old = {
        let job = st.jobs.get_mut(&id).expect("job present under lock");
        let old = std::mem::replace(&mut job.nonce, nonce.clone());
        job.since = Instant::now();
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
        claim(st, id, &poll.reply);
        return;
    }
    // No match: kick the deepest poll whose lineage covers the job. One kick
    // per offer — the freed parent's poll either matches or is kicked in turn.
    // An owner idle for less than `evict_after_idle` is skipped: the sweep
    // evicts it for this job, if it is still waiting, once it has been idle
    // that long ([`evict_idle_owners`]).
    let kick = st
        .parked
        .iter()
        .enumerate()
        .filter(|(_, p)| live(p) && p.lineage.iter().any(|l| matches(l, &arg_entries)))
        .filter(|(_, p)| p.tenure.as_ref().is_none_or(|t| evictable(st, t, now)))
        .max_by_key(|(_, p)| (p.required.len(), p.id))
        .map(|(i, _)| i);
    if let Some(i) = kick {
        let poll = st.parked.remove(i);
        st.jobs.get_mut(&id).expect("job present under lock").kicked = true;
        // An evicted owner is released. Its queue is empty: a job for its key
        // is handed to a parked owner at once, so a parked owner never has one.
        if let Some(tenure) = &poll.tenure {
            eprintln!(
                "caos-server: evicting parked owner {tenure} (key {}) for waiting job {}",
                owner_key(st, tenure),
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
fn claim(st: &mut State, id: u64, reply: &mpsc::Sender<PollReply>) {
    let key = st.jobs.get(&id).and_then(|job| job.key.clone());
    if let Some(key) = key {
        if !st.by_key.contains_key(&key) {
            create_owner(st, id, key);
        }
    }
    let job = st.jobs.get_mut(&id).expect("job present under lock");
    job.phase = Phase::Inflight;
    QUEUE_SECONDS.observe(job.probe, job.since.elapsed());
    job.since = Instant::now();
    let _ = job.events.send(DispatchEvent::Note(Note::Started));
    let body = payload(job);
    let _ = reply.send(PollReply::Job(body));
}

/// Make the runner that is taking job `id` the owner of `key`, and pull every
/// other pending job for the key into its queue. Jobs for the key that arrive
/// from now on queue through [`offer_job`].
fn create_owner(st: &mut State, id: u64, key: String) {
    let tenure = new_nonce(st.next_id);
    st.next_id += 1;
    let now = Instant::now();
    let mut waiting: Vec<((std::cmp::Reverse<i64>, Instant), u64)> = st
        .jobs
        .iter()
        .filter(|(&other, job)| {
            other != id
                && job.key.as_deref() == Some(key.as_str())
                && matches!(job.phase, Phase::Pending { .. })
        })
        .map(|(&other, job)| (dispatch_order(job, now), other))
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
            queue: waiting.into_iter().map(|(_, other)| other).collect(),
            current: Some(id),
            parked: None,
            idle_since: None,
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
    let id = take_next(st, tenure).expect("queue checked non-empty");
    let owner = st.owners.get_mut(tenure).expect("owner present under lock");
    owner.parked = None;
    owner.current = Some(id);
    owner.idle_since = None;
    st.jobs.get_mut(&id).expect("job present under lock").tenure = Some(tenure.to_string());
    claim(st, id, &poll.reply);
}

/// Take from `tenure`'s queue the job to hand out next, by [`dispatch_order`]:
/// the most urgent now, the oldest among equals. Every hand-out from an owner's
/// queue goes through here, whether the owner was parked or is polling.
fn take_next(st: &mut State, tenure: &str) -> Option<u64> {
    let now = Instant::now();
    let queue = &st.owners.get(tenure)?.queue;
    let (_, position) = queue
        .iter()
        .enumerate()
        .filter_map(|(position, id)| Some((dispatch_order(st.jobs.get(id)?, now), position)))
        .min()?;
    st.owners.get_mut(tenure)?.queue.remove(position)
}

/// The owner's job has finished. With `keep` the runner stays the owner and is
/// about to poll for its queue; otherwise it is done with the key.
fn settle_owner(st: &mut State, tenure: &str, keep: bool) {
    if keep {
        if let Some(owner) = st.owners.get_mut(tenure) {
            owner.current = None;
            owner.idle_since = Some(Instant::now());
        }
    } else {
        release_owner(st, tenure);
    }
}

/// The key `tenure` owns, for a log line: `<base>/<affinity>`, by oid, so an
/// eviction can be told apart by instance. `?` if the owner is already gone.
fn owner_key(st: &State, tenure: &str) -> String {
    st.owners
        .get(tenure)
        .map_or_else(|| "?".to_string(), |owner| owner.key.clone())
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
        st.parked.retain(|p| p.id != poll_id);
    }
    // Offered most urgent first, so that one becomes the next owner's first
    // job and the rest queue behind it.
    let now = Instant::now();
    let mut queue: Vec<u64> = owner.queue.into();
    queue.sort_by_cached_key(|id| st.jobs.get(id).map(|job| dispatch_order(job, now)));
    for id in queue {
        if let Some(job) = st.jobs.get_mut(&id) {
            job.phase = Phase::Pending {
                deadline: Instant::now() + pending_timeout(),
                defer_generic_until: None,
            };
            job.tenure = None;
        }
        offer_job(st, id);
    }
}

/// An owner whose lease lapsed is presumed dead. Its job in flight FAILS — a
/// failure is never cached, so the caller can retry — and its queue returns to
/// the pool as for [`release_owner`].
fn lapse_owner(st: &mut State, tenure: &str) {
    let Some(current) = st.owners.get(tenure).and_then(|owner| owner.current) else {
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

/// Sweep lapsed leases, and evict owners that have now been idle long enough
/// for a job that waited for them. One thread per process, started with the
/// first owner; it only ever takes the rendezvous lock, so an owner's death is
/// noticed within a second of its lease running out.
fn spawn_sweeper() {
    static STARTED: std::sync::Once = std::sync::Once::new();
    STARTED.call_once(|| {
        std::thread::spawn(|| loop {
            std::thread::sleep(Duration::from_secs(1));
            let mut st = lock();
            let now = Instant::now();
            let lapsed: Vec<String> = st
                .owners
                .iter()
                .filter(|(_, owner)| owner.lease_until < now)
                .map(|(tenure, _)| tenure.clone())
                .collect();
            for tenure in lapsed {
                eprintln!("caos-server: owner {tenure}'s lease lapsed; releasing its key");
                lapse_owner(&mut st, &tenure);
            }
            evict_idle_owners(&mut st);
        });
    });
}

/// `POST /runner/lease` — an owner's runner renewing its lease (or, with
/// `release`, giving the key up). 410 if the tenure is not live, which is how a
/// runner learns it was presumed dead and must stop.
pub(crate) fn lease(authorization: Option<&str>, body: &str) -> Result<Vec<u8>, HttpError> {
    check_auth(authorization)?;
    let v: serde_json::Value = serde_json::from_str(body)
        .map_err(|e| HttpError::new(400, format!("invalid lease json: {e}")))?;
    let tenure = v["tenure"].as_str().unwrap_or_default();
    let mut st = lock();
    if v["release"].as_bool() == Some(true) {
        release_owner(&mut st, tenure);
        return Ok(b"{}".to_vec());
    }
    match st.owners.get_mut(tenure) {
        Some(owner) => {
            owner.lease_until = Instant::now() + lease_ttl();
            Ok(b"{}".to_vec())
        }
        None => Err(HttpError::new(410, "unknown or lapsed tenure")),
    }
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

    let (reply_tx, reply_rx) = mpsc::channel();
    let poll_id = {
        let mut st = lock();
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
            };
            let parked = owner_poll(&mut st, tenure, poll)?;
            publish(&mut st);
            if !parked {
                // Answered from the queue at once.
                return match reply_rx.recv() {
                    Ok(PollReply::Job(payload)) => reply_job(&payload),
                    Ok(PollReply::Exit) => Ok(br#"{"exit":true}"#.to_vec()),
                    Err(_) => Err(HttpError::new(500, "poll reply lost")),
                };
            }
            id
        } else {
            publish(&mut st);
            // A pending job may already be waiting for exactly this runner.
            if let Some(id) = best_pending(&st, &required) {
                claim(&mut st, id, &reply_tx);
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
            });
            id
        }
    };

    match reply_rx.recv_timeout(ttl) {
        Ok(PollReply::Job(payload)) => reply_job(&payload),
        Ok(PollReply::Exit) => Ok(br#"{"exit":true}"#.to_vec()),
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
fn owner_poll(st: &mut State, tenure: &str, poll: ParkedPoll) -> Result<bool, HttpError> {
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
    if owner.current.is_some() {
        // A runner polls only after it has posted its result, and a result
        // that keeps the tenure clears `current`.
        return Err(HttpError::new(409, "tenure has a job in flight"));
    }
    owner.lease_until = Instant::now() + lease_ttl();
    if let Some(id) = take_next(st, tenure) {
        let owner = st.owners.get_mut(tenure).expect("owner present under lock");
        owner.current = Some(id);
        owner.idle_since = None;
        st.jobs.get_mut(&id).expect("job present under lock").tenure = Some(tenure.to_string());
        claim(st, id, &poll.reply);
        return Ok(false);
    }
    // `offer_job` can only evict an owner that is parked when a job is
    // enqueued. An owner that was busy then parks here with that job still
    // pending, so it is evicted now rather than holding its slot against it —
    // if it has been idle long enough. Otherwise it parks, and the sweep
    // evicts it once it has been ([`evict_idle_owners`]).
    let now = Instant::now();
    let waiting = if evictable(st, tenure, now) {
        first_waiting(st, &poll.lineage, now)
    } else {
        None
    };
    if let Some(id) = waiting {
        st.jobs.get_mut(&id).expect("job present under lock").kicked = true;
        eprintln!(
            "caos-server: evicting owner {tenure} (key {}) as it parks, for waiting job {}",
            owner_key(st, tenure),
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

/// Whether `tenure`'s owner may be evicted at `now`: it is idle, and has been
/// for at least `evict_after_idle`.
fn evictable(st: &State, tenure: &str, now: Instant) -> bool {
    st.owners
        .get(tenure)
        .and_then(|owner| owner.idle_since)
        .is_some_and(|since| now.saturating_duration_since(since) >= st.evict_after_idle)
}

/// The pending job first in dispatch order (priority, then age), not already
/// the reason for an eviction, that a runner with this lineage could make room
/// for by leaving.
fn first_waiting(st: &State, lineage: &[ArgTree], now: Instant) -> Option<u64> {
    st.jobs
        .iter()
        .filter(|(_, job)| matches!(job.phase, Phase::Pending { .. }) && !job.kicked)
        .filter(|(_, job)| lineage.iter().any(|l| matches(l, &job.arg_entries)))
        .min_by_key(|(_, job)| dispatch_order(job, now))
        .map(|(&id, _)| id)
}

/// Evict every parked owner that has now been idle for `evict_after_idle` and
/// that a waiting job could use the slot of: one owner per job, in dispatch
/// order. This is the deferred half of the two eviction points (`offer_job`,
/// `owner_poll`), each of which skips an owner idle for less than that; the
/// sweep runs it every second.
fn evict_idle_owners(st: &mut State) {
    let now = Instant::now();
    loop {
        let found = st
            .parked
            .iter()
            .filter(|p| now < p.matchable_until)
            .filter_map(|p| p.tenure.as_ref().map(|t| (p, t)))
            .filter(|(_, t)| evictable(st, t, now))
            .find_map(|(p, t)| first_waiting(st, &p.lineage, now).map(|id| (p.id, t.clone(), id)));
        let Some((poll_id, tenure, id)) = found else {
            return;
        };
        let position = st
            .parked
            .iter()
            .position(|p| p.id == poll_id)
            .expect("poll present under lock");
        let poll = st.parked.remove(position);
        st.jobs.get_mut(&id).expect("job present under lock").kicked = true;
        eprintln!(
            "caos-server: evicting idle owner {tenure} (key {}) for waiting job {}",
            owner_key(st, &tenure),
            st.jobs[&id].arg_tree
        );
        release_owner(st, &tenure);
        let _ = poll.reply.send(PollReply::Exit);
    }
}

/// The best pending job this poll's required set matches (respecting a
/// requeue's defer-generic window), if any: highest effective priority, then
/// oldest.
fn best_pending(st: &State, required: &ArgTree) -> Option<u64> {
    let now = Instant::now();
    st.jobs
        .iter()
        .filter(|(_, job)| match job.phase {
            Phase::Pending {
                defer_generic_until,
                ..
            } => !(required.is_empty() && defer_generic_until.is_some_and(|until| until > now)),
            Phase::Inflight | Phase::Queued => false,
        })
        .filter(|(_, job)| matches(required, &job.arg_entries))
        .min_by_key(|(_, job)| dispatch_order(job, now))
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

    let mut st = lock();
    let Some(&id) = st.by_nonce.get(nonce) else {
        return Err(HttpError::new(410, "unknown or consumed nonce"));
    };
    if st.jobs[&id].arg_tree != arg_tree {
        return Err(HttpError::new(410, "nonce does not belong to this req"));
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

    fn args(pairs: &[(&str, &str)]) -> ArgTree {
        pairs
            .iter()
            .map(|(k, v)| (k.to_string(), v.to_string()))
            .collect()
    }

    #[test]
    fn native_identity_owner_admission_precedes_publication_and_renewal() {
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
                    queue: VecDeque::new(),
                    current: None,
                    parked: None,
                    idle_since: None,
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
    /// per (phase, priority, pool) and the parked-poll gauge per pool, each
    /// declared with its TYPE.
    #[test]
    fn metrics_expose_every_phase_and_the_parked_polls() {
        let text = metrics();
        for phase in ["pending", "queued", "inflight"] {
            for band in ["high", "normal", "low"] {
                for pool in POOLS {
                    assert!(
                        text.contains(&format!(
                            "caos_runner_jobs{{phase=\"{phase}\",priority=\"{band}\",pool=\"{pool}\"}} "
                        )),
                        "{text}"
                    );
                }
            }
        }
        for pool in POOLS {
            assert!(
                text.contains(&format!("caos_runner_parked_polls{{pool=\"{pool}\"}} ")),
                "{text}"
            );
        }
        assert!(text.contains("# TYPE caos_runner_jobs gauge"), "{text}");
        assert!(
            text.contains("# TYPE caos_runner_parked_polls gauge"),
            "{text}"
        );
    }

    #[test]
    fn metrics_classify_jobs_and_polls_into_matching_pools() {
        let nix_oid = pool_oid(caos_world::REQUIRED_NIX_VALUE);
        let mac_profile = "tenant/darwin-arm64/xcode";
        let mac_oid = pool_oid(mac_profile);
        let native_img = pool_oid(
            "native@sha256:0000000000000000000000000000000000000000000000000000000000000000",
        );

        let mut st = State::default();

        // Parked polls across all four pools, including a native Linux poll
        // whose `required-native-worker-image` must not push it into `other`.
        let poll_cases: Vec<ArgTree> = vec![
            ArgTree::new(),
            ArgTree::from([(NATIVE_IDENTITY_ARG.to_string(), native_img.clone())]),
            ArgTree::from([(caos_world::REQUIRED_NIX_ARG.to_string(), nix_oid.clone())]),
            ArgTree::from([
                (REQUIRED_MAC_ARG.to_string(), mac_oid.clone()),
                (NATIVE_IDENTITY_ARG.to_string(), native_img),
            ]),
            ArgTree::from([("required-pool".to_string(), pool_oid("gpu"))]),
        ];
        for required in &poll_cases {
            let id = st.next_id;
            st.next_id += 1;
            let (reply, _rx) = mpsc::channel();
            st.parked.push(ParkedPoll {
                id,
                required: required.clone(),
                lineage: Vec::new(),
                matchable_until: Instant::now() + Duration::from_secs(60),
                reply,
                tenure: None,
            });
        }

        // Jobs across pools, phases and priority bands.
        let mut add_job = |entries: ArgTree, phase: Phase, priority: i32| {
            let id = st.next_id;
            st.next_id += 1;
            let (events, _rx) = mpsc::channel();
            st.jobs.insert(
                id,
                Job {
                    arg_tree: format!("job-{id}"),
                    image_ref: "docker://img".into(),
                    arg_entries: entries,
                    secrets: Vec::new(),
                    nonce: format!("nonce-{id}"),
                    phase,
                    enqueued: Instant::now(),
                    priority,
                    since: Instant::now(),
                    probe: false,
                    events,
                    key: None,
                    tenure: None,
                    kicked: false,
                },
            );
        };

        let pending = || Phase::Pending {
            deadline: Instant::now() + Duration::from_secs(60),
            defer_generic_until: None,
        };
        add_job(ArgTree::new(), pending(), 0);
        add_job(
            ArgTree::from([(caos_world::REQUIRED_NIX_ARG.to_string(), nix_oid.clone())]),
            Phase::Inflight,
            10,
        );
        add_job(
            ArgTree::from([(REQUIRED_MAC_ARG.to_string(), mac_oid.clone())]),
            Phase::Queued,
            -5,
        );
        add_job(
            ArgTree::from([("required-pool".to_string(), pool_oid("gpu"))]),
            Phase::Inflight,
            0,
        );

        // Shared classifier agrees for every matching (poll, job) pair.
        for poll in &st.parked {
            for job in st.jobs.values() {
                if matches(&poll.required, &job.arg_entries) {
                    assert_eq!(
                        classify_pool(&poll.required, &nix_oid),
                        classify_pool(&job.arg_entries, &nix_oid)
                    );
                }
            }
        }

        let text = render_metrics(&st);
        assert!(
            text.contains("caos_runner_parked_polls{pool=\"linux\"} 2\n"),
            "{text}"
        );
        assert!(
            text.contains("caos_runner_parked_polls{pool=\"linux-nix\"} 1\n"),
            "{text}"
        );
        assert!(
            text.contains("caos_runner_parked_polls{pool=\"macos\"} 1\n"),
            "{text}"
        );
        assert!(
            text.contains("caos_runner_parked_polls{pool=\"other\"} 1\n"),
            "{text}"
        );

        assert!(
            text.contains(
                "caos_runner_jobs{phase=\"pending\",priority=\"normal\",pool=\"linux\"} 1\n"
            ),
            "{text}"
        );
        assert!(
            text.contains(
                "caos_runner_jobs{phase=\"inflight\",priority=\"high\",pool=\"linux-nix\"} 1\n"
            ),
            "{text}"
        );
        assert!(
            text.contains("caos_runner_jobs{phase=\"queued\",priority=\"low\",pool=\"macos\"} 1\n"),
            "{text}"
        );
        assert!(
            text.contains(
                "caos_runner_jobs{phase=\"inflight\",priority=\"normal\",pool=\"other\"} 1\n"
            ),
            "{text}"
        );
        // Never leak tenant/profile names or hashes into /metrics.
        assert!(!text.contains(mac_profile), "{text}");
        assert!(!text.contains(&mac_oid), "{text}");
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
        submit_with_priority(st, entries, tag, 0)
    }

    fn submit_with_priority(
        st: &mut State,
        entries: ArgTree,
        tag: &str,
        priority: i32,
    ) -> (u64, mpsc::Receiver<DispatchEvent>) {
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
                phase: Phase::Pending {
                    deadline: Instant::now() + Duration::from_secs(60),
                    defer_generic_until: None,
                },
                enqueued: Instant::now(),
                priority,
                since: Instant::now(),
                probe: false,
                events,
                tenure: None,
                kicked: false,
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

    // ---- priority ----

    /// Mark job `id` as already enqueued `age` ago, with `priority`, so a test
    /// can build a backlog without sleeping.
    fn set_priority(st: &mut State, id: u64, priority: i32, age: Duration) {
        let job = st.jobs.get_mut(&id).expect("job present");
        job.priority = priority;
        job.enqueued = Instant::now() - age;
    }

    /// A pending job with no parked runner to take it: it stays pending.
    fn pend(st: &mut State, tag: &str, priority: i32, age: Duration) -> u64 {
        let (id, rx) = submit(st, args(&[("base", "image"), ("tag", tag)]), tag);
        std::mem::forget(rx);
        set_priority(st, id, priority, age);
        id
    }

    fn payload_req(rx: &mpsc::Receiver<PollReply>) -> String {
        answered_job(rx)["req"].as_str().unwrap().to_string()
    }

    #[test]
    fn higher_priority_is_claimed_first_even_if_enqueued_later() {
        let mut st = State::default();
        let old_normal = pend(&mut st, "old-normal", 0, Duration::from_secs(10));
        let new_urgent = pend(&mut st, "new-urgent", 5, Duration::from_secs(1));
        let required = ArgTree::new();
        assert_eq!(best_pending(&st, &required), Some(new_urgent));
        st.jobs.remove(&new_urgent);
        assert_eq!(best_pending(&st, &required), Some(old_normal));
    }

    #[test]
    fn a_poll_that_parks_afterwards_takes_the_urgent_job() {
        let mut st = State::default();
        pend(&mut st, "old-normal", 0, Duration::from_secs(10));
        let urgent = pend(&mut st, "new-urgent", 7, Duration::from_secs(1));
        let (reply, rx) = mpsc::channel();
        let id = best_pending(&st, &ArgTree::new()).expect("a pending job");
        assert_eq!(id, urgent);
        claim(&mut st, id, &reply);
        assert_eq!(payload_req(&rx), "new-urgent");
    }

    #[test]
    fn equal_priority_keeps_fifo() {
        let mut st = State::default();
        let first = pend(&mut st, "first", 3, Duration::from_secs(30));
        let _second = pend(&mut st, "second", 3, Duration::from_secs(20));
        let _third = pend(&mut st, "third", 3, Duration::from_secs(10));
        assert_eq!(best_pending(&st, &ArgTree::new()), Some(first));
    }

    #[test]
    fn aging_lets_an_old_low_priority_job_beat_a_new_high_one() {
        let mut st = State::default();
        // -5 after 20 whole periods is 15, ahead of a fresh 10.
        let old_low = pend(
            &mut st,
            "old-low",
            -5,
            PRIORITY_AGING * 20 + Duration::from_secs(1),
        );
        let new_high = pend(&mut st, "new-high", 10, Duration::ZERO);
        assert_eq!(effective_priority(&st.jobs[&old_low], Instant::now()), 15);
        assert_eq!(best_pending(&st, &ArgTree::new()), Some(old_low));
        // Aging counts whole periods only.
        set_priority(
            &mut st,
            old_low,
            -5,
            PRIORITY_AGING - Duration::from_secs(1),
        );
        assert_eq!(effective_priority(&st.jobs[&old_low], Instant::now()), -5);
        assert_eq!(best_pending(&st, &ArgTree::new()), Some(new_high));
    }

    /// What an owner busy with `running` is handed from its queue, in order,
    /// as `caos next` takes it one job at a time.
    fn served_order(st: &mut State, tenure: &str, running: u64) -> Vec<String> {
        let mut served = Vec::new();
        let mut current = running;
        loop {
            st.jobs.remove(&current);
            settle_owner(st, tenure, true);
            let (parked, rx) = owner_polls(st, tenure);
            if parked {
                return served;
            }
            let req = answered_job(&rx)["req"].as_str().unwrap().to_string();
            current = st
                .jobs
                .iter()
                .find(|(_, job)| job.arg_tree == req)
                .map(|(&id, _)| id)
                .unwrap();
            served.push(req);
        }
    }

    /// An owner busy with a job, and its tenure.
    fn busy_owner(st: &mut State) -> (u64, String) {
        let owner = park_generic(st);
        let (running, rx) = submit(st, keyed("a"), "running");
        std::mem::forget(rx);
        let tenure = answered_job(&owner)["tenure"].as_str().unwrap().to_string();
        (running, tenure)
    }

    fn queue_for(st: &mut State, tag: &str, priority: i32) -> u64 {
        let (id, rx) = submit_with_priority(st, keyed("a"), tag, priority);
        std::mem::forget(rx);
        id
    }

    #[test]
    fn the_owner_serves_its_queue_by_priority_and_in_arrival_order_among_equals() {
        let mut st = State::default();
        let (running, tenure) = busy_owner(&mut st);
        for (tag, priority) in [
            ("normal-1", 0),
            ("low", -3),
            ("urgent", 9),
            ("normal-2", 0),
            ("urgent-2", 9),
        ] {
            queue_for(&mut st, tag, priority);
        }
        assert_eq!(
            served_order(&mut st, &tenure, running),
            ["urgent", "urgent-2", "normal-1", "normal-2", "low"]
        );
    }

    /// The owner's queue is chosen from when a job is handed out, so a job that
    /// has aged past one ahead of it goes first. Neither arrival order nor a
    /// queue sorted at insertion (when the low job was still at -5) would.
    #[test]
    fn aging_reaches_the_owner_queue() {
        let mut st = State::default();
        let (running, tenure) = busy_owner(&mut st);
        queue_for(&mut st, "new-high", 10);
        let old_low = queue_for(&mut st, "old-low", -5);
        set_priority(
            &mut st,
            old_low,
            -5,
            PRIORITY_AGING * 20 + Duration::from_secs(1),
        );
        assert_eq!(
            served_order(&mut st, &tenure, running),
            ["old-low", "new-high"]
        );
    }

    #[test]
    fn a_raise_reaches_the_owner_queue_and_never_lowers() {
        let mut st = State::default();
        let (running, tenure) = busy_owner(&mut st);
        let first = queue_for(&mut st, "first", 0);
        let second = queue_for(&mut st, "second", 0);
        raise_jobs(&mut st, "second", 4);
        assert_eq!(st.jobs[&second].priority, 4);
        // A later, less urgent duplicate lowers nothing.
        raise_jobs(&mut st, "second", 1);
        raise_jobs(&mut st, "first", -50);
        assert_eq!(st.jobs[&second].priority, 4);
        assert_eq!(st.jobs[&first].priority, 0);
        assert_eq!(served_order(&mut st, &tenure, running), ["second", "first"]);
    }

    /// A request at the default priority that joins a low-priority job lifts
    /// it to 0: the max of the two, whichever side of 0 they are on.
    #[test]
    fn a_default_priority_joiner_lifts_a_low_priority_job() {
        let mut st = State::default();
        let low = pend(&mut st, "low", -5, Duration::from_secs(1));
        let other = pend(&mut st, "other", -5, Duration::from_secs(1));
        raise_jobs(&mut st, "low", 0);
        assert_eq!(st.jobs[&low].priority, 0);
        assert_eq!(st.jobs[&other].priority, -5, "only the joined tree's jobs");
    }

    #[test]
    fn a_requested_priority_is_clamped_into_range() {
        assert_eq!(clamp_priority(10_000), MAX_PRIORITY);
        assert_eq!(clamp_priority(-10_000), MIN_PRIORITY);
        assert_eq!(clamp_priority(i64::MIN), MIN_PRIORITY);
        assert_eq!(clamp_priority(7), 7);
    }

    /// A key whose owner goes away is offered again most urgent first, so the
    /// next owner starts with that job.
    #[test]
    fn a_released_queue_is_offered_most_urgent_first() {
        let mut st = State::default();
        let (running, tenure) = busy_owner(&mut st);
        queue_for(&mut st, "normal", 0);
        queue_for(&mut st, "urgent", 9);
        // A runner is waiting when the queue is offered again: it takes the
        // first job offered, and owns the key for the rest.
        let next = park_generic(&mut st);
        st.jobs.remove(&running);
        settle_owner(&mut st, &tenure, false);
        assert_eq!(answered_job(&next)["req"], "urgent");
    }

    #[test]
    fn requeue_keeps_priority_and_original_enqueue_time() {
        let mut st = State::default();
        let id = pend(&mut st, "requeued", 8, Duration::from_secs(120));
        let enqueued = st.jobs[&id].enqueued;
        let (reply, _rx) = mpsc::channel();
        claim(&mut st, id, &reply);
        requeue(&mut st, id, None);
        assert!(matches!(st.jobs[&id].phase, Phase::Pending { .. }));
        assert_eq!(st.jobs[&id].priority, 8);
        assert_eq!(st.jobs[&id].enqueued, enqueued);
    }

    #[test]
    fn the_eviction_scan_prefers_the_urgent_waiting_job() {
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
        });
        let (j1, _r1) = submit(&mut st, nix_job("tree-a"), "a");
        let tenure = answered_job(&runner)["tenure"]
            .as_str()
            .unwrap()
            .to_string();
        let (old, ro) = submit(&mut st, nix_job("tree-old"), "old");
        let (urgent, ru) = submit(&mut st, nix_job("tree-urgent"), "urgent");
        std::mem::forget((ro, ru));
        set_priority(&mut st, old, 0, Duration::from_secs(20));
        set_priority(&mut st, urgent, 9, Duration::from_secs(1));
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = nix_owner_polls(&mut st, &tenure, "tree-a");
        assert!(!parked);
        assert!(matches!(rx.try_recv(), Ok(PollReply::Exit)));
        assert!(
            st.jobs[&urgent].kicked,
            "the urgent job is the one evicted for"
        );
        assert!(!st.jobs[&old].kicked);
    }

    #[test]
    fn priority_bands_classify_positive_zero_and_negative() {
        for (priority, band) in [(100, "high"), (1, "high"), (0, "normal"), (-1, "low")] {
            assert_eq!(PRIORITY_BANDS[priority_band(priority)], band);
        }
    }

    // ---- evict after idle ----

    /// Pretend `tenure`'s owner became idle `ago`.
    fn idle_for(st: &mut State, tenure: &str, ago: Duration) {
        st.owners.get_mut(tenure).unwrap().idle_since = Some(Instant::now() - ago);
    }

    /// A state that keeps an idle owner for a minute.
    fn keeping_state() -> State {
        State {
            evict_after_idle: Duration::from_secs(60),
            ..State::default()
        }
    }

    /// A nix-runner owner for `instance`, made the way runnerd claims a first
    /// message, and now parked idle. Its tenure and its poll's receiver.
    fn parked_nix_owner(st: &mut State, instance: &str) -> (String, mpsc::Receiver<PollReply>) {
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
        });
        let (j, _r) = submit(st, nix_job(instance), instance);
        let tenure = answered_job(&runner)["tenure"]
            .as_str()
            .unwrap()
            .to_string();
        st.jobs.remove(&j);
        settle_owner(st, &tenure, true);
        let (parked, rx) = nix_owner_polls(st, &tenure, instance);
        assert!(parked);
        (tenure, rx)
    }

    /// A parked owner idle for less than `evict_after_idle` is not kicked by a
    /// job that arrives; the sweep evicts it for that job once it has been.
    #[test]
    fn a_freshly_idle_owner_is_kept_until_the_sweep() {
        let mut st = keeping_state();
        let first = park_generic(&mut st);
        let (j1, _r1) = submit(&mut st, keyed("a"), "one");
        let tenure = answered_job(&first)["tenure"].as_str().unwrap().to_string();
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = owner_polls(&mut st, &tenure);
        assert!(parked);
        let (other, _r) = submit(&mut st, args(&[("base", "other")]), "other");
        assert!(rx.try_recv().is_err(), "kicked inside the keep");
        evict_idle_owners(&mut st);
        assert!(rx.try_recv().is_err(), "swept inside the keep");
        assert_eq!(st.owners.len(), 1);
        idle_for(&mut st, &tenure, Duration::from_secs(61));
        evict_idle_owners(&mut st);
        assert!(matches!(rx.try_recv(), Ok(PollReply::Exit)));
        assert!(st.owners.is_empty() && st.by_key.is_empty());
        assert!(st.jobs[&other].kicked);
    }

    /// An owner that parks inside the keep with a job waiting parks; it does
    /// not leave until it has been idle long enough. A message for it in the
    /// meantime is its own, and resets the clock.
    #[test]
    fn an_owner_parking_inside_the_keep_parks() {
        let mut st = keeping_state();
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
        });
        let (j1, _r1) = submit(&mut st, nix_job("tree-a"), "a");
        let tenure = answered_job(&runner)["tenure"]
            .as_str()
            .unwrap()
            .to_string();
        let (_jb, _rb) = submit(&mut st, nix_job("tree-b"), "b");
        st.jobs.remove(&j1);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = nix_owner_polls(&mut st, &tenure, "tree-a");
        assert!(parked);
        // Its own instance's message is handed over, and it is busy again.
        idle_for(&mut st, &tenure, Duration::from_secs(61));
        let (j2, _r2) = submit(&mut st, nix_job("tree-a"), "a2");
        assert!(matches!(rx.try_recv(), Ok(PollReply::Job(_))));
        assert!(st.owners[&tenure].idle_since.is_none());
        evict_idle_owners(&mut st);
        assert_eq!(st.owners.len(), 1);
        st.jobs.remove(&j2);
        settle_owner(&mut st, &tenure, true);
        let (parked, rx) = nix_owner_polls(&mut st, &tenure, "tree-a");
        assert!(parked, "idle again from now, so inside the keep");
        idle_for(&mut st, &tenure, Duration::from_secs(61));
        evict_idle_owners(&mut st);
        assert!(matches!(rx.try_recv(), Ok(PollReply::Exit)));
        assert!(st.owners.is_empty());
    }

    /// The sweep, like the other two eviction points, evicts one owner per
    /// waiting job.
    #[test]
    fn the_sweep_evicts_one_owner_per_waiting_job() {
        let mut st = keeping_state();
        let mut polls = Vec::new();
        for instance in ["a", "b"] {
            let (tenure, rx) = parked_nix_owner(&mut st, instance);
            idle_for(&mut st, &tenure, Duration::from_secs(61));
            polls.push(rx);
        }
        let (_jc, _rc) = submit(&mut st, nix_job("tree-c"), "c");
        // Arrival kicks one at once: both are past the keep.
        let exits = |polls: &[mpsc::Receiver<PollReply>]| {
            polls
                .iter()
                .filter(|rx| matches!(rx.try_recv(), Ok(PollReply::Exit)))
                .count()
        };
        assert_eq!(exits(&polls), 1);
        evict_idle_owners(&mut st);
        assert_eq!(exits(&polls), 0, "a second owner left for the same job");
        assert_eq!(st.owners.len(), 1);
    }

    /// The sweep picks the job it evicts for in dispatch order, as the other
    /// eviction points do: the urgent one, though it arrived later.
    #[test]
    fn the_sweep_evicts_for_the_urgent_waiting_job() {
        let mut st = keeping_state();
        let (tenure, rx) = parked_nix_owner(&mut st, "tree-a");
        let (old, ro) = submit(&mut st, nix_job("tree-old"), "old");
        let (urgent, ru) = submit(&mut st, nix_job("tree-urgent"), "urgent");
        std::mem::forget((ro, ru));
        set_priority(&mut st, old, 0, Duration::from_secs(20));
        set_priority(&mut st, urgent, 9, Duration::from_secs(1));
        assert!(rx.try_recv().is_err(), "kicked inside the keep");
        idle_for(&mut st, &tenure, Duration::from_secs(61));
        evict_idle_owners(&mut st);
        assert!(matches!(rx.try_recv(), Ok(PollReply::Exit)));
        assert!(st.jobs[&urgent].kicked);
        assert!(!st.jobs[&old].kicked);
    }
}
