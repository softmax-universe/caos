//! caos-runnerd: the generic runner — the host agent that mints fresh worker
//! containers (see `design/runner-protocol.md`).
//!
//! Each of its slots long-polls the server's `POST /runner/poll` with the
//! required args from `CAOS_RUNNER_REQUIRE` — *none* by default, so the generic
//! pool matches any job that does not itself demand a pool. On a job it runs
//!
//! ```text
//! docker run --name caos-worker-<nonce> --label caos.runnerd.owner=<id> \
//!     --network <net> -e CAOS_SERVER_URL=<url> [-e CAOS_WORKER_REDIS_ADDR=<a>] \
//!     --entrypoint /bin/caos <image_ref> runner --job=<json>
//! ```
//!
//! and waits for the container to exit, then removes it itself (`docker rm -f`)
//! — NOT `--rm`, which would make the CLI wait on `condition=removed` and pin a
//! core inside podman; see `run_container`. The container owns the job from here:
//! it posts the result itself, then polls for more work for its image (that's
//! what makes it a warm runner) — this slot doesn't poll again until the
//! container dies, so each slot is exactly one machine's worth of capacity.
//! runnerd is only the crash backstop: a container that exits nonzero may have
//! died before posting, so runnerd posts a failure result with the captured
//! log (harmlessly answered 410 if the container already reported).
//!
//! Forcing `--entrypoint /bin/caos` means any image carrying the `caos` binary
//! and a `/worker` works as a compute image, regardless of its own configured
//! entrypoint/command.
//!
//! Configuration (env): `CAOS_SERVER_URL` (default `http://caos-server`; also
//! injected into the containers), `CAOS_RUNNER_TOKEN` (bearer token, if the
//! server requires one), `CAOS_RUNNER_SLOTS` (default 8), `CAOS_DOCKER_NETWORK`
//! (default `caos-net`), `CAOS_DOCKER_BIN` (default `docker`),
//! `CAOS_DOCKER_ARGS` (global flags before `run`, e.g.
//! `--remote --url unix://…` for the socket-delegation backend),
//! `CAOS_RUNNER_SOCKET` (an engine socket, granted only to images that declare
//! `CAOS_GRANT_ENGINE_SOCKET=1` in their own config env; `CAOS_GRANT_VOLUMES`
//! is declared the same way and backs the listed mountpoints with persistent
//! named volumes — but ONLY by the nix runner, see below), and
//! `CAOS_WORKER_REDIS_ADDR` (a redis a worker may use for its own caching,
//! injected into the containers; unset means none is offered).
//!
//! The redis address is the same two-value shape as `CAOS_SERVER_URL`, for the
//! same reason: where workers share the stack's netns it is loopback, and where
//! they get their own netns on a bridge it has to be a name that resolves
//! there. `stack/serve` supplies whichever the placement needs.
//!
//! PERSISTENT VOLUMES ARE GRANTED BY THE NIX RUNNER ALONE. Named volumes are
//! the host's storage — the shared nix store above all — so a runnerd grants
//! them only when it is a nix runner: started with
//! `CAOS_RUNNER_REQUIRE=required-nix=true`. A job that needs them carries the
//! same arg (`--required-nix=true`, caos_world `REQUIRED_NIX_ARG`), and
//! because the arg is `required*` the server never offers it to any other
//! runner. So a plain runnerd — on this machine or any other — mounts no
//! volumes into anything and is safe to run anywhere, while the jobs that need
//! the nix store run on the nix runner.

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::io::Read;
use std::os::unix::process::CommandExt;
use std::process::{Command, ExitStatus, Output, Stdio};
use std::sync::{Arc, Condvar, Mutex};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

/// The caos binary inside every compute image, forced as the entrypoint.
const CAOS_BIN: &str = "/bin/caos";

/// Fixed in-container path where a granted engine socket is bind-mounted
/// (`CAOS_RUNNER_SOCKET`); advertised to the worker as `CAOS_ENGINE_SOCKET`.
/// Its HOST path rides alongside as `CAOS_ENGINE_SOCKET_HOST`, for a worker
/// that has to mount it into a container of its own — see `run_container`.
const ENGINE_SOCKET_PATH: &str = "/run/caos/engine.sock";

/// An image declares in its own config env that it hosts a caos stack and
/// needs the engine socket (design/test-stack-image.md). Same shape as the
/// `CAOS_WORKER_UID=0` root grant: the image states what containment it needs,
/// and the runner decides whether to honor it. Before this, every worker in
/// the pool got the socket because one image needed it.
const SOCKET_GRANT_ENV: &str = "CAOS_GRANT_ENGINE_SOCKET";

/// Declared the same way and read from the same place: the mountpoints an image
/// wants backed by persistent named volumes. See `ImageGrants::volumes`.
const VOLUME_GRANT_ENV: &str = "CAOS_GRANT_VOLUMES";

/// Declared the same way: this image needs CAP_SYS_ADMIN. The one caller is an
/// image that mounts a persistent store OVER its own — `mount --bind` is the
/// only way to replace a directory whose replacement lives on a different
/// filesystem (rename is EXDEV), and it needs the capability.
const SYS_ADMIN_GRANT_ENV: &str = "CAOS_GRANT_SYS_ADMIN";

/// Declared the same way: device nodes this image needs passed through.
///
/// The one caller wants `/dev/fuse`, because it runs a container engine of its
/// own and that engine's overlay driver is `fuse-overlayfs` here. Without the
/// device it falls back to `vfs`, which copies a whole rootfs per container
/// instead of layering — measured at 1.84s against 0.25s for three starts of a
/// 120 MB image, and the gap grows with image size.
const DEVICE_GRANT_ENV: &str = "CAOS_GRANT_DEVICES";

/// Label stamped on every worker container we start, so a restarted runnerd can
/// find and delete the containers its predecessor left behind. Its value is
/// `owner_id()`, not a constant: containers are not `--rm` any more, so the
/// reaper is what keeps a crash from leaking them.
const OWNER_LABEL: &str = "caos.runnerd.owner";

/// Which runnerd owns a container. The hostname is this runnerd's container id
/// under docker/podman — stable across process restarts inside one container,
/// and distinct from any other runnerd sharing the same engine (an inner
/// runnerd delegating over `--remote` is a different container). Falls back to
/// a literal, which only costs the reaper precision, never correctness: it only
/// ever deletes containers already in `exited`.
fn owner_id() -> String {
    std::fs::read_to_string("/etc/hostname")
        .map(|h| h.trim().to_string())
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "unknown".to_string())
}

fn fallback_runnerd_id(hostname: Option<&str>, nonce: u64) -> String {
    let base = hostname
        .map(str::trim)
        .filter(|h| !h.is_empty() && *h != "unknown" && *h != "localhost")
        .unwrap_or("host");
    format!("host:{base}:{nonce:016x}")
}

fn random_u64() -> u64 {
    let mut buf = [0u8; 8];
    if let Ok(mut f) = std::fs::File::open("/dev/urandom") {
        if f.read_exact(&mut buf).is_ok() {
            return u64::from_le_bytes(buf);
        }
    }
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos() as u64;
    nanos ^ ((std::process::id() as u64).wrapping_mul(0x9E37_79B9_7F4A_7C15))
}

fn daemon_scope(role: Option<&str>, required: &BTreeMap<String, String>) -> String {
    let req_tag = if required.is_empty() {
        "generic".to_string()
    } else {
        let joined: String = required
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect::<Vec<_>>()
            .join(",");
        format!("req-{}", &blob_oid(&joined)[..12])
    };
    let clean_role: Option<String> = role.map(str::trim).filter(|r| !r.is_empty()).map(|r| {
        r.chars()
            .map(|c| {
                if c.is_ascii_alphanumeric() || c == '-' || c == '_' {
                    c
                } else {
                    '-'
                }
            })
            .collect()
    });
    match clean_role {
        Some(r) => format!("{r}:{req_tag}"),
        None => req_tag,
    }
}

fn valid_engine_field(raw: &str) -> Option<&str> {
    let trimmed = raw.trim();
    if trimmed.is_empty()
        || trimmed == "<no value>"
        || trimmed == "0"
        || trimmed.contains("template:")
    {
        None
    } else {
        Some(trimmed)
    }
}

fn non_generic_host_field(raw: &str) -> Option<&str> {
    let trimmed = valid_engine_field(raw)?;
    if trimmed.eq_ignore_ascii_case("localhost") || trimmed.eq_ignore_ascii_case("unknown") {
        None
    } else {
        Some(trimmed)
    }
}

fn sanitize_id_token(raw: &str) -> String {
    raw.chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.') {
                c
            } else {
                '-'
            }
        })
        .collect()
}

fn read_local_host_anchor() -> Option<String> {
    for path in ["/etc/machine-id", "/var/lib/dbus/machine-id"] {
        if let Ok(contents) = std::fs::read_to_string(path) {
            let trimmed = contents.trim();
            if !trimmed.is_empty() && trimmed.chars().any(|c| c != '0') {
                return Some(format!("mid-{}", &blob_oid(trimmed)[..12]));
            }
        }
    }
    std::fs::read_to_string("/etc/hostname")
        .ok()
        .and_then(|h| non_generic_host_field(&h).map(sanitize_id_token))
}

fn parse_engine_probe_output(
    docker_id: Option<&str>,
    podman_host_and_store: Option<&str>,
    local_host_anchor: Option<&str>,
) -> Option<String> {
    if let Some(id) = docker_id.and_then(valid_engine_field) {
        return Some(id.to_string());
    }
    if let Some(raw) = podman_host_and_store {
        let trimmed = raw.trim();
        let (host_part, store_part) = match trimmed.split_once('|') {
            Some((h, s)) => (Some(h), Some(s)),
            None => (None, Some(trimmed)),
        };
        let engine_host = host_part
            .and_then(non_generic_host_field)
            .map(sanitize_id_token);
        let local_anchor = local_host_anchor
            .and_then(non_generic_host_field)
            .map(sanitize_id_token);
        let host_key = match (engine_host, local_anchor) {
            (Some(h), Some(a)) if h != a => Some(format!("{h}:{a}")),
            (Some(h), _) => Some(h),
            (None, Some(a)) => Some(a),
            (None, None) => None,
        };
        let store_hash = store_part
            .and_then(valid_engine_field)
            .map(|graph_root| blob_oid(graph_root)[..12].to_string());
        return match (host_key, store_hash) {
            (Some(h), Some(s)) => Some(format!("{h}:{s}")),
            (Some(h), None) => Some(h),
            (None, Some(s)) => Some(format!("store:{s}")),
            (None, None) => None,
        };
    }
    None
}

