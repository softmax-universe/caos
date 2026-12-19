//! Shared helpers for the Rust caos workers.
//!
//! A worker is a `/worker` program: the `caos` runner materializes the run's
//! arguments under `/cas/args` (one entry per `--name=value` arg the run request
//! passed), runs the worker, and on exit reads the hash of `/cas/out`. Every CAS
//! operation is a shell-out to the `caos` CLI — these helpers wrap the handful of
//! calls every worker repeats: fetching args, reading blobs, staging a result in
//! a scratch directory, and listing a fetched tree.
//!
//! Workers stage results by symlinking already-fetched `/cas/...` paths into a
//! scratch tree and `caos put`ting it; `caos put` resolves those symlinks to the
//! content's recorded hash, so nothing is re-read or re-uploaded. That's why a
//! worker needs no `cp`/coreutils — and so no shell in its image.
//!
//! What a worker curries and calls is an *ArgTree*, not an image (SPEC, "Work"):
//! currying takes an ArgTree and args and returns a new ArgTree, and its in-code
//! form is a curry node (`{base, args, .caos-curry}`). An image is just one arg
//! (the reserved `base`), so the *simplest* ArgTree is a bare image — which is
//! exactly what `own_image` hands you: an image ref, the value under
//! that one arg. `caos curry` binds args onto such a ref to build a richer
//! ArgTree; the `map`/`then`/`run` operands are ArgTree refs (a bare image, or a
//! curry node carrying an image plus other args).
//!
//! To recurse, a worker calls a new ArgTree built from itself. Two ways: curry
//! onto [`own_image`] (the bare base) and re-supply the args to carry — simple,
//! but every carried arg must be re-listed; or carry the whole ArgTree forward
//! with [`own_args_tree`] + [`caos_recurry`], unbinding only the args that
//! change. The latter is what a worker with mutable loop state wants — config
//! rides along untouched, and only the state is unbound and rebound.

pub mod files;

use std::fs;
use std::os::unix::fs::symlink;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

/// Default CAS root when `CAOS_CAS_DIR` is unset.
pub const DEFAULT_CAS_DIR: &str = "/cas";
/// Environment override for the CAS directory (e.g. per-job macOS host runs).
pub const CAS_DIR_ENV: &str = "CAOS_CAS_DIR";
/// Where the `caos` runner materializes this run's arguments by default.
pub const ARGS: &str = "/cas/args";

/// Default secrets directory when `CAOS_SECRET_DIR` is unset.
pub const SECRETS: &str = "/secret";
/// Environment override for the granted secrets directory.
pub const SECRET_DIR_ENV: &str = "CAOS_SECRET_DIR";

/// Effective CAS directory (`$CAOS_CAS_DIR` if non-empty, else `/cas`), without
/// trailing slash.
pub fn cas_dir() -> String {
    match std::env::var(CAS_DIR_ENV) {
        Ok(val) if !val.trim().is_empty() => val.trim().trim_end_matches('/').to_string(),
        _ => DEFAULT_CAS_DIR.to_string(),
    }
}

/// Effective arguments directory (`<cas_dir>/args`).
pub fn args_dir() -> String {
    format!("{}/args", cas_dir())
}

/// Effective secrets directory (`$CAOS_SECRET_DIR` if non-empty, else `/secret`),
/// without trailing slash.
pub fn secrets_dir() -> String {
    match std::env::var(SECRET_DIR_ENV) {
        Ok(val) if !val.trim().is_empty() => val.trim().trim_end_matches('/').to_string(),
        _ => SECRETS.to_string(),
    }
}

/// The target triple a produced binary is built for: musl, so it is static and
/// runs on ANY base — the runner pool's image today, a scratch image tomorrow,
/// or (llm-stub) as a plain sidecar process in a test's own container. The arch
/// follows this worker's own build, which is the image's arch.
///
/// It lives here because two workers need the same answer: `worker-cargo`
/// defaults `--target` to it for `--cmd=build`, and `worker-rustc` is a wrapper
/// around exactly that call. A `.caos-expr` is static text and cannot compute a
/// triple, so a std entry built straight by cargo relies on this default.
pub const MUSL_TARGET: &str = if cfg!(target_arch = "aarch64") {
    "aarch64-unknown-linux-musl"
} else {
    "x86_64-unknown-linux-musl"
};