fn probe_engine_id(docker_bin: &str, docker_args: &[String], timeout: Duration) -> Option<String> {
    let docker_out = run_command_with_timeout(
        docker_bin,
        docker_args,
        &["info", "--format", "{{.ID}}"],
        timeout,
    )
    .ok()
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    if let Some(id) = parse_engine_probe_output(docker_out.as_deref(), None, None) {
        return Some(id);
    }
    let local_anchor = read_local_host_anchor();
    // Upstream Podman's `define.Info` (`libpod/define/info.go`) exposes
    // `Host.Hostname` and `Store.GraphRoot` (neither `Info.ID` nor `Host.ID`
    // exists, and Go `text/template` exits 125 on unknown struct fields).
    let podman_out = run_command_with_timeout(
        docker_bin,
        docker_args,
        &[
            "info",
            "--format",
            "{{.Host.Hostname}}|{{.Store.GraphRoot}}",
        ],
        timeout,
    )
    .ok()
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    if let Some(id) =
        parse_engine_probe_output(None, podman_out.as_deref(), local_anchor.as_deref())
    {
        return Some(id);
    }
    let podman_store_only = run_command_with_timeout(
        docker_bin,
        docker_args,
        &["info", "--format", "{{.Store.GraphRoot}}"],
        timeout,
    )
    .ok()
    .filter(|o| o.status.success())
    .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    parse_engine_probe_output(None, podman_store_only.as_deref(), local_anchor.as_deref())
}

fn resolve_runnerd_id_inner(
    explicit: Option<&str>,
    docker_bin: &str,
    docker_args: &[String],
    role: Option<&str>,
    required: &BTreeMap<String, String>,
) -> String {
    if let Some(trimmed) = explicit.map(str::trim).filter(|s| !s.is_empty()) {
        return trimmed.to_string();
    }
    let scope = daemon_scope(role, required);
    if let Some(id) = probe_engine_id(docker_bin, docker_args, DOCKER_CMD_TIMEOUT) {
        return format!("engine:{id}:{scope}");
    }
    let host = std::fs::read_to_string("/etc/hostname").ok();
    format!(
        "{}:{scope}",
        fallback_runnerd_id(host.as_deref(), random_u64())
    )
}

fn resolve_runnerd_id(
    docker_bin: &str,
    docker_args: &[String],
    role: Option<&str>,
    required: &BTreeMap<String, String>,
) -> String {
    let explicit = std::env::var("CAOS_RUNNERD_ID").ok();
    resolve_runnerd_id_inner(explicit.as_deref(), docker_bin, docker_args, role, required)
}

/// How long each generic poll hangs. Purely a reconnect cadence — a generic
/// runner never idles out, it just polls again.
const POLL_TTL: Duration = Duration::from_secs(60);

/// Backoff after a failed poll (server down or restarting).
const POLL_RETRY: Duration = Duration::from_secs(2);

/// Cadence at which this runnerd polls `/runner/reap-poll` for quarantined
/// containers whose lease lapsed on `caos-server`.
const REAP_POLL_INTERVAL: Duration = Duration::from_secs(1);

/// Maximum wait per reap attempt for a local slot still in `Preparing` or
/// `Running` to drain before retrying on the next `reap_poll` tick.
const REAP_SLOT_DRAIN_TIMEOUT: Duration = Duration::from_secs(5);

/// Bounded wall-clock timeout for non-run engine metadata/teardown CLI calls
/// (`info`, `rm -f`, `container inspect`) so a hung daemon or D-state teardown
/// kills the CLI child and frees the reap worker slot instead of wedging
/// `reap_poll_loop` forever.
const DOCKER_CMD_TIMEOUT: Duration = Duration::from_secs(15);

/// Bounded ring of container names already reaped on this `runnerd`, preventing
/// a delayed `poll` response or slow `docker pull` from spawning a container
/// after `/runner/reaped` was acknowledged.
const MAX_REAPED_TOMBSTONES: usize = 4096;

#[derive(Clone, Copy, PartialEq, Eq)]
enum LaunchStage {
    Preparing,
    Running,
}

struct ActiveLaunch {
    stage: LaunchStage,
    child_pid: Option<u32>,
    aborted: bool,
}

#[derive(Default)]
struct LaunchRegistry {
    active: HashMap<String, ActiveLaunch>,
    tombstoned: HashSet<String>,
    tombstone_order: VecDeque<String>,
}

impl LaunchRegistry {
    fn record_tombstone(&mut self, name: &str) {
        if self.tombstoned.insert(name.to_string()) {
            if self.tombstone_order.len() >= MAX_REAPED_TOMBSTONES {
                if let Some(oldest) = self.tombstone_order.pop_front() {
                    self.tombstoned.remove(&oldest);
                }
            }
            self.tombstone_order.push_back(name.to_string());
        }
    }
}

fn kill_process(pid: u32) {
    extern "C" {
        fn kill(pid: i32, sig: std::ffi::c_int) -> std::ffi::c_int;
    }
    const SIGKILL: std::ffi::c_int = 9;
    if let Ok(raw_pid) = i32::try_from(pid) {
        if raw_pid > 0 {
            unsafe {
                let _ = kill(raw_pid, SIGKILL);
            }
        }
    }
}

fn kill_process_group(pid: u32) {
    extern "C" {
        fn kill(pid: i32, sig: std::ffi::c_int) -> std::ffi::c_int;
    }
    const SIGKILL: std::ffi::c_int = 9;
    if let Ok(raw_pid) = i32::try_from(pid) {
        if raw_pid > 0 {
            unsafe {
                let _ = kill(-raw_pid, SIGKILL);
                let _ = kill(raw_pid, SIGKILL);
            }
        }
    }
}

fn run_command_with_timeout(
    bin: &str,
    base_args: &[String],
    extra_args: &[&str],
    timeout: Duration,
) -> std::io::Result<Output> {
    let mut child = Command::new(bin)
        .args(base_args)
        .args(extra_args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .process_group(0)
        .spawn()?;
    let pid = child.id();
    let deadline = Instant::now() + timeout;
    let status: ExitStatus = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        let now = Instant::now();
        if now >= deadline {
            kill_process_group(pid);
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!("{bin} {} timed out after {timeout:?}", extra_args.join(" ")),
            ));
        }
        std::thread::sleep(
            deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(10)),
        );
    };
    let mut stdout = Vec::new();
    let mut stderr = Vec::new();
    if let Some(mut out) = child.stdout.take() {
        let _ = out.read_to_end(&mut stdout);
    }
    if let Some(mut err) = child.stderr.take() {
        let _ = err.read_to_end(&mut stderr);
    }
    Ok(Output {
        status,
        stdout,
        stderr,
    })
}

struct Config {
    server_url: String,
    /// Stable engine-scoped identifier reported on `/runner/poll`,
    /// `/runner/reap-poll`, `/runner/reaped`, and `CAOS_RUNNERD_ID`. Derived
    /// from `CAOS_RUNNERD_ID` -> Docker `{{.ID}}` / Podman
    /// `{{.Host.Hostname}}|{{.Store.GraphRoot}}` (+ machine anchor) -> randomized
    /// host fallback so two machines never collide on `"unknown"`/`"localhost"`
    /// and a restarted `runnerd` on the same engine reaps orphans immediately.
    runnerd_id: String,
    /// Address (host:port) of a redis a worker may use for its OWN caching,
    /// injected as `CAOS_WORKER_REDIS_ADDR` into every worker container. This
    /// is a courtesy, not a contract: unset means no worker is offered one, so
    /// a worker must treat its absence as "no cache available" and still do the
    /// work, never as a reason to fail.
    worker_redis_addr: Option<String>,
    token: Option<String>,
    /// Args this runner REQUIRES a job to carry, name → git blob oid of the
    /// value, from `CAOS_RUNNER_REQUIRE` (`name=value` pairs, whitespace or
    /// comma separated). Empty for the generic pool.
    ///
    /// The server's rendezvous is symmetric: this says which jobs the runner
    /// will accept, and a job's own `required*` args say which runners it will
    /// accept. So a dedicated pool needs BOTH halves — this process requiring
    /// a pool arg, and the job carrying it — and neither alone changes
    /// anything: a runner requiring it simply never matches ordinary work,
    /// which is the point.
    required: std::collections::BTreeMap<String, String>,
    /// Whether this runnerd honors `CAOS_GRANT_VOLUMES` at all: true exactly
    /// when it is the nix runner (`grants_volumes`). Derived from
    /// `required` rather than configured beside it, so the two cannot disagree
    /// — a runner that grants volumes is one the server only ever hands jobs
    /// that asked for them.
    volumes: bool,
    slots: u32,
    network: String,
    docker_bin: String,
    /// Global args inserted *before* the `run` subcommand — e.g.
    /// `--remote --url unix://…` so an INNER runnerd delegates to an outer
    /// engine's API socket (the sibling/socket-delegation backend,
    /// design/cargo-workers.md phase 4) instead of running a nested runtime.
    docker_args: Vec<String>,
    docker_cmd_timeout: Duration,
    slot_drain_timeout: Duration,
    /// The engine socket this runnerd can grant. It is bind-mounted only into
    /// worker containers whose IMAGE asks for it (`SOCKET_GRANT_ENV` in the
    /// image's own config env) — the socket is root-equivalent over this
    /// engine, so it is a per-image grant, declared by the image the same way
    /// `CAOS_WORKER_UID=0` declares its root grant. Unset here means no worker
    /// can be granted it at all, whatever the image claims.
    socket: Option<String>,
    /// Memo for `image_grants`: image ref -> what it declared. Refs are
    /// content-addressed, so a cached answer cannot go stale, and the same
    /// handful of images run over and over.
    grants: Mutex<HashMap<String, ImageGrants>>,
    /// Coordinates active slot launches (`Preparing` / `Running`) with
    /// `confirm_container_gone` so `"No such container"` during a cold
    /// `docker pull` never reports `/runner/reaped` and then spawns `docker run`.
    launches: (Mutex<LaunchRegistry>, Condvar),
}

/// What an image asks for in its own config env. Both are read from the IMAGE,
/// never from a job or its args, so a caller cannot talk its way into either —
/// only the image's author can, and an image is content-addressed.
#[derive(Clone, Default)]
struct ImageGrants {
    /// `CAOS_GRANT_ENGINE_SOCKET=1`.
    socket: bool,
    /// `CAOS_GRANT_VOLUMES=<abs path> [<abs path>…]` — mountpoints this image
    /// wants backed by persistent named volumes.
    ///
    /// NOT EXCLUSIVE, and that is the whole design rather than an omission.
    /// What lands in them — a nix store, a git object database — is
    /// content-addressed and safe for concurrent writers, so several workers
    /// share one volume rather than queueing for it. The one thing that is NOT
    /// safe that way is redis, which is why a dev stack points at an existing
    /// redis instead of running its own on a shared directory: two servers on
    /// one dbdir both start, neither locks, and they interleave one AOF between
    /// two disagreeing datasets (measured).
    ///
    /// The image names PATHS; runnerd names the volumes. So an image cannot
    /// address another deployment's storage, and nothing about the host's
    /// filesystem layout has to reach a worker.
    volumes: Vec<String>,
    /// `CAOS_GRANT_DEVICES=<abs path> [<abs path>…]` — device nodes to pass
    /// through. Validated like a mountpoint; runnerd decides nothing about what
    /// they are, only that the image asked by absolute traversal-free path.
    devices: Vec<String>,
    /// `CAOS_GRANT_SYS_ADMIN=1` — add CAP_SYS_ADMIN.
    ///
    /// Asked for by exactly one thing: an image that mounts a persistent store
    /// over its own with `mount --bind`. Nothing else can do that job. A
    /// volume and a container's overlay are different filesystems (measured:
    /// device 178 against 37), so `rename` and `renameat2(RENAME_EXCHANGE)` are
    /// both EXDEV, and a symlink swap cannot be atomic — the `ln` that would
    /// make it has its ELF interpreter under the very path being replaced, so
    /// it cannot even start once the old one is gone.
    ///
    /// SMALLER THAN IT SOUNDS, in this company. It is CAP_SYS_ADMIN inside the
    /// container's user namespace, and the image that asks for it already holds
    /// the engine socket, which is root-equivalent on the HOST. This does not
    /// widen what that image can reach; it lets it arrange its own filesystem.
    sys_admin: bool,
}

/// The volume backing `path` for this deployment. Derived, never taken from the
/// image: a mountpoint is a claim about the container's own filesystem, which is
/// safe for an image to make, while a volume NAME is a claim about shared
/// storage, which is not.
fn volume_name(path: &str) -> String {
    let slug: String = path
        .trim_matches('/')
        .chars()
        .map(|c| if c.is_ascii_alphanumeric() { c } else { '-' })
        .collect();
    format!("caos-vol-{slug}")
}

/// Is this a mountpoint an image may ask for? Absolute, no traversal, no room
/// for a second `-v` argument to hide in.
fn valid_mountpoint(path: &str) -> bool {
    path.starts_with('/')
        && path.len() > 1
        && !path.contains("..")
        && !path.contains(char::is_whitespace)
        && !path.contains(':')
}

fn env_or(key: &str, default: &str) -> String {
    std::env::var(key).unwrap_or_else(|_| default.to_string())
}

/// Install handlers so the process terminates on `SIGINT`/`SIGTERM` — as PID 1
/// in a container the kernel applies no default disposition, so without these
/// `docker stop` would hang until the 10s `SIGKILL`.
fn install_termination_handlers() {
    extern "C" fn terminate(_signum: std::ffi::c_int) {
        unsafe { exit_now(0) }
    }
    extern "C" {
        fn signal(signum: std::ffi::c_int, handler: extern "C" fn(std::ffi::c_int)) -> usize;
        #[link_name = "_exit"]
        fn exit_now(code: std::ffi::c_int) -> !;
    }
    const SIGINT: std::ffi::c_int = 2;
    const SIGTERM: std::ffi::c_int = 15;
    unsafe {
        signal(SIGINT, terminate);
        signal(SIGTERM, terminate);
    }
}

/// Resolve the server URL's host to an ADDRESS, once, and hand that on.
///
/// A name costs about a second per lookup inside a worker's netns — the
/// container resolver is asked for each search-domain permutation, A and AAAA —
/// and git makes roughly ten lookups per operation. Measured from a worker:
/// `git ls-remote http://caos-server` 10022ms, the same by address 50ms, and a
/// single `curl` 1046ms against 41ms. Every worker pays that on every push and
/// every fetch, so it is the largest fixed cost in a test job.
///
/// Resolved HERE because this is the one place it can be paid once: runnerd
/// outlives every worker, and hands the result to all of them. It also fixes
/// runnerd's own long-polling, which would otherwise pay a lookup per poll.
///
/// IPv4 by preference — the AAAA half is what makes these lookups slow, and a
/// v6 literal would need bracketing in the URL. An unresolvable name is left
/// exactly as it was: this is a shortcut, never the thing that decides whether
/// the server is reachable.
fn as_address(url: &str) -> String {
    use std::net::ToSocketAddrs;
    let resolved = (|| {
        let (scheme, rest) = url.split_once("://")?;
        let (hostport, path) = match rest.find('/') {
            Some(i) => (&rest[..i], &rest[i..]),
            None => (rest, ""),
        };
        let (host, port_text) = match hostport.rsplit_once(':') {
            Some((h, p)) if !p.is_empty() && p.chars().all(|c| c.is_ascii_digit()) => (h, Some(p)),
            _ => (hostport, None),
        };
        if host.parse::<std::net::IpAddr>().is_ok() {
            return None;
        }
        let port: u16 = port_text.and_then(|p| p.parse().ok()).unwrap_or(80);
        let ip = (host, port)
            .to_socket_addrs()
            .ok()?
            .find(|a| a.is_ipv4())?
            .ip();
        Some(match port_text {
            Some(p) => format!("{scheme}://{ip}:{p}{path}"),
            None => format!("{scheme}://{ip}{path}"),
        })
    })();
    match resolved {
        Some(addr) => {
            eprintln!("caos-runnerd: serving workers {url} as {addr}");
            addr
        }
        None => url.to_string(),
    }
}

fn main() {
    install_termination_handlers();
    let required = required_args(&env_or("CAOS_RUNNER_REQUIRE", ""));
    let volumes = grants_volumes(&required);
    let docker_bin = env_or("CAOS_DOCKER_BIN", "docker");
    let docker_args: Vec<String> = std::env::var("CAOS_DOCKER_ARGS")
        .unwrap_or_default()
        .split_whitespace()
        .map(str::to_string)
        .collect();
    let role = std::env::var("CAOS_RUNNERD_ROLE").ok();
    let runnerd_id = resolve_runnerd_id(&docker_bin, &docker_args, role.as_deref(), &required);
    let config = Arc::new(Config {
        server_url: as_address(&env_or("CAOS_SERVER_URL", "http://caos-server")),
        runnerd_id,
        worker_redis_addr: std::env::var("CAOS_WORKER_REDIS_ADDR")
            .ok()
            .filter(|s| !s.is_empty()),
        token: std::env::var("CAOS_RUNNER_TOKEN")
            .ok()
            .filter(|t| !t.is_empty()),
        slots: env_or("CAOS_RUNNER_SLOTS", "8").parse().unwrap_or(8),
        network: env_or("CAOS_DOCKER_NETWORK", "caos-net"),
        docker_bin,
        docker_args,
        docker_cmd_timeout: DOCKER_CMD_TIMEOUT,
        slot_drain_timeout: REAP_SLOT_DRAIN_TIMEOUT,
        grants: Mutex::new(HashMap::new()),
        launches: (Mutex::new(LaunchRegistry::default()), Condvar::new()),
        socket: std::env::var("CAOS_RUNNER_SOCKET")
            .ok()
            .filter(|s| !s.is_empty()),
        required,
        volumes,
    });
    // The required set is part of this line because it is what decides which
    // jobs this process can ever see, and `stack/serve` greps this line to know
    // runnerd is up.
    eprintln!(
        "caos-runnerd: {} slots, server {}, network {}, requiring {:?}, {}",
        config.slots,
        config.server_url,
        config.network,
        config.required,
        if config.volumes {
            "granting persistent volumes (the nix runner)"
        } else {
            "granting no persistent volumes"
        }
    );
    reap_leftovers(&config);
    {
        let config = Arc::clone(&config);
        std::thread::spawn(move || reap_poll_loop(&config));
    }
    let mut threads = Vec::new();
    for slot in 1..config.slots {
        let config = Arc::clone(&config);
        threads.push(std::thread::spawn(move || slot_loop(&config, slot)));
    }
    slot_loop(&config, 0);
}

fn register_claimed_launch(config: &Config, name: &str) -> bool {
    let mut reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
    if reg.tombstoned.contains(name) {
        return false;
    }
    reg.active.entry(name.to_string()).or_insert(ActiveLaunch {
        stage: LaunchStage::Preparing,
        child_pid: None,
        aborted: false,
    });
    true
}

fn is_launch_aborted(config: &Config, name: &str) -> bool {
    let reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
    reg.tombstoned.contains(name) || reg.active.get(name).is_some_and(|e| e.aborted)
}

struct LaunchGuard<'a> {
    config: &'a Config,
    name: String,
}

impl<'a> LaunchGuard<'a> {
    fn acquire(config: &'a Config, name: &str) -> Option<Self> {
        let mut reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
        if reg.tombstoned.contains(name) || reg.active.get(name).is_some_and(|e| e.aborted) {
            if reg.active.remove(name).is_some() {
                config.launches.1.notify_all();
            }
            return None;
        }
        reg.active.entry(name.to_string()).or_insert(ActiveLaunch {
            stage: LaunchStage::Preparing,
            child_pid: None,
            aborted: false,
        });
        Some(LaunchGuard {
            config,
            name: name.to_string(),
        })
    }
}

impl Drop for LaunchGuard<'_> {
    fn drop(&mut self) {
        let mut reg = self
            .config
            .launches
            .0
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        reg.active.remove(&self.name);
        self.config.launches.1.notify_all();
    }
}

fn run_docker_for_launch(
    config: &Config,
    launch_name: &str,
    args: &[&str],
) -> std::io::Result<std::process::Output> {
    if is_launch_aborted(config, launch_name) {
        return Err(std::io::Error::new(
            std::io::ErrorKind::Interrupted,
            "launch aborted by reap order",
        ));
    }
    let child = Command::new(&config.docker_bin)
        .args(&config.docker_args)
        .args(args)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()?;
    let pid = child.id();
    {
        let mut reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
        let aborted = reg.tombstoned.contains(launch_name)
            || reg.active.get(launch_name).is_some_and(|e| e.aborted);
        if let Some(entry) = reg.active.get_mut(launch_name) {
            entry.child_pid = Some(pid);
        }
        if aborted {
            kill_process(pid);
        }
    }
    let out = child.wait_with_output();
    {
        let mut reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(entry) = reg.active.get_mut(launch_name) {
            if entry.child_pid == Some(pid) {
                entry.child_pid = None;
            }
        }
    }
    out
}