/// Absolute path of an argument under `<cas_dir>/args`.
pub fn arg(name: &str) -> String {
    format!("{}/{name}", args_dir())
}

/// Read the granted secret `name` from `<secrets_dir>/<name>` (design/secrets.md).
/// The server injects it out of band only when this worker's ArgTree is a
/// superset of one of the secret's readers, so a worker that isn't entitled
/// (or a rotated-away secret) gets a plain not-found error — which a tool that
/// needs the secret should surface as a failure, never a silent no-op. The
/// bytes are returned verbatim (no trimming): a token is used as-is.
pub fn secret(name: &str) -> Result<String, String> {
    let path = format!("{}/{name}", secrets_dir());
    fs::read_to_string(&path).map_err(|e| format!("reading secret {name}: {e}"))
}

/// This worker's *own* image ref — the request's reserved `base` args entry,
/// which a git image materializes as a tree at `/cas/args/base`. It's the
/// UNWRAPPED base image (never a curry node), so curry your args back onto it to
/// recurse by calling yourself — an ArgTree built from the exact image running,
/// needing no std lookup, for any git image (a rustc-built worker as much as a
/// builtin). Not for `docker://` workers — there the entry is a blob naming the
/// registry ref, and a path resolves to the recorded hash, not the ref.
///
/// Reaching for this to rebuild your whole ArgTree by hand? Prefer
/// [`own_args_tree`] + [`caos_recurry`], which carry every other arg forward.
///
/// It is a `/cas` PATH, so it is curried as `Arg::Path(&own_image())`.
pub fn own_image() -> String {
    arg("base")
}

/// This worker's *own* ArgTree — the git hash of the args tree the server
/// materialized at `/cas/args` (the `base` image plus every bound and call arg).
/// Unlike [`own_image`], which is just the base, this is the WHOLE ArgTree, so a
/// worker can recurse by currying it *forward* — [`caos_recurry`] — instead of
/// re-listing its config arg by arg (miss one and it silently vanishes next
/// round). Its per-call args (`in`, `result`, `children`, …) ride along too, so
/// `unbind` any that shouldn't persist into the next call.
///
/// It is a git HASH, so it is curried as `Arg::Hash(&own_args_tree()?)`.
pub fn own_args_tree() -> Result<String, String> {
    cas_hash(&args_dir())
}

/// A worker's `main`: run `run`, map its `Result` to an exit code, and prefix any
/// error with the worker's `name`. Every worker is `fn main() -> ExitCode {
/// worker_common::run_worker("name", run) }`.
pub fn run_worker(name: &str, run: fn() -> Result<(), String>) -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(err) => {
            eprintln!("{name}: {err}");
            ExitCode::FAILURE
        }
    }
}

/// Run `caos` with the given arguments, inheriting stdio; error on failure.
pub fn caos<const N: usize>(args: [&str; N]) -> Result<(), String> {
    caos_argv(&args)
}