/// Does this image ASK for the engine socket (`SOCKET_GRANT_ENV` in its config
/// env)? Read from the image itself, not from the job or its args, so a caller
/// cannot talk its way into the grant — only the image's author can, and the
/// image is content-addressed.
///
/// `image inspect` needs the image present, and `run` is what normally pulls
/// it, so a miss pulls first. Both answers are memoized per ref: a wrong
/// answer here is a silent loss of containment, so the failure mode is chosen
/// deliberately — anything that goes wrong reads as "no grant".
/// Returns `None` if `launch_name` was tombstoned/reaped mid-pull so neither
/// `docker run` nor the `config.grants` memo is touched.
fn image_grants(config: &Config, launch_name: &str, image_ref: &str) -> Option<ImageGrants> {
    if is_launch_aborted(config, launch_name) {
        return None;
    }
    if let Some(known) = config.grants.lock().expect("grant memo").get(image_ref) {
        return Some(known.clone());
    }
    let inspect = |args: &[&str]| run_docker_for_launch(config, launch_name, args);
    let mut out = inspect(&[
        "image",
        "inspect",
        "--format",
        "{{range .Config.Env}}{{println .}}{{end}}",
        image_ref,
    ]);
    if !matches!(&out, Ok(o) if o.status.success()) {
        if is_launch_aborted(config, launch_name) {
            return None;
        }
        // Not pulled yet: `run` would have fetched it, so fetch it here.
        let _ = inspect(&["pull", image_ref]);
        if is_launch_aborted(config, launch_name) {
            return None;
        }
        out = inspect(&[
            "image",
            "inspect",
            "--format",
            "{{range .Config.Env}}{{println .}}{{end}}",
            image_ref,
        ]);
    }
    if is_launch_aborted(config, launch_name) {
        return None;
    }
    let mut grants = ImageGrants::default();
    match &out {
        Ok(o) if o.status.success() => {
            for line in String::from_utf8_lossy(&o.stdout).lines() {
                let line = line.trim();
                if line == format!("{SOCKET_GRANT_ENV}=1") {
                    grants.socket = true;
                } else if line == format!("{SYS_ADMIN_GRANT_ENV}=1") {
                    grants.sys_admin = true;
                } else if let Some(list) = line.strip_prefix(&format!("{DEVICE_GRANT_ENV}=")) {
                    for path in list.split_whitespace() {
                        if valid_mountpoint(path) {
                            grants.devices.push(path.to_string());
                        } else {
                            eprintln!("caos-runnerd: {image_ref} asks for device {path:?}, which is not an absolute traversal-free path; ignoring it");
                        }
                    }
                } else if let Some(list) = line.strip_prefix(&format!("{VOLUME_GRANT_ENV}=")) {
                    for path in list.split_whitespace() {
                        if valid_mountpoint(path) {
                            grants.volumes.push(path.to_string());
                        } else {
                            eprintln!(
                                "caos-runnerd: {image_ref} asks for mountpoint {path:?}, \
                                 which is not an absolute traversal-free path; ignoring it"
                            );
                        }
                    }
                }
            }
        }
        // The wrong answer here is a silent loss of containment, so anything
        // that goes wrong reads as "nothing granted".
        _ => eprintln!("caos-runnerd: cannot inspect {image_ref}; granting it nothing"),
    }
    if grants.socket {
        eprintln!("caos-runnerd: {image_ref} declares {SOCKET_GRANT_ENV}; granting engine socket");
    }
    if !grants.volumes.is_empty() {
        eprintln!(
            "caos-runnerd: {image_ref} declares {VOLUME_GRANT_ENV}={} (granted by the nix runner only)",
            grants.volumes.join(" ")
        );
    }
    config
        .grants
        .lock()
        .expect("grant memo")
        .insert(image_ref.to_string(), grants.clone());
    Some(grants)
}

/// One slot: poll for a job, run its container, wait for the container to die,
/// poll again. The container (a warm runner) may serve many jobs before dying;
/// this slot stays parked on `wait` the whole time — one poll per slot lineage.
fn slot_loop(config: &Config, slot: u32) {
    loop {
        match poll(config) {
            Ok(Some(job)) => run_container(config, slot, &job),
            Ok(None) => {} // idle (or evicted, which we ignore): poll again
            Err(e) => {
                eprintln!("runnerd slot {slot}: poll failed: {e}");
                std::thread::sleep(POLL_RETRY);
            }
        }
    }
}

/// A claimed job: the fields runnerd itself needs, plus the payload verbatim to
/// hand the container. (`req` is the wire field name; its value is the ArgTree
/// hash.)
struct Job {
    arg_tree: String,
    nonce: String,
    epoch: u64,
    image_ref: String,
    payload: String,
}