/// An argument value for `caos curry`/`map-then`/`run-then`. Each kind
/// serializes with its own operator — `--name=v`, `--name:@=v`, `--name:hash=v`,
/// `--name:docker=v` — so the type is always the caller's explicit choice, never
/// sniffed from the value's shape. This mirrors caos' one arg-type vocabulary
/// (`caos::ArgType`); an image is named with the same operators as any other
/// argument, because it IS one (the reserved `base`).
#[derive(Clone, Copy)]
pub enum Arg<'a> {
    /// A literal string (e.g. a mode, or a flag value).
    Lit(&'a str),
    /// A `/cas` path to reference (or, off-worker, a host path to ingest).
    Path(&'a str),
    /// An object already in the store, by git hash — what [`caos_curry`] prints,
    /// or an image ref a caller was handed as a literal. Location-independent,
    /// so unlike a `/cas` path it survives being passed on to another worker.
    Hash(&'a str),
    /// A registry image, by docker ref (stored as the blob `docker://<ref>`).
    Docker(&'a str),
    /// A native host runner profile (stored as the blob `host://<profile>`).
    Host(&'a str),
}

impl Arg<'_> {
    /// This argument as the `--name[:type]=value` token `caos` parses.
    fn token(&self, name: &str) -> String {
        match self {
            Arg::Lit(s) => format!("--{name}={s}"),
            Arg::Path(s) => format!("--{name}:@={s}"),
            Arg::Hash(s) => format!("--{name}:hash={s}"),
            Arg::Docker(s) => format!("--{name}:docker={s}"),
            Arg::Host(s) => format!("--{name}:host={s}"),
        }
    }
}

/// `caos curry --base:<type>=<arg tree> …` — bind the given named arguments to
/// `base`, returning a ref to the resulting curried ArgTree. Currying is strict:
/// it refuses to rebind an already-bound name — use [`caos_recurry`] to release
/// one first.
pub fn caos_curry(base: Arg, args: &[(&str, Arg)]) -> Result<String, String> {
    caos_recurry(base, &[], args)
}

/// Construct the exact flat runnable ArgTree for `base` plus `args`, without
/// executing it. The returned hash is suitable for durable recording and later
/// `sub-run`/`run-request-then` calls; unlike [`caos_curry`], it is not a
/// partial curry node.
pub fn prepare_request(base: Arg, args: &[(&str, Arg)]) -> Result<String, String> {
    let mut argv = vec!["prepare-request".to_string(), base.token("base")];
    argv.extend(args.iter().map(|(name, value)| value.token(name)));
    caos_capture(&str_refs(&argv))
}

/// `caos curry --unbind=… --base:<type>=<arg tree> …` — carry `base` forward,
/// dropping each name in `unbind` so it can be rebound, then binding `args`;
/// returns a ref to the new ArgTree. This is the self-recurry primitive: pair it
/// with [`own_args_tree`] to change a few args and keep every other one untouched,
/// e.g. `caos_recurry(Arg::Hash(&own_args_tree()?), &["step"],
/// &[("step", Arg::Path(&next))])`.
pub fn caos_recurry(base: Arg, unbind: &[&str], args: &[(&str, Arg)]) -> Result<String, String> {
    let mut argv = vec!["curry".to_string()];
    argv.extend(unbind.iter().map(|name| format!("--unbind={name}")));
    // The ArgTree being curried onto is the reserved `base` arg — typed like any
    // other, so there is no positional image (and no `--`) anywhere in the
    // grammar; `base` and `unbind` are reserved NAMES instead.
    argv.push(base.token("base"));
    argv.extend(args.iter().map(|(k, v)| v.token(k)));
    caos_capture(&str_refs(&argv))
}

/// Map-then: record a continuation over `input` (a CAS path) as this worker's
/// result at `/cas/out` — `caos map-then <input> --map:<t>=<map> --then:<t>=<then>`. The
/// *server* resolves it after this worker exits: `map` runs over each child of
/// `input` in parallel, the results are assembled into a `children` tree under
/// the original names, and `then(--in=<input>, --children=<children>)` produces
/// the final result — with no worker slot held anywhere in between (see
/// `design/map-then.md`). A blob `input` has no children (a leaf), so `then`
/// gets an empty `children` tree. With no `then`, the children tree itself is
/// the result; with no `map`, `then(--in=<input>)` is a plain tail call.
/// `map`/`then` are arg-tree refs, TYPED by the caller ([`Arg`]) rather than
/// sniffed: `Arg::Path` a `/cas` node, `Arg::Hash` a git/curry hash,
/// `Arg::Docker` a registry ref — usually curried with whatever else they need.
///
/// This is a worker's *final act*: it produces `/cas/out`, so call it once, in
/// tail position.
pub fn map_then(input: &str, map: Option<Arg>, then: Option<Arg>) -> Result<(), String> {
    if map.is_none() && then.is_none() {
        return Err("map_then needs a map or a then arg tree".to_string());
    }
    let mut argv: Vec<String> = vec!["map-then".into(), input.into()];
    if let Some(map) = map {
        argv.push(map.token("map"));
    }
    if let Some(then) = then {
        argv.push(then.token("then"));
    }
    caos_argv(&str_refs(&argv))
}

/// Run-then: the single-valued [`map_then`] — record a continuation over
/// `input` (a CAS path) as this worker's result at `/cas/out`: `caos run-then
/// <input> --run:<t>=<run> [--then:<t>=<then>]`. The *server* resolves it after this
/// worker exits: one sub-run `run(--in=<input>)` yields R, then
/// `then(--in=<input>, --result=<R>)` produces the final result — or R itself
/// with no `then`, a plain tail call to `run`. R may itself be a promise; the
/// server collapses it fully before `then` sees it. `run`/`then` are typed
/// arg-tree refs exactly as in [`map_then`], usually curried with whatever else they need
/// (e.g. a worker currying its own state into `then` to be called back with the
/// sub-run's result).
///
/// Like `map_then`, this is a worker's *final act*: it produces `/cas/out`, so
/// call it once, in tail position.
///
/// [`run_then_catching`] is the same call with a failing `run` turned into a
/// value for `then` instead of an error that propagates.
pub fn run_then(input: &str, run: Arg, then: Option<Arg>) -> Result<(), String> {
    run_then_inner(input, run, then, false)
}

/// [`run_then`] with `--catch`: if the sub-run FAILS, the server calls
/// `then(--in=<input>, --error=<blob>)` — the blob holding the failure text,
/// in place of `--result` — and the request succeeds. `then` is required (an
/// error needs a recipient), and the enclosing request is left uncached so a
/// retry genuinely retries.
///
/// For drivers that must outlive their callees. The agent loop is the case this
/// exists for: a tool that dies has to come back to the model as an `is_error`
/// tool_result it can read and react to, not take the whole turn down with it.
pub fn run_then_catching(input: &str, run: Arg, then: Arg) -> Result<(), String> {
    run_then_inner(input, run, Some(then), true)
}

/// Tail-call an already-complete ArgTree request without adding or rebuilding
/// any args. With `then`, the callback receives only `--result=<R>`; without
/// one, the exact request's result is returned directly.
pub fn run_request_then(request: &str, then: Option<Arg>) -> Result<(), String> {
    run_request_then_inner(request, then, false)
}

/// [`run_request_then`] with a failing request delivered to `then` as its sole
/// `--error=<blob>` arg. The enclosing request remains uncached, matching
/// [`run_then_catching`].
pub fn run_request_then_catching(request: &str, then: Arg) -> Result<(), String> {
    run_request_then_inner(request, Some(then), true)
}

fn run_request_then_inner(request: &str, then: Option<Arg>, catch: bool) -> Result<(), String> {
    let mut argv: Vec<String> = vec!["run-request-then".into(), request.into()];
    if let Some(then) = then {
        argv.push(then.token("then"));
    }
    if catch {
        argv.push("--catch".into());
    }
    caos_argv(&str_refs(&argv))
}

fn run_then_inner(input: &str, run: Arg, then: Option<Arg>, catch: bool) -> Result<(), String> {
    let mut argv: Vec<String> = vec!["run-then".into(), input.into(), run.token("run")];
    if let Some(then) = then {
        argv.push(then.token("then"));
    }
    if catch {
        argv.push("--catch".into());
    }
    caos_argv(&str_refs(&argv))
}

/// Eval-then: the evaluation sibling of [`run_then`]. Record a continuation
/// `{in, eval, then?}` over `input` (a CAS path) as this worker's result — the
/// SERVER walks `.caos-expr` from `input`'s root down to `path` (blocking a
/// request thread, not this worker) and threads the result R into
/// `then(--in=<input>, --result=<R>)`, or returns R with no `then`. This is how
/// a worker gets a `.caos-expr` evaluated: it may not block on a run, so it asks
/// the server to (design/caos-expr.md). Like [`run_then`], a worker's final act.
pub fn eval_then(input: &str, path: &str, then: Option<Arg>) -> Result<(), String> {
    eval_then_inner(input, path, then, false)
}

/// [`eval_then`] with `--catch`: a FAILED walk reaches `then` as `--error=<blob>`
/// instead of failing the request. `then` is required.
pub fn eval_then_catching(input: &str, path: &str, then: Arg) -> Result<(), String> {
    eval_then_inner(input, path, Some(then), true)
}

fn eval_then_inner(input: &str, path: &str, then: Option<Arg>, catch: bool) -> Result<(), String> {
    // `--eval` is the one non-image entry in a continuation: the PATH is
    // recorded verbatim, so it stays a plain literal while `then` is typed like
    // every other image ref.
    let mut argv: Vec<String> = vec![
        "eval-path-then".into(),
        input.into(),
        format!("--eval={path}"),
    ];
    if let Some(then) = then {
        argv.push(then.token("then"));
    }
    if catch {
        argv.push("--catch".into());
    }
    caos_argv(&str_refs(&argv))
}

fn str_refs(args: &[String]) -> Vec<&str> {
    args.iter().map(String::as_str).collect()
}

/// How many `caos` commands this process has run through this crate. Perf
/// data, as `session_protocol`'s count of its stores' commands is.
static COMMANDS: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// How many `caos` commands this process has run through this crate.
pub fn commands_run() -> u64 {
    COMMANDS.load(std::sync::atomic::Ordering::Relaxed)
}

/// Count a `caos` command the caller runs itself, with its own `Command`.
pub fn note_command() {
    COMMANDS.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
}

/// Run `caos`, inheriting stdio; error on failure. Slice form behind [`caos`].
pub fn caos_argv(args: &[&str]) -> Result<(), String> {
    note_command();
    let status = Command::new("caos")
        .args(args)
        .status()
        .map_err(|e| format!("running caos: {e}"))?;
    if status.success() {
        Ok(())
    } else {
        Err(format!("caos {} exited with {status}", args.join(" ")))
    }
}

/// Run `caos`, capturing its stdout (stderr inherited) and returning it trimmed;
/// error on failure. For commands whose stdout is a result, e.g. `caos curry`.
fn caos_capture(args: &[&str]) -> Result<String, String> {
    note_command();
    let output = Command::new("caos")
        .args(args)
        .stderr(std::process::Stdio::inherit())
        .output()
        .map_err(|e| format!("running caos: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "caos {} exited with {}",
            args.join(" "),
            output.status
        ));
    }
    String::from_utf8(output.stdout)
        .map(|s| s.trim().to_string())
        .map_err(|e| format!("caos {} stdout not UTF-8: {e}", args.join(" ")))
}

/// A parsed git commit, as a worker sees one: the tree it snapshots, its
/// parents, its author's name, and its message. In caos a commit is a
/// first-class value — e.g. an agent session head, where the message is a
/// turn's text, the tree the source tree state, and the parent the previous
/// turn. The author name is how the agent harness tells its own turn commits
/// (author `caos-agent`) apart from everything else when walking a
/// session (see `design/agent-harness.md`).
pub struct Commit {
    pub tree: String,
    pub parents: Vec<String>,
    pub author: String,
    pub message: String,
}

/// The git hash recorded on a CAS path (`caos hash`) — e.g. a commit-valued
/// arg's own id, which becomes the `parent` of the commit minted from it.
pub fn cas_kind(cas_path: &str) -> Result<String, String> {
    caos_capture(&["kind", cas_path])
}

pub fn cas_hash(cas_path: &str) -> Result<String, String> {
    caos_capture(&["hash", cas_path])
}

/// Make `to` name the same blob/tree/commit result as `from`, preserving the
/// kind without materializing its bytes. `to` must be a fresh CAS path.
pub fn forward(from: &str, to: &str) -> Result<(), String> {
    caos(["forward", from, to])
}

/// Fetch and parse the commit at a CAS path (e.g. a `--name:commit=` arg, which
/// materializes as a file holding the raw commit object). Walk the history by
/// hash from here: `caos get-hash <commit.tree> <path>` for the snapshot,
/// `get-hash` on a parent for the previous commit.
pub fn read_commit(cas_path: &str) -> Result<Commit, String> {
    caos(["get", cas_path])?;
    let text = fs::read_to_string(cas_path).map_err(|e| format!("reading {cas_path}: {e}"))?;
    parse_commit(&text)
}

/// Mint a commit — `{tree, parents, message}` — record it at `out` (usually
/// `/cas/out`, making `commit <hash>` this worker's result), and return its
/// hash. The author/committer identity and timestamp are fixed, so a commit is
/// a pure value: its hash depends only on the tree, parents, and message.
pub fn write_commit(
    tree: &str,
    parents: &[&str],
    message: &str,
    out: &str,
) -> Result<String, String> {
    write_commit_as(tree, parents, message, None, out)
}

/// [`write_commit`] with an explicit author: `(name, unix-seconds)` stamps the
/// commit with a real identity and wall-clock time (the agent harness stamps
/// step/turn commits `caos-agent` + now, so a retried turn is a *distinct*
/// commit). `None` keeps the fixed zero-timestamp identity — the pure-value
/// behavior every other caller wants.
pub fn write_commit_as(
    tree: &str,
    parents: &[&str],
    message: &str,
    author: Option<(&str, i64)>,
    out: &str,
) -> Result<String, String> {
    let (name, timestamp) = author.unwrap_or(("caos", 0));
    let mut text = format!("tree {tree}\n");
    for parent in parents {
        text += &format!("parent {parent}\n");
    }
    text += &format!(
        "author {name} <caos@caos> {timestamp} +0000\n\
         committer {name} <caos@caos> {timestamp} +0000\n\n"
    );
    text += message;
    if !message.ends_with('\n') {
        text.push('\n');
    }
    let file = scratch("commit")?.join("commit");
    fs::write(&file, text).map_err(|e| format!("writing {}: {e}", file.display()))?;
    caos_capture(&["put-commit", path(&file), out])
}

/// Parse a raw commit object: header lines (`tree`, `parent`, `author` — the
/// name only; the email/timestamp aren't surfaced) up to the first blank line,
/// then the message.
fn parse_commit(text: &str) -> Result<Commit, String> {
    let (headers, message) = text
        .split_once("\n\n")
        .ok_or_else(|| format!("malformed commit (no blank line): {text:?}"))?;
    let mut tree = None;
    let mut parents = Vec::new();
    let mut author = String::new();
    for line in headers.lines() {
        if let Some(hash) = line.strip_prefix("tree ") {
            tree = Some(hash.to_string());
        } else if let Some(hash) = line.strip_prefix("parent ") {
            parents.push(hash.to_string());
        } else if let Some(ident) = line.strip_prefix("author ") {
            // `author NAME <EMAIL> TS TZ` — keep just the name.
            author = ident
                .split_once(" <")
                .map(|(name, _)| name)
                .unwrap_or(ident)
                .to_string();
        }
    }
    Ok(Commit {
        tree: tree.ok_or_else(|| format!("commit has no tree line: {text:?}"))?,
        parents,
        author,
        message: message.to_string(),
    })
}

/// Fetch and read a blob argument as a trimmed string.
pub fn read_arg(name: &str) -> Result<String, String> {
    caos(["get", &arg(name)])?;
    let text = fs::read_to_string(arg(name)).map_err(|e| format!("reading {name}: {e}"))?;
    Ok(text.trim().to_string())
}

/// Like [`read_arg`], but `Ok(None)` if the argument wasn't passed.
pub fn read_arg_opt(name: &str) -> Result<Option<String>, String> {
    if Path::new(&arg(name)).exists() {
        read_arg(name).map(Some)
    } else {
        Ok(None)
    }
}

/// (Re)create an empty scratch directory under `std::env::temp_dir()` (`/tmp`
/// inside Linux containers, `$TMPDIR` on macOS per-job host runs) and return
/// its path.
pub fn scratch(name: &str) -> Result<PathBuf, String> {
    let dir = std::env::temp_dir().join(name);
    if let Err(e) = fs::remove_dir_all(&dir) {
        if e.kind() != std::io::ErrorKind::NotFound {
            return Err(format!("clearing {}: {e}", dir.display()));
        }
    }
    fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Symlink `at` -> `target`, for staging an already-fetched CAS path into a
/// scratch tree before `caos put` (which resolves the link to the content's
/// recorded hash, so nothing is re-read).
pub fn link(target: impl AsRef<Path>, at: impl AsRef<Path>) -> Result<(), String> {
    let (target, at) = (target.as_ref(), at.as_ref());
    symlink(target, at)
        .map_err(|e| format!("symlink {} -> {}: {e}", at.display(), target.display()))
}

/// Child paths of `dir`, sorted for deterministic ordering.
pub fn entries(dir: &str) -> Result<Vec<PathBuf>, String> {
    let mut paths: Vec<PathBuf> = fs::read_dir(dir)
        .map_err(|e| format!("reading {dir}: {e}"))?
        .map(|e| {
            e.map(|e| e.path())
                .map_err(|e| format!("reading {dir}: {e}"))
        })
        .collect::<Result<_, _>>()?;
    paths.sort();
    Ok(paths)
}

/// The final path component of `p` as a string (entries never end in `..`).
pub fn file_name(p: &Path) -> String {
    p.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}

/// `&Path` as a `&str` for passing to `caos` (CAS paths are UTF-8).
pub fn path(p: &Path) -> &str {
    p.to_str().unwrap_or_default()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn env_dirs_and_scratch_honor_overrides_and_defaults() {
        let root = std::env::temp_dir().join(format!("worker-common-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&root);
        let cas = root.join("cas");
        let sec = root.join("secret");
        let tmp = root.join("tmp");
        fs::create_dir_all(&cas).unwrap();
        fs::create_dir_all(&sec).unwrap();
        fs::create_dir_all(&tmp).unwrap();
        fs::write(sec.join("tok"), "s3cr3t").unwrap();

        let prev_cas = std::env::var_os(CAS_DIR_ENV);
        let prev_sec = std::env::var_os(SECRET_DIR_ENV);
        let prev_tmp = std::env::var_os("TMPDIR");

        std::env::set_var(CAS_DIR_ENV, &cas);
        std::env::set_var(SECRET_DIR_ENV, &sec);
        std::env::set_var("TMPDIR", &tmp);

        assert_eq!(args_dir(), format!("{}/args", cas.display()));
        assert_eq!(arg("worker1"), format!("{}/args/worker1", cas.display()));
        assert_eq!(secret("tok").unwrap(), "s3cr3t");
        let s = scratch("run").unwrap();
        assert!(s.starts_with(&tmp), "scratch {s:?} not under {tmp:?}");
        assert_eq!(
            Arg::Host("darwin-arm64/xcode").token("base"),
            "--base:host=darwin-arm64/xcode"
        );

        match prev_cas {
            Some(v) => std::env::set_var(CAS_DIR_ENV, v),
            None => std::env::remove_var(CAS_DIR_ENV),
        }
        match prev_sec {
            Some(v) => std::env::set_var(SECRET_DIR_ENV, v),
            None => std::env::remove_var(SECRET_DIR_ENV),
        }
        match prev_tmp {
            Some(v) => std::env::set_var("TMPDIR", v),
            None => std::env::remove_var("TMPDIR"),
        }
        let _ = fs::remove_dir_all(&root);
    }
}