/// A git blob's object id: sha1 over `blob <len>\0` then the content. The
/// server's rendezvous compares OIDS, and a job's arg value reaches it as the
/// blob of that value — so a runner requiring `required-nix=true` has to
/// name the same object the ArgTree does, not the string.
fn blob_oid(value: &str) -> String {
    use sha1::{Digest, Sha1};
    let mut hasher = Sha1::new();
    hasher.update(format!("blob {}\0", value.len()).as_bytes());
    hasher.update(value.as_bytes());
    hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Parse `CAOS_RUNNER_REQUIRE` — `name=value` pairs, whitespace or comma
/// separated — into the required set. A pair with no `=`, or an empty name, is
/// dropped with a warning rather than failing the process: a runner that starts
/// and matches nothing is far easier to diagnose than one that does not start.
fn required_args(spec: &str) -> std::collections::BTreeMap<String, String> {
    let mut out = std::collections::BTreeMap::new();
    for pair in spec.split([' ', '\t', '\n', ',']).filter(|s| !s.is_empty()) {
        match pair.split_once('=') {
            Some((name, value)) if !name.is_empty() => {
                out.insert(name.to_string(), blob_oid(value));
            }
            _ => eprintln!("caos-runnerd: ignoring malformed CAOS_RUNNER_REQUIRE entry {pair:?}"),
        }
    }
    out
}

/// Is a runnerd with this required set the nix runner — the one runner that
/// grants persistent volumes? Exactly when it requires
/// `required-nix=true`: the server then hands it ONLY jobs carrying that
/// arg, and no other runner gets those jobs, so "this runner grants volumes"
/// and "this job asked for them" are the same statement.
fn grants_volumes(required: &std::collections::BTreeMap<String, String>) -> bool {
    required.get(caos_world::REQUIRED_NIX_ARG) == Some(&blob_oid(caos_world::REQUIRED_NIX_VALUE))
}

/// One long-poll. `Some(job)` to run; `None` on idle/evicted.
fn poll(config: &Config) -> Result<Option<Job>, String> {
    let body = serde_json::json!({
        "required": config.required,
        "lineage": [],
        "runnerd_id": config.runnerd_id,
        "ttl_ms": POLL_TTL.as_millis() as u64,
    });
    let url = format!("{}/runner/poll", config.server_url.trim_end_matches('/'));
    let mut req = minreq::post(&url)
        .with_header("content-type", "application/json")
        .with_timeout(POLL_TTL.as_secs() + 15)
        .with_body(body.to_string());
    if let Some(token) = &config.token {
        req = req.with_header("Authorization", format!("Bearer {token}"));
    }
    let resp = req.send().map_err(|e| format!("POST {url}: {e}"))?;
    if resp.status_code != 200 {
        return Err(format!(
            "poll failed ({}): {}",
            resp.status_code,
            resp.as_str().unwrap_or("")
        ));
    }
    let v: serde_json::Value = serde_json::from_str(resp.as_str().unwrap_or(""))
        .map_err(|e| format!("invalid poll reply: {e}"))?;
    let Some(job) = v.get("job").filter(|j| j.is_object()) else {
        return Ok(None);
    };
    let field = |k: &str| job[k].as_str().unwrap_or_default().to_string();
    let parsed = Job {
        arg_tree: field("req"),
        nonce: field("nonce"),
        epoch: job
            .get("epoch")
            .and_then(serde_json::Value::as_u64)
            .unwrap_or(1),
        image_ref: field("image_ref"),
        payload: job.to_string(),
    };
    if parsed.arg_tree.is_empty() || parsed.nonce.is_empty() || parsed.image_ref.is_empty() {
        return Err(format!(
            "job missing req/nonce/image_ref: {}",
            parsed.payload
        ));
    }
    let container_name = format!("caos-worker-{}", parsed.nonce);
    if !register_claimed_launch(config, &container_name) {
        eprintln!(
            "caos-runnerd: dropping pre-reaped job {} ({container_name})",
            parsed.arg_tree
        );
        return Ok(None);
    }
    Ok(Some(parsed))
}

/// Run the job's container and wait it out. The container posts its own
/// results; we only backstop a crash — nonzero exit means it may never have
/// reported, so post a failure with the captured log (410 if it did report).
///
/// Deliberately NOT `--rm`: an *attached* `docker run --rm` waits with
/// `condition=removed`, i.e. `POST /containers/<id>/wait?condition=removed`,
/// and podman's compat handler spins a core on that call for as long as the
/// container is stopped-but-not-yet-removed. Podman also loses auto-removals
/// outright (containers sit in `Exited` with `AutoRemove=true` forever), which
/// turns that spin into a permanent one. So we take exit-wait only — which the
/// engine answers from an event, not a poll — and delete the container
/// ourselves afterwards.
fn run_container(config: &Config, slot: u32, job: &Job) {
    let name = format!("caos-worker-{}", job.nonce);
    let Some(launch_guard) = LaunchGuard::acquire(config, &name) else {
        eprintln!(
            "runnerd slot {slot}: arg_tree {} ({name}) aborted before launch by reap order",
            job.arg_tree
        );
        return;
    };
    eprintln!(
        "runnerd slot {slot}: arg_tree {} -> container ({})",
        job.arg_tree, job.image_ref
    );
    let mut command = Command::new(&config.docker_bin);
    command
        .args(&config.docker_args) // global flags (e.g. --remote --url …) precede `run`
        .arg("run")
        .args(["--name", &name])
        // Our mark for the crash reaper — see `reap_leftovers`. Scoped to this
        // runnerd, because an INNER runnerd delegating to the outer engine
        // (`--remote --url …`) shares a container namespace with the outer one,
        // and must not sweep its siblings' containers.
        .args(["--label", &format!("{OWNER_LABEL}={}", owner_id())])
        .args(["--network", &config.network])
        // The log reaches us through the attach stream (`output()` below), so
        // the engine's own copy is a second one nobody reads: conmon wrote it to
        // the store's disk at ~19 MB/s in a suite run, fsyncing as it went, on
        // the volume whose fsync latency is what every container start waits on.
        .args(["--log-driver", "none"]);
    // One inspect answers both grants, memoized together; returns `None` if a
    // reap order arrived while pulling the image.
    let Some(grants) = image_grants(config, &name, &job.image_ref) else {
        eprintln!(
            "runnerd slot {slot}: arg_tree {} ({name}) aborted during image pull by reap order",
            job.arg_tree
        );
        return;
    };
    if let Some(sock) = &config.socket {
        if grants.socket {
            // Hand THIS worker the engine socket so its own inner runnerd can
            // delegate sibling containers to this engine (phase 4). Bind it at
            // a fixed in-container path and advertise that path, so a worker
            // that only TALKS to the engine never needs to know the host
            // socket's location.
            //
            // …and the host location too, for the one worker that cannot use
            // the fixed path: a bind mount's source is resolved on the HOST, so
            // a worker CREATING a container that itself needs the engine can
            // only name the socket as the host sees it. That is how a shared
            // test stack gets started as a detached sibling
            // (design/faster-tests.md).
            //
            // Not a second grant, and not a wider one: it sits inside the same
            // per-image gate, and a holder of this socket can already read the
            // host path straight out of the engine by inspecting itself. This
            // hands it over rather than making it do the archaeology.
            command
                .args(["-v", &format!("{sock}:{ENGINE_SOCKET_PATH}")])
                .args(["-e", &format!("CAOS_ENGINE_SOCKET={ENGINE_SOCKET_PATH}")])
                .args(["-e", &format!("CAOS_ENGINE_SOCKET_HOST={sock}")]);
        }
    }
    // Persistent storage the image asked for. Named volumes rather than bind
    // mounts, deliberately: the engine owns the name, so nothing about the
    // host's filesystem has to be known by — or reach — a worker. It also seeds
    // itself, because mounting a FRESH named volume over a path that has content
    // in the image copies that content in (verified), which is what lets a nix
    // store survive here without any bootstrap step.
    if grants.sys_admin {
        command.args(["--cap-add", "SYS_ADMIN"]);
        // A nested container engine needs more than the capability: pivot_root
        // and keyctl are blocked by the default seccomp profile even with
        // SYS_ADMIN, so crun dies with "OCI permission denied" before the
        // container starts. Unconfined is the standard answer for a container
        // that runs its own engine — and this grant already implies that trust.
        command.args(["--security-opt", "seccomp=unconfined"]);
        // Same story one layer up: on hosts with AppArmor (Ubuntu's docker
        // ships the `docker-default` profile) `mount` is denied regardless of
        // the capability, so the bind over /nix fails with EPERM. Docker
        // Desktop and OrbStack have no AppArmor, which is why this only bites
        // on a Linux box.
        command.args(["--security-opt", "apparmor=unconfined"]);
    }
    for dev in &grants.devices {
        command.args(["--device", dev]);
    }
    // Only by the nix runner (`grants_volumes`). Anywhere else an image's
    // request is refused rather than half-honored: these volumes are THIS
    // host's storage, and a job that needs them has to say so with
    // `--required-nix=true` so it is routed to the host that has them.
    // The worker sees the mountpoints absent, and says what it is missing.
    if config.volumes {
        for path in &grants.volumes {
            command.args(["-v", &format!("{}:{path}", volume_name(path))]);
        }
    } else if !grants.volumes.is_empty() {
        eprintln!(
            "runnerd slot {slot}: {} declares {VOLUME_GRANT_ENV}={}, but this runner is not \
             the nix runner; granting none (the job must carry --{}={})",
            job.image_ref,
            grants.volumes.join(" "),
            caos_world::REQUIRED_NIX_ARG,
            caos_world::REQUIRED_NIX_VALUE,
        );
    }
    // A worker's own scratch cache, when this deployment offers one. Passed
    // only when set, so an unset address reaches the worker as an ABSENT env
    // var rather than an empty one it might dial.
    if let Some(addr) = &config.worker_redis_addr {
        command.args(["-e", &format!("CAOS_WORKER_REDIS_ADDR={addr}")]);
    }
    command
        .args(["-e", &format!("CAOS_SERVER_URL={}", config.server_url)])
        .args(["-e", &format!("CAOS_RUNNERD_ID={}", config.runnerd_id)])
        .args(["-e", &format!("CAOS_CONTAINER_NAME={name}")])
        .args(["--entrypoint", CAOS_BIN])
        .arg(&job.image_ref)
        .arg("runner")
        .arg(format!("--job={}", job.payload))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    {
        let mut reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
        if reg.tombstoned.contains(&name) || reg.active.get(&name).is_some_and(|e| e.aborted) {
            return;
        }
        if let Some(entry) = reg.active.get_mut(&name) {
            entry.stage = LaunchStage::Running;
        }
    }
    let out = match command.spawn() {
        Ok(child) => {
            let pid = child.id();
            {
                let mut reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
                let aborted = reg.tombstoned.contains(&name)
                    || reg.active.get(&name).is_some_and(|e| e.aborted);
                if let Some(entry) = reg.active.get_mut(&name) {
                    entry.child_pid = Some(pid);
                }
                if aborted {
                    kill_process(pid);
                }
            }
            let waited = child.wait_with_output();
            {
                let mut reg = config.launches.0.lock().unwrap_or_else(|p| p.into_inner());
                if let Some(entry) = reg.active.get_mut(&name) {
                    if entry.child_pid == Some(pid) {
                        entry.child_pid = None;
                    }
                }
            }
            waited
        }
        Err(e) => Err(e),
    };
    // Delete it ourselves, now that we hold its exit status and its log. A
    // plain `rm -f` is one DELETE the engine answers synchronously — none of
    // the auto-remove machinery, and nothing polls.
    remove_container(config, &name);
    let was_reaped = is_launch_aborted(config, &name);
    drop(launch_guard);
    if was_reaped {
        return;
    }
    let failure = match out {
        Ok(out) => {
            // Relay the container's log (the runner relays its workers' output
            // to its stderr) so it survives the container's removal.
            eprint!("{}", String::from_utf8_lossy(&out.stderr));
            if out.status.success() {
                None
            } else {
                Some((
                    format!("worker container exited with {}", out.status),
                    String::from_utf8_lossy(&out.stderr).into_owned(),
                ))
            }
        }
        Err(e) => Some((format!("running {}: {e}", config.docker_bin), String::new())),
    };
    if let Some((error, log)) = failure {
        eprintln!("runnerd slot {slot}: arg_tree {}: {error}", job.arg_tree);
        if let Err(e) = post_failure(config, job, &error, &log) {
            eprintln!("runnerd slot {slot}: reporting failure: {e}");
        }
    }
}

/// Delete one worker container. Best-effort and quiet: a container that is
/// already gone is the normal case for the reaper, and a removal that fails is
/// a leaked container, not a failed job — the job's result is already settled
/// by the time we get here.
fn remove_container(config: &Config, name_or_id: &str) {
    let out = run_command_with_timeout(
        &config.docker_bin,
        &config.docker_args,
        &["rm", "-f", name_or_id],
        config.docker_cmd_timeout,
    );
    match out {
        Ok(o) if o.status.success() => {}
        Ok(o) => eprintln!(
            "caos-runnerd: removing {name_or_id}: {}",
            String::from_utf8_lossy(&o.stderr).trim()
        ),
        Err(e) => eprintln!("caos-runnerd: removing {name_or_id}: {e}"),
    }
}

/// Delete the exited worker containers this runnerd's predecessor left behind.
/// Without `--rm` the engine no longer cleans up after a runnerd that died
/// mid-run, so this is the replacement — run once at startup, before any slot
/// claims a job.
///
/// `status=exited` is load-bearing as well as safe: our own live workers are
/// still running, and so are any siblings that happen to share the label.
fn reap_leftovers(config: &Config) {
    let filter = format!("label={OWNER_LABEL}={}", owner_id());
    let out = run_command_with_timeout(
        &config.docker_bin,
        &config.docker_args,
        &[
            "ps",
            "-aq",
            "--filter",
            "status=exited",
            "--filter",
            &filter,
        ],
        config.docker_cmd_timeout,
    );
    let listed = match out {
        Ok(o) if o.status.success() => String::from_utf8_lossy(&o.stdout).into_owned(),
        Ok(o) => {
            eprintln!(
                "caos-runnerd: listing leftover containers: {}",
                String::from_utf8_lossy(&o.stderr).trim()
            );
            return;
        }
        Err(e) => {
            eprintln!("caos-runnerd: listing leftover containers: {e}");
            return;
        }
    };
    let ids: Vec<&str> = listed.split_whitespace().collect();
    if ids.is_empty() {
        return;
    }
    eprintln!("caos-runnerd: reaping {} leftover container(s)", ids.len());
    for id in ids {
        remove_container(config, id);
    }
}

/// The crash backstop: report a container that died without (necessarily)
/// posting. A 410 means it did post before dying — the job is settled.
fn post_failure(config: &Config, job: &Job, error: &str, log: &str) -> Result<(), String> {
    // Keep only the tail of a big log: the failure is usually at the end, and
    // the message lands in an error string a client will read.
    let tail: String = log
        .lines()
        .rev()
        .take(40)
        .collect::<Vec<_>>()
        .into_iter()
        .rev()
        .collect::<Vec<_>>()
        .join("\n");
    let body = serde_json::json!({
        "req": job.arg_tree,
        "nonce": job.nonce,
        "epoch": job.epoch,
        "ok": false,
        "error": error,
        "log": tail,
    });
    let url = format!("{}/runner/result", config.server_url.trim_end_matches('/'));
    let mut req = minreq::post(&url)
        .with_header("content-type", "application/json")
        .with_timeout(30)
        .with_body(body.to_string());
    if let Some(token) = &config.token {
        req = req.with_header("Authorization", format!("Bearer {token}"));
    }
    let resp = req.send().map_err(|e| format!("POST {url}: {e}"))?;
    match resp.status_code {
        200 | 410 => Ok(()),
        code => Err(format!(
            "result post failed ({code}): {}",
            resp.as_str().unwrap_or("")
        )),
    }
}

/// Whether a `docker rm -f <container>` or `docker container inspect` output
/// confirmed the container is absent on the engine (as opposed to a runtime
/// teardown failure such as `"docker-runc not found"` or an unreachable daemon).
fn rm_output_confirms_gone(success: bool, stderr: &str) -> bool {
    if success {
        return true;
    }
    let lower = stderr.to_ascii_lowercase();
    lower.contains("no such container") || lower.contains("no container with name or id")
}

/// Kill and remove a quarantined container (`docker rm -f`), returning `true`
/// once both any local `Preparing`/`Running` slot launch has drained AND the
/// engine confirms the container is dead or absent.
fn confirm_container_gone(config: &Config, name: &str) -> bool {
    let prep_deadline = Instant::now() + config.slot_drain_timeout;
    let still_running_in_slot = {
        let (lock, cvar) = &config.launches;
        let mut reg = lock.lock().unwrap_or_else(|p| p.into_inner());
        reg.record_tombstone(name);
        if let Some(entry) = reg.active.get_mut(name) {
            entry.aborted = true;
            if entry.stage == LaunchStage::Preparing {
                if let Some(pid) = entry.child_pid {
                    kill_process(pid);
                }
            }
        }
        while reg
            .active
            .get(name)
            .is_some_and(|e| e.stage == LaunchStage::Preparing)
        {
            if let Some(pid) = reg.active.get(name).and_then(|e| e.child_pid) {
                kill_process(pid);
            }
            let now = Instant::now();
            if now >= prep_deadline {
                return false;
            }
            let wait = prep_deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            let (next_reg, _) = cvar
                .wait_timeout(reg, wait)
                .unwrap_or_else(|p| p.into_inner());
            reg = next_reg;
        }
        reg.active.contains_key(name)
    };

    if still_running_in_slot {
        // First ask the container engine to kill & remove the container cleanly.
        // Only if `docker rm -f` succeeded OR confirmed the container absent on
        // the engine (pre-registration race) may we `SIGKILL` the `docker run`
        // CLI and drain the slot; on a transient daemon/teardown error we must
        // leave the CLI waiting so the slot stays occupied until the next reap
        // tick actually kills the container.
        if !docker_rm_confirms_gone(config, name) {
            return false;
        }
        let post_rm_deadline = Instant::now() + config.slot_drain_timeout;
        let (lock, cvar) = &config.launches;
        let mut reg = lock.lock().unwrap_or_else(|p| p.into_inner());
        while reg.active.contains_key(name) {
            if let Some(pid) = reg.active.get(name).and_then(|e| e.child_pid) {
                kill_process(pid);
            }
            let now = Instant::now();
            if now >= post_rm_deadline {
                return false;
            }
            let wait = post_rm_deadline
                .saturating_duration_since(now)
                .min(Duration::from_millis(100));
            let (next_reg, _) = cvar
                .wait_timeout(reg, wait)
                .unwrap_or_else(|p| p.into_inner());
            reg = next_reg;
        }
    }

    docker_rm_confirms_gone(config, name)
}

fn docker_rm_confirms_gone(config: &Config, name: &str) -> bool {
    let out = run_command_with_timeout(
        &config.docker_bin,
        &config.docker_args,
        &["rm", "-f", name],
        config.docker_cmd_timeout,
    );
    match out {
        Ok(o) => {
            let stderr = String::from_utf8_lossy(&o.stderr);
            if rm_output_confirms_gone(o.status.success(), &stderr) {
                return true;
            }
            // If `rm -f` exited nonzero without a clear "no such container"
            // message (e.g. a concurrent removal race), verify via `container
            // inspect` before treating the container as dead.
            if let Ok(insp) = run_command_with_timeout(
                &config.docker_bin,
                &config.docker_args,
                &["container", "inspect", "--format", "{{.Id}}", name],
                config.docker_cmd_timeout,
            ) {
                let insp_err = String::from_utf8_lossy(&insp.stderr);
                if !insp.status.success() && rm_output_confirms_gone(false, &insp_err) {
                    return true;
                }
            }
            eprintln!(
                "caos-runnerd: reaping quarantined {name} failed (will retry): {}",
                stderr.trim()
            );
            false
        }
        Err(e) => {
            eprintln!("caos-runnerd: reaping quarantined {name} failed (will retry): {e}");
            false
        }
    }
}

#[derive(Clone)]
struct ReapOrder {
    container: String,
    epoch: u64,
    tenure: Option<String>,
    nonce: Option<String>,
}

/// Non-blocking poll against `POST /runner/reap-poll` so `runnerd_last_seen`
/// stays fresh even when a background `docker rm -f` stalls in D-state I/O.
fn fetch_reap_orders(config: &Config) -> Result<Vec<ReapOrder>, String> {
    let poll_url = format!(
        "{}/runner/reap-poll",
        config.server_url.trim_end_matches('/')
    );
    let poll_body = serde_json::json!({ "runnerd_id": config.runnerd_id });
    let mut req = minreq::post(&poll_url)
        .with_header("content-type", "application/json")
        .with_timeout(10)
        .with_body(poll_body.to_string());
    if let Some(token) = &config.token {
        req = req.with_header("Authorization", format!("Bearer {token}"));
    }
    let resp = req.send().map_err(|e| format!("POST {poll_url}: {e}"))?;
    if resp.status_code != 200 {
        return Err(format!(
            "reap-poll failed ({}): {}",
            resp.status_code,
            resp.as_str().unwrap_or("")
        ));
    }
    let v: serde_json::Value = serde_json::from_str(resp.as_str().unwrap_or(""))
        .map_err(|e| format!("invalid reap-poll reply: {e}"))?;
    let Some(kills) = v["kills"].as_array() else {
        return Ok(Vec::new());
    };
    let mut orders = Vec::with_capacity(kills.len());
    for item in kills {
        let Some(container) = item["container"].as_str() else {
            continue;
        };
        let Some(epoch) = item["epoch"].as_u64() else {
            continue;
        };
        orders.push(ReapOrder {
            container: container.to_string(),
            epoch,
            tenure: item["tenure"].as_str().map(str::to_string),
            nonce: item["nonce"].as_str().map(str::to_string),
        });
    }
    Ok(orders)
}

fn execute_reap_order(config: &Config, order: ReapOrder) {
    if !confirm_container_gone(config, &order.container) {
        return;
    }
    let reaped_url = format!("{}/runner/reaped", config.server_url.trim_end_matches('/'));
    let mut ack = serde_json::json!({
        "runnerd_id": config.runnerd_id,
        "container": order.container,
        "epoch": order.epoch,
    });
    if let Some(tenure) = order.tenure {
        ack["tenure"] = serde_json::Value::String(tenure);
    }
    if let Some(nonce) = order.nonce {
        ack["nonce"] = serde_json::Value::String(nonce);
    }
    let mut ack_req = minreq::post(&reaped_url)
        .with_header("content-type", "application/json")
        .with_timeout(10)
        .with_body(ack.to_string());
    if let Some(token) = &config.token {
        ack_req = ack_req.with_header("Authorization", format!("Bearer {token}"));
    }
    match ack_req.send() {
        Ok(resp) if (200..300).contains(&resp.status_code) => {}
        Ok(resp) => eprintln!(
            "caos-runnerd: posting reaped confirmation for {} failed ({}): {}",
            ack["container"],
            resp.status_code,
            resp.as_str().unwrap_or("").trim()
        ),
        Err(e) => eprintln!(
            "caos-runnerd: posting reaped confirmation for {}: {e}",
            ack["container"]
        ),
    }
}

fn reap_poll_loop(config: &Arc<Config>) {
    let in_flight: Arc<Mutex<HashSet<(String, u64)>>> = Arc::new(Mutex::new(HashSet::new()));
    let max_concurrent = (config.slots as usize).saturating_add(4);
    loop {
        match fetch_reap_orders(config) {
            Ok(orders) => {
                for order in orders {
                    let key = (order.container.clone(), order.epoch);
                    {
                        let mut active = in_flight.lock().unwrap_or_else(|p| p.into_inner());
                        if active.contains(&key) || active.len() >= max_concurrent {
                            continue;
                        }
                        active.insert(key.clone());
                    }
                    let cfg = Arc::clone(config);
                    let active = Arc::clone(&in_flight);
                    std::thread::spawn(move || {
                        struct Guard {
                            set: Arc<Mutex<HashSet<(String, u64)>>>,
                            key: (String, u64),
                        }
                        impl Drop for Guard {
                            fn drop(&mut self) {
                                self.set
                                    .lock()
                                    .unwrap_or_else(|p| p.into_inner())
                                    .remove(&self.key);
                            }
                        }
                        let _guard = Guard { set: active, key };
                        execute_reap_order(&cfg, order);
                    });
                }
                std::thread::sleep(REAP_POLL_INTERVAL);
            }
            Err(e) => {
                eprintln!("caos-runnerd: {e}");
                std::thread::sleep(POLL_RETRY);
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::{
        daemon_scope, fallback_runnerd_id, grants_volumes, parse_engine_probe_output,
        required_args, rm_output_confirms_gone,
    };

    #[test]
    fn only_a_nix_runner_grants_volumes() {
        // A plain runnerd, here or on any other machine.
        assert!(!grants_volumes(&required_args("")));
        // A runner that requires something else entirely.
        assert!(!grants_volumes(&required_args("required-pool=x")));
        // The right name with the wrong value names a runner no job asks for.
        assert!(!grants_volumes(&required_args("required-nix=yes")));
        // The nix runner, alone or alongside another requirement.
        assert!(grants_volumes(&required_args("required-nix=true")));
        assert!(grants_volumes(&required_args(
            "required-pool=x,required-nix=true"
        )));
    }

    #[test]
    fn rm_output_distinguishes_absent_containers_from_engine_errors() {
        assert!(rm_output_confirms_gone(true, ""));
        assert!(rm_output_confirms_gone(
            false,
            "Error response from daemon: No such container: caos-worker-abc"
        ));
        assert!(rm_output_confirms_gone(
            false,
            "Error: no container with name or ID \"caos-worker-abc\" found: no such container"
        ));
        // Runtime teardown errors containing bare "not found" on a still-live
        // container MUST NOT be treated as confirmed kills!
        assert!(!rm_output_confirms_gone(
            false,
            "Error response from daemon: cannot stop container caos-worker-abc: executable file 'docker-runc' not found in $PATH"
        ));
        assert!(!rm_output_confirms_gone(
            false,
            "Error: OCI runtime error: unmount target not found while container still running"
        ));
        assert!(!rm_output_confirms_gone(
            false,
            "Cannot connect to the Docker daemon at unix:///var/run/docker.sock"
        ));
    }

    #[test]
    fn fallback_runnerd_id_never_collides_on_unknown_or_localhost() {
        let a = fallback_runnerd_id(None, 0x1234);
        let b = fallback_runnerd_id(Some("localhost\n"), 0x5678);
        assert_eq!(a, "host:host:0000000000001234");
        assert_eq!(b, "host:host:0000000000005678");
        assert_ne!(a, b);
    }

    #[test]
    fn pre_creation_pull_reap_and_live_run_reap_never_spawn_after_ack() {
        use super::{
            execute_reap_order, poll, random_u64, run_container, Config, LaunchRegistry, ReapOrder,
        };
        use std::collections::{BTreeMap, HashMap};
        use std::io::{Read, Write};
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!(
            "caos-runnerd-reap-test-{}-{:016x}",
            std::process::id(),
            random_u64()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _clean = CleanDir(dir.clone());

        // Compile a tiny standalone mock-docker binary with `rustc` so the test
        // works inside `std/cargo/bake.nix` (where `PATH` has `rustc` + `cc` +
        // `git` and NO `/bin/sh` or `sleep`).
        let mock_src = dir.join("mock_docker.rs");
        let mock_bin = dir.join("mock-docker");
        let log_file = dir.join("events.log");
        let run_pid_file = dir.join("live_run.pid");
        std::fs::write(
            &mock_src,
            r#"
use std::fs::OpenOptions;
use std::io::Write;
use std::path::PathBuf;
use std::time::Duration;

extern "C" {
    fn kill(pid: i32, sig: std::ffi::c_int) -> std::ffi::c_int;
}

fn append(path: &PathBuf, line: &str) {
    if let Ok(mut f) = OpenOptions::new().create(true).append(true).open(path) {
        let _ = writeln!(f, "{line}");
    }
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(&args[0]);
    let log = dir.join("events.log");
    let pid_file = dir.join("live_run.pid");
    let sub = &args[1..];
    match sub.first().map(String::as_str) {
        Some("image") => {
            let img = sub.last().map(String::as_str).unwrap_or("");
            if img.contains("fast") {
                println!("CAOS_GRANT_VOLUMES=/nix");
                std::process::exit(0);
            }
            eprintln!("Error: No such image: {img}");
            std::process::exit(1);
        }
        Some("pull") => {
            let img = sub.get(1).map(String::as_str).unwrap_or("");
            append(&log, &format!("PULL_START {img}"));
            std::thread::sleep(Duration::from_secs(4));
            append(&log, &format!("PULL_DONE {img}"));
            std::process::exit(0);
        }
        Some("run") => {
            let mut name = String::new();
            let mut i = 0;
            while i + 1 < sub.len() {
                if sub[i] == "--name" {
                    name = sub[i + 1].clone();
                    break;
                }
                i += 1;
            }
            append(&log, &format!("DOCKER_RUN {name}"));
            let _ = std::fs::write(&pid_file, format!("{}", std::process::id()));
            std::thread::sleep(Duration::from_secs(4));
            std::process::exit(0);
        }
        Some("rm") => {
            let name = sub.last().map(String::as_str).unwrap_or("");
            if name == "caos-worker-live-run" && pid_file.exists() {
                if let Ok(s) = std::fs::read_to_string(&pid_file) {
                    if let Ok(pid) = s.trim().parse::<i32>() {
                        unsafe {
                            let _ = kill(pid, 9);
                        }
                    }
                }
                let _ = std::fs::remove_file(&pid_file);
                append(&log, &format!("RM_KILLED {name}"));
                std::process::exit(0);
            }
            append(&log, &format!("RM_NOSUCH {name}"));
            eprintln!("Error response from daemon: No such container: {name}");
            std::process::exit(1);
        }
        _ => std::process::exit(0),
    }
}
"#,
        )
        .unwrap();

        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let compile = std::process::Command::new(rustc)
            .arg(&mock_src)
            .arg("-O")
            .arg("-o")
            .arg(&mock_bin)
            .output()
            .expect("invoke rustc for mock-docker");
        assert!(
            compile.status.success(),
            "compiling mock-docker failed: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let server_events: Arc<Mutex<Vec<String>>> = Arc::new(Mutex::new(Vec::new()));
        let poll_queue: Arc<Mutex<std::collections::VecDeque<serde_json::Value>>> =
            Arc::new(Mutex::new(std::collections::VecDeque::from([
                serde_json::json!({
                    "job": {
                        "req": "1111111111111111111111111111111111111111",
                        "nonce": "pull-race",
                        "image_ref": "test/slow-pull:v1"
                    }
                }),
                serde_json::json!({
                    "job": {
                        "req": "2222222222222222222222222222222222222222",
                        "nonce": "live-run",
                        "image_ref": "test/fast:v1"
                    }
                }),
            ])));
        let stop_srv = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let srv_events_clone = Arc::clone(&server_events);
        let poll_queue_clone = Arc::clone(&poll_queue);
        let log_for_srv = log_file.clone();
        let stop_srv_clone = Arc::clone(&stop_srv);
        listener.set_nonblocking(true).unwrap();
        let srv = std::thread::spawn(move || {
            while !stop_srv_clone.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 4096];
                let mut header_end = None;
                let mut content_len = 0usize;
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let h_end = pos + 4;
                            header_end = Some(h_end);
                            let head = String::from_utf8_lossy(&req_buf[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(h_end) = header_end {
                        if req_buf.len() >= h_end + content_len {
                            break;
                        }
                    }
                }
                let head_end = header_end.unwrap_or(req_buf.len());
                let head_str = String::from_utf8_lossy(&req_buf[..head_end]);
                let first_line = head_str.lines().next().unwrap_or("");
                let body_str = String::from_utf8_lossy(&req_buf[head_end..]).into_owned();
                let resp_body = if first_line.contains("/runner/poll") {
                    poll_queue_clone
                        .lock()
                        .unwrap()
                        .pop_front()
                        .unwrap_or_else(|| serde_json::json!({}))
                        .to_string()
                } else if first_line.contains("/runner/reaped") {
                    if let Ok(mut f) = std::fs::OpenOptions::new()
                        .create(true)
                        .append(true)
                        .open(&log_for_srv)
                    {
                        let _ = writeln!(f, "SERVER_GOT_REAPED {body_str}");
                    }
                    srv_events_clone
                        .lock()
                        .unwrap()
                        .push(format!("REAPED:{body_str}"));
                    "{}".to_string()
                } else {
                    srv_events_clone
                        .lock()
                        .unwrap()
                        .push(format!("OTHER:{first_line}:{body_str}"));
                    "{}".to_string()
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(http.as_bytes());
            }
        });

        let cfg = Arc::new(Config {
            server_url: format!("http://{addr}"),
            runnerd_id: "engine:test-runnerd".to_string(),
            worker_redis_addr: None,
            token: None,
            required: BTreeMap::new(),
            volumes: true,
            slots: 1,
            network: "caos-net".to_string(),
            docker_bin: mock_bin.to_string_lossy().into_owned(),
            docker_args: vec![dir.to_string_lossy().into_owned()],
            docker_cmd_timeout: Duration::from_secs(5),
            slot_drain_timeout: Duration::from_secs(5),
            socket: None,
            grants: Mutex::new(HashMap::new()),
            launches: (Mutex::new(LaunchRegistry::default()), Condvar::new()),
        });

        // 1. Pre-creation reap arriving mid-`docker pull`: must kill pull, never
        //    spawn `docker run`, avoid poisoning `grants`, and ACK `/runner/reaped`
        //    only AFTER `Preparing` has drained.
        let job1 = poll(&cfg).unwrap().expect("job1 claimed");
        let cfg_slot = Arc::clone(&cfg);
        let t_slot1 = std::thread::spawn(move || run_container(&cfg_slot, 0, &job1));

        let wait_start = Instant::now();
        while !std::fs::read_to_string(&log_file)
            .unwrap_or_default()
            .contains("PULL_START test/slow-pull:v1")
        {
            assert!(
                wait_start.elapsed() < Duration::from_secs(3),
                "timed out waiting for PULL_START"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        execute_reap_order(
            &cfg,
            ReapOrder {
                container: "caos-worker-pull-race".to_string(),
                epoch: 2,
                tenure: Some("t1".to_string()),
                nonce: None,
            },
        );
        t_slot1.join().unwrap();

        let log1 = std::fs::read_to_string(&log_file).unwrap_or_default();
        assert!(
            !log1.contains("DOCKER_RUN caos-worker-pull-race"),
            "tombstoned pre-creation job must NEVER spawn docker run; log:\n{log1}"
        );
        assert!(
            !log1.contains("PULL_DONE test/slow-pull:v1"),
            "in-flight docker pull must be SIGKILLed promptly on reap; log:\n{log1}"
        );
        assert!(
            log1.contains("SERVER_GOT_REAPED"),
            "server must receive /runner/reaped after Preparing drains; log:\n{log1}"
        );
        assert!(
            !cfg.grants.lock().unwrap().contains_key("test/slow-pull:v1"),
            "aborted image pull must not poison the grants memo"
        );

        // 2. Live `Running` container reap: kills running container, drains slot,
        //    posts `/runner/reaped`, and suppresses crash `/runner/result` noise.
        let job2 = poll(&cfg).unwrap().expect("job2 claimed");
        let cfg_slot2 = Arc::clone(&cfg);
        let t_slot2 = std::thread::spawn(move || run_container(&cfg_slot2, 0, &job2));

        let wait_run = Instant::now();
        while !run_pid_file.exists() {
            assert!(
                wait_run.elapsed() < Duration::from_secs(3),
                "timed out waiting for DOCKER_RUN caos-worker-live-run"
            );
            std::thread::sleep(Duration::from_millis(10));
        }

        execute_reap_order(
            &cfg,
            ReapOrder {
                container: "caos-worker-live-run".to_string(),
                epoch: 3,
                tenure: None,
                nonce: Some("live-run".to_string()),
            },
        );
        t_slot2.join().unwrap();

        stop_srv.store(true, std::sync::atomic::Ordering::Relaxed);
        srv.join().unwrap();

        let evs = server_events.lock().unwrap().clone();
        assert_eq!(
            evs.iter().filter(|e| e.starts_with("REAPED:")).count(),
            2,
            "expected exactly 2 /runner/reaped ACKs, got: {evs:?}"
        );
        assert!(
            !evs.iter().any(|e| e.contains("/runner/result")),
            "reaped containers must not post spurious crash failures: {evs:?}"
        );
    }

    #[test]
    fn runnerd_id_scopes_sibling_roles_and_supports_real_podman_schema() {
        use super::{probe_engine_id, random_u64, resolve_runnerd_id_inner};
        use std::time::Duration;

        let plain_req = required_args("");
        let nix_req = required_args("required-nix=true");
        let s_plain = daemon_scope(Some("runnerd"), &plain_req);
        let s_nix = daemon_scope(Some("runnerd-nix"), &nix_req);
        assert_ne!(s_plain, s_nix);
        assert_ne!(
            daemon_scope(None, &plain_req),
            daemon_scope(None, &nix_req),
            "sibling runnerds with different CAOS_RUNNER_REQUIRE must never share a runnerd_id"
        );
        assert_eq!(
            s_nix,
            daemon_scope(Some("runnerd-nix"), &required_args("required-nix=true")),
            "daemon scope must be deterministic across restarts"
        );

        assert_eq!(
            parse_engine_probe_output(Some("docker-uuid-123\n"), None, None).as_deref(),
            Some("docker-uuid-123")
        );
        let podman_a = parse_engine_probe_output(
            Some("<no value>"),
            Some("podman-ctr-a|/var/lib/containers/a\n"),
            Some("mid-112233445566"),
        )
        .expect("podman host+store id");
        let podman_b = parse_engine_probe_output(
            Some("template: info:1:2: executing \"info\" at <.ID>"),
            Some("podman-ctr-a|/var/lib/containers/b\n"),
            Some("mid-112233445566"),
        )
        .expect("second podman store id");
        assert!(podman_a.starts_with("podman-ctr-a:mid-112233445566:"));
        assert_ne!(
            podman_a, podman_b,
            "isolated podman --root stores on one host must have distinct engine ids"
        );
        // Generic `localhost` / missing host part still preserves GraphRoot + local anchor.
        let localhost_store = parse_engine_probe_output(
            None,
            Some("localhost|/caos-images/store\n"),
            Some("mid-aabbccddeeff"),
        )
        .expect("localhost with machine anchor and store");
        assert!(localhost_store.starts_with("mid-aabbccddeeff:"));
        let store_only = parse_engine_probe_output(None, Some("|/caos-images/store\n"), None)
            .expect("store-only fallback when host_part is empty");
        assert!(store_only.starts_with("store:"));

        // Compile a mock Podman CLI reproducing upstream `libpod/define/info.go`
        // (exits 125 on `{{.ID}}` and `{{.Host.ID}}`, answers `{{.Host.Hostname}}`
        // and `{{.Store.GraphRoot}}`) and verify `probe_engine_id` +
        // `resolve_runnerd_id_inner` stay deterministic across restarts.
        let dir = std::env::temp_dir().join(format!(
            "caos-runnerd-podman-probe-{}-{:016x}",
            std::process::id(),
            random_u64()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _clean = CleanDir(dir.clone());
        let mock_src = dir.join("mock_podman.rs");
        let mock_bin = dir.join("mock-podman");
        std::fs::write(
            &mock_src,
            r#"
fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut graph_root = "/var/lib/containers/storage".to_string();
    let mut fmt = String::new();
    let mut saw_info = false;
    let mut i = 0;
    while i < args.len() {
        match args[i].as_str() {
            "--root" if i + 1 < args.len() => {
                graph_root = args[i + 1].clone();
                i += 2;
            }
            "info" => {
                saw_info = true;
                i += 1;
            }
            "--format" if i + 1 < args.len() => {
                fmt = args[i + 1].clone();
                i += 2;
            }
            _ => {
                i += 1;
            }
        }
    }
    if !saw_info {
        std::process::exit(1);
    }
    if fmt.contains(".ID") {
        eprintln!("Error: template: info:1:2: can't evaluate field ID in type define.HostInfo");
        std::process::exit(125);
    }
    match fmt.as_str() {
        "{{.Host.Hostname}}|{{.Store.GraphRoot}}" => {
            println!("devstack-ctr-9a1b2c|{graph_root}");
            std::process::exit(0);
        }
        "{{.Store.GraphRoot}}" => {
            println!("{graph_root}");
            std::process::exit(0);
        }
        _ => {
            eprintln!("Error: unsupported format {fmt}");
            std::process::exit(125);
        }
    }
}
"#,
        )
        .unwrap();
        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let compile = std::process::Command::new(rustc)
            .arg(&mock_src)
            .arg("-O")
            .arg("-o")
            .arg(&mock_bin)
            .output()
            .expect("invoke rustc for mock-podman");
        assert!(
            compile.status.success(),
            "compiling mock-podman failed: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        let podman_bin = mock_bin.to_string_lossy().into_owned();
        let store_a_args = vec![
            "--root".to_string(),
            "/caos-images/store-a".to_string(),
            "--runroot".to_string(),
            "/run/caos/engine-a".to_string(),
            "--transient-store".to_string(),
        ];
        let store_b_args = vec!["--root".to_string(), "/caos-images/store-b".to_string()];

        let probed = probe_engine_id(&podman_bin, &store_a_args, Duration::from_secs(2))
            .expect("real podman schema probe must succeed without {{.ID}} or {{.Host.ID}}");
        assert!(
            probed.starts_with("devstack-ctr-9a1b2c:"),
            "unexpected probed id: {probed}"
        );

        let run1 = resolve_runnerd_id_inner(
            None,
            &podman_bin,
            &store_a_args,
            Some("runnerd"),
            &plain_req,
        );
        let run2 = resolve_runnerd_id_inner(
            None,
            &podman_bin,
            &store_a_args,
            Some("runnerd"),
            &plain_req,
        );
        assert_eq!(
            run1, run2,
            "Podman runnerd_id must stay identical across daemon restarts"
        );
        assert!(
            run1.starts_with("engine:devstack-ctr-9a1b2c:"),
            "Podman runnerd_id must not fall back to random host nonce: {run1}"
        );

        let run_nix = resolve_runnerd_id_inner(
            None,
            &podman_bin,
            &store_a_args,
            Some("runnerd-nix"),
            &nix_req,
        );
        let run_other_store = resolve_runnerd_id_inner(
            None,
            &podman_bin,
            &store_b_args,
            Some("runnerd"),
            &plain_req,
        );
        assert_ne!(run1, run_nix, "sibling plain vs nix runnerds must differ");
        assert_ne!(
            run1, run_other_store,
            "distinct Podman --root stores must differ"
        );
    }

    #[test]
    fn failed_or_hung_docker_rm_keeps_slot_held_times_out_and_post_failure_sends_epoch() {
        use super::{
            confirm_container_gone, docker_rm_confirms_gone, poll, post_failure, random_u64,
            run_container, Config, Job, LaunchRegistry,
        };
        use std::collections::{BTreeMap, HashMap};
        use std::io::{Read, Write};
        use std::sync::{Arc, Condvar, Mutex};
        use std::time::{Duration, Instant};

        let dir = std::env::temp_dir().join(format!(
            "caos-runnerd-err-timeout-test-{}-{:016x}",
            std::process::id(),
            random_u64()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        struct CleanDir(std::path::PathBuf);
        impl Drop for CleanDir {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let _clean = CleanDir(dir.clone());

        let mock_src = dir.join("mock_docker_err.rs");
        let mock_bin = dir.join("mock-docker-err");
        let run_pid_file = dir.join("live_run.pid");
        let fail_rm_flag = dir.join("fail_rm");
        let slow_rm_flag = dir.join("slow_rm");
        let hang_rm_flag = dir.join("hang_rm");
        std::fs::write(
            &mock_src,
            r#"
use std::path::PathBuf;
use std::time::Duration;

extern "C" {
    fn kill(pid: i32, sig: std::ffi::c_int) -> std::ffi::c_int;
}

fn main() {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let dir = PathBuf::from(&args[0]);
    let pid_file = dir.join("live_run.pid");
    let fail_flag = dir.join("fail_rm");
    let slow_flag = dir.join("slow_rm");
    let hang_flag = dir.join("hang_rm");
    let sub = &args[1..];
    match sub.first().map(String::as_str) {
        Some("image") => {
            std::process::exit(0);
        }
        Some("run") => {
            let _ = std::fs::write(&pid_file, format!("{}", std::process::id()));
            std::thread::sleep(Duration::from_secs(5));
            std::process::exit(0);
        }
        Some("container") => {
            eprintln!("Cannot connect to the Docker daemon");
            std::process::exit(1);
        }
        Some("rm") => {
            if hang_flag.exists() {
                std::thread::sleep(Duration::from_secs(10));
                std::process::exit(0);
            }
            if fail_flag.exists() {
                eprintln!("Cannot connect to the Docker daemon at unix:///var/run/docker.sock");
                std::process::exit(1);
            }
            if slow_flag.exists() {
                let _ = std::fs::remove_file(&slow_flag);
                std::thread::sleep(Duration::from_millis(180));
            }
            if pid_file.exists() {
                if let Ok(s) = std::fs::read_to_string(&pid_file) {
                    if let Ok(pid) = s.trim().parse::<i32>() {
                        unsafe {
                            let _ = kill(pid, 9);
                        }
                    }
                }
                let _ = std::fs::remove_file(&pid_file);
                std::process::exit(0);
            }
            eprintln!("Error response from daemon: No such container");
            std::process::exit(1);
        }
        _ => std::process::exit(0),
    }
}
"#,
        )
        .unwrap();

        let rustc = std::env::var("RUSTC").unwrap_or_else(|_| "rustc".to_string());
        let compile = std::process::Command::new(rustc)
            .arg(&mock_src)
            .arg("-O")
            .arg("-o")
            .arg(&mock_bin)
            .output()
            .expect("invoke rustc for mock-docker-err");
        assert!(
            compile.status.success(),
            "compiling mock-docker-err failed: {}",
            String::from_utf8_lossy(&compile.stderr)
        );

        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let captured_results: Arc<Mutex<Vec<serde_json::Value>>> = Arc::new(Mutex::new(Vec::new()));
        let captured_clone = Arc::clone(&captured_results);
        let stop_srv = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let stop_clone = Arc::clone(&stop_srv);
        listener.set_nonblocking(true).unwrap();
        let srv = std::thread::spawn(move || {
            let mut served_poll = false;
            while !stop_clone.load(std::sync::atomic::Ordering::Relaxed) {
                let Ok((mut stream, _)) = listener.accept() else {
                    std::thread::sleep(Duration::from_millis(5));
                    continue;
                };
                let _ = stream.set_nonblocking(false);
                let _ = stream.set_read_timeout(Some(Duration::from_secs(2)));
                let mut req_buf = Vec::new();
                let mut tmp = [0u8; 2048];
                let mut header_end = None;
                let mut content_len = 0usize;
                while let Ok(n) = stream.read(&mut tmp) {
                    if n == 0 {
                        break;
                    }
                    req_buf.extend_from_slice(&tmp[..n]);
                    if header_end.is_none() {
                        if let Some(pos) = req_buf.windows(4).position(|w| w == b"\r\n\r\n") {
                            let h_end = pos + 4;
                            header_end = Some(h_end);
                            let head = String::from_utf8_lossy(&req_buf[..pos]);
                            for line in head.lines() {
                                if let Some((k, v)) = line.split_once(':') {
                                    if k.eq_ignore_ascii_case("content-length") {
                                        content_len = v.trim().parse().unwrap_or(0);
                                    }
                                }
                            }
                        }
                    }
                    if let Some(h_end) = header_end {
                        if req_buf.len() >= h_end + content_len {
                            break;
                        }
                    }
                }
                let h_end = header_end.unwrap_or(req_buf.len());
                let head_str = String::from_utf8_lossy(&req_buf[..h_end]);
                let first_line = head_str.lines().next().unwrap_or("");
                let body_str = String::from_utf8_lossy(&req_buf[h_end..]).into_owned();
                let resp_body = if first_line.contains("/runner/poll") && !served_poll {
                    served_poll = true;
                    serde_json::json!({
                        "job": {
                            "req": "3333333333333333333333333333333333333333",
                            "nonce": "daemon-err",
                            "epoch": 4,
                            "image_ref": "test/fast:v1"
                        }
                    })
                    .to_string()
                } else {
                    if first_line.contains("/runner/result") {
                        if let Ok(v) = serde_json::from_str::<serde_json::Value>(&body_str) {
                            captured_clone.lock().unwrap().push(v);
                        }
                    }
                    "{}".to_string()
                };
                let http = format!(
                    "HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                    resp_body.len(),
                    resp_body
                );
                let _ = stream.write_all(http.as_bytes());
            }
        });

        let cfg = Arc::new(Config {
            server_url: format!("http://{addr}"),
            runnerd_id: "engine:test:runnerd:generic".to_string(),
            worker_redis_addr: None,
            token: None,
            required: BTreeMap::new(),
            volumes: false,
            slots: 1,
            network: "caos-net".to_string(),
            docker_bin: mock_bin.to_string_lossy().into_owned(),
            docker_args: vec![dir.to_string_lossy().into_owned()],
            docker_cmd_timeout: Duration::from_millis(350),
            slot_drain_timeout: Duration::from_millis(100),
            socket: None,
            grants: Mutex::new(HashMap::new()),
            launches: (Mutex::new(LaunchRegistry::default()), Condvar::new()),
        });

        // 1. Start container, simulate daemon error on `docker rm -f`: must return
        //    false WITHOUT killing `docker run` CLI or releasing the slot!
        std::fs::write(&fail_rm_flag, "1").unwrap();
        let job = poll(&cfg).unwrap().expect("job claimed");
        assert_eq!(job.epoch, 4);
        let cfg_slot = Arc::clone(&cfg);
        let t_slot = std::thread::spawn(move || run_container(&cfg_slot, 0, &job));
        let wait_run = Instant::now();
        while !run_pid_file.exists() {
            assert!(wait_run.elapsed() < Duration::from_secs(3));
            std::thread::sleep(Duration::from_millis(10));
        }
        assert!(
            !confirm_container_gone(&cfg, "caos-worker-daemon-err"),
            "daemon failure on docker rm -f must not report container gone"
        );
        assert!(
            cfg.launches
                .0
                .lock()
                .unwrap()
                .active
                .contains_key("caos-worker-daemon-err"),
            "slot must remain held while container teardown failed"
        );

        // Once daemon recovers, even a slow `rm -f` (180ms > 100ms
        // `slot_drain_timeout`, < 350ms `docker_cmd_timeout`) resets its post-`rm`
        // drain deadline, kills the container, and drains the slot in one pass.
        std::fs::remove_file(&fail_rm_flag).unwrap();
        std::fs::write(&slow_rm_flag, "1").unwrap();
        assert!(
            confirm_container_gone(&cfg, "caos-worker-daemon-err"),
            "post-rm drain deadline must start after docker_rm_confirms_gone completes"
        );
        t_slot.join().unwrap();
        assert!(cfg.launches.0.lock().unwrap().active.is_empty());

        // 2. Hung `docker rm -f` must time out promptly and kill the hung CLI.
        std::fs::write(&hang_rm_flag, "1").unwrap();
        let t0 = Instant::now();
        assert!(!docker_rm_confirms_gone(&cfg, "caos-worker-hung"));
        assert!(
            t0.elapsed() < Duration::from_secs(2),
            "hung docker rm -f must time out promptly"
        );

        // 3. `post_failure` includes integer `epoch` on `/runner/result`.
        let crash_job = Job {
            arg_tree: "4444444444444444444444444444444444444444".to_string(),
            nonce: "crash-nonce".to_string(),
            epoch: 7,
            image_ref: "test/fast:v1".to_string(),
            payload: "{}".to_string(),
        };
        post_failure(&cfg, &crash_job, "container died", "boom").unwrap();

        stop_srv.store(true, std::sync::atomic::Ordering::Relaxed);
        srv.join().unwrap();
        let results = captured_results.lock().unwrap();
        assert_eq!(results.len(), 1);
        assert_eq!(results[0]["epoch"], serde_json::json!(7));
    }
}
