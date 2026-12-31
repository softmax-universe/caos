//! Compute: the `/run` pipeline.
//!
//! A **WorkRequest** (`SPEC.md`) is an **ArgTree** to run plus runtime context
//! (an ancestor `stack` for cycle detection) that is
//! NOT part of the cache key. The ArgTree is a content-addressed git tree, so its
//! hash *is* the cache key with nothing keyed alongside it: the worker image,
//! and cache-busting `salt` ride inside it under
//! reserved entries. `/run?req=<argTreeHash>`
//! reads it, then: cache lookup (Redis) → run-cycle detection → image
//! resolution (a digest-pinned `docker://` ref used as-is, or a git-docker image
//! converted and pushed to the registry) → dispatch through the runner
//! rendezvous ([`crate::runner`]:
//! the job is matched to a long-polling runner, which posts back
//! `"<type> <hash>"`) — or `"promise <hash>"`, a map-then continuation the
//! worker left behind instead of a value, which [`resolve_promise`] resolves
//! *after* the worker has moved on (see `design/map-then.md`). A top-level run
//! also pins `refs/caos/res/<argTreeHash>` at the (fully resolved) result.
//! Results, converted images, and built layers are all cached in Redis
//! (best-effort).
//!
//! Workers never wait on other workers: a worker either computes a value or
//! describes the remaining work (its promise) and finishes its job. Only server
//! threads block, so any number of concurrent runs cannot deadlock — capacity
//! lives runner-side (the set of parked polls), not in a server semaphore.

use std::collections::{HashMap, HashSet};
use std::io::{BufRead, BufReader, Write};
use std::net::TcpStream;
use std::os::unix::ffi::OsStrExt;
use std::os::unix::fs::{symlink, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{mpsc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use sha2::{Digest, Sha256};

use crate::histogram::ByProbe;
use crate::storage::{fetch_blob, fetch_object, fetch_tree, store_git_blob, store_git_tree};
use crate::{Config, HttpError};

/// Repository name converted images are pushed under. They're addressed by
/// digest, so the name is arbitrary and fixed.
const REGISTRY_REPO: &str = "caos";

#[cfg(test)]
#[path = "native_identity_tests.rs"]
mod native_identity_tests;

/// Prefix marking the `image` parameter as an ordinary docker reference rather
/// than one of our git images (the default).
const DOCKER_SCHEME: &str = "docker://";

/// Media type for the uncompressed-tar layers we build from git trees. Base
/// layers pulled from another registry keep their own (often gzipped) media type.
const OCI_LAYER_MEDIA_TYPE: &str = "application/vnd.oci.image.layer.v1.tar";

/// A manifest layer descriptor: `(media_type, digest, size)`.
type ManifestLayer = (String, String, u64);

/// A base image's contribution to a stacked image: its manifest layers and its
/// config `diff_id`s (the uncompressed layer digests) — the lower part of the
/// stack our delta layers sit on. Returned by [`fetch_base`].
type BaseLayers = (Vec<ManifestLayer>, Vec<String>);

/// How long to wait on Redis before giving up and running uncached.
const REDIS_TIMEOUT: Duration = Duration::from_secs(5);

/// Result type a worker reports when its output is a map-then continuation to
/// resolve rather than a final value (the hash names the continuation tree).
const PROMISE_KIND: &str = "promise";

/// How long a `ref-then` waits when it names no `--timeout`.
const REF_WAIT_DEFAULT_SECS: u64 = 600;

/// Marker entry naming a curry node — a tree pairing a `base` image ref with an
/// `args` subtree of bound arguments (mirrors the client's `CURRY_MARKER`).
/// Promise resolution unwraps these server-side so `map`/`then` can be
/// curried images.
const CURRY_MARKER: &str = ".caos-curry";

/// Reserved suffix for the per-entry permission sidecars `import-image` writes.
const META_SUFFIX: &str = ".caosmeta";

/// Disambiguates temp dirs created across handler threads.
static TEMP_COUNTER: AtomicU64 = AtomicU64::new(0);

/// A **WorkRequest** (per `SPEC.md`): an `ArgTree` to run, plus the runtime
/// context that is deliberately NOT part of its cache key — the ancestor `stack`
/// (run-cycle detection). Only `arg_tree` is hashed and
/// cached; `stack` rides alongside it. The ArgTree carries the
/// worker image and salt under reserved entries, so its hash *is* the whole
/// cache key (`SPEC.md`: "The ArgTree is the cache key").
/// What asked for a run.
#[derive(Clone, Copy)]
enum Asker {
    /// A caller over HTTP: `GET /run`, or a ticket's own request.
    Client,
    /// An evaluation, which had to run this to walk a tree down to a path.
    Eval,
    /// A job: a promise it left behind, or its `POST /sub-run`.
    Job,
}

#[derive(Clone, Copy)]
struct WorkRequest<'a> {
    /// The ArgTree hash — the request's identity and cache key.
    arg_tree: &'a str,
    /// Ancestor ArgTree hashes (empty = top-level), for run-cycle detection.
    stack: &'a [String],
    /// The secrets the run carries as ephemeral context (design/secrets.md):
    /// matched + injected at every dispatch, threaded into promise sub-runs.
    /// NOT part of the ArgTree or the cache key.
    secrets: &'a crate::secrets::Context,
    /// What asked for this run. For the metrics only.
    asker: Asker,
}

/// `GET /resolve-image?image=<hex hash | docker://ref>` — the reference a
/// runner would pull for this image, and nothing else. A git-docker tree is
/// converted (and the convert is cached) exactly as a run would convert it.
///
/// This exists because the convert is otherwise INVISIBLE from outside the
/// server: a client can hand a git image to `run` and a worker can curry one,
/// but neither can learn the ref it resolved to. That left anyone who wants to
/// hand the resulting image to a *different* registry — a policy image bound
/// for a platform, say — reimplementing `convert_git_image` against the same
/// base, which is a second copy of the layer/diff_id/manifest arithmetic and a
/// second place for it to be wrong.
pub(crate) fn resolve_image_endpoint(config: &Config, query: &str) -> Result<Vec<u8>, HttpError> {
    let image = query_param(query, "image")
        .ok_or_else(|| HttpError::new(400, "resolve-image needs ?image=<hash|docker://ref>"))?;
    let reference = if crate::runner::is_native_base(&image) {
        let entries = std::collections::BTreeMap::from([(
            "base".to_string(),
            crate::runner::pool_oid(&image),
        )]);
        crate::runner::native_identity(&entries)?
    } else {
        resolve_image(config, &image)?
    };
    Ok(reference.into_bytes())
}

/// `GET /eval?root:<type>=<value>[&path=<path>]` — walk `.caos-expr` from a root
/// down to a path SERVER-SIDE, returning what falls out as `"<type> <hash>"`,
/// and memoize it.
///
/// **The ROOT is a typed argument, because the root is the only thing that
/// varies.** Both forms evaluate a path; they differ in where the walk starts,
/// so the type is named by the caller in the vocabulary every other typed value
/// in caos uses (`--base:hash=`, `--base:@@=`) rather than sniffed from a
/// value's shape:
///
/// * `root:hash=<oid>&path=<p>` — start from an object this store already holds.
/// * `root:@@=<locator>` — start from a PIN, fetching the commit if this store
///   lacks it ([`crate::locator`]). A locator carries its own `dir=`, so it
///   already says which path and `&path=` is refused alongside it; that
///   asymmetry is the difference between the two kinds of reference, not a wart.
///
/// This was two endpoints, `/eval-locator` and `/resolve-locator`, and the names
/// were the problem: `resolve` elsewhere in this tree means a RAW lookup that
/// cannot evaluate (`gitlinks::resolve`, `locator::resolve_root`), and
/// `/eval-locator` took no locator at all — it was named after its caller. One
/// operation with a typed root says what both were for.
///
/// **It exists because the walk is otherwise re-run by every client** that names
/// the same tree and path — a caos session names it three times over (its
/// `serve` resolver for `tools/list`, its `UserPromptSubmit` hook, and each tool
/// call's dispatch), in separate processes whose in-memory eval memo
/// (`caos-eval`) cannot be shared. And a client-side walk is CHATTY: measured,
/// ~54 fresh HTTP round trips — 0.1s over a loopback, ~30s over a cloud
/// session's tunnel. Here each hop is sub-millisecond and the client makes ONE
/// request.
///
/// The walk is [`resolve_promise`]'s `eval` step ([`ServerEvalHost`]); its
/// sub-builds already ride `/run`'s single-flight and memo, so concurrent
/// callers are correct and cheap on repeat even before the result cache below
/// skips the re-walk. A request carrying SecretReaderKeys skips that cache:
/// evaluation is where grants are decided and recorded (SPEC, "Secrets").
pub(crate) fn eval_endpoint(
    config: &Config,
    query: &str,
    secrets: &crate::secrets::Context,
    token: Option<&str>,
) -> Result<Vec<u8>, HttpError> {
    let by_hash = query_param(query, "root:hash");
    let by_locator = query_param(query, "root:@@");
    let path = query_param(query, "path");
    let purpose = query_param(query, "for");
    let purpose = purpose.as_deref();
    match (by_hash, by_locator) {
        (Some(_), Some(_)) => Err(HttpError::new(
            400,
            "eval names one root: root:hash=<oid> or root:@@=<locator>, not both",
        )),
        (None, None) => Err(HttpError::new(
            400,
            "eval needs a root: ?root:hash=<oid>&path=<p> or ?root:@@=<locator>",
        )),
        (Some(root), None) => {
            let path = path.ok_or_else(|| {
                HttpError::new(400, "root:hash=<oid> needs &path=<p> to evaluate within it")
            })?;
            eval_in_tree(config, &root, &path, secrets, purpose)
        }
        (None, Some(locator)) => {
            // A locator IS a path: `dir=` says which. Taking `&path=` as well
            // would leave two answers to one question.
            if path.is_some() {
                return Err(HttpError::new(
                    400,
                    "a locator carries its own `dir=`, so &path= has nothing to add",
                ));
            }
            eval_locator(config, &locator, secrets, token, purpose)
        }
    }
}

/// What a pinned locator names, as `"<kind> <hash>"`: its commit's tree,
/// descended to `dir=` by evaluation, or left unevaluated under `raw=1`.
pub(crate) fn eval_locator(
    config: &Config,
    locator: &str,
    secrets: &crate::secrets::Context,
    token: Option<&str>,
    purpose: Option<&str>,
) -> Result<Vec<u8>, HttpError> {
    let git_ref = git_locator::parse_git_ref(locator).map_err(|e| HttpError::new(400, e))?;
    let root = crate::locator::resolve_root(config, &git_ref, token)
        .map_err(|e| HttpError::new(502, format!("git ref {locator:?}: {e}")))?;
    if git_ref.raw {
        return raw_root(config, locator, &git_ref, &root).map(String::into_bytes);
    }
    let dir = git_ref.dir.as_deref().unwrap_or("");
    eval_in_tree(config, &root.to_string(), dir, secrets, purpose)
        .map_err(|e| HttpError::new(e.status(), format!("git ref {locator:?}: {}", e.message())))
}

/// [`eval_endpoint`]'s body once the root is an object this store holds. Both
/// root types land here, so a locator's descent and a direct one over the same
/// fetched root are ONE memo entry rather than two.
fn eval_in_tree(
    config: &Config,
    root: &str,
    path: &str,
    secrets: &crate::secrets::Context,
    purpose: Option<&str>,
) -> Result<Vec<u8>, HttpError> {
    evaluate(config, root, path, secrets, None, purpose).map(String::into_bytes)
}

/// Walk `root` down to `path`, returning `"<kind> <hash>"`, memoized on the
/// tree, the path, and whatever a grant could depend on
/// ([`crate::secrets::Context::walk_key`]). A cached result needs nothing
/// replayed: the walk's grant records are kept in redis too.
///
/// `parent` is the trace node the walk's dispatches are recorded under -- the
/// ticket of the request that asked, so what it had to evaluate shows up in
/// that request's trace. `None` names the walk's own continuation, which no
/// one reads. A memo hit does no work and records nothing, as for any reuse.
///
/// `purpose` is what a caller with no ticket said the walk is for (`/eval`'s
/// `for=`): it leads the walk's own trace label and decides nothing.
fn evaluate(
    config: &Config,
    root: &str,
    path: &str,
    secrets: &crate::secrets::Context,
    parent: Option<&str>,
    purpose: Option<&str>,
) -> Result<String, HttpError> {
    // Content-addressed by storing it, so the redis key is fixed-length.
    let identity = match secrets.walk_key() {
        None => format!("eval\u{0}{root}\u{0}{path}"),
        Some(scope) => format!("eval\u{0}{root}\u{0}{path}\u{0}{scope}"),
    };
    let id = store_git_blob(config, identity.as_bytes()).map_err(|e| HttpError::new(500, e))?;
    let key = result_key(config, &id.to_string());
    if let Ok(Some(result)) = cache_get(&config.redis_addr, &key) {
        return Ok(result);
    }
    let began = Instant::now();
    let result = match parent {
        Some(_) => walk(config, root, path, secrets, parent),
        None if config.trace_root.is_empty() => walk(config, root, path, secrets, None),
        None => {
            // A top-level walk on a stack that reports to a trace root (`Config::trace_root`).
            // It has no ticket, so what it dispatches (a tool's image build, which is where
            // `secrets-push` spends its time) would be recorded under a node nobody reads.
            // The walk's identity is its node: it joins the root and its dispatches hang off it.
            let node = id.to_string();
            crate::status::requested(config, &node);
            crate::status::started(config, &node);
            crate::status::session_call(
                config,
                &config.trace_root,
                &trace_label(
                    &purpose.map_or("eval".into(), |p| format!("{p}: eval")),
                    [path],
                ),
                &node,
            );
            let walked = walk(config, root, path, secrets, Some(&node));
            crate::status::ended(config, &node, walked.is_ok());
            walked
        }
    };
    EVAL_SECONDS.observe(secrets.probe(), began.elapsed());
    let result = result?;
    let _ = cache_set(&config.redis_addr, &key, &result);
    Ok(result)
}

/// Walk `root` down to `path`, returning `"<kind> <hash>"`.
fn walk(
    config: &Config,
    root: &str,
    path: &str,
    secrets: &crate::secrets::Context,
    parent: Option<&str>,
) -> Result<String, HttpError> {
    use gix::objs::tree::{Entry, EntryKind};

    let root_oid = gix::ObjectId::from_hex(root.as_bytes())
        .map_err(|_| HttpError::new(400, format!("root:hash={root:?} is not an object id")))?;
    // The `{in, eval}` continuation `resolve_promise` walks: `in` is the tree,
    // `eval` a blob naming the path within it.
    let eval_blob = store_git_blob(config, path.as_bytes()).map_err(|e| HttpError::new(500, e))?;
    let cont = store_git_tree(
        config,
        vec![
            Entry {
                mode: EntryKind::Tree.into(),
                filename: b"in".to_vec().into(),
                oid: root_oid,
            },
            Entry {
                mode: EntryKind::Blob.into(),
                filename: b"eval".to_vec().into(),
                oid: eval_blob,
            },
        ],
    )
    .map_err(|e| HttpError::new(500, e))?;

    // No salt and no stack: an eval is deterministic in its inputs, and this is
    // a top-level resolution with no ancestors. `parent` is only a trace label
    // here (no `then`, so no pool inheritance reads it): the asking request's
    // ticket when there is one, else the continuation names itself.
    let cont = cont.to_string();
    let (result, _caught) = resolve_promise(
        config,
        parent.unwrap_or(&cont),
        &cont,
        "",
        &[],
        secrets,
        Asker::Eval,
    )?;
    Ok(result)
}

/// A `raw=1` locator's answer: the pinned commit's own tree (or the subtree its
/// `dir=` names), unevaluated, as `"<kind> <hash>"`.
fn raw_root(
    config: &Config,
    locator: &str,
    git_ref: &git_locator::GitRef,
    root: &gix::ObjectId,
) -> Result<String, HttpError> {
    let (kind, hash) = raw_walk(config, root, git_ref.dir.as_deref().unwrap_or(""))
        .map_err(|e| HttpError::new(404, format!("git ref {locator:?}: {e}")))?;
    Ok(format!("{kind} {hash}"))
}

/// Walk `root` down `dir` by tree entries alone: no `.caos-expr` is applied on the
/// way, so what comes back is what the commit holds there.
fn raw_walk(
    config: &Config,
    root: &gix::ObjectId,
    dir: &str,
) -> Result<(&'static str, gix::ObjectId), String> {
    use gix::objs::tree::EntryKind;

    let mut hash = *root;
    let mut kind = "tree";
    for component in dir.split('/').filter(|c| !c.is_empty() && *c != ".") {
        if component == ".." {
            return Err("dir= may not contain `..`".to_string());
        }
        let (found, content) = fetch_object(config, &hash.to_string())?;
        if found != "tree" {
            return Err(format!("{component:?} is below a {found}, not a tree"));
        }
        let tree = gix::objs::TreeRef::from_bytes(&content, gix::hash::Kind::Sha1)
            .map_err(|e| format!("malformed tree {hash}: {e}"))?;
        let entry = tree
            .entries
            .iter()
            .find(|e| e.filename == component.as_bytes())
            .ok_or_else(|| format!("{component:?} is not in the pinned tree"))?;
        kind = match entry.mode.kind() {
            EntryKind::Tree => "tree",
            EntryKind::Commit => {
                return Err(format!(
                    "{component:?} is a submodule; raw=1 does not enter one"
                ))
            }
            _ => "blob",
        };
        hash = entry.oid.to_owned();
    }
    Ok((kind, hash))
}

/// A locator's object: its `rev`'s tree, descended to `dir=` by evaluation.
fn evaluate_locator(
    config: &Config,
    locator: &str,
    token: Option<&str>,
    secrets: &crate::secrets::Context,
    parent: Option<&str>,
) -> Result<String, HttpError> {
    let git_ref = git_locator::parse_git_ref(locator).map_err(|e| HttpError::new(400, e))?;
    let root = crate::locator::resolve_root(config, &git_ref, token)
        .map_err(|e| HttpError::new(502, format!("git ref {locator:?}: {e}")))?;
    if git_ref.raw {
        return raw_root(config, locator, &git_ref, &root);
    }
    let dir = git_ref.dir.as_deref().unwrap_or("");
    evaluate(config, &root.to_string(), dir, secrets, parent, None)
        .map_err(|e| HttpError::new(e.status(), format!("git ref {locator:?}: {}", e.message())))
}

/// `POST /submit` — form a request (SPEC, "Submitting work") and return
/// `tree <ArgTree>` and a `granted <name>…` line: the secrets a run of it
/// would be given. The body is JSON:
///
/// - `bundle`: a tree the client pushed, holding `args` (the call's entries,
///   ready) and, when `base` is a path, `root` (the tree it is a path in);
/// - `base`: `{"type": "path"|"locator"|"hash"|"docker", "value": …}`;
/// - `locators` (optional): `{name: locator}`, args evaluated here;
/// - `salt` (optional).
///
/// Everything that needs evaluating is evaluated here, so the client's whole
/// part is one push and this call.
pub(crate) fn submit(
    config: &Config,
    body: &[u8],
    secrets: &crate::secrets::Context,
    token: Option<&str>,
) -> Result<Vec<u8>, HttpError> {
    let json = parse_bundle_body(body)?;
    let (arg_tree, granted) = form_bundle(config, &json, secrets, token, None)?;
    Ok(format!("tree {arg_tree}\ngranted {granted}\n").into_bytes())
}

fn parse_bundle_body(body: &[u8]) -> Result<serde_json::Value, HttpError> {
    serde_json::from_slice(body).map_err(|e| HttpError::new(400, format!("body is not JSON: {e}")))
}

/// Form the request a `/submit` body states: its ArgTree, and the names of the
/// secrets a run of it would be given. This is where everything that needs
/// evaluating is evaluated, for `POST /submit` (which answers with the result)
/// and for a started bundle (which does it on the ticket's own thread, with
/// `parent` the ticket, so the evaluation is part of that ticket's trace).
fn form_bundle(
    config: &Config,
    json: &serde_json::Value,
    secrets: &crate::secrets::Context,
    token: Option<&str>,
    parent: Option<&str>,
) -> Result<(String, String), HttpError> {
    let bad = |message: String| HttpError::new(400, message);
    let text = |value: &serde_json::Value, what: &str| {
        value
            .as_str()
            .map(str::to_string)
            .ok_or_else(|| bad(format!("{what} must be a string")))
    };
    let bundle = text(&json["bundle"], "bundle")?;
    let entry = |name: &str| -> Result<Option<gix::objs::tree::Entry>, HttpError> {
        Ok(fetch_tree(config, &bundle)
            .map_err(|e| bad(format!("bundle {bundle}: {e}")))?
            .into_iter()
            .find(|e| e.name == name)
            .map(|e| named_entry(&e.name, e.mode, e.oid)))
    };
    let kind_hash = |result: String| -> Result<(String, String), HttpError> {
        result
            .split_once(' ')
            .map(|(k, h)| (k.to_string(), h.to_string()))
            .ok_or_else(|| HttpError::new(500, format!("malformed result {result:?}")))
    };

    let base_value = text(&json["base"]["value"], "base.value")?;
    let image = match json["base"]["type"].as_str() {
        Some("path") => {
            let root = entry("root")?.ok_or_else(|| bad("a path base needs bundle/root".into()))?;
            kind_hash(evaluate(
                config,
                &root.oid.to_string(),
                &base_value,
                secrets,
                parent,
                None,
            )?)?
            .1
        }
        Some("locator") => {
            kind_hash(evaluate_locator(
                config,
                &base_value,
                token,
                secrets,
                parent,
            )?)?
            .1
        }
        Some("hash") => base_value,
        Some("docker") => format!("docker://{base_value}"),
        Some("nix") => caos_eval::nix_base(&base_value).map_err(bad)?,
        other => return Err(bad(format!("unknown base type {other:?}"))),
    };

    let mut call = match entry("args")? {
        Some(args) => fetch_tree(config, &args.oid.to_string())
            .map_err(|e| bad(format!("bundle args: {e}")))?
            .into_iter()
            .map(|e| named_entry(&e.name, e.mode, e.oid))
            .collect(),
        None => Vec::new(),
    };
    if let Some(locators) = json["locators"].as_object() {
        for (name, locator) in locators {
            let locator = text(locator, "a locator")?;
            let (kind, hash) =
                kind_hash(evaluate_locator(config, &locator, token, secrets, parent)?)?;
            let oid = gix::ObjectId::from_hex(hash.as_bytes())
                .map_err(|_| HttpError::new(500, format!("{hash:?} is not an object id")))?;
            call.push(named_entry(name, caos_eval::mode_of_kind(&kind), oid));
        }
    }
    // A base may itself be a formed request, carried forward with more args.
    let (image, call) = match flat_arg_tree(config, &image)? {
        Some((inner, bound)) => (inner, merge_entries(bound, call)),
        None => (image, call),
    };
    let salt = json["salt"].as_str().unwrap_or("");
    let arg_tree = form_arg_tree(config, &image, call, salt)?;
    let granted = crate::secrets::granted_names(config, secrets, &args_entries(config, &arg_tree)?);
    Ok((arg_tree, granted.join(" ")))
}

/// A formed ArgTree's `base` and its other entries; `None` for anything else.
/// A git-docker image carries a `base` of its own, and `config.json`, which no
/// arg can be named.
fn flat_arg_tree(
    config: &Config,
    hash: &str,
) -> Result<Option<(String, Vec<gix::objs::tree::Entry>)>, HttpError> {
    if !(hash.len() == 40 && hash.bytes().all(|b| b.is_ascii_hexdigit())) {
        return Ok(None);
    }
    let Ok(entries) = fetch_tree(config, hash) else {
        return Ok(None);
    };
    if entries
        .iter()
        .any(|e| e.name == CURRY_MARKER || e.name == "config.json")
    {
        return Ok(None);
    }
    let Some(base) = entries.iter().find(|e| e.name == "base") else {
        return Ok(None);
    };
    let base = if base.mode.is_tree() {
        base.oid.to_string()
    } else {
        blob_string(config, &base.oid.to_string())?
    };
    let bound = entries
        .into_iter()
        .filter(|e| e.name != "base")
        .map(|e| named_entry(&e.name, e.mode, e.oid))
        .collect();
    Ok(Some((base, bound)))
}

/// `GET /run?req=<argTreeHash>` — run the ArgTree `<argTreeHash>` (which carries
/// the worker image and salt under reserved entries) and return its result
/// as `"<type> <hash>"`. (`req` is the query param's historical name; its value
/// is the ArgTree hash.)
///
/// The ArgTree being a content-addressed object means its hash *is* the cache key
/// (it captures everything — image, salt and the rest)
/// and the rendezvous id: an external run also pins
/// `refs/caos/res/<argTreeHash>` at the result, so a client can fetch it by ref.
/// Most worker sub-runs are promise resolutions the server performs itself
/// ([`run_work_request`] recursion). Detached worker work enters through
/// `POST /sub-run`, which starts this same pipeline with the launching job's
/// existing stack and secret store.
pub(crate) fn run(
    config: &Config,
    query: &str,
    secrets: &crate::secrets::Context,
) -> Result<RunResponse, HttpError> {
    run_with(config, query, |arg_tree| {
        run_work_request_receipt(
            config,
            &WorkRequest {
                arg_tree,
                stack: &[],
                secrets,
                asker: Asker::Client,
            },
        )
    })
}

fn run_with(
    config: &Config,
    query: &str,
    execute: impl FnOnce(&str) -> Result<(String, Origin, Option<String>), HttpError>,
) -> Result<RunResponse, HttpError> {
    let arg_tree = parse_arg_tree(query)?;
    // An HTTP run is by definition top-level: the run stack (cycle detection)
    // exists only inside the server, threaded through promise sub-runs.
    let result = execute(&arg_tree);
    // Top-level publication is part of `run_work_request`: a flight owner pins
    // before releasing its ownership, and waiters receive that combined
    // compute-and-publication outcome.
    let (result, origin, native_image) = result?;
    // Reporting must never convert or push an image, even if its independently
    // evictable image memo disappeared while the result memo survived.
    let image = native_image.or_else(|| {
        read_arg_tree(config, &arg_tree)
            .ok()
            .and_then(|(image, _)| {
                receipt_image(&image, |key| {
                    if std::env::var("CAOS_IMAGE_RESOLVE").as_deref() == Ok("none") {
                        return None;
                    }
                    cache_get(&config.redis_addr, key)
                        .ok()
                        .flatten()
                        .map(|digest| image_ref(config, &digest))
                })
            })
    });
    Ok(RunResponse::new(result, origin, image))
}

fn receipt_image(image: &str, lookup: impl FnOnce(&str) -> Option<String>) -> Option<String> {
    if let Some(reference) = image.strip_prefix(DOCKER_SCHEME) {
        return validate_docker_reference(reference)
            .ok()
            .map(|_| reference.to_string());
    }
    lookup(&format!("caos:image:{image}"))
}

/// Whether a run's result came from executing the worker or from a result that
/// was already there, for ONE invocation (README, "Run receipts").
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Origin {
    /// This invocation ran the worker. `X-Caos-Cache: miss`.
    Executed,
    /// This invocation did not run the worker: the result was in the cache, or
    /// it waited on an identical in-flight invocation that did run it.
    /// `X-Caos-Cache: hit`.
    CacheHit,
}

/// The header carrying [`Origin`].
pub(crate) const CACHE_HEADER: &str = "X-Caos-Cache";
/// The header carrying the resolved worker image reference.
pub(crate) const IMAGE_HEADER: &str = "X-Caos-Image";

/// A `GET /run` answer: the result line and the receipt for this invocation.
pub(crate) struct RunResponse {
    pub(crate) body: Vec<u8>,
    pub(crate) headers: Vec<(&'static str, String)>,
}

impl RunResponse {
    fn new(result: String, origin: Origin, image: Option<String>) -> RunResponse {
        let cache = match origin {
            Origin::Executed => "miss",
            Origin::CacheHit => "hit",
        };
        let mut headers = vec![(CACHE_HEADER, cache.to_string())];
        if let Some(image) = image {
            headers.push((IMAGE_HEADER, image));
        }
        RunResponse {
            body: format!("{result}\n").into_bytes(),
            headers,
        }
    }
}

/// Parse and validate the request identity.
fn parse_arg_tree(query: &str) -> Result<String, HttpError> {
    let arg_tree = query_param(query, "req")
        .ok_or_else(|| HttpError::new(400, "missing 'req' query parameter"))?;
    if arg_tree.len() != 40
        || !arg_tree
            .bytes()
            .all(|byte| byte.is_ascii_digit() || matches!(byte, b'a'..=b'f'))
    {
        return Err(HttpError::new(
            400,
            format!("invalid arg-tree hash: {arg_tree:?}"),
        ));
    }
    Ok(arg_tree)
}

/// Run WorkRequest `request` (its ArgTree, with `request.stack` the chain of
/// ancestor ArgTree hashes — empty = top-level), returning the fully-resolved
/// `"<type> <hash>"`. The whole pipeline behind both `GET /run` and promise
/// sub-runs: cache lookup → run-cycle detection → the container run → promise
/// resolution → cache store → top-level result publication.
/// The redis key an ArgTree's result is cached under.
///
/// Unprefixed when no namespace is configured, so a deployment that sets nothing
/// keeps the keys it already has and nothing has to be migrated.
fn result_key(config: &Config, arg_tree: &str) -> String {
    if config.cache_namespace.is_empty() {
        format!("caos:result:{arg_tree}")
    } else {
        format!("caos:result:{}:{arg_tree}", config.cache_namespace)
    }
}

/// Work requests since this server started, by [`Asker`] and then by whether
/// the request was a prober's. Every arrival counts, whether it is then
/// served from the cache or run.
static WORK_REQUESTS: [[AtomicU64; 2]; 3] = [const { [const { AtomicU64::new(0) }; 2] }; 3];

/// How long each evaluation took that was not answered from its memo: the
/// walk down to the path, with whatever it had to build or run on the way.
static EVAL_SECONDS: ByProbe = ByProbe::new();

/// The compute half of `GET /metrics`, in Prometheus text format.
pub(crate) fn metrics() -> String {
    let mut text = "# HELP caos_work_requests_total Work requests received, by what asked: a client, an evaluation, or a running job. Cache hits included.\n\
                    # TYPE caos_work_requests_total counter\n"
        .to_string();
    for (asker, counts) in ["client", "eval", "job"].iter().zip(&WORK_REQUESTS) {
        for probe in [false, true] {
            text.push_str(&format!(
                "caos_work_requests_total{{from=\"{asker}\",probe=\"{probe}\"}} {}\n",
                counts[probe as usize].load(Ordering::Relaxed)
            ));
        }
    }
    text + &EVAL_SECONDS.render(
        "caos_eval_seconds",
        "How long an evaluation took that was not answered from its memo.",
    )
}

fn run_work_request(config: &Config, request: &WorkRequest) -> Result<String, HttpError> {
    run_work_request_receipt(config, request).map(|(result, _, _)| result)
}

/// Bind executable content before any cache/flight lookup. Never trust a caller
/// supplied identity arg: discovery selects from live worker advertisements.
fn bind_native_request(
    config: &Config,
    arg_tree: &str,
    image: &str,
) -> Result<Option<(String, String)>, HttpError> {
    if !crate::runner::is_native_base(image) {
        return Ok(None);
    }
    let mut entries = args_entries(config, arg_tree)?;
    entries.remove(crate::runner::NATIVE_IDENTITY_ARG);
    let digest = crate::runner::native_identity(&entries)?;
    let oid = store_git_blob(config, digest.as_bytes()).map_err(|e| HttpError::new(500, e))?;
    let mut tree: Vec<_> = fetch_tree(config, arg_tree)
        .map_err(|e| HttpError::new(400, e))?
        .into_iter()
        .filter(|e| e.name != crate::runner::NATIVE_IDENTITY_ARG)
        .map(|e| named_entry(&e.name, e.mode, e.oid))
        .collect();
    tree.push(named_entry(
        crate::runner::NATIVE_IDENTITY_ARG,
        gix::objs::tree::EntryKind::Blob.into(),
        oid,
    ));
    let bound = store_git_tree(config, tree).map_err(|e| HttpError::new(500, e))?;
    Ok(Some((bound.to_string(), digest)))
}

/// [`run_work_request`], also saying whether THIS invocation executed the
/// worker or was served a result someone else (or an earlier call) produced.
fn run_work_request_receipt(
    config: &Config,
    request: &WorkRequest,
) -> Result<(String, Origin, Option<String>), HttpError> {
    WORK_REQUESTS[request.asker as usize][request.secrets.probe() as usize]
        .fetch_add(1, Ordering::Relaxed);
    let (image, _) = read_arg_tree(config, request.arg_tree)?;
    let binding = bind_native_request(config, request.arg_tree, &image)?;
    let bound_request = WorkRequest {
        arg_tree: binding
            .as_ref()
            .map(|(bound, _)| bound.as_str())
            .unwrap_or(request.arg_tree),
        ..*request
    };
    let (result, origin) = run_prepared_request(config, &bound_request)?;
    if binding.is_some() && request.stack.is_empty() {
        pin_result(config, request.arg_tree, &result)?;
    }
    Ok((result, origin, binding.map(|(_, digest)| digest)))
}

fn run_prepared_request(
    config: &Config,
    request: &WorkRequest,
) -> Result<(String, Origin), HttpError> {
    let WorkRequest {
        arg_tree,
        stack,
        secrets: _,
        asker: _,
    } = *request;
    // Unpack the ArgTree's reserved worker `base` (an embedded tree for a git
    // image, a ref blob for `docker://`) and cache-busting `salt`. Both are part
    // of the ArgTree — hence part of the cache key — and inherited by any
    // promise sub-runs this request leaves behind.
    let (image, salt) = read_arg_tree(config, arg_tree)?;
    if image.is_empty() {
        return Err(HttpError::new(400, "request has empty image"));
    }

    // The ArgTree hash is the cache key (it captures image, salt and every
    // other arg), NAMESPACED by the stack — see `Config::cache_namespace`, which
    // covers the one thing the ArgTree cannot: which build of caos produced the
    // answer. The value is
    // the final result "<type> <hash>" — a promise is resolved before it's cached,
    // so a hit never re-resolves. A hit skips image conversion and the container
    // run. Redis is best-effort: a lookup error just means we run uncached.
    let key = &result_key(config, arg_tree);
    // Priority is scheduling metadata, never part of the key above. A request
    // that arrives while an identical one is already waiting for (or running
    // on) a runner dedupes onto it via single-flight, so raise that job to the
    // max of the two priorities: unconditionally, since a request at the
    // default 0 still lifts a job waiting at -5. Nothing is raised when the
    // first request has not dispatched its job yet (it is still resolving its
    // image, say); that job then waits at the first request's priority
    // (design/runner-protocol.md, "Priority").
    crate::runner::raise_priority(arg_tree, request.secrets.priority());
    serve_request(
        arg_tree,
        stack,
        || match cache_get(&config.redis_addr, key) {
            Ok(Some(result)) => {
                eprintln!("cache hit: arg_tree={arg_tree} -> {result}");
                Ok(Some(result))
            }
            Ok(None) => {
                eprintln!("cache miss: arg_tree={arg_tree} (image={image}); running worker");
                Ok(None)
            }
            Err(e) => {
                eprintln!("cache lookup failed ({e}); running worker: arg_tree={arg_tree}");
                Err(e)
            }
        },
        || cache_get(&config.redis_addr, key),
        || run_dispatch(config, request, &image, &salt, key),
        |result| pin_result(config, arg_tree, result),
    )
    .map_err(|(status, msg)| HttpError::new(status, msg))
}

/// The single-flight pipeline behind [`run_work_request_receipt`], with its
/// effects passed in so the receipt it reports can be tested without a redis,
/// registry or runner: `lookup` is the first cache read, `reread` the one
/// after claiming the flight, `execute` the worker run plus cache store,
/// `publish` the top-level result pin.
///
/// The returned [`Origin`] is a property of THIS call. `Executed` is reported
/// only by the arrival whose `execute` ran; a cache hit, a post-claim re-read
/// hit, and a waiter on an in-flight run all report `CacheHit`, so of N
/// identical concurrent calls that start one run exactly one reports
/// `Executed`.
fn serve_request(
    arg_tree: &str,
    stack: &[String],
    lookup: impl FnOnce() -> Result<Option<String>, String>,
    reread: impl FnOnce() -> Result<Option<String>, String>,
    execute: impl FnOnce() -> Result<String, (u16, String)>,
    publish: impl FnOnce(&str) -> Result<(), HttpError>,
) -> Result<(String, Origin), (u16, String)> {
    if let Ok(Some(result)) = lookup() {
        return complete_cache_hit(arg_tree, stack, result, publish)
            .map(|result| (result, Origin::CacheHit));
    }

    // Re-entering an ArgTree already on the stack has no fixpoint — fail, listing
    // the cycle. (A cache hit can't be on the stack: a cyclic computation never
    // completes, so it never caches, which is why checking only on a miss is
    // sound.) The ArgTree hash is exactly this frame's identity.
    if let Some(pos) = stack.iter().position(|f| f == arg_tree) {
        let mut cycle: Vec<&str> = stack[pos..].iter().map(String::as_str).collect();
        cycle.push(arg_tree);
        let listing = cycle.join("\n  -> ");
        eprintln!("run cycle detected:\n  {listing}");
        return Err((400, format!("run cycle detected:\n  {listing}")));
    }

    // Single-flight: identical concurrent requests share one run. A diamond
    // DAG (parallel map children with a shared dependency) otherwise computes
    // the shared node once per concurrent parent — same result, wasted
    // containers. The first arrival runs; later ones park on a channel and
    // get the same final result.
    //
    // Parking needs a waits-for check (predicted in design/map-then.md): in a
    // CYCLIC graph, the in-flight run we'd park on can transitively depend on
    // one of OUR ancestors — parking then closes a cross-thread wait cycle
    // the local stack check above cannot see (the old always-duplicate
    // behavior escaped it by re-running until the repeat landed on one
    // thread's stack). `park_would_deadlock` walks the parked-waiter graph
    // for exactly that reachability; an unsafe arrival runs independently —
    // the duplicate grows its descendants' stacks and the genuine cycle then
    // errors cleanly. An owner guard clears and broadcasts if its thread
    // unwinds; a waiter never promotes itself merely because a valid run is
    // slow, since duplicate execution may repeat external side effects.
    let (outcome, owner, origin) = match claim_flight_after_miss(arg_tree, stack, reread) {
        FlightDisposition::Run(owner) => (execute(), owner, Origin::Executed),
        FlightDisposition::Complete {
            outcome,
            cache_hit,
            owner,
        } => {
            // A hit HERE is the post-claim re-read catching a result that
            // landed while this arrival was between its own miss and the
            // flight — the near-duplicate the re-read exists to prevent.
            // Logged beside the ordinary hit/miss lines because it is the
            // only place that saving is visible; the trace records nothing
            // for it, since this arrival performed no work.
            if cache_hit {
                eprintln!("cache hit after claiming the flight: arg_tree={arg_tree}");
            }
            // Either way this arrival ran nothing: it re-read a result, or it
            // waited on the owner's run. The owner alone reports `Executed`.
            (outcome, owner, Origin::CacheHit)
        }
    };
    let outcome = match owner {
        // Any top-level participant marks the shared flight for publication,
        // even when its executor entered as a promise sub-run. The owner keeps
        // the flight fenced until that publication finishes.
        Some(owner) => owner.finish_with(outcome, publish),
        // A waiter receives the owner's already-published outcome. The only
        // ownerless executor is a cycle-breaking sub-run: an external request
        // has no ancestors, so it can never take the unsafe path.
        None => outcome,
    };
    outcome.map(|result| (result, origin))
}

/// The dispatch + promise-resolution + cache-store tail of [`run_work_request`],
/// factored out so single-flight can broadcast its outcome. The error type is
/// `(status, message)` — a plain-data [`HttpError`] that can be cloned to every
/// waiter.
///
/// This is also the whole of the traced path (SPEC.md "Tracing"): only an
/// arrival that actually RUNS the work gets here, so a cache hit and a
/// single-flight waiter record nothing. That is what makes the reader's
/// inference sound — a child whose record ended before its parent started was
/// reused rather than re-run, and it would not be if every consumer appended.
fn run_dispatch(
    config: &Config,
    request: &WorkRequest,
    image: &str,
    salt: &str,
    key: &str,
) -> Result<String, (u16, String)> {
    // `requested` before anything else, `ended` however we leave — including
    // the continuation resolution inside, which is why this wraps the whole
    // body rather than sitting beside the runner dispatch. A promise's children
    // are started after the worker has exited, so an `ended` that stopped at
    // the container would place every child after its parent's end and make
    // the reader call all of them evicted-and-rerun.
    crate::status::requested(config, request.arg_tree);
    let outcome = run_dispatch_inner(config, request, image, salt, key);
    crate::status::ended(config, request.arg_tree, outcome.is_ok());
    outcome
}

fn run_dispatch_inner(
    config: &Config,
    request: &WorkRequest,
    image: &str,
    salt: &str,
    key: &str,
) -> Result<String, (u16, String)> {
    let WorkRequest {
        arg_tree,
        stack,
        secrets,
        asker: _,
    } = *request;
    let fail = |e: HttpError| (e.status(), e.message().to_string());

    // Promise sub-runs see this computation as an ancestor.
    let mut child_stack: Vec<String> = stack.to_vec();
    child_stack.push(arg_tree.to_string());

    // Run the worker through the runner rendezvous: resolve the image to a
    // docker-pullable ref (always sent — a warm runner that pinned the image
    // ignores it, and conversion is Redis-cached, so re-resolving is a lookup),
    // read the ArgTree's top level (what runners' required args match
    // against), and hand the job to a polling runner. The dispatch blocks this
    // server thread until a runner posts the result; capacity is runner-side
    // (the set of parked polls), so there's no server-side slot to hold.
    let result = {
        let arg_entries = args_entries(config, arg_tree).map_err(fail)?;
        let image_ref = if crate::runner::is_native_base(image) {
            let oid = arg_entries
                .get(crate::runner::NATIVE_IDENTITY_ARG)
                .ok_or_else(|| (503, "native request has no bound identity".to_string()))?;
            let digest = blob_string(config, oid).map_err(fail)?;
            if !crate::runner::valid_native_image(&digest) {
                return Err((400, "invalid bound native digest".to_string()));
            }
            digest
        } else {
            resolve_image(config, image).map_err(fail)?
        };
        crate::blacklist::check_job(
            config,
            secrets.reader_digests(),
            arg_tree,
            &arg_entries,
            &image_ref,
        )
        .map_err(fail)?;
        // Find the secrets this job's identity is entitled to (SPEC, "Secrets"):
        // those of every image evaluation granted that ours contains. They ride
        // out of band in the job payload — never in the ArgTree, so never in the
        // cache key — and the container runner drops them at `/secret/<name>`.
        // Read from `arg_entries` before dispatch takes ownership of it.
        let granted = crate::secrets::grant(config, secrets, &arg_entries);
        let packet_plane = match &config.rocaos {
            Some(rocaos) => rocaos
                .mint_job_lease(arg_entries.get("workspace").map(String::as_str))
                .map_err(|e| fail(HttpError::new(500, e)))?,
            None => None,
        };
        register_active_arg_tree(arg_tree);
        let dispatched = crate::runner::dispatch(
            arg_tree,
            arg_entries,
            &image_ref,
            granted,
            crate::runner::RequestMeta {
                probe: secrets.probe(),
                priority: secrets.priority(),
                packet_plane,
            },
            |sub_request| start_sub_run(config, sub_request, &child_stack, secrets),
            |note| match note {
                crate::runner::Note::Started => crate::status::started(config, arg_tree),
                crate::runner::Note::OutTrace(oid) => {
                    crate::status::out_trace(config, arg_tree, &oid)
                }
            },
        );
        unregister_active_arg_tree(arg_tree);
        dispatched.map_err(fail)?
    };

    if result_hash(&result).is_empty() {
        eprintln!("worker produced no result on stdout: arg_tree={arg_tree}");
        return Err((500, "worker produced no result on stdout".to_string()));
    }

    // A promise is not a value: the worker exited leaving a map-then continuation
    // behind. Resolve it — the container (and its slot) are already gone.
    let (result, caught) = match result.split_once(' ') {
        Some((PROMISE_KIND, cont)) => {
            eprintln!("resolving promise: arg_tree={arg_tree} -> continuation {cont}");
            resolve_promise(
                config,
                arg_tree,
                cont,
                salt,
                &child_stack,
                secrets,
                Asker::Job,
            )
            .map_err(fail)?
        }
        _ => (result, false),
    };

    // Cache the (resolved) result for next time (best-effort) — unless a `catch`
    // folded a sub-run failure into it. A failed sub-run is deliberately never
    // cached; memoizing the parent that swallowed it would reintroduce exactly
    // the memoized red that rule exists to prevent, and make it unretryable.
    if caught {
        eprintln!("ran worker: arg_tree={arg_tree} -> {result} (not cached: caught a failure)");
    } else {
        match cache_set(&config.redis_addr, key, &result) {
            Ok(()) => eprintln!("ran worker: arg_tree={arg_tree} -> {result} (cached)"),
            Err(e) => {
                eprintln!("ran worker: arg_tree={arg_tree} -> {result} (cache store failed: {e})")
            }
        }
    }

    Ok(result)
}

/// Admit an exact detached child request while the parent job is still in
/// flight. Ownership crosses the thread boundary here: the server clones the
/// current unhashed context, while the worker sends only the child hash and its
/// job-scoped nonce. Validation happens before acknowledgment so a missing or
/// malformed request is not reported as queued.
fn start_sub_run(
    config: &Config,
    arg_tree: &str,
    stack: &[String],
    secrets: &crate::secrets::Context,
) -> Result<(), HttpError> {
    let (image, _) = read_arg_tree(config, arg_tree)?;
    if image.is_empty() {
        return Err(HttpError::new(400, "sub-run request has empty image"));
    }

    let config = config.clone();
    let arg_tree = arg_tree.to_string();
    let stack = stack.to_vec();
    let secrets = secrets.clone();
    std::thread::spawn(move || {
        let result = run_work_request(
            &config,
            &WorkRequest {
                arg_tree: &arg_tree,
                stack: &stack,
                secrets: &secrets,
                asker: Asker::Job,
            },
        );
        match result {
            Ok(result) => eprintln!("sub-run completed: arg_tree={arg_tree} -> {result}"),
            Err(error) => eprintln!("sub-run failed: arg_tree={arg_tree}: {}", error.message()),
        }
    });
    Ok(())
}

// ---- Single-flight -----------------------------------------------------------

/// A run's outcome in plain data, so it can be sent to every parked waiter.
type Outcome = Result<String, (u16, String)>;

struct FlightEntry {
    waiters: Vec<mpsc::Sender<Outcome>>,
    /// At least one participant is a top-level HTTP run and therefore needs
    /// the result pinned before the flight completes.
    publish_result: bool,
}

/// In-flight runs: ArgTree hash → the flight's waiters and publication need.
fn flights() -> &'static Mutex<HashMap<String, FlightEntry>> {
    static FLIGHTS: OnceLock<Mutex<HashMap<String, FlightEntry>>> = OnceLock::new();
    FLIGHTS.get_or_init(|| Mutex::new(HashMap::new()))
}

/// One parked waiter: its ancestor stack, and the ArgTree it waits on — an
/// edge of the waits-for graph `park_would_deadlock` walks. The ID prevents a
/// delayed guard from removing an identical edge belonging to a later flight.
struct ParkedEdge {
    id: u64,
    stack: Vec<String>,
    target: String,
}

struct ParkedState {
    next_id: u64,
    edges: Vec<ParkedEdge>,
}

/// Every parked waiter, as the edges of that graph.
fn parked() -> &'static Mutex<ParkedState> {
    static PARKED: OnceLock<Mutex<ParkedState>> = OnceLock::new();
    PARKED.get_or_init(|| {
        Mutex::new(ParkedState {
            next_id: 0,
            edges: Vec::new(),
        })
    })
}

/// Would parking a waiter (ancestry `stack`) on in-flight `arg_tree` close a wait
/// cycle? True iff `arg_tree`'s in-progress subtree — reached transitively through
/// parked waiters (a waiter whose ancestry contains a frontier ArgTree descends
/// from it, so the frontier ArgTree's completion awaits the waiter's target) —
/// contains one of OUR ancestors: that ancestor's completion awaits us, so
/// waiting on `arg_tree` would deadlock.
fn park_would_deadlock(arg_tree: &str, stack: &[String]) -> bool {
    let parked = parked().lock().expect("parked lock");
    let mut frontier: Vec<String> = vec![arg_tree.to_string()];
    let mut seen: HashSet<String> = HashSet::new();
    seen.insert(arg_tree.to_string());
    while let Some(cur) = frontier.pop() {
        if stack.contains(&cur) {
            return true;
        }
        for edge in &parked.edges {
            if edge.stack.contains(&cur) && seen.insert(edge.target.clone()) {
                frontier.push(edge.target.clone());
            }
        }
    }
    false
}

enum Flight {
    /// Nobody is running this request: run it (and `finish_flight` after).
    Owner(FlightOwner),
    /// Someone is: park here for their outcome. The guard unregisters the
    /// waits-for edge when the wait ends (either way).
    Waiter(mpsc::Receiver<Outcome>, ParkGuard),
    /// Someone is, but parking would deadlock: run independently.
    Unsafe,
}

enum FlightDisposition {
    /// This arrival must execute. `Some` owns the canonical flight; `None` is
    /// the independent duplicate required to expose a cross-thread cycle.
    Run(Option<FlightOwner>),
    /// A live owner or the post-claim cache re-read supplied the outcome. The
    /// latter retains its owner so top-level publication happens before the
    /// flight is released.
    Complete {
        outcome: Outcome,
        cache_hit: bool,
        owner: Option<FlightOwner>,
    },
}

/// Join the flight after an initial cache miss, then re-read the cache if this
/// arrival will execute. A miss can be descheduled before it reaches the flight
/// table; the previous owner may finish, cache, and remove its entry meanwhile.
/// The new owner must therefore check again while its ownership excludes any
/// other ordinary in-process executor. Unsafe cycle-breaking duplicates also
/// re-read before repeating possibly effectful work.
fn claim_flight_after_miss(
    arg_tree: &str,
    stack: &[String],
    reread_cache: impl FnOnce() -> Result<Option<String>, String>,
) -> FlightDisposition {
    match join_flight(arg_tree, stack) {
        Flight::Owner(owner) => match reread_cache() {
            Ok(Some(result)) => {
                eprintln!("cache hit after single-flight claim: arg_tree={arg_tree} -> {result}");
                let outcome = Ok(result);
                FlightDisposition::Complete {
                    outcome,
                    cache_hit: true,
                    owner: Some(owner),
                }
            }
            Ok(None) => FlightDisposition::Run(Some(owner)),
            Err(error) => {
                eprintln!(
                    "cache lookup after single-flight claim failed ({error}); running worker: arg_tree={arg_tree}"
                );
                FlightDisposition::Run(Some(owner))
            }
        },
        Flight::Unsafe => match reread_cache() {
            Ok(Some(result)) => {
                eprintln!("cache hit before cycle-breaking run: arg_tree={arg_tree} -> {result}");
                FlightDisposition::Complete {
                    outcome: Ok(result),
                    cache_hit: true,
                    owner: None,
                }
            }
            Ok(None) => {
                eprintln!(
                    "single-flight: arg_tree={arg_tree} parking would deadlock; running independently"
                );
                FlightDisposition::Run(None)
            }
            Err(error) => {
                eprintln!(
                    "cache lookup before cycle-breaking run failed ({error}); running independently: arg_tree={arg_tree}"
                );
                FlightDisposition::Run(None)
            }
        },
        Flight::Waiter(rx, guard) => {
            let outcome = wait_for_flight(arg_tree, rx, guard);
            FlightDisposition::Complete {
                outcome,
                cache_hit: false,
                owner: None,
            }
        }
    }
}

/// Complete a cache hit without letting an external caller bypass a live
/// flight. A top-level hit either owns a short publication-only flight or waits
/// for the existing owner's newer compute-and-publication outcome. Promise
/// sub-runs keep the direct cache-hit path: they publish no durable result ref,
/// and joining after a hit would add waits-for edges that cache resolution does
/// not need.
fn complete_cache_hit(
    arg_tree: &str,
    stack: &[String],
    result: String,
    publish: impl FnOnce(&str) -> Result<(), HttpError>,
) -> Outcome {
    if !stack.is_empty() {
        return Ok(result);
    }
    match join_flight(arg_tree, stack) {
        Flight::Owner(owner) => owner.finish_with(Ok(result), publish),
        Flight::Waiter(rx, guard) => wait_for_flight(arg_tree, rx, guard),
        Flight::Unsafe => Err((
            500,
            format!("top-level cache hit for {arg_tree} could not join its result flight"),
        )),
    }
}

fn wait_for_flight(arg_tree: &str, rx: mpsc::Receiver<Outcome>, guard: ParkGuard) -> Outcome {
    let outcome = rx.recv();
    drop(guard);
    match outcome {
        Ok(outcome) => {
            eprintln!("single-flight: arg_tree={arg_tree} joined an in-flight run");
            outcome
        }
        Err(_) => Err((
            500,
            format!("single-flight owner for {arg_tree} ended without an outcome"),
        )),
    }
}

/// The unique owner of one in-process flight. Normal completion explicitly
/// broadcasts its outcome. Unwinding is a provable owner loss, so Drop clears
/// the entry and wakes waiters with an error; a later request may then own it.
struct FlightOwner {
    arg_tree: String,
    finished: bool,
}

impl FlightOwner {
    #[cfg(test)]
    fn finish(mut self, outcome: &Outcome) {
        finish_flight(&self.arg_tree, outcome);
        self.finished = true;
    }

    /// If an external participant requested durable publication, publish while
    /// this owner remains in the flight table, then broadcast the combined
    /// outcome. A publication failure is therefore seen by every waiter.
    fn finish_with(
        mut self,
        outcome: Outcome,
        publish: impl FnOnce(&str) -> Result<(), HttpError>,
    ) -> Outcome {
        let outcome = if reserve_publication_or_finish(&self.arg_tree, &outcome) {
            match outcome {
                Ok(result) => match publish(&result) {
                    Ok(()) => Ok(result),
                    Err(error) => Err((error.status(), error.message().to_string())),
                },
                Err(error) => Err(error),
            }
        } else {
            // `reserve_publication_or_finish` already removed the flight and
            // broadcast this outcome atomically with deciding no pin was needed.
            self.finished = true;
            return outcome;
        };
        finish_flight(&self.arg_tree, &outcome);
        self.finished = true;
        outcome
    }
}

impl Drop for FlightOwner {
    fn drop(&mut self) {
        if self.finished {
            return;
        }
        finish_flight(
            &self.arg_tree,
            &Err((
                500,
                format!("single-flight owner for {} was lost", self.arg_tree),
            )),
        );
    }
}

/// Removes this waiter's waits-for edge on drop.
struct ParkGuard {
    id: u64,
}

impl Drop for ParkGuard {
    fn drop(&mut self) {
        let mut parked = parked().lock().expect("parked lock");
        if let Some(pos) = parked.edges.iter().position(|edge| edge.id == self.id) {
            parked.edges.swap_remove(pos);
        }
    }
}

fn join_flight(arg_tree: &str, stack: &[String]) -> Flight {
    let mut table = flights().lock().expect("flights lock");
    match table.get_mut(arg_tree) {
        Some(flight) => {
            // The waits-for check runs under the flights lock, so a
            // concurrent park can't slip in between the check and the edge
            // registration.
            if park_would_deadlock(arg_tree, stack) {
                return Flight::Unsafe;
            }
            let (tx, rx) = mpsc::channel();
            let id = {
                let mut parked = parked().lock().expect("parked lock");
                let id = parked.next_id;
                parked.next_id = parked
                    .next_id
                    .checked_add(1)
                    .expect("parked waiter ID space exhausted");
                parked.edges.push(ParkedEdge {
                    id,
                    stack: stack.to_vec(),
                    target: arg_tree.to_string(),
                });
                id
            };
            flight.waiters.push(tx);
            // An external request may join a flight whose executor is a
            // promise sub-run. Record its need here so that executor publishes
            // before waking it.
            if stack.is_empty() {
                flight.publish_result = true;
            }
            Flight::Waiter(rx, ParkGuard { id })
        }
        None => {
            table.insert(
                arg_tree.to_string(),
                FlightEntry {
                    waiters: Vec::new(),
                    publish_result: stack.is_empty(),
                },
            );
            Flight::Owner(FlightOwner {
                arg_tree: arg_tree.to_string(),
                finished: false,
            })
        }
    }
}

/// Decide, under the flight-table lock, whether successful completion needs a
/// publication phase. If it does, leave the entry present so new arrivals keep
/// waiting while the ref is pinned. Otherwise remove and broadcast now; an
/// external request racing this decision either marks the existing flight
/// first or becomes the next owner after removal.
fn reserve_publication_or_finish(arg_tree: &str, outcome: &Outcome) -> bool {
    let waiters = {
        let mut table = flights().lock().expect("flights lock");
        if outcome.is_ok()
            && table
                .get(arg_tree)
                .is_some_and(|flight| flight.publish_result)
        {
            return true;
        }
        take_flight(&mut table, arg_tree)
    };
    broadcast(waiters, outcome);
    false
}

/// Broadcast the outcome to every parked waiter and clear the entry. Only the
/// owner calls this; an unsafe cycle-breaking duplicate must not steal its
/// waiters or publish a cycle error as the canonical flight outcome.
fn finish_flight(arg_tree: &str, outcome: &Outcome) {
    let waiters = {
        let mut table = flights().lock().expect("flights lock");
        take_flight(&mut table, arg_tree)
    };
    broadcast(waiters, outcome);
}

fn take_flight(
    table: &mut HashMap<String, FlightEntry>,
    arg_tree: &str,
) -> Vec<mpsc::Sender<Outcome>> {
    let waiters = table
        .remove(arg_tree)
        .map(|flight| flight.waiters)
        .unwrap_or_default();
    // A sent outcome no longer waits on this flight, even if the receiving
    // thread has not yet been scheduled to drop its ParkGuard. Remove the
    // completed edges while still holding the flights lock so a new flight for
    // the same key cannot register an edge that this completion would mistake
    // for one of its own.
    parked()
        .lock()
        .expect("parked lock")
        .edges
        .retain(|edge| edge.target != arg_tree);
    waiters
}

fn broadcast(waiters: Vec<mpsc::Sender<Outcome>>, outcome: &Outcome) {
    for tx in waiters {
        let _ = tx.send(outcome.clone());
    }
}

// ---- Promise resolution ------------------------------------------------------

/// The SERVER backend for the shared `.caos-expr` walk (crate `caos-eval`): CAS
/// over the in-process object database, and a `run` dispatched by [`run_image`]
/// — which blocks THIS request thread (never a worker slot), exactly as
/// [`resolve_promise`]'s own `run` step does. This is what lets a worker request
/// evaluation server-side, via an `eval` continuation, and get the byte-identical
/// object a client `eval-path` would build, marked where a directory is one a
/// secrets reader approves ([`crate::secrets::evaluated`]).
struct ServerEvalHost<'a> {
    config: &'a Config,
    salt: &'a str,
    stack: &'a [String],
    secrets: &'a crate::secrets::Context,
    asker: Asker,
    /// The promising ArgTree whose continuation this walk is, and the path it
    /// was asked to evaluate — together the name under which each dispatch is
    /// recorded as that node's child.
    ///
    /// An eval step's fan-out is NOT one child per directory: `eval_path` is a
    /// loop on this thread whose `--base`/arg resolution recurses, and a `run`
    /// verb at any depth dispatches (`caos-eval`). So the count comes from the
    /// interpreter, not from anything in the continuation, and the only way to
    /// know what ran is to record each dispatch as it goes.
    parent: &'a str,
    eval_path: &'a str,
    dispatches: std::sync::atomic::AtomicUsize,
}

impl ServerEvalHost<'_> {
    /// Which of a tree's cached values this walk reads and writes: everything
    /// an expression's value depends on that its tree does not hold.
    fn cache_variant(&self) -> String {
        crate::eval_cache::variant(self.salt, self.secrets.walk_key().as_deref())
    }
}

impl caos_eval::EvalHost for ServerEvalHost<'_> {
    fn concurrent(&self) -> Option<&(dyn caos_eval::EvalHost + Sync)> {
        Some(self)
    }
    fn get_object(&self, oid: &str) -> Result<(String, Vec<u8>), String> {
        fetch_object(self.config, oid)
    }
    fn post_object(&self, kind: &str, bytes: &[u8]) -> Result<gix::ObjectId, String> {
        if kind != "blob" {
            return Err(format!("eval host can only post blobs, got {kind}"));
        }
        store_git_blob(self.config, bytes)
    }
    fn fetch_tree_entries(
        &self,
        tree: &str,
    ) -> Result<Option<Vec<gix::objs::tree::Entry>>, String> {
        // Match the client's fetch_tree_entries exactly: `None` for a non-tree,
        // parsed straight from the object bytes (one fetch).
        let (kind, content) = fetch_object(self.config, tree)?;
        if kind != "tree" {
            return Ok(None);
        }
        let parsed = gix::objs::TreeRef::from_bytes(&content, gix::hash::Kind::Sha1)
            .map_err(|e| format!("malformed tree {tree}: {e}"))?;
        Ok(Some(
            parsed
                .entries
                .iter()
                .map(|e| gix::objs::tree::Entry {
                    mode: e.mode,
                    filename: e.filename.to_vec().into(),
                    oid: e.oid.to_owned(),
                })
                .collect(),
        ))
    }
    fn post_tree(&self, entries: Vec<gix::objs::tree::Entry>) -> Result<gix::ObjectId, String> {
        store_git_tree(self.config, entries)
    }
    /// `:@@=`. This is what a worker's `eval` continuation ultimately reaches,
    /// and it is why a session can evaluate a repository that pins caos:
    /// the walk is the server's, so the fetch has to be too (`crate::locator`).
    ///
    /// The content-addressing rule is unchanged — the locator becomes an oid
    /// BEFORE the ArgTree it goes into is assembled, which is the same point in
    /// the same walk the client resolved at. What moved is WHO fetches, not
    /// when.
    ///
    /// `dir=` descends through EVALUATION, never a raw tree walk: a bare
    /// `std/<x>` names `DEEP-DEPS/…` mounts that only exist once the root
    /// expression has deepened the tree (design/flake-inputs.md, 4a).
    fn eval_remote(
        &self,
        value: &str,
    ) -> Result<(gix::objs::tree::EntryMode, gix::ObjectId), String> {
        let git_ref = git_locator::parse_git_ref(value)?;
        let root = crate::locator::resolve_root(self.config, &git_ref, None)
            .map_err(|e| format!("git ref {value:?}: {e}"))?;
        if git_ref.raw {
            // The pinned commit's own tree, unevaluated: a session's content,
            // which is code to read, not an expression to run.
            let (kind, hash) = raw_walk(self.config, &root, git_ref.dir.as_deref().unwrap_or(""))
                .map_err(|e| format!("git ref {value:?}: {e}"))?;
            return Ok((caos_eval::mode_of_kind(kind), hash));
        }
        let dir = git_ref.dir.as_deref().unwrap_or("");
        let (kind, hash) = caos_eval::eval_path(self, &root.to_string(), dir)
            .map_err(|e| format!("git ref {value:?}: {e}"))?;
        Ok((
            caos_eval::mode_of_kind(&kind),
            gix::ObjectId::from_hex(hash.as_bytes())
                .map_err(|_| format!("git ref {value:?}: {hash:?} is not an object id"))?,
        ))
    }
    /// The eval cache, for one expression (`MemoKind::Node`). A whole walk
    /// (`MemoKind::Path`) is left to [`evaluate`], which already keeps the
    /// top-level ones; with every expression on the way a hit, the rest of a
    /// walk is tree lookups.
    fn memo_get(&self, kind: caos_eval::MemoKind, key: &str) -> Option<(String, String)> {
        match kind {
            caos_eval::MemoKind::Node => {
                crate::eval_cache::get(self.config, key, &self.cache_variant())
            }
            caos_eval::MemoKind::Path => None,
        }
    }
    fn memo_put(&self, kind: caos_eval::MemoKind, key: &str, value: &(String, String)) {
        if kind == caos_eval::MemoKind::Node {
            crate::eval_cache::put(self.config, key, &self.cache_variant(), value);
        }
    }
    fn evaluated(&self, node: &str, value: (String, String)) -> Result<(String, String), String> {
        crate::secrets::evaluated(self.config, self, self.secrets, node, value)
    }
    fn dispatch(
        &self,
        line: &str,
        image: &str,
        entries: Vec<gix::objs::tree::Entry>,
    ) -> Result<(String, String), String> {
        let n = self
            .dispatches
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let result = run_image(
            self.config,
            image,
            entries,
            self.salt,
            self.stack,
            self.secrets,
            self.asker,
            |arg_tree| {
                crate::status::child(
                    self.config,
                    self.parent,
                    "eval",
                    &trace_label(&format!("{}#{n}", self.eval_path), [line]),
                    arg_tree,
                )
            },
        )
        .map_err(|e| e.message().to_string())?;
        // run_image returns "<kind> <hash>".
        let (kind, hash) = result
            .split_once(' ')
            .ok_or_else(|| format!("malformed run result {result:?}"))?;
        Ok((kind.to_string(), hash.to_string()))
    }
}

/// Resolve a continuation — either `{in, map?|run?|then?, catch?}` or
/// `{request, then?, catch?}`. `request` is a tree entry naming an already
/// complete ArgTree, executed unchanged; `map`/`run`/`then` are blobs naming
/// images. The four middle forms `map`/`run`/`request`/`eval` are mutually exclusive
/// (the client already refuses to record both; this is defense in depth). One
/// resolution path covers both forms — a *middle step*, then `then`:
///
/// 1. if `map` is given: run `map --in=<child>` for each child of `in` in
///    parallel (a blob `in` is a leaf — no children), assembling the results
///    into a `children` tree under the original names;
/// 2. if `run` is given: one sub-run, `run(--in=<in>)` — the single-valued
///    form. Its result R may be any kind (a commit as much as a blob/tree);
/// 3. if `request` is given: run exactly that ArgTree, adding no args;
/// 4. if `eval` is given: walk `.caos-expr` from `in`'s root down to that path,
///    server-side, and its result R is the value (see `ServerEvalHost`);
/// 5. `then` receives the available args: `--in` for the image forms, plus
///    `--children`/`--result`; the exact-request form passes only `--result`.
///
/// Every sub-run goes through [`run_work_request`], so promises nest arbitrarily (a map
/// child, a `run`, or a `then` may itself promise) and each sub-run gets its
/// own memoization and cycle detection (via `stack`).
///
/// **`catch`** (a marker blob, `run`, `request` or `eval`) makes a failing middle step a
/// value `then` receives as `--error=<blob>`, exactly where `--result` would
/// have been. Without it a failed sub-run fails the whole
/// request, which is the right default for a pipeline — but wrong for a driver
/// that must survive its callee, the agent loop being the case that forced it
/// (`design/agent-harness.md`, "Tool failures are values"). A caught `map`
/// would have to say WHICH child failed and what the surviving siblings'
/// results mean, so catch remains single-valued (`run`, `request` or `eval`).
///
/// The bool in the return says a catch fired. It rides out to [`run_dispatch`]
/// so the enclosing request is NOT memoized: sub-run failures are uncached by
/// design (`design/cargo-workers.md`), and folding one into a cached parent
/// result would launder it into a permanent answer — a retry would replay the
/// failure without re-running anything. `then`'s own request still caches
/// normally; the error blob is in its ArgTree, so same error in, same out.
fn resolve_promise(
    config: &Config,
    parent: &str,
    cont: &str,
    salt: &str,
    stack: &[String],
    secrets: &crate::secrets::Context,
    asker: Asker,
) -> Result<(String, bool), HttpError> {
    use gix::objs::tree::EntryKind;

    let mut input: Option<gix::objs::tree::Entry> = None;
    let mut request: Option<String> = None;
    let (mut map, mut run, mut then) = (None, None, None);
    let mut eval = None;
    // `ref-then`: the ref to wait on, the value it is waiting to leave, and
    // how long it may wait (design/refs.md).
    let (mut ref_name, mut ref_expected, mut ref_timeout) = (None, None, None);
    let mut catch = false;
    let mut max_parallel: Option<usize> = None;
    for entry in fetch_tree(config, cont)
        .map_err(|e| HttpError::new(500, format!("reading continuation {cont}: {e}")))?
    {
        match entry.name.as_str() {
            "in" => input = Some(named_entry("in", entry.mode, entry.oid)),
            "request" if entry.mode.is_tree() => request = Some(entry.oid.to_string()),
            "request" => {
                return Err(HttpError::new(
                    500,
                    format!("continuation {cont} has a non-tree 'request' entry"),
                ))
            }
            "map" => map = Some(blob_string(config, &entry.oid.to_string())?),
            "run" => run = Some(blob_string(config, &entry.oid.to_string())?),
            "then" => then = Some(blob_string(config, &entry.oid.to_string())?),
            // The PATH to evaluate (a blob, not an image): the middle step walks
            // `.caos-expr` from `in`'s root down to it. See `ServerEvalHost`.
            "eval" => eval = Some(blob_string(config, &entry.oid.to_string())?),
            // A ref NAME, the value it is waiting to leave, and a timeout in
            // seconds — all strings, recorded verbatim by `caos ref-then`.
            "ref" => ref_name = Some(blob_string(config, &entry.oid.to_string())?),
            "expected" => ref_expected = Some(blob_string(config, &entry.oid.to_string())?),
            "timeout" => ref_timeout = Some(blob_string(config, &entry.oid.to_string())?),
            // Presence is the whole signal; the content is unread.
            "catch" => catch = true,
            // How many map children may be IN FLIGHT at once. Absent means all
            // of them, which is what this always did.
            "max-parallel" => {
                let text = blob_string(config, &entry.oid.to_string())?;
                max_parallel = Some(text.trim().parse::<usize>().map_err(|_| {
                    HttpError::new(
                        400,
                        format!("continuation {cont}: max-parallel must be a positive integer, got {text:?}"),
                    )
                })?);
                if max_parallel == Some(0) {
                    return Err(HttpError::new(
                        400,
                        format!("continuation {cont}: max-parallel must be at least 1"),
                    ));
                }
            }
            other => {
                return Err(HttpError::new(
                    500,
                    format!("continuation {cont} has unknown entry {other:?}"),
                ))
            }
        }
    }
    validate_continuation_shape(
        cont,
        input.is_some(),
        map.is_some(),
        run.is_some(),
        request.is_some(),
        eval.is_some(),
        ref_name.is_some(),
        then.is_some(),
        catch,
    )?;
    if (ref_expected.is_some() || ref_timeout.is_some()) && ref_name.is_none() {
        return Err(HttpError::new(
            500,
            format!("continuation {cont} has 'expected' or 'timeout' without 'ref'"),
        ));
    }

    // The middle step, if any: `map` fans out over `in`'s children and yields a
    // `children` tree; `run` builds one request from its image + `in`; `request`
    // runs an already-complete ArgTree unchanged.
    let mid: Option<(gix::objs::tree::Entry, String, bool)> = if let Some(img) = &map {
        let input = input.as_ref().expect("validated input");
        // Map the children in parallel — each a full [`run_work_request`], so a
        // child may itself promise and this thread is held for its WHOLE chain,
        // continuations included. A blob `in` is a leaf: nothing to map, an
        // empty children tree.
        //
        // `--max-parallel` bounds how many are in flight. Without it the bound
        // is the runner pool, which is a bound on CONTAINERS and therefore not a
        // bound on children at all: a child that has recorded a continuation and
        // exited holds no slot while the work it is waiting for runs, so a
        // fan-out of 46 reaches 46 in flight however few slots exist. Bounding
        // it here is the only place the two coincide, because a child's thread
        // spans exactly the child's life.
        //
        // A FIXED SET OF THREADS PULLING AN INDEX, not chunks of N: chunking
        // would gate each group on its slowest member, which for a test suite is
        // the difference between the cap costing nothing and costing the tail of
        // every batch.
        let children: Vec<gix::objs::tree::Entry> = if input.mode.is_tree() {
            let kids = fetch_tree(config, &input.oid.to_string())
                .map_err(|e| HttpError::new(500, format!("reading map source: {e}")))?;
            let width = max_parallel.unwrap_or(kids.len()).min(kids.len()).max(1);
            let next = std::sync::atomic::AtomicUsize::new(0);
            // One slot per child, filled by whichever thread takes that index —
            // so results stay in the input's order however they interleave.
            let slots: Vec<Mutex<Option<Result<gix::objs::tree::Entry, HttpError>>>> =
                (0..kids.len()).map(|_| Mutex::new(None)).collect();
            std::thread::scope(|scope| {
                for _ in 0..width {
                    let (kids, next, slots) = (&kids, &next, &slots);
                    let img = img.as_str();
                    std::thread::Builder::new()
                        .stack_size(EVAL_STACK_BYTES)
                        .spawn_scoped(scope, move || loop {
                            let i = next.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
                            let Some(kid) = kids.get(i) else { return };
                            let outcome = (|| {
                                let arg = named_entry("in", kid.mode, kid.oid);
                                let result = run_image(
                                    config,
                                    img,
                                    vec![arg],
                                    salt,
                                    stack,
                                    secrets,
                                    asker,
                                    // The map entry's own name — which for the
                                    // test suite is the test name, and is the
                                    // only thing that gives a 29-way fan-out
                                    // readable nodes. A `help` lookup cannot:
                                    // children are curried from `base`, not
                                    // from the tool's own ArgTree, so the
                                    // tool's help is not in their lineage.
                                    |arg_tree| {
                                        crate::status::child(
                                            config, parent, "map", &kid.name, arg_tree,
                                        )
                                    },
                                )?;
                                result_entry(&kid.name, &result)
                            })();
                            *slots[i].lock().expect("map result slot") = Some(outcome);
                        })
                        .expect("spawning a map thread");
                }
            });
            let results: Vec<Result<gix::objs::tree::Entry, HttpError>> = slots
                .into_iter()
                .map(|slot| {
                    slot.into_inner()
                        .expect("map result slot")
                        .unwrap_or_else(|| Err(HttpError::new(500, "a map worker thread panicked")))
                })
                .collect();
            // Every child ran to completion (or failure) before we got here; the
            // first failure fails the whole map, exactly like a failing child in
            // the old blocking recursion.
            results.into_iter().collect::<Result<Vec<_>, _>>()?
        } else {
            Vec::new()
        };
        let children_tree = store_git_tree(config, children)
            .map_err(|e| HttpError::new(500, format!("storing children tree: {e}")))?;
        Some((
            named_entry("children", EntryKind::Tree.into(), children_tree),
            format!("tree {children_tree}"),
            false,
        ))
    } else if let Some(img) = &run {
        let input = input.as_ref().expect("validated input");
        // The single-valued form: `run(--in=<in>)`, fully resolved by [`run_work_request`]
        // (so a promise R leaves behind is already collapsed to a value here).
        Some(continuation_result(
            config,
            cont,
            run_image(
                config,
                img,
                vec![input.clone()],
                salt,
                stack,
                secrets,
                asker,
                |arg_tree| crate::status::child(config, parent, "run", "run", arg_tree),
            ),
            catch,
        )?)
    } else if let Some(arg_tree) = &request {
        // The one form whose child needs no currying: the continuation carries
        // a complete ArgTree, so it is recorded as-is.
        crate::status::child(config, parent, "request", "request", arg_tree);
        Some(continuation_result(
            config,
            cont,
            run_work_request(
                config,
                &WorkRequest {
                    arg_tree,
                    stack,
                    secrets,
                    asker,
                },
            ),
            catch,
        )?)
    } else if let Some(path) = &eval {
        let input = input.as_ref().expect("validated input");
        // Walk `.caos-expr` from `in`'s root down to `path`, on THIS request
        // thread — its own `run`s dispatch through `run_image`, so cycle
        // detection, memoization and secret grants all ride the same `stack`/
        // `secrets`, and the object built is byte-identical to a client
        // `eval-path`. `catch` turns a failed walk into `--error`, like `run`.
        let host = ServerEvalHost {
            config,
            salt,
            stack,
            secrets,
            asker,
            parent,
            eval_path: path,
            dispatches: std::sync::atomic::AtomicUsize::new(0),
        };
        let evaluated = caos_eval::eval_path(&host, &input.oid.to_string(), path)
            .map(|(kind, hash)| format!("{kind} {hash}"))
            .map_err(|e| {
                HttpError::new(
                    500,
                    format!("eval-path {path:?} in continuation {cont}: {e}"),
                )
            });
        Some(continuation_result(config, cont, evaluated, catch)?)
    } else if let Some(name) = &ref_name {
        // Wait, on THIS request thread, for the ref to leave the value the
        // worker saw. The worker has exited, so no runner slot is held while
        // the writer it is waiting for runs. The new commit travels as
        // `result`, a gitlink entry like any commit result; a deletion as a
        // bare `absent` marker. A timeout is a failure `catch` can deliver.
        crate::refs::validate_name(name)?;
        let from =
            crate::refs::Value::parse(ref_expected.as_deref().unwrap_or(crate::refs::ABSENT))
                .map_err(|e| HttpError::new(400, format!("continuation {cont}: expected: {e}")))?;
        let seconds = match ref_timeout.as_deref() {
            None => REF_WAIT_DEFAULT_SECS,
            Some(text) => match text.parse::<u64>() {
                Ok(n) if (1..=crate::refs::MAX_WAIT_SECS).contains(&n) => n,
                _ => {
                    return Err(HttpError::new(
                        400,
                        format!(
                            "continuation {cont}: timeout must be whole seconds from 1 to {}, got {text:?}",
                            crate::refs::MAX_WAIT_SECS
                        ),
                    ))
                }
            },
        };
        let waited = crate::refs::wait_for_change_config(
            config,
            name,
            &from,
            Duration::from_secs(seconds),
        )
        .map_err(|e| HttpError::new(500, e));
        match waited {
            Ok(crate::refs::Value::Absent) => {
                // Presence is the whole signal, as for `catch`. Without a
                // `then` the empty blob is the request's result.
                let oid = store_git_blob(config, b"")
                    .map_err(|e| HttpError::new(500, format!("storing absent marker: {e}")))?;
                Some((
                    named_entry("absent", gix::objs::tree::EntryKind::Blob.into(), oid),
                    format!("blob {oid}"),
                    false,
                ))
            }
            waited => {
                let waited = waited.map(|value| format!("commit {}", value.text()));
                Some(continuation_result(config, cont, waited, catch)?)
            }
        }
    } else {
        None
    };

    // A REF WAIT IS NEVER CACHED, caught or not: what it answers depends on
    // when it ran, not on its ArgTree, so a memoized answer would hand the
    // next caller a value the ref may no longer hold — and skip the wait. The
    // same flag a caught failure sets keeps it out of the cache.
    let caught = mid.as_ref().is_some_and(|(_, _, caught)| *caught) || ref_name.is_some();

    // The promise type, for the record. A continuation with only a `then` has
    // no middle step at all (a plain tail call), which is a shape in its own
    // right and not a missing one.
    let kind = match (&map, &run, &request, &eval, &ref_name) {
        (Some(_), _, _, _, _) => "map",
        (_, Some(_), _, _, _) => "run",
        (_, _, Some(_), _, _) => "request",
        (_, _, _, Some(_), _) => "eval",
        (_, _, _, _, Some(_)) => "ref",
        _ => "then",
    };

    match (then, mid) {
        // `then` combines: it gets the original `in` when this is an image
        // continuation, plus the middle step's contribution when one ran. An
        // exact-request continuation has no `in`, so it passes only `result`
        // or `error`.
        (Some(img), mid) => {
            let mut args = Vec::new();
            if let Some(input) = input {
                args.push(input);
            }
            if let Some((extra, _, _)) = mid {
                args.push(extra);
            }
            // THE HANDLER INHERITS THE PARENT'S RUNNER POOL, and this is the
            // only place in the file that does it — the `run` and `map` sites
            // above deliberately do not.
            //
            // A continuation is the SAME LOGICAL WORK one stage on, which the
            // trace already models (`status::walk` follows a node's completion
            // as that node continuing, not as a child of it). So a job that
            // asked for a pool is still asking for it at its next stage, and
            // that has to hold without every worker remembering to re-bind it:
            // a test whose `next()` forgot dropped its later stages into the
            // general pool, freed its slot the moment it recorded a
            // continuation, and let another test start — so the cap bounded
            // the first job of each test and nothing else.
            //
            // A CHILD IS NOT THE SAME WORK. It is new work the parent may be
            // waiting for, so inheriting there would put a blocked parent and
            // the child it needs in one bounded pool, which is the deadlock the
            // pools exist to prevent.
            args.extend(inherited_pool_entries(config, parent)?);
            Ok((
                run_image(
                    config,
                    &img,
                    args,
                    salt,
                    stack,
                    secrets,
                    asker,
                    // The handler's ArgTree is the one thing in a continuation
                    // that is NOT derivable: its extra arg is the middle step's
                    // RESULT (the `children` tree, `--result`, or a caught
                    // `--error`), which no amount of replaying the continuation
                    // can produce.
                    |arg_tree| crate::status::continuation(config, parent, kind, Some(arg_tree)),
                )?,
                caught,
            ))
        }
        // No `then`: the middle step's own result is the request's result.
        (None, Some((_, result, _))) => {
            crate::status::continuation(config, parent, kind, None);
            Ok((result, caught))
        }
        // Unreachable — the presence check above requires some step.
        (None, None) => Err(HttpError::new(
            500,
            format!("continuation {cont} has no step to run"),
        )),
    }
}

#[allow(clippy::too_many_arguments)]
fn validate_continuation_shape(
    cont: &str,
    has_input: bool,
    has_map: bool,
    has_run: bool,
    has_request: bool,
    has_eval: bool,
    has_ref: bool,
    has_then: bool,
    catch: bool,
) -> Result<(), HttpError> {
    let middle_count = usize::from(has_map)
        + usize::from(has_run)
        + usize::from(has_request)
        + usize::from(has_eval)
        + usize::from(has_ref);
    if middle_count > 1 {
        return Err(HttpError::new(
            500,
            format!(
                "continuation {cont} has more than one of 'map', 'run', 'request', 'eval' and 'ref' (they are mutually exclusive)"
            ),
        ));
    }
    if has_request && has_input {
        return Err(HttpError::new(
            500,
            format!("continuation {cont} has both 'request' and 'in'"),
        ));
    }
    // `ref-then` waits on a named ref: there is no data node to carry.
    if has_ref && has_input {
        return Err(HttpError::new(
            500,
            format!("continuation {cont} has both 'ref' and 'in'"),
        ));
    }
    if !has_request && !has_ref && !has_input {
        return Err(HttpError::new(
            500,
            format!("continuation {cont} missing 'in'"),
        ));
    }
    if middle_count == 0 && !has_then {
        return Err(HttpError::new(
            500,
            format!("continuation {cont} has none of 'map', 'run', 'request', 'eval', or 'then'"),
        ));
    }
    // Both checked here rather than client-side only: a continuation is a tree
    // any worker can hand us, so the interpreter states its own contract.
    if catch && !has_run && !has_request && !has_eval && !has_ref {
        return Err(HttpError::new(
            500,
            format!(
                "continuation {cont} has 'catch' without 'run', 'request', 'eval' or 'ref' (catch covers one fallible step)"
            ),
        ));
    }
    if catch && !has_then {
        return Err(HttpError::new(
            500,
            format!(
                "continuation {cont} has 'catch' without 'then' (nothing would receive the error)"
            ),
        ));
    }
    Ok(())
}

/// Turn one single-valued middle step into the callback entry/result pair,
/// optionally representing a failure as an `error` blob. Shared by rebuilt
/// `run` requests and exact `request` continuations so catch semantics cannot
/// drift between them.
/// The `required*` entries of `parent`, to be merged into the ArgTree of a
/// continuation OF that parent (see the call site in `resolve_promise`).
///
/// Read off the parent's own ArgTree rather than threaded through as a
/// parameter, because that is where the answer already is: `required-pool` is
/// an ordinary arg, and a job that has one has it in its entries.
///
/// Returns caller `required*` entries, not `required-pool` specifically. Native
/// executable identity is server-bound per handler, never inherited. The prefix
/// is the reserved namespace for runner selection (`caos_world`), so a second
/// pool dimension added later inherits without touching this.
fn inherited_pool_entries(
    config: &Config,
    parent: &str,
) -> Result<Vec<gix::objs::tree::Entry>, HttpError> {
    let entries = args_entries(config, parent)?;

    entries
        .into_iter()
        .filter(|(name, _)| {
            name.starts_with(caos_world::REQUIRED_ARG_PREFIX)
                && name != crate::runner::NATIVE_IDENTITY_ARG
        })
        .map(|(name, oid)| {
            let oid = gix::ObjectId::from_hex(oid.as_bytes())
                .map_err(|e| HttpError::new(500, format!("invalid {name} oid: {e}")))?;
            Ok(named_entry(
                &name,
                gix::objs::tree::EntryKind::Blob.into(),
                oid,
            ))
        })
        .collect()
}

fn continuation_result(
    config: &Config,
    cont: &str,
    result: Result<String, HttpError>,
    catch: bool,
) -> Result<(gix::objs::tree::Entry, String, bool), HttpError> {
    use gix::objs::tree::EntryKind;

    match result {
        Ok(result) => Ok((result_entry("result", &result)?, result, false)),
        Err(error) if catch => {
            let text = error.message().to_string();
            eprintln!("caught sub-run failure in continuation {cont}: {text}");
            let oid = store_git_blob(config, text.as_bytes())
                .map_err(|e| HttpError::new(500, format!("storing error blob: {e}")))?;
            Ok((
                named_entry("error", EntryKind::Blob.into(), oid),
                format!("blob {oid}"),
                true,
            ))
        }
        Err(error) => Err(error),
    }
}

/// Run image `image_ref` over the given call args as a promise sub-run: unwrap
/// any curry layers and build the ArgTree — worker image folded in under its
/// reserved `base` entry and salt under `salt` — whose hash IS
/// the request, built server-side byte-identically to what a client would build,
/// so the ArgTree hash (and cache key) is the same no matter who assembles it —
/// and send it through [`run_work_request`]. Returns `"<type> <hash>"`.
#[allow(clippy::too_many_arguments)] // the run context travels together
/// `record` sees the ArgTree this call FORMED, before it is run.
///
/// The tree exists only here: a worker hands over an image (`--map:hash=…`,
/// `--then:hash=…`) and the server curries the input into it, so nothing on
/// disk holds the identity of the child that actually ran. A reader given only
/// the continuation would have to replay this currying to name it, which is a
/// second implementation of key-forming logic whose drift fails silently — it
/// would point at hashes that have no records and report that nothing ran. So
/// the caller records what it ran, and the reader never curries at all.
fn run_image(
    config: &Config,
    image_ref: &str,
    call_args: Vec<gix::objs::tree::Entry>,
    salt: &str,
    stack: &[String],
    secrets: &crate::secrets::Context,
    asker: Asker,
    record: impl FnOnce(&str),
) -> Result<String, HttpError> {
    let arg_tree = form_arg_tree(config, image_ref, call_args, salt)?;
    record(&arg_tree);
    run_work_request(
        config,
        &WorkRequest {
            arg_tree: &arg_tree,
            stack,
            secrets,
            asker,
        },
    )
}

/// The ArgTree `image_ref` with `call_args` makes: its bound args, the call's,
/// its `base`, and the salt.
fn form_arg_tree(
    config: &Config,
    image_ref: &str,
    call_args: Vec<gix::objs::tree::Entry>,
    salt: &str,
) -> Result<String, HttpError> {
    use gix::objs::tree::EntryKind;

    let (image, bound) = unwrap_curry(config, image_ref)?;
    let store_err = |e: String| HttpError::new(500, format!("building sub-request: {e}"));

    // The worker image rides *in* the ArgTree under the reserved `base` entry
    // (embedded as the image's own tree for a git image, a ref blob for
    // `docker://`) — the same shape the client builds, merged last so the
    // reserved name wins over any like-named user arg.
    let image_entry = if image.len() == 40 && image.bytes().all(|b| b.is_ascii_hexdigit()) {
        let oid = gix::ObjectId::from_hex(image.as_bytes())
            .map_err(|e| HttpError::new(500, format!("invalid image hash: {e}")))?;
        named_entry("base", EntryKind::Tree.into(), oid)
    } else {
        named_entry(
            "base",
            EntryKind::Blob.into(),
            store_git_blob(config, image.as_bytes()).map_err(store_err)?,
        )
    };
    let mut args = merge_entries(merge_entries(bound, call_args), vec![image_entry]);
    // The salt also rides in the ArgTree, under its reserved entry — added (only
    // when non-empty) exactly as the client does, so the ArgTree, and hence the
    // request, is byte-identical. It is threaded down from the parent run.
    if !salt.is_empty() {
        let salt_entry = named_entry(
            "salt",
            EntryKind::Blob.into(),
            store_git_blob(config, salt.as_bytes()).map_err(store_err)?,
        );
        args = merge_entries(args, vec![salt_entry]);
    }
    // The ArgTree IS the request — its hash is the cache key, nothing wraps it.
    Ok(store_git_tree(config, args).map_err(store_err)?.to_string())
}

/// `image_ref` as one curry node with the arg `name` released.
pub(crate) fn unbind(config: &Config, image_ref: &str, name: &str) -> Result<String, HttpError> {
    use gix::objs::tree::EntryKind;
    let store_err = |e: String| HttpError::new(500, format!("unbinding {name}: {e}"));
    let (image, bound) = unwrap_curry(config, image_ref)?;
    let args: Vec<_> = bound
        .into_iter()
        .filter(|e| e.filename != name.as_bytes())
        .collect();
    let node = vec![
        named_entry(
            "base",
            EntryKind::Blob.into(),
            store_git_blob(config, image.as_bytes()).map_err(store_err)?,
        ),
        named_entry(
            "args",
            EntryKind::Tree.into(),
            store_git_tree(config, args).map_err(store_err)?,
        ),
        named_entry(
            CURRY_MARKER,
            EntryKind::Blob.into(),
            store_git_blob(config, b"1").map_err(store_err)?,
        ),
    ];
    Ok(store_git_tree(config, node).map_err(store_err)?.to_string())
}

/// The entries `run_image` puts in every ArgTree formed from `image_ref`,
/// before any call args or salt: its bound args and its `base`.
pub(crate) fn image_entries(
    config: &Config,
    image_ref: &str,
) -> Result<std::collections::BTreeMap<String, String>, HttpError> {
    let (image, bound) = unwrap_curry(config, image_ref)?;
    let mut entries: std::collections::BTreeMap<String, String> = bound
        .iter()
        .map(|e| {
            (
                String::from_utf8_lossy(e.filename.as_ref()).into_owned(),
                e.oid.to_string(),
            )
        })
        .collect();
    let base = if image.len() == 40 && image.bytes().all(|b| b.is_ascii_hexdigit()) {
        image
    } else {
        gix::objs::compute_hash(
            gix::hash::Kind::Sha1,
            gix::objs::Kind::Blob,
            image.as_bytes(),
        )
        .map_err(|e| HttpError::new(500, format!("hashing {image:?}: {e}")))?
        .to_string()
    };
    entries.insert("base".to_string(), base);
    Ok(entries)
}

/// Peel any curry layers off `image_ref`, returning the underlying plain image
/// and the args bound into it (outer layers win). The server-side counterpart of
/// the client's `unwrap_curry`, reading straight from the object database. A
/// hash that isn't a curry node (a git image, or any other object) passes
/// through unchanged.
fn unwrap_curry(
    config: &Config,
    image_ref: &str,
) -> Result<(String, Vec<gix::objs::tree::Entry>), HttpError> {
    let mut image = image_ref.to_string();
    let mut bound: Vec<gix::objs::tree::Entry> = Vec::new();
    while image.len() == 40 && image.bytes().all(|b| b.is_ascii_hexdigit()) {
        // Not a tree at all → not a curry node; let image resolution complain if
        // it isn't an image either.
        let Ok(entries) = fetch_tree(config, &image) else {
            break;
        };
        if !entries.iter().any(|e| e.name == CURRY_MARKER) {
            break;
        }
        let find = |name: &str| {
            entries
                .iter()
                .find(|e| e.name == name)
                .map(|e| e.oid.to_string())
                .ok_or_else(|| HttpError::new(500, format!("curry node {image} missing {name:?}")))
        };
        let base = blob_string(config, &find("base")?)?;
        let args = fetch_tree(config, &find("args")?)
            .map_err(|e| HttpError::new(500, format!("curry node {image} args: {e}")))?
            .into_iter()
            .map(|e| named_entry(&e.name, e.mode, e.oid))
            .collect();
        // `bound` holds outer layers, which win over this deeper one.
        bound = merge_entries(args, bound);
        image = base;
    }
    Ok((image, bound))
}

/// Merge two sets of tree entries by filename; entries in `high` override those
/// in `low`. Order is irrelevant — `store_tree` sorts before encoding.
fn merge_entries(
    low: Vec<gix::objs::tree::Entry>,
    high: Vec<gix::objs::tree::Entry>,
) -> Vec<gix::objs::tree::Entry> {
    let mut by_name = std::collections::BTreeMap::new();
    for e in low.into_iter().chain(high) {
        by_name.insert(e.filename.to_vec(), e);
    }
    by_name.into_values().collect()
}

/// A gix tree entry with the given name.
fn named_entry(
    name: &str,
    mode: gix::objs::tree::EntryMode,
    oid: gix::ObjectId,
) -> gix::objs::tree::Entry {
    gix::objs::tree::Entry {
        mode,
        filename: name.as_bytes().to_vec().into(),
        oid,
    }
}

/// Turn a sub-run result `"<type> <hash>"` into a tree entry named `name`. A
/// `commit` result rides as a gitlink entry (mode 160000) — workers fetch
/// objects by hash explicitly, so git's don't-fetch gitlink semantics never
/// apply inside caos.
fn result_entry(name: &str, result: &str) -> Result<gix::objs::tree::Entry, HttpError> {
    use gix::objs::tree::EntryKind;
    let (kind, hash) = result
        .split_once(' ')
        .ok_or_else(|| HttpError::new(500, format!("malformed sub-run result: {result:?}")))?;
    let mode = match kind {
        "tree" => EntryKind::Tree,
        "blob" => EntryKind::Blob,
        "commit" => EntryKind::Commit,
        other => {
            return Err(HttpError::new(
                500,
                format!("sub-run returned unexpected type {other:?}"),
            ))
        }
    };
    let oid = gix::ObjectId::from_hex(hash.trim().as_bytes())
        .map_err(|e| HttpError::new(500, format!("sub-run returned invalid hash: {e}")))?;
    Ok(named_entry(name, mode.into(), oid))
}

/// The ArgTree's top-level name → oid map — what a runner's required args are
/// matched against (pure oid equality; see `crate::runner`).
fn args_entries(
    config: &Config,
    arg_tree: &str,
) -> Result<std::collections::BTreeMap<String, String>, HttpError> {
    let entries = fetch_tree(config, arg_tree)
        .map_err(|e| HttpError::new(400, format!("reading arg tree: {e}")))?;
    Ok(entries
        .into_iter()
        .map(|e| (e.name, e.oid.to_string()))
        .collect())
}

/// Unpack an ArgTree into the reserved entries the server needs: the image ref
/// (its `base` entry) and the salt (its `salt` entry, empty if none). Those two
/// are the whole reserved set — a dependency is not an arg at all, it rides
/// inside the caller's own tree as a `DEEP-DEPS/<name>` mount (SPEC, "Work";
/// design/caos-expr.md, "no ambient std"). Both are entries of this one tree, so
/// the ArgTree's hash *is* the cache key with nothing keyed alongside it — the
/// ArgTree hash itself is the request identity, so it is not returned here.
fn read_arg_tree(config: &Config, arg_tree: &str) -> Result<(String, String), HttpError> {
    let entries = fetch_tree(config, arg_tree)
        .map_err(|e| HttpError::new(400, format!("reading arg tree: {e}")))?;
    let mut image = None;
    let mut salt = String::new();
    for entry in entries {
        match entry.name.as_str() {
            // A git-docker image *is* a git tree, so it rides embedded (the entry
            // is a tree, its oid the image hash — the image travels inside the
            // ArgTree graph); a `docker://` image has no git object, so it rides
            // as a blob naming the registry ref.
            "base" => {
                image = Some(if entry.mode.is_tree() {
                    entry.oid.to_string()
                } else {
                    blob_string(config, &entry.oid.to_string())?
                });
            }
            // The salt is a plain, opaque blob.
            "salt" => salt = blob_string(config, &entry.oid.to_string())?,
            _ => {}
        }
    }
    let image = image.ok_or_else(|| HttpError::new(400, "arg tree missing 'base'"))?;
    Ok((image, salt))
}

/// Fetch a blob and return its content as a trimmed string.
fn blob_string(config: &Config, hash: &str) -> Result<String, HttpError> {
    let bytes =
        fetch_blob(config, hash).map_err(|e| HttpError::new(400, format!("reading blob: {e}")))?;
    String::from_utf8(bytes)
        .map(|s| s.trim().to_string())
        .map_err(|e| HttpError::new(400, format!("blob {hash} not UTF-8: {e}")))
}

/// The hash in a `"<type> <hash>"` result string (empty if malformed).
fn result_hash(result: &str) -> &str {
    result.split_whitespace().nth(1).unwrap_or("")
}

/// Pin `refs/caos/res/<argTreeHash>` at the result, so receive-pack advertises
/// it and a client's next push can build on a result it never fetched. Swept
/// after a while with the request refs (`spawn_request_ref_pruner`); a result
/// is fetched by hash. This is part of top-level run success.
fn pin_result(config: &Config, arg_tree: &str, result: &str) -> Result<(), HttpError> {
    let hash = result_hash(result);
    if hash.is_empty() {
        return Err(HttpError::new(
            500,
            format!("cannot pin malformed result {result:?}"),
        ));
    }
    let refname = format!("refs/caos/res/{arg_tree}");
    if let Some(rocaos) = &config.rocaos {
        return rocaos
            .cas_ref(&refname, hash, None)
            .map_err(|e| HttpError::new(500, format!("RoCAOS pin_result {refname}: {e}")));
    }
    pin_result_in(&config.git_dir, &refname, hash)
}

fn pin_result_in(git_dir: &str, refname: &str, hash: &str) -> Result<(), HttpError> {
    const ATTEMPTS: usize = 8;
    let mut last_error = String::new();
    for attempt in 0..ATTEMPTS {
        match Command::new("git")
            .envs(crate::git_env())
            .args(["-C", git_dir, "update-ref", refname, hash])
            .output()
        {
            Ok(output) if output.status.success() => return Ok(()),
            Ok(output) => {
                last_error = format!(
                    "git update-ref exited with {}: {}",
                    output.status,
                    String::from_utf8_lossy(&output.stderr).trim()
                );
            }
            Err(error) => last_error = format!("running git update-ref: {error}"),
        }
        if attempt + 1 < ATTEMPTS {
            std::thread::sleep(Duration::from_millis(10));
        }
    }
    Err(HttpError::new(
        500,
        format!("pinning {refname} after {ATTEMPTS} attempts: {last_error}"),
    ))
}

/// Require an immutable Docker distribution reference. `name:tag@digest` is
/// accepted because Docker resolves by the digest; a bare tag or digest-like
/// image id is not a registry locator pinned by the manifest digest required by
/// the spec.
fn validate_docker_reference(reference: &str) -> Result<(), String> {
    if reference.is_empty() || reference.starts_with('-') {
        return Err(format!("invalid docker image: {reference:?}"));
    }
    let Some((name, digest)) = reference.rsplit_once('@') else {
        return Err(format!(
            "docker image {reference:?} is mutable; use <name>@sha256:<64 lowercase hex digits>"
        ));
    };
    let Some(encoded) = digest.strip_prefix("sha256:") else {
        return Err(format!(
            "docker image {reference:?} is not pinned by a sha256 digest"
        ));
    };
    if name.is_empty()
        || encoded.len() != 64
        || !encoded
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'))
    {
        return Err(format!(
            "invalid docker digest reference {reference:?}; expected <name>@sha256:<64 lowercase hex digits>"
        ));
    }
    Ok(())
}

/// Resolve the `image` parameter to a reference the host docker daemon can run.
///
/// `docker://<ref>` is a digest-pinned docker reference, used as-is. Anything
/// else is one of our git images (the default): convert it to a real image, push it to the registry,
/// and return a digest reference into the registry.
fn resolve_image(config: &Config, image: &str) -> Result<String, HttpError> {
    if image.starts_with(caos_eval::NIX_SCHEME) {
        return resolve_image(config, &nix_image(image)?);
    }
    if let Some(reference) = image.strip_prefix(DOCKER_SCHEME) {
        validate_docker_reference(reference).map_err(|e| HttpError::new(400, e))?;
        return Ok(reference.to_string());
    }
    if !image.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpError::new(
            400,
            format!("git image must be a hex hash (or use {DOCKER_SCHEME}<ref>): {image:?}"),
        ));
    }
    // The nested test stack (tests/lib/run-test.sh) runs on images the
    // outer suite already built and pushed, so its server passes git images
    // through unconverted: no OCI convert, no registry round-trip. The
    // default keeps converting.
    if std::env::var("CAOS_IMAGE_RESOLVE").as_deref() == Ok("none") {
        return Ok(image.to_string());
    }
    // A git image tree, converted. NOT a flake: do not add a branch here that
    // notices `flake.nix` + `flake.lock` and builds it. Doing so needs a builder
    // resolved BY NAME out of an ambient library, which is the one thing the
    // server must not have — it holds an arg tree, not a project tree, so it
    // cannot resolve a dependency by descent the way a client can. A flake
    // directory says `run --base:@=DEEP-DEPS/flake-builder --in:@=.` and the CLIENT
    // evaluates it, so what arrives here is already an image (design/caos-expr.md).
    convert_git_image(config, image)
        .map_err(|e| HttpError::new(500, format!("converting git image {image}: {e}")))
}

/// The image that runs the nix primitive `base` (`nix:v1`): THIS STACK'S
/// `caos-worker-nix`, whose /worker (`stack/nix-worker`) builds a flake
/// attribute and adds nothing (design/nix-bootstrap.md).
///
/// Which stack ran it is deliberately not part of the job's key — that is the
/// point of the primitive — so the image is looked up here, at dispatch, and
/// never written into an ArgTree. `stack/serve` names the file
/// (`CAOS_NIX_IMAGE_FILE`) and `build-builtins.sh` writes the git image hash
/// into it; it is read per job, so a re-publish takes effect without a
/// restart.
fn nix_image(base: &str) -> Result<String, HttpError> {
    let version = &base[caos_eval::NIX_SCHEME.len()..];
    caos_eval::nix_base(version).map_err(|e| HttpError::new(400, e))?;
    let Ok(file) = std::env::var("CAOS_NIX_IMAGE_FILE") else {
        return Err(HttpError::new(
            503,
            format!("{base}: this stack runs no nix primitive (CAOS_NIX_IMAGE_FILE is unset)"),
        ));
    };
    let image = std::fs::read_to_string(&file)
        .map_err(|e| HttpError::new(503, format!("{base}: reading {file}: {e}")))?;
    let image = image.trim();
    if image.len() != 40 || !image.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpError::new(
            503,
            format!("{base}: {file} holds {image:?}, not a git image hash"),
        ));
    }
    Ok(image.to_string())
}

/// The lock for one cache key, minted on first use. A redis cache read followed
/// by a redis cache write is CHECK-THEN-ACT, and this server answers requests on
/// a thread pool: when a suite fans out, every client asks for the same image at
/// the same moment, every one of them misses, and every one of them does the
/// whole job. Measured: 29 tests, 29 identical `converted image` lines, each
/// materializing a ~200 MB tree to a temp dir, tarring it, sha256ing it and
/// pushing it to the registry. That was ~24s in which the suite created no
/// containers at all, and it is the skopeo/gzip CPU a `top` during a run shows.
///
/// One process per stack, so an in-process lock is the whole requirement — no
/// redis lock, no lease, nothing to expire. The waiters RE-READ the cache after
/// acquiring, so the winner's result is what they all return.
///
/// The map is never pruned. It holds one small entry per distinct image and
/// layer this server has ever converted, which is bounded by the work it has
/// done and is kilobytes at the scale that matters.
fn key_lock(key: &str) -> std::sync::Arc<Mutex<()>> {
    static LOCKS: OnceLock<Mutex<HashMap<String, std::sync::Arc<Mutex<()>>>>> = OnceLock::new();
    let locks = LOCKS.get_or_init(|| Mutex::new(HashMap::new()));
    let mut map = locks.lock().unwrap_or_else(|e| e.into_inner());
    std::sync::Arc::clone(
        map.entry(key.to_string())
            .or_insert_with(|| std::sync::Arc::new(Mutex::new(()))),
    )
}

/// Convert the git-docker image tree `git_hash` to a real image and push it to
/// the registry, returning a digest reference. Cached in Redis by git hash, and
/// SINGLE-FLIGHTED behind [`key_lock`] — see there for why the cache alone is
/// not enough.
fn convert_git_image(config: &Config, git_hash: &str) -> Result<String, String> {
    let image_key = format!("caos:image:{git_hash}");
    if let Ok(Some(manifest_digest)) = cache_get(&config.redis_addr, &image_key) {
        eprintln!("image cache hit: {git_hash} -> {manifest_digest}");
        return Ok(image_ref(config, &manifest_digest));
    }
    let lock = key_lock(&image_key);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    // RE-READ under the lock: while we waited, the winner finished and cached.
    if let Ok(Some(manifest_digest)) = cache_get(&config.redis_addr, &image_key) {
        eprintln!("image cache hit (after wait): {git_hash} -> {manifest_digest}");
        return Ok(image_ref(config, &manifest_digest));
    }

    // The image tree holds `config.json` (a blob), `layer<NN>` subtrees, and an
    // optional `base` blob naming a `docker://<ref>` to stack our layers on top
    // of — so a heavy toolchain rides as registry layers pulled from its source,
    // never as git objects.
    let mut config_oid: Option<String> = None;
    let mut base_oid: Option<String> = None;
    let mut layers: Vec<(u64, String)> = Vec::new();
    for entry in fetch_tree(config, git_hash)? {
        if entry.name == "config.json" {
            config_oid = Some(entry.oid.to_string());
        } else if entry.name == "base" {
            base_oid = Some(entry.oid.to_string());
        } else if let Some(suffix) = entry.name.strip_prefix("layer") {
            // layer<NN>: number it for ordering (matches config.rootfs.diff_ids).
            if let Ok(num) = suffix.parse::<u64>() {
                if !entry.mode.is_tree() {
                    return Err(format!("layer entry {} is not a directory", entry.name));
                }
                layers.push((num, entry.oid.to_string()));
            }
        }
    }
    let config_oid = config_oid.ok_or("image tree has no config.json")?;
    let has_base = base_oid.is_some();
    if !has_base && layers.is_empty() {
        return Err("image tree has no base and no layer<NN> entries".to_string());
    }
    layers.sort_by_key(|(num, _)| *num);

    // A manifest layer is (mediaType, digest, size); a diff_id is the layer's
    // *uncompressed* sha256. A `base`'s layers and diff_ids come from the copied
    // base image (its layers are usually gzipped, so digest != diff_id). Our own
    // layers are uncompressed tar, so digest == diff_id. Base layers go on the
    // bottom; ours stack on top.
    let mut manifest_layers: Vec<(String, String, u64)> = Vec::new();
    let mut diff_ids: Vec<String> = Vec::new();
    if let Some(base_oid) = base_oid {
        let base_ref = String::from_utf8(fetch_blob(config, &base_oid)?)
            .map_err(|e| format!("base ref not UTF-8: {e}"))?;
        let base_ref = base_ref.trim();
        let base_ref = base_ref.strip_prefix(DOCKER_SCHEME).unwrap_or(base_ref);
        validate_docker_reference(base_ref)?;
        let (base_layers, base_diff_ids) = fetch_base(config, base_ref)?;
        diff_ids.extend(base_diff_ids);
        manifest_layers.extend(base_layers);
    }
    for (_, oid) in &layers {
        let (digest, size) = ensure_layer(config, oid)?;
        diff_ids.push(digest.clone());
        manifest_layers.push((OCI_LAYER_MEDIA_TYPE.to_string(), digest, size));
    }

    // Set the config's diff_ids to the full stack (base ++ ours) so the image is
    // self-consistent. We generate them outright — the stored config needn't
    // carry diff_ids (the producer can't know them without tarring / resolving
    // the base).
    let config_bytes = fetch_blob(config, &config_oid)?;
    let new_config = set_config_diff_ids(&config_bytes, &diff_ids)?;
    let config_digest = format!("sha256:{}", sha256_hex(&new_config));
    push_blob(config, &config_digest, &new_config)?;

    let manifest = build_manifest(&config_digest, new_config.len() as u64, &manifest_layers);
    let manifest_bytes =
        serde_json::to_vec(&manifest).map_err(|e| format!("serializing manifest: {e}"))?;
    let manifest_digest = format!("sha256:{}", sha256_hex(&manifest_bytes));
    push_manifest(config, &manifest_digest, &manifest_bytes)?;

    let _ = cache_set(&config.redis_addr, &image_key, &manifest_digest);
    eprintln!("converted image {git_hash} -> {manifest_digest}");
    Ok(image_ref(config, &manifest_digest))
}

/// The digest reference the host daemon uses to pull the converted image.
fn image_ref(config: &Config, manifest_digest: &str) -> String {
    format!(
        "{}/{REGISTRY_REPO}@{manifest_digest}",
        config.registry_pull_host.trim_end_matches('/')
    )
}

/// Copy a base image (`base_ref`, a bare docker reference) from its source
/// registry into our own repo with skopeo, so its blobs are available for a
/// converted git image to reference. Returns the base's manifest layers
/// `(media_type, digest, size)` and its config `diff_id`s (uncompressed digests)
/// — the lower part of the stack our delta layers sit on. `--format oci` rewrites
/// the manifest to OCI media types so it composes cleanly with our OCI layers;
/// the layer *blobs* (and their digests) are untouched.
fn fetch_base(config: &Config, base_ref: &str) -> Result<BaseLayers, String> {
    let push = config.registry_push_url.trim_end_matches('/');
    let host = push
        .strip_prefix("http://")
        .or_else(|| push.strip_prefix("https://"))
        .unwrap_or(push);
    // A deterministic tag per base ref: re-converting reuses the same copy.
    let tag = format!("base-{}", sha256_hex(base_ref.as_bytes()));
    let dest = format!("docker://{host}/{REGISTRY_REPO}:{tag}");
    let man_url = format!("{push}/v2/{REGISTRY_REPO}/manifests/{tag}");
    let accept = "application/vnd.oci.image.manifest.v1+json, \
                  application/vnd.docker.distribution.manifest.v2+json";

    // Skip the (slow, network-bound) skopeo pull if this base is already in the
    // registry from an earlier convert — the tag is deterministic per ref, so a
    // resolvable manifest means the blobs are present. This makes the stock base a
    // once-per-registry cost, not once-per-convert.
    let cached = minreq::get(&man_url)
        .with_header("Accept", accept)
        .send()
        .map(|r| (200..300).contains(&r.status_code))
        .unwrap_or(false);
    if !cached {
        let status = Command::new("skopeo")
            .args([
                "--insecure-policy",
                "copy",
                "--format",
                "oci",
                "--src-tls-verify=false",
                "--dest-tls-verify=false",
                "--override-os",
                "linux",
                "--override-arch",
                "amd64",
            ])
            .arg(format!("docker://{base_ref}"))
            .arg(&dest)
            // The slim server image runs as uid 0 with no /etc/passwd entry, so
            // skopeo can't resolve $HOME (it wants one for its auth/config dirs).
            // Point it at a writable dir so the anonymous pull works.
            .env("HOME", "/tmp")
            .status()
            .map_err(|e| format!("skopeo copy {base_ref}: {e}"))?;
        if !status.success() {
            return Err(format!(
                "skopeo copy {base_ref} -> {dest} failed ({status})"
            ));
        }
    }

    // Read the manifest (just copied, or already cached): the base layers' media
    // types/digests/sizes.
    let resp = minreq::get(&man_url)
        .with_header("Accept", accept)
        .send()
        .map_err(|e| format!("GET {man_url}: {e}"))?;
    if !(200..300).contains(&resp.status_code) {
        return Err(format!(
            "reading base manifest {tag}: {} {}",
            resp.status_code, resp.reason_phrase
        ));
    }
    let manifest: serde_json::Value = serde_json::from_slice(resp.as_bytes())
        .map_err(|e| format!("parsing base manifest: {e}"))?;
    let layers = manifest["layers"]
        .as_array()
        .ok_or("base manifest has no layers")?
        .iter()
        .map(|l| {
            let media = l["mediaType"]
                .as_str()
                .unwrap_or(OCI_LAYER_MEDIA_TYPE)
                .to_string();
            let digest = l["digest"].as_str().unwrap_or_default().to_string();
            let size = l["size"].as_u64().unwrap_or_default();
            (media, digest, size)
        })
        .collect::<Vec<_>>();
    let config_digest = manifest["config"]["digest"]
        .as_str()
        .ok_or("base manifest has no config digest")?;

    // Read the base config blob for its uncompressed diff_ids.
    let cfg_url = format!("{push}/v2/{REGISTRY_REPO}/blobs/{config_digest}");
    let resp = minreq::get(&cfg_url)
        .send()
        .map_err(|e| format!("GET {cfg_url}: {e}"))?;
    if !(200..300).contains(&resp.status_code) {
        return Err(format!(
            "reading base config {config_digest}: {} {}",
            resp.status_code, resp.reason_phrase
        ));
    }
    let cfg: serde_json::Value =
        serde_json::from_slice(resp.as_bytes()).map_err(|e| format!("parsing base config: {e}"))?;
    let diff_ids = cfg["rootfs"]["diff_ids"]
        .as_array()
        .ok_or("base config has no rootfs.diff_ids")?
        .iter()
        .map(|d| d.as_str().unwrap_or_default().to_string())
        .collect::<Vec<_>>();
    if layers.len() != diff_ids.len() {
        return Err(format!(
            "base layer/diff_id count mismatch: {} layers vs {} diff_ids",
            layers.len(),
            diff_ids.len()
        ));
    }
    Ok((layers, diff_ids))
}

/// Build (if not cached) and push the layer whose git tree is `layer_oid`,
/// returning its `(digest, size)`. The git-hash → digest+size mapping is cached
/// in Redis so an unchanged layer is never re-tarred or re-pushed.
fn ensure_layer(config: &Config, layer_oid: &str) -> Result<(String, u64), String> {
    let key = format!("caos:layer:{layer_oid}");
    if let Ok(Some(value)) = cache_get(&config.redis_addr, &key) {
        if let Some((digest, size)) = value.split_once(' ') {
            if let Ok(size) = size.parse::<u64>() {
                eprintln!("layer cache hit: {layer_oid} -> {digest}");
                return Ok((digest.to_string(), size));
            }
        }
    }
    // Single-flighted for the same reason as the image above, and this is where
    // the bytes actually are: build_layer_tar materializes the whole tree to a
    // temp dir and tars it, so N concurrent misses are N full copies of the
    // layer on disk at once as well as N pushes.
    let lock = key_lock(&key);
    let _held = lock.lock().unwrap_or_else(|e| e.into_inner());
    if let Ok(Some(value)) = cache_get(&config.redis_addr, &key) {
        if let Some((digest, size)) = value.split_once(' ') {
            if let Ok(size) = size.parse::<u64>() {
                eprintln!("layer cache hit (after wait): {layer_oid} -> {digest}");
                return Ok((digest.to_string(), size));
            }
        }
    }
    let tar = build_layer_tar(config, layer_oid)?;
    let digest = format!("sha256:{}", sha256_hex(&tar));
    let size = tar.len() as u64;
    push_blob(config, &digest, &tar)?;
    let _ = cache_set(&config.redis_addr, &key, &format!("{digest} {size}"));
    eprintln!("converted layer {layer_oid} -> {digest} ({size} bytes)");
    Ok((digest, size))
}

/// Materialize a layer's git tree to a temp dir, apply its `.caosmeta` sidecars,
/// and tar it deterministically (GNU format handles the long /nix/store paths and
/// symlinks; the flags zero the mtimes and sort entries, so the output — hence its
/// digest — is stable).
fn build_layer_tar(config: &Config, tree_hash: &str) -> Result<Vec<u8>, String> {
    let dir = temp_dir()?;
    let result = (|| {
        materialize_tree(config, &dir, tree_hash)?;
        apply_layer_metadata(&dir)?;
        tar_dir(&dir)
    })();
    let _ = std::fs::remove_dir_all(&dir);
    result
}

/// Apply the `<name>.caosmeta` sidecars written by `import-image`: for each one,
/// restore the sibling entry's mode and owner, then remove the sidecar so it
/// doesn't land in the layer tar. We run as root, so chmod/chown/unlink and the
/// later read-for-tar all work regardless of the perms we set.
fn apply_layer_metadata(dir: &Path) -> Result<(), String> {
    let mut sidecars = Vec::new();
    let mut subdirs = Vec::new();
    for dirent in std::fs::read_dir(dir).map_err(|e| format!("{}: {e}", dir.display()))? {
        let dirent = dirent.map_err(|e| format!("{}: {e}", dir.display()))?;
        let name = dirent.file_name().to_string_lossy().into_owned();
        if let Some(target) = name.strip_suffix(META_SUFFIX) {
            sidecars.push((dirent.path(), dir.join(target)));
        } else if dirent
            .file_type()
            .map_err(|e| format!("{}: {e}", dirent.path().display()))?
            .is_dir()
        {
            subdirs.push(dirent.path());
        }
    }

    for (sidecar, target) in sidecars {
        let bytes = std::fs::read(&sidecar).map_err(|e| format!("{}: {e}", sidecar.display()))?;
        let meta: serde_json::Value =
            serde_json::from_slice(&bytes).map_err(|e| format!("{}: {e}", sidecar.display()))?;
        let mode = meta
            .get("mode")
            .and_then(|v| v.as_str())
            .and_then(|s| u32::from_str_radix(s, 8).ok())
            .ok_or_else(|| format!("{}: missing/invalid mode", sidecar.display()))?;
        let uid = meta.get("uid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        let gid = meta.get("gid").and_then(|v| v.as_u64()).unwrap_or(0) as u32;
        std::os::unix::fs::chown(&target, Some(uid), Some(gid))
            .map_err(|e| format!("chown {}: {e}", target.display()))?;
        set_mode(&target, mode)?;
        std::fs::remove_file(&sidecar).map_err(|e| format!("{}: {e}", sidecar.display()))?;
    }

    for subdir in subdirs {
        apply_layer_metadata(&subdir)?;
    }
    Ok(())
}

/// A fresh, unique temp directory.
fn temp_dir() -> Result<PathBuf, String> {
    let base = std::env::temp_dir().join("caos-convert");
    std::fs::create_dir_all(&base).map_err(|e| format!("creating {}: {e}", base.display()))?;
    let n = TEMP_COUNTER.fetch_add(1, Ordering::Relaxed);
    let dir = base.join(format!("{}-{n}", std::process::id()));
    std::fs::create_dir(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    Ok(dir)
}

/// Write a git tree's contents into `dir`: files (with their exec bit), symlinks,
/// and subdirectories, recursively. Modes are set explicitly so the tar is
/// independent of the umask.
fn materialize_tree(config: &Config, dir: &Path, tree_hash: &str) -> Result<(), String> {
    use gix::objs::tree::EntryKind;
    for entry in fetch_tree(config, tree_hash)? {
        let path = dir.join(&entry.name);
        match entry.mode.kind() {
            EntryKind::Tree => {
                std::fs::create_dir(&path).map_err(|e| format!("{}: {e}", path.display()))?;
                set_mode(&path, 0o755)?;
                materialize_tree(config, &path, &entry.oid.to_string())?;
            }
            EntryKind::Link => {
                let target = fetch_blob(config, &entry.oid.to_string())?;
                symlink(Path::new(std::ffi::OsStr::from_bytes(&target)), &path)
                    .map_err(|e| format!("symlink {}: {e}", path.display()))?;
            }
            EntryKind::Blob | EntryKind::BlobExecutable => {
                let content = fetch_blob(config, &entry.oid.to_string())?;
                std::fs::write(&path, content).map_err(|e| format!("{}: {e}", path.display()))?;
                let mode = if entry.mode.kind() == EntryKind::BlobExecutable {
                    0o755
                } else {
                    0o644
                };
                set_mode(&path, mode)?;
            }
            EntryKind::Commit => {
                return Err(format!("unexpected submodule entry: {}", entry.name));
            }
        }
    }
    Ok(())
}

/// Set a path's permission bits.
fn set_mode(path: &Path, mode: u32) -> Result<(), String> {
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("chmod {}: {e}", path.display()))
}

/// Tar `dir`'s contents reproducibly (GNU format, zeroed mtimes, sorted, numeric
/// owners read from disk — which the `.caosmeta` sidecars already set).
fn tar_dir(dir: &Path) -> Result<Vec<u8>, String> {
    let output = Command::new("tar")
        .args([
            "--format=gnu",
            "--numeric-owner",
            "--mtime=@0",
            "--sort=name",
        ])
        .arg("-C")
        .arg(dir)
        .args(["-cf", "-", "."])
        .output()
        .map_err(|e| format!("running tar: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "tar failed ({}): {}",
            output.status,
            String::from_utf8_lossy(&output.stderr).trim_end()
        ));
    }
    Ok(output.stdout)
}

/// Set `rootfs.diff_ids` in the image config to `diff_ids` (in layer order),
/// creating `rootfs` if absent — we generate these outright rather than reading
/// any stored value, so the config needn't carry diff_ids (the producer can't
/// know them without tarring). Everything else in the config passes through;
/// other keys may be reordered by re-serialization, which is fine since we
/// compute the config digest from the result.
fn set_config_diff_ids(config_bytes: &[u8], diff_ids: &[String]) -> Result<Vec<u8>, String> {
    let mut value: serde_json::Value =
        serde_json::from_slice(config_bytes).map_err(|e| format!("parsing config.json: {e}"))?;
    let obj = value
        .as_object_mut()
        .ok_or("config.json is not a JSON object")?;
    let rootfs = obj.entry("rootfs").or_insert_with(|| serde_json::json!({}));
    let rootfs = rootfs
        .as_object_mut()
        .ok_or("config.json rootfs is not an object")?;
    rootfs.insert(
        "type".to_string(),
        serde_json::Value::String("layers".to_string()),
    );
    rootfs.insert(
        "diff_ids".to_string(),
        serde_json::Value::Array(
            diff_ids
                .iter()
                .map(|d| serde_json::Value::String(d.clone()))
                .collect(),
        ),
    );
    serde_json::to_vec(&value).map_err(|e| format!("serializing config.json: {e}"))
}

/// Build the OCI image manifest referencing the config and layer blobs.
fn build_manifest(
    config_digest: &str,
    config_size: u64,
    layers: &[(String, String, u64)],
) -> serde_json::Value {
    serde_json::json!({
        "schemaVersion": 2,
        "mediaType": "application/vnd.oci.image.manifest.v1+json",
        "config": {
            "mediaType": "application/vnd.oci.image.config.v1+json",
            "digest": config_digest,
            "size": config_size,
        },
        "layers": layers.iter().map(|(media_type, digest, size)| serde_json::json!({
            "mediaType": media_type,
            "digest": digest,
            "size": size,
        })).collect::<Vec<_>>(),
    })
}

/// Upload a blob to the registry (monolithic two-step: start, then PUT bytes).
fn push_blob(config: &Config, digest: &str, data: &[u8]) -> Result<(), String> {
    let base = config.registry_push_url.trim_end_matches('/');
    let start = format!("{base}/v2/{REGISTRY_REPO}/blobs/uploads/");
    let response = minreq::post(&start)
        .send()
        .map_err(|e| format!("POST {start}: {e}"))?;
    if response.status_code != 202 {
        return Err(format!(
            "starting blob upload: {} {}",
            response.status_code, response.reason_phrase
        ));
    }
    let location = response
        .headers
        .get("location")
        .ok_or("blob upload response missing Location")?
        .clone();
    let upload = if location.starts_with("http://") || location.starts_with("https://") {
        location
    } else {
        format!("{base}{location}")
    };
    let sep = if upload.contains('?') { '&' } else { '?' };
    let put = format!("{upload}{sep}digest={digest}");
    let response = minreq::put(&put)
        .with_header("Content-Type", "application/octet-stream")
        .with_body(data.to_vec())
        .send()
        .map_err(|e| format!("PUT {put}: {e}"))?;
    if !(200..300).contains(&response.status_code) {
        return Err(format!(
            "uploading blob {digest}: {} {}",
            response.status_code, response.reason_phrase
        ));
    }
    Ok(())
}

/// Upload a manifest to the registry, addressed by its digest.
fn push_manifest(config: &Config, digest: &str, data: &[u8]) -> Result<(), String> {
    const ATTEMPTS: usize = 8;
    let base = config.registry_push_url.trim_end_matches('/');
    let url = format!("{base}/v2/{REGISTRY_REPO}/manifests/{digest}");
    for attempt in 0..ATTEMPTS {
        let response = minreq::put(&url)
            .with_header("Content-Type", "application/vnd.oci.image.manifest.v1+json")
            .with_body(data.to_vec())
            .send()
            .map_err(|e| format!("PUT {url}: {e}"))?;
        if (200..300).contains(&response.status_code) {
            return Ok(());
        }
        // Concurrent conversion of one cold image can race in distribution:
        // one request observes the shared layer while its content link is
        // still becoming visible, and the manifest PUT briefly reports
        // `manifest blob unknown` (400). The manifest is content-addressed, so
        // retrying this one response is idempotent. Other client errors are
        // permanent; server errors remain loud instead of being hidden here.
        if response.status_code != 400 || attempt + 1 == ATTEMPTS {
            return Err(format!(
                "uploading manifest {digest}: {} {}",
                response.status_code, response.reason_phrase
            ));
        }
        let delay_ms = 25_u64 << attempt.min(6);
        std::thread::sleep(Duration::from_millis(delay_ms));
    }
    unreachable!("manifest upload loop either succeeds or returns its last error")
}

/// Hex sha256 of `data`.
fn sha256_hex(data: &[u8]) -> String {
    let digest = Sha256::digest(data);
    let mut out = String::with_capacity(64);
    for byte in digest {
        out.push_str(&format!("{byte:02x}"));
    }
    out
}

#[derive(Default)]
struct MemoryCache {
    kv: HashMap<String, (String, Option<Instant>)>,
    lists: HashMap<String, Vec<String>>,
    hashes: HashMap<String, HashMap<String, String>>,
    zsets: HashMap<String, HashMap<String, u64>>,
}

fn memory_cache() -> &'static Mutex<MemoryCache> {
    static MEM: OnceLock<Mutex<MemoryCache>> = OnceLock::new();
    MEM.get_or_init(|| Mutex::new(MemoryCache::default()))
}

fn is_memory_cache(addr: &str) -> bool {
    let t = addr.trim();
    t.is_empty() || t.eq_ignore_ascii_case("memory")
}

/// `GET key` from Redis, returning the value or None if the key is absent.
fn cache_get(addr: &str, key: &str) -> Result<Option<String>, String> {
    if is_memory_cache(addr) {
        let mut mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some((val, exp)) = mem.kv.get(key) {
            if exp.is_none_or(|until| Instant::now() < until) {
                return Ok(Some(val.clone()));
            }
        }
        mem.kv.remove(key);
        return Ok(None);
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["GET", key]))
        .map_err(|e| format!("write: {e}"))?;
    read_bulk_reply(&mut BufReader::new(stream))
}

/// `SET key value` in Redis.
fn cache_set(addr: &str, key: &str, value: &str) -> Result<(), String> {
    if is_memory_cache(addr) {
        let mut mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        mem.kv.insert(key.to_string(), (value.to_string(), None));
        return Ok(());
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["SET", key, value]))
        .map_err(|e| format!("write: {e}"))?;
    read_status_reply(&mut BufReader::new(stream))
}

/// `SET key value EX secs` in Redis: a value that expires unless set again.
fn cache_set_ex(addr: &str, key: &str, value: &str, secs: u64) -> Result<(), String> {
    if is_memory_cache(addr) {
        let mut mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        mem.kv.insert(
            key.to_string(),
            (value.to_string(), Some(Instant::now() + Duration::from_secs(secs))),
        );
        return Ok(());
    }
    let mut stream = redis_connect(addr)?;
    let secs = secs.to_string();
    stream
        .write_all(&resp_command(&["SET", key, value, "EX", &secs]))
        .map_err(|e| format!("write: {e}"))?;
    read_status_reply(&mut BufReader::new(stream))
}

/// `RPUSH key value` — append one element to a Redis list.
pub(crate) fn list_append(addr: &str, key: &str, value: &str) -> Result<(), String> {
    if is_memory_cache(addr) {
        let mut mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        mem.lists
            .entry(key.to_string())
            .or_default()
            .push(value.to_string());
        return Ok(());
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["RPUSH", key, value]))
        .map_err(|e| format!("write: {e}"))?;
    read_integer_reply(&mut BufReader::new(stream)).map(|_| ())
}

/// `RPUSH key value` for every pair, over one connection: one write, then
/// every reply.
pub(crate) fn list_append_many(addr: &str, pairs: &[(String, String)]) -> Result<(), String> {
    if pairs.is_empty() {
        return Ok(());
    }
    if is_memory_cache(addr) {
        let mut mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        for (k, v) in pairs {
            mem.lists.entry(k.clone()).or_default().push(v.clone());
        }
        return Ok(());
    }
    let mut stream = redis_connect(addr)?;
    let mut buf = Vec::new();
    for (key, value) in pairs {
        buf.extend_from_slice(&resp_command(&["RPUSH", key, value]));
    }
    stream.write_all(&buf).map_err(|e| format!("write: {e}"))?;
    let mut reader = BufReader::new(stream);
    for _ in pairs {
        read_integer_reply(&mut reader)?;
    }
    Ok(())
}

/// `HVALS key` — every value of a hash, in no particular order.
pub(crate) fn hash_values(addr: &str, key: &str) -> Result<Vec<String>, String> {
    if is_memory_cache(addr) {
        let mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        return Ok(mem
            .hashes
            .get(key)
            .map(|h| h.values().cloned().collect())
            .unwrap_or_default());
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["HVALS", key]))
        .map_err(|e| format!("write: {e}"))?;
    read_array_reply(&mut BufReader::new(stream))
}

/// `HGET key field` — one field of a hash, or None when the key or the field
/// is absent.
pub(crate) fn hash_get(addr: &str, key: &str, field: &str) -> Result<Option<String>, String> {
    if is_memory_cache(addr) {
        let mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        return Ok(mem.hashes.get(key).and_then(|h| h.get(field)).cloned());
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["HGET", key, field]))
        .map_err(|e| format!("write: {e}"))?;
    read_bulk_reply(&mut BufReader::new(stream))
}

/// `HSET key field value` — set one field of a hash, creating the hash.
pub(crate) fn hash_set(addr: &str, key: &str, field: &str, value: &str) -> Result<(), String> {
    if is_memory_cache(addr) {
        let mut mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        mem.hashes
            .entry(key.to_string())
            .or_default()
            .insert(field.to_string(), value.to_string());
        return Ok(());
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["HSET", key, field, value]))
        .map_err(|e| format!("write: {e}"))?;
    read_integer_reply(&mut BufReader::new(stream)).map(|_| ())
}

/// `LRANGE key 0 -1` — the whole list, in insertion order.
pub(crate) fn list_read(addr: &str, key: &str) -> Result<Vec<String>, String> {
    if is_memory_cache(addr) {
        let mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        return Ok(mem.lists.get(key).cloned().unwrap_or_default());
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["LRANGE", key, "0", "-1"]))
        .map_err(|e| format!("write: {e}"))?;
    read_array_reply(&mut BufReader::new(stream))
}

pub(crate) fn sorted_set_touch(
    addr: &str,
    key: &str,
    score: u64,
    members: &[String],
    expire_below: u64,
) -> Result<(), String> {
    if is_memory_cache(addr) {
        let mut mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        let set = mem.zsets.entry(key.to_string()).or_default();
        for m in members {
            set.insert(m.clone(), score);
        }
        set.retain(|_, &mut s| s >= expire_below);
        return Ok(());
    }
    let score = score.to_string();
    let mut add = vec!["ZADD", key];
    for member in members {
        add.extend([score.as_str(), member.as_str()]);
    }
    let mut buf = resp_command(&add);
    buf.extend_from_slice(&resp_command(&[
        "ZREMRANGEBYSCORE",
        key,
        "0",
        &format!("({expire_below}"),
    ]));
    let mut stream = redis_connect(addr)?;
    stream.write_all(&buf).map_err(|e| format!("write: {e}"))?;
    let mut reader = BufReader::new(stream);
    read_integer_reply(&mut reader)?;
    read_integer_reply(&mut reader)?;
    Ok(())
}

/// `ZCOUNT key min +inf`: the members scored `min` or later.
pub(crate) fn sorted_set_count(addr: &str, key: &str, min: u64) -> Result<i64, String> {
    if is_memory_cache(addr) {
        let mem = memory_cache().lock().unwrap_or_else(|e| e.into_inner());
        let n = mem
            .zsets
            .get(key)
            .map(|s| s.values().filter(|&&v| v >= min).count() as i64)
            .unwrap_or(0);
        return Ok(n);
    }
    let mut stream = redis_connect(addr)?;
    stream
        .write_all(&resp_command(&["ZCOUNT", key, &min.to_string(), "+inf"]))
        .map_err(|e| format!("write: {e}"))?;
    read_integer_reply(&mut BufReader::new(stream))
}

/// Connect to Redis with read/write timeouts so a stuck server can't hang us.
fn redis_connect(addr: &str) -> Result<TcpStream, String> {
    let stream = TcpStream::connect(addr).map_err(|e| format!("connect {addr}: {e}"))?;
    let _ = stream.set_read_timeout(Some(REDIS_TIMEOUT));
    let _ = stream.set_write_timeout(Some(REDIS_TIMEOUT));
    Ok(stream)
}

/// Encode a Redis command as a RESP array of bulk strings (binary-safe, so the
/// NUL in our cache key is fine).
fn resp_command(args: &[&str]) -> Vec<u8> {
    let mut buf = format!("*{}\r\n", args.len()).into_bytes();
    for arg in args {
        buf.extend_from_slice(format!("${}\r\n", arg.len()).as_bytes());
        buf.extend_from_slice(arg.as_bytes());
        buf.extend_from_slice(b"\r\n");
    }
    buf
}

/// Read a RESP bulk-string reply (`$<len>\r\n<data>\r\n`); a nil reply (`$-1`)
/// becomes None and an error reply (`-...`) becomes Err.
fn read_bulk_reply(reader: &mut impl BufRead) -> Result<Option<String>, String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b'$') => {
            let len: i64 = header[1..]
                .parse()
                .map_err(|e| format!("bad bulk length: {e}"))?;
            if len < 0 {
                return Ok(None); // nil
            }
            let mut buf = vec![0u8; len as usize + 2]; // data + trailing CRLF
            reader
                .read_exact(&mut buf)
                .map_err(|e| format!("read: {e}"))?;
            buf.truncate(len as usize);
            String::from_utf8(buf)
                .map(Some)
                .map_err(|e| format!("non-utf8 value: {e}"))
        }
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// Read a RESP integer reply (`:<n>\r\n`); an error reply becomes Err.
fn read_integer_reply(reader: &mut impl BufRead) -> Result<i64, String> {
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
fn read_array_reply(reader: &mut impl BufRead) -> Result<Vec<String>, String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b'*') => {
            let count: i64 = header[1..]
                .parse()
                .map_err(|e| format!("bad array length: {e}"))?;
            let mut out = Vec::new();
            for _ in 0..count.max(0) {
                match read_bulk_reply(reader)? {
                    Some(item) => out.push(item),
                    // A nil element inside a LRANGE is not a thing redis emits;
                    // treat it as the end rather than inventing a placeholder.
                    None => break,
                }
            }
            Ok(out)
        }
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// Read a RESP simple-status reply (`+OK\r\n`); an error reply becomes Err.
fn read_status_reply(reader: &mut impl BufRead) -> Result<(), String> {
    let header = read_reply_line(reader)?;
    match header.as_bytes().first() {
        Some(b'+') => Ok(()),
        Some(b'-') => Err(format!("redis error: {}", &header[1..])),
        _ => Err(format!("unexpected reply: {header:?}")),
    }
}

/// Read one CRLF-terminated reply line, without the trailing CRLF.
fn read_reply_line(reader: &mut impl BufRead) -> Result<String, String> {
    let mut line = String::new();
    if reader
        .read_line(&mut line)
        .map_err(|e| format!("read: {e}"))?
        == 0
    {
        return Err("redis closed the connection".to_string());
    }
    Ok(line.trim_end_matches(['\r', '\n']).to_string())
}

/// Find `name` in an `a=b&c=d` query string and percent-decode its value.
pub(crate) fn query_param(query: &str, name: &str) -> Option<String> {
    query.split('&').find_map(|pair| {
        let (k, v) = pair.split_once('=')?;
        (k == name).then(|| percent_decode(v))
    })
}

/// Percent-decode a URL component. `%XX` becomes its byte; `+` is left as-is
/// (we never encode spaces as `+`). Invalid escapes are passed through verbatim.
fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        // `%XX` (two hex digits) decodes to one byte; anything else passes through.
        if bytes[i] == b'%' {
            if let (Some(hi), Some(lo)) = (
                bytes.get(i + 1).and_then(|b| hex_val(*b)),
                bytes.get(i + 2).and_then(|b| hex_val(*b)),
            ) {
                out.push(hi << 4 | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

/// Value of a single hex digit, or `None` if it isn't one.
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ---- Expression lines: /eval/<verb>, /start/<verb>, /result/<ticket> ----------

/// One `.caos-expr` line as an HTTP caller states it: a verb (`run` or `curry`)
/// and the args of `caos-cli run`, with the type riding in the parameter's name
/// (`?base:@@=<locator>&msg=hello`) exactly as it rides in `--base:@@=…`.
/// `salt` is the one reserved parameter. There is no `:@=`: nothing local to
/// name (`caos_eval::eval_line` says so).
struct Expression {
    verb: String,
    /// `--name[:type]=value`, sorted, so two spellings of one call are one
    /// ticket.
    args: Vec<String>,
    salt: String,
}

fn parse_expression(verb: &str, params: &str) -> Result<Expression, HttpError> {
    let bad = |message: String| HttpError::new(400, message);
    if verb != "run" && verb != "curry" {
        return Err(bad(format!("expected /run or /curry, got {verb:?}")));
    }
    let mut args = Vec::new();
    let mut names = HashSet::new();
    let mut salt = String::new();
    for pair in params.split('&').filter(|pair| !pair.is_empty()) {
        let (key, value) = pair
            .split_once('=')
            .ok_or_else(|| bad(format!("parameter {pair:?} has no `=`")))?;
        let (key, value) = (percent_decode(key), percent_decode(value));
        if key == "salt" {
            salt = value;
            continue;
        }
        let arg = format!("--{key}={value}");
        let (name, _, _) = caos_eval::parse_arg(&arg).map_err(bad)?;
        if !names.insert(name.to_string()) {
            return Err(bad(format!("argument {name:?} given twice")));
        }
        args.push(arg);
    }
    args.sort();
    Ok(Expression {
        verb: verb.to_string(),
        args,
        salt,
    })
}

/// The name of an evaluation, derived from its content: the git blob oid of its
/// canonical form. Everything the answer depends on is in it — the verb, the
/// salt, the args (which are content: a pinned locator, an oid, a literal) and
/// the secret scope, whose readers change what a `curry` evaluates to. So the
/// same call always has the same ticket, and `GET /status/<ticket>` reads its
/// trace.
fn ticket_of(
    config: &Config,
    expression: &Expression,
    secrets: &crate::secrets::Context,
) -> Result<String, HttpError> {
    let canonical = serde_json::json!([
        expression.verb,
        expression.salt,
        secrets.walk_key().unwrap_or_default(),
        expression.args,
    ]);
    store_git_blob(config, canonical.to_string().as_bytes())
        .map(|id| id.to_string())
        .map_err(|e| HttpError::new(500, e))
}

/// The trace ticket of a session: the root every one of its tool calls hangs
/// off, so `caos-cli watch <ticket>` shows what the session is doing.
///
/// Derived from the session id alone, the way [`ticket_of`] derives a call's
/// ticket from its content, so anything that knows the session can name it
/// without asking a server. It shares no input with a call's own ticket: a call
/// stays traceable by itself, and the session names it as a child.
pub(crate) fn session_trace_root(config: &Config, session: &str) -> Result<String, HttpError> {
    store_git_blob(config, &caos_world::session_trace_material(session))
        .map(|id| id.to_string())
        .map_err(|e| HttpError::new(500, e))
}

fn eval_expression(
    config: &Config,
    expression: &Expression,
    ticket: &str,
    secrets: &crate::secrets::Context,
) -> Result<String, HttpError> {
    let host = ServerEvalHost {
        config,
        salt: &expression.salt,
        stack: &[],
        secrets,
        asker: Asker::Client,
        parent: ticket,
        eval_path: "",
        dispatches: std::sync::atomic::AtomicUsize::new(0),
    };
    let args: Vec<&str> = expression.args.iter().map(String::as_str).collect();
    caos_eval::eval_line(&host, &expression.verb, &args)
        .map(|(kind, hash)| format!("{kind} {hash}"))
        .map_err(|e| HttpError::new(500, e))
}

/// `GET|POST /eval/<verb>` — evaluate the line and block for the answer,
/// `<kind> <hash>`. `run` is what `caos-cli run` does; `curry` forms the
/// ArgTree and runs nothing.
///
/// This is `/start/<verb>` and then waiting for the ticket: the same ticket,
/// the same evaluation on the same thread, the same trace. A run is a start
/// whose caller stays.
pub(crate) fn eval_expression_endpoint(
    config: &std::sync::Arc<Config>,
    verb: &str,
    params: &str,
    secrets: &crate::secrets::Context,
) -> Result<Vec<u8>, HttpError> {
    let ticket = begin_expression(config, verb, params, secrets)?;
    wait_ticket(config, &ticket)
}

/// `GET /wait/<ticket>` — block until the ticket has an answer, and give it as
/// `/eval` does: `<kind> <hash>`, or the failure the ticket recorded. Nothing is
/// dispatched: it reads what `GET /result/<ticket>` reads until that stops
/// saying `pending`.
pub(crate) fn wait_ticket(config: &Config, ticket: &str) -> Result<Vec<u8>, HttpError> {
    // A READ THAT FAILS IS RETRIED, for a while: the work goes on without this
    // waiter, and redis stalls under load (a fork for BGSAVE, a slow AOF fsync)
    // past REDIS_TIMEOUT. Giving up at the first one ended a ten-minute suite
    // run whose job was still going.
    let mut failing_since: Option<std::time::Instant> = None;
    loop {
        let state = match expression_result(config, ticket) {
            Ok(state) => {
                failing_since = None;
                state
            }
            Err(e) if e.status() == 500 => {
                let since = *failing_since.get_or_insert_with(std::time::Instant::now);
                if since.elapsed() > std::time::Duration::from_secs(60) {
                    return Err(e);
                }
                std::thread::sleep(std::time::Duration::from_secs(1));
                continue;
            }
            Err(e) => return Err(e),
        };
        let state = String::from_utf8_lossy(&state).trim().to_string();
        if let Some(answer) = state.strip_prefix("ok ") {
            return Ok(format!("{answer}\n").into_bytes());
        }
        if let Some(failure) = state.strip_prefix("failed ") {
            let (status, message) = failure.split_once(' ').unwrap_or((failure, ""));
            return Err(HttpError::new(status.parse().unwrap_or(500), message));
        }
        std::thread::sleep(std::time::Duration::from_millis(100));
    }
}

/// Evaluations running in THIS process.
///
/// NOT THE WHOLE ANSWER TO "IS IT RUNNING?". A ticket's state is in redis, and
/// redis is shared by every server of one cache namespace: every dev stack of
/// one build on a host is one (dev/stack-up), which is what a busy host running
/// several sessions' suites of the same commit has. A ticket recorded `pending`
/// that is not in here may be running on one of THOSE. Reading that as "the
/// server restarted" failed calls that were fine (tests/expression-http,
/// tests/std-files, and tests/tracing's retry), and only where more than one
/// stack shared the redis, so never on a laptop. So `pending` names the server
/// that owns it ([`server_instance`]), and every server that owns tickets holds
/// a lease in redis ([`hold_lease`]): a pending ticket is dead only when its
/// owner is neither this process nor a server whose lease is current.
fn live_tickets() -> &'static Mutex<HashSet<String>> {
    static LIVE: OnceLock<Mutex<HashSet<String>>> = OnceLock::new();
    LIVE.get_or_init(|| Mutex::new(HashSet::new()))
}

/// This server process's name as a ticket owner: random, so a restarted server
/// is a different owner from the one that died.
fn server_instance() -> &'static str {
    static ID: OnceLock<String> = OnceLock::new();
    ID.get_or_init(|| {
        let mut bytes = [0u8; 16];
        let random = std::fs::File::open("/dev/urandom")
            .and_then(|mut f| std::io::Read::read_exact(&mut f, &mut bytes));
        if random.is_err() {
            let nanos = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .map(|d| d.as_nanos())
                .unwrap_or_default();
            bytes = (nanos ^ ((std::process::id() as u128) << 64)).to_le_bytes();
        }
        bytes.iter().map(|b| format!("{b:02x}")).collect()
    })
}

/// How long an owner's lease lasts, and how often it is renewed. A server that
/// dies is noticed within `TICKET_LEASE_SECS`; one that lives renews well
/// inside it, so a slow redis round trip cannot expire it.
const TICKET_LEASE_SECS: u64 = 30;
const TICKET_LEASE_RENEW: Duration = Duration::from_secs(10);

fn lease_key(instance: &str) -> String {
    format!("caos:ticket-owner:{instance}")
}

/// Take this server's lease, and keep it for the life of the process. Taken
/// once, synchronously, before the first ticket is recorded as ours, so a peer
/// never sees one of our tickets without our lease.
fn hold_lease(config: &Config) {
    static HELD: OnceLock<()> = OnceLock::new();
    HELD.get_or_init(|| {
        let addr = config.redis_addr.clone();
        let renew = |addr: &str| {
            let key = lease_key(server_instance());
            if let Err(e) = cache_set_ex(addr, &key, "1", TICKET_LEASE_SECS) {
                eprintln!("ticket lease {key}: {e}");
            }
        };
        renew(&addr);
        let spawned = std::thread::Builder::new()
            .name("ticket-lease".to_string())
            .spawn(move || loop {
                std::thread::sleep(TICKET_LEASE_RENEW);
                renew(&addr);
            });
        if let Err(e) = spawned {
            eprintln!("ticket lease: cannot start its renewer: {e}");
        }
    });
}

/// The owner a ticket state names if it is pending: `pending <instance>`, or
/// the empty owner for a bare `pending` (written by a server from before
/// owners, so nobody can vouch for it).
fn pending_owner(state: &str) -> Option<&str> {
    if state == "pending" {
        return Some("");
    }
    state.strip_prefix("pending ")
}

/// Whether `owner` is ANOTHER server that is alive now. This process's own
/// tickets are [`live_tickets`]'s business, not the lease's.
fn peer_alive(config: &Config, owner: &str) -> bool {
    !owner.is_empty()
        && owner != server_instance()
        && matches!(
            cache_get(&config.redis_addr, &lease_key(owner)),
            Ok(Some(_))
        )
}

fn ticket_key(config: &Config, ticket: &str) -> String {
    if config.cache_namespace.is_empty() {
        format!("caos:ticket:{ticket}")
    } else {
        format!("caos:ticket:{}:{ticket}", config.cache_namespace)
    }
}

/// Ends a started evaluation however its thread ends: a panic must not leave a
/// ticket `pending` for a caller to poll forever.
struct TicketGuard {
    config: std::sync::Arc<Config>,
    ticket: String,
    outcome: Option<String>,
}

impl TicketGuard {
    /// Record `state` and release the ticket (the drop does both).
    fn finish(mut self, state: String) {
        self.outcome = Some(state);
    }
}

impl Drop for TicketGuard {
    fn drop(&mut self) {
        let state = self
            .outcome
            .take()
            .unwrap_or_else(|| "failed 500 the evaluation panicked".to_string());
        let key = ticket_key(&self.config, &self.ticket);
        // Do not overwrite an explicit cancellation (`failed 499 cancelled`).
        let already_cancelled = cache_get(&self.config.redis_addr, &key)
            .ok()
            .flatten()
            .is_some_and(|s| s.starts_with("failed 499 "));
        if !already_cancelled {
            if let Err(e) = cache_set(&self.config.redis_addr, &key, &state) {
                eprintln!("ticket {}: cannot record {state:?}: {e}", self.ticket);
            }
        }
        live_tickets().lock().unwrap().remove(&self.ticket);
    }
}

std::thread_local! {
    static CURRENT_TICKET: std::cell::RefCell<Option<String>> = const { std::cell::RefCell::new(None) };
}

fn ticket_readers() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn ticket_arg_trees() -> &'static Mutex<HashMap<String, Vec<String>>> {
    static MAP: OnceLock<Mutex<HashMap<String, Vec<String>>>> = OnceLock::new();
    MAP.get_or_init(|| Mutex::new(HashMap::new()))
}

fn record_ticket_readers(ticket: &str, readers: &[String]) {
    ticket_readers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(ticket.to_string(), readers.to_vec());
}

fn register_active_arg_tree(arg_tree: &str) {
    CURRENT_TICKET.with(|cell| {
        if let Some(t) = cell.borrow().as_ref() {
            ticket_arg_trees()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .entry(t.clone())
                .or_default()
                .push(arg_tree.to_string());
        }
    });
}

fn unregister_active_arg_tree(arg_tree: &str) {
    CURRENT_TICKET.with(|cell| {
        if let Some(t) = cell.borrow().as_ref() {
            if let Some(list) = ticket_arg_trees()
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get_mut(t)
            {
                list.retain(|a| a != arg_tree);
            }
        }
    });
}

pub(crate) fn cancel_ticket_endpoint(
    config: &Config,
    ticket: &str,
    secrets: &crate::secrets::Context,
) -> Result<Vec<u8>, HttpError> {
    if ticket.len() != 40 || !ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpError::new(400, format!("invalid ticket: {ticket:?}")));
    }
    let key = ticket_key(config, ticket);
    let Some(state) = cache_get(&config.redis_addr, &key)
        .map_err(|e| HttpError::new(500, format!("reading ticket {ticket}: {e}")))?
    else {
        return Ok(b"unknown\n".to_vec());
    };
    if let Some(expected_readers) = ticket_readers()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get(ticket)
        .cloned()
    {
        if !expected_readers.is_empty() {
            let caller = secrets.reader_digests();
            if !expected_readers.iter().any(|r| caller.contains(r)) {
                return Err(HttpError::new(
                    403,
                    "caller does not hold the SecretReaderKey that started this ticket",
                ));
            }
        }
    }
    if pending_owner(&state).is_none() {
        return Ok(b"ended\n".to_vec());
    }
    let _ = cache_set(&config.redis_addr, &key, "failed 499 cancelled");
    live_tickets().lock().unwrap().remove(ticket);
    let trees = ticket_arg_trees()
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(ticket)
        .unwrap_or_default();
    for tree in trees {
        let grants = crate::runner::cancel_by_arg_tree(&tree);
        if let Some(rocaos) = &config.rocaos {
            for g in grants {
                rocaos.expire_lease(g);
            }
        }
    }
    Ok(b"cancelled\n".to_vec())
}

/// `POST /start/<verb>` — begin an evaluation and return its ticket at once.
/// Starting the same call again returns the same ticket: while it runs it
/// joins it, and once it has succeeded it is already answered. A FAILED one is
/// started afresh, because a failure is not an answer (the same rule the
/// result cache keeps).
pub(crate) fn start_expression(
    config: &std::sync::Arc<Config>,
    verb: &str,
    params: &str,
    secrets: &crate::secrets::Context,
) -> Result<Vec<u8>, HttpError> {
    let ticket = begin_expression(config, verb, params, secrets)?;
    Ok(format!("{ticket}\n").into_bytes())
}

/// Start the line `verb` and `params` state, and return its ticket.
fn begin_expression(
    config: &std::sync::Arc<Config>,
    verb: &str,
    params: &str,
    secrets: &crate::secrets::Context,
) -> Result<String, HttpError> {
    let expression = parse_expression(verb, params)?;
    let ticket = ticket_of(config, &expression, secrets)?;
    record_ticket_readers(&ticket, secrets.reader_digests());
    let secrets = secrets.clone();
    let label = trace_label(verb, expression.args.iter().map(String::as_str));
    start_work(config, &ticket, label, move |config, ticket| {
        eval_expression(config, &expression, ticket, &secrets)
    })?;
    Ok(ticket)
}

/// `POST /start` — the same as `/start/<verb>` for a request a client has
/// bundled rather than spelled: the body is `POST /submit`'s, and so is the
/// meaning. The ticket comes back at once; forming the request (a base's build,
/// a locator's fetch) and running it both happen on the ticket's thread, where
/// the trace sees them. A client that wants to wait asks `GET /wait/<ticket>`.
pub(crate) fn start_bundle(
    config: &std::sync::Arc<Config>,
    body: &[u8],
    secrets: &crate::secrets::Context,
    token: Option<&str>,
) -> Result<Vec<u8>, HttpError> {
    let json = parse_bundle_body(body)?;
    let ticket = bundle_ticket(config, &json, secrets)?;
    record_ticket_readers(&ticket, secrets.reader_digests());
    let (secrets, token) = (secrets.clone(), token.map(str::to_string));
    // A locator is mostly its URL and a 40-character rev, which fill a label
    // before it reaches the one part that says what runs: the `dir=`.
    let base = json["base"]["value"].as_str().unwrap_or_default();
    let label = match git_locator::parse_git_ref(base) {
        Ok(git_locator::GitRef {
            url,
            rev: Some(rev),
            dir,
            ..
        }) if json["base"]["type"] == "locator" => {
            let repo = url.rsplit('/').next().unwrap_or_default();
            trace_label(
                "run",
                [
                    dir.as_deref().unwrap_or("."),
                    &format!("({repo}@{})", &rev[..8]),
                ],
            )
        }
        _ => trace_label(
            "run",
            [&json["base"]["type"], &json["base"]["value"]]
                .into_iter()
                .filter_map(serde_json::Value::as_str),
        ),
    };
    start_work(config, &ticket, label, move |config, ticket| {
        let (arg_tree, _granted) =
            form_bundle(config, &json, &secrets, token.as_deref(), Some(ticket))?;
        crate::status::child(config, ticket, "request", "request", &arg_tree);
        // A ticket's run is top-level, whichever way it was started.
        run_work_request(
            config,
            &WorkRequest {
                arg_tree: &arg_tree,
                stack: &[],
                secrets: &secrets,
                asker: Asker::Client,
            },
        )
    })?;
    Ok(format!("{ticket}\n").into_bytes())
}

/// The name of a bundled request, derived from its content as an expression's
/// is: the bundle the client pushed (which holds the args, and the tree a path
/// base is in), the base, the locators, the salt, and the secret scope.
fn bundle_ticket(
    config: &Config,
    json: &serde_json::Value,
    secrets: &crate::secrets::Context,
) -> Result<String, HttpError> {
    let text = |value: &serde_json::Value| value.as_str().unwrap_or_default().to_string();
    if json["bundle"].as_str().is_none() {
        return Err(HttpError::new(400, "bundle must be a string"));
    }
    let locators: std::collections::BTreeMap<String, String> = json["locators"]
        .as_object()
        .map(|map| {
            map.iter()
                .map(|(name, value)| (name.clone(), text(value)))
                .collect()
        })
        .unwrap_or_default();
    let canonical = serde_json::json!([
        "bundle",
        text(&json["salt"]),
        secrets.walk_key().unwrap_or_default(),
        text(&json["bundle"]),
        text(&json["base"]["type"]),
        text(&json["base"]["value"]),
        locators,
    ]);
    store_git_blob(config, canonical.to_string().as_bytes())
        .map(|id| id.to_string())
        .map_err(|e| HttpError::new(500, e))
}

/// What a started request is called in the live view of `Config::trace_root`: its
/// verb and the start of its arguments, cut short so a long locator does not fill
/// a line.
///
/// A full object hash is cut to its first eight characters. Forty characters of
/// hash are half a label, and they sat in front of the part that says what
/// runs: a locator's `rev=` before its `dir=`, a `--base:hash=` before every
/// other argument. The node's ArgTree is what a reader goes to for identity.
fn trace_label<'a>(verb: &str, args: impl IntoIterator<Item = &'a str>) -> String {
    const LABEL_CHARS: usize = 80;
    const HASH_CHARS: usize = 40;
    let mut full = verb.to_string();
    for arg in args {
        full.push(' ');
        full.push_str(arg);
    }
    let mut label = String::new();
    let mut run = 0;
    for c in full.chars() {
        run = if c.is_ascii_hexdigit() && !c.is_ascii_uppercase() {
            run + 1
        } else {
            0
        };
        // The rest of a longer one (a sha256) goes with it.
        if run > HASH_CHARS {
            continue;
        }
        label.push(c);
        if run == HASH_CHARS {
            label.truncate(label.len() - (HASH_CHARS - 8));
        }
    }
    match label.char_indices().nth(LABEL_CHARS) {
        Some((end, _)) => format!("{}…", &label[..end]),
        None => label,
    }
}

/// Stack for a thread that evaluates: a request, a ticket, a map child. Rust's
/// default is 2 MiB, and the evaluator recurses by the depth of the tree it
/// walks. A ticket thread overflowed it on caosd-prod, which aborts the whole
/// server (`fatal runtime error: stack overflow`) and took the stack down for a
/// day. The stack is virtual memory, mapped lazily, so a generous bound costs
/// nothing until a walk needs it.
pub(crate) const EVAL_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Run `work` under `ticket` on a thread of its own, and note on the ticket's
/// trace that it was requested, started and ended. Starting what is already
/// running joins it, and what has succeeded is already answered; a FAILED one
/// is started afresh, because a failure is not an answer (the same rule the
/// result cache keeps).
///
/// The trace events are what let `watch` and `status` take a ticket: the ticket
/// is a node like any other, and whatever `work` dispatches or evaluates is
/// recorded under it as its children.
fn start_work(
    config: &std::sync::Arc<Config>,
    ticket: &str,
    label: String,
    work: impl FnOnce(&std::sync::Arc<Config>, &str) -> Result<String, HttpError> + Send + 'static,
) -> Result<(), HttpError> {
    let key = ticket_key(config, ticket);
    {
        // Held across the read so two arrivals cannot both start it.
        let mut live = live_tickets().lock().unwrap();
        if live.contains(ticket) {
            return Ok(());
        }
        if let Ok(Some(state)) = cache_get(&config.redis_addr, &key) {
            if state.starts_with("ok ") {
                return Ok(());
            }
            // Running on a peer that shares this redis: join it, as a second
            // start joins one running here. Overwriting its `pending` with ours
            // is check-then-act across processes: if the peer finishes in
            // between, its answer is replaced by a pending one its own waiters
            // cannot account for.
            if pending_owner(&state).is_some_and(|owner| peer_alive(config, owner)) {
                return Ok(());
            }
        }
        hold_lease(config);
        cache_set(
            &config.redis_addr,
            &key,
            &format!("pending {}", server_instance()),
        )
        .map_err(|e| HttpError::new(500, format!("cannot record ticket {ticket}: {e}")))?;
        live.insert(ticket.to_string());
    }
    let guard = TicketGuard {
        config: std::sync::Arc::clone(config),
        ticket: ticket.to_string(),
        outcome: None,
    };
    let spawned = std::thread::Builder::new()
        .name(format!("ticket-{ticket}"))
        .stack_size(EVAL_STACK_BYTES)
        .spawn(move || {
            CURRENT_TICKET.with(|c| *c.borrow_mut() = Some(guard.ticket.clone()));
            crate::status::requested(&guard.config, &guard.ticket);
            crate::status::started(&guard.config, &guard.ticket);
            crate::status::named(&guard.config, &guard.ticket, &label);
            if !guard.config.trace_root.is_empty() {
                crate::status::session_call(
                    &guard.config,
                    &guard.config.trace_root,
                    &label,
                    &guard.ticket,
                );
            }
            let outcome = work(&guard.config, &guard.ticket);
            crate::status::ended(&guard.config, &guard.ticket, outcome.is_ok());
            guard.finish(match outcome {
                Ok(result) => format!("ok {result}"),
                Err(e) => format!("failed {} {}", e.status(), e.message()),
            });
        });
    if let Err(e) = spawned {
        // The closure, and the guard in it, are gone: the guard's drop has
        // already recorded the failure and released the ticket.
        return Err(HttpError::new(
            500,
            format!("cannot start ticket {ticket}: {e}"),
        ));
    }
    Ok(())
}

/// `GET /result/<ticket>` — `pending`, `ok <kind> <hash>`, or
/// `failed <status> <message>`. It only reads: asking never dispatches work,
/// which is what lets a caller poll without risk of re-running a failure.
pub(crate) fn expression_result(config: &Config, ticket: &str) -> Result<Vec<u8>, HttpError> {
    if ticket.len() != 40 || !ticket.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(HttpError::new(400, format!("invalid ticket: {ticket:?}")));
    }
    let read = || {
        cache_get(&config.redis_addr, &ticket_key(config, ticket))
            .map_err(|e| HttpError::new(500, format!("cannot read ticket {ticket}: {e}")))?
            .ok_or_else(|| HttpError::new(404, format!("unknown ticket {ticket}")))
    };
    let state = read()?;
    // What callers read is a bare `pending`: the owner is the servers' business.
    let state = match pending_owner(&state) {
        None => state,
        Some(owner) => {
            // Its own statement, so the lock is not held across the lease read.
            let here = live_tickets().lock().unwrap().contains(ticket);
            if here || peer_alive(config, owner) {
                "pending".to_string()
            } else {
                // READ AGAIN before calling it dead: a ticket of this server's
                // that finished between the read above and the look at
                // `live_tickets` has left the set, and TicketGuard records the
                // outcome before it leaves, so the second read has it. One read
                // answered a call that had just succeeded as a restart (seen
                // failing tests/mcp-serve in a loaded suite run).
                let again = read()?;
                if pending_owner(&again).is_none() {
                    again
                } else {
                    "failed 500 the server restarted before this finished; start it again"
                        .to_string()
                }
            }
        }
    };
    Ok(format!("{state}\n").into_bytes())
}

#[cfg(test)]
mod expression_tests {
    use super::*;

    fn parse(verb: &str, params: &str) -> Expression {
        parse_expression(verb, params).unwrap_or_else(|e| panic!("{}", e.message()))
    }

    #[test]
    fn args_are_sorted_so_one_call_has_one_spelling() {
        let a = parse("run", "msg=hi&base:hash=abc");
        let b = parse("run", "base:hash=abc&msg=hi");
        assert_eq!(a.args, b.args);
        assert_eq!(a.args, vec!["--base:hash=abc", "--msg=hi"]);
    }

    #[test]
    fn the_type_rides_in_the_name_and_values_are_decoded() {
        let e = parse(
            "curry",
            "base%3A%40%40=github%3Ao%2Fr%3Frev%3Dabc&msg=a%20b%3Dc",
        );
        assert_eq!(e.args, vec!["--base:@@=github:o/r?rev=abc", "--msg=a b=c"]);
    }

    #[test]
    fn a_pending_ticket_names_its_owner() {
        assert_eq!(pending_owner("pending"), Some(""));
        assert_eq!(pending_owner("pending 0a1b"), Some("0a1b"));
        assert_eq!(pending_owner("ok tree abc"), None);
        assert_eq!(pending_owner("failed 500 pending"), None);
        // One name for the life of the process, 128 random bits in hex.
        assert_eq!(server_instance().len(), 32);
        assert_eq!(server_instance(), server_instance());
    }

    #[test]
    fn salt_is_a_parameter_not_an_argument() {
        let e = parse("run", "salt=s1&base:hash=abc");
        assert_eq!(e.salt, "s1");
        assert_eq!(e.args, vec!["--base:hash=abc"]);
    }

    #[test]
    fn caller_mistakes_are_400() {
        for (verb, params) in [
            ("walk", "base:hash=abc"),
            ("run", "base:hash=abc&msg=a&msg=b"),
            ("run", "base:hash=abc&msg"),
            ("run", "base:nonsense=abc"),
            ("run", "a%2Fb=1"),
        ] {
            let error = parse_expression(verb, params)
                .err()
                .unwrap_or_else(|| panic!("{verb} {params:?} should have been refused"));
            assert_eq!(
                error.status(),
                400,
                "{verb} {params:?}: {}",
                error.message()
            );
        }
    }
}

#[cfg(test)]
mod single_flight_tests {
    use super::*;

    #[test]
    fn external_run_identity_is_canonical_lowercase() {
        assert_eq!(
            parse_arg_tree(&format!("req={}", "a".repeat(40)))
                .ok()
                .as_deref(),
            Some("aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa")
        );
        let error = parse_arg_tree(&format!("req={}", "A".repeat(40))).unwrap_err();
        assert_eq!(error.status(), 400);
    }

    #[test]
    fn top_level_cache_hit_waits_for_an_existing_flights_outcome() {
        let request = "0".repeat(40);
        let ancestor = "b".repeat(40);
        let owner = match join_flight(&request, std::slice::from_ref(&ancestor)) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };

        // This caller read an older cached value while the existing executor
        // got a transient cache error and is producing a newer outcome. It must
        // join that executor instead of publishing the stale cache hit itself.
        let stale_cache = format!("tree {}", "c".repeat(40));
        let request_for_hit = request.clone();
        let cache_hit = std::thread::spawn(move || {
            complete_cache_hit(&request_for_hit, &[], stale_cache, |_| {
                panic!("cache-hit waiter attempted to publish")
            })
        });

        let deadline = std::time::Instant::now() + Duration::from_secs(1);
        loop {
            let joined = flights()
                .lock()
                .expect("flights lock")
                .get(&request)
                .is_some_and(|flight| flight.waiters.len() == 1);
            if joined {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "cache-hit caller did not join the existing flight"
            );
            std::thread::yield_now();
        }
        assert!(!cache_hit.is_finished());

        let newer = format!("tree {}", "d".repeat(40));
        assert_eq!(
            owner.finish_with(Ok(newer.clone()), |_| Ok(())),
            Ok(newer.clone())
        );
        assert_eq!(cache_hit.join().unwrap(), Ok(newer));
    }

    #[test]
    fn waiter_receives_the_owners_outcome() {
        let request = "d".repeat(40);
        let owner = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };
        let (rx, guard) = match join_flight(&request, &[]) {
            Flight::Waiter(rx, guard) => (rx, guard),
            _ => panic!("second arrival did not wait"),
        };
        let outcome = Ok(format!("blob {}", "a".repeat(40)));
        owner.finish(&outcome);
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), outcome);
        drop(guard);
    }

    #[test]
    fn top_level_publication_happens_before_the_flight_is_released() {
        let request = "7".repeat(40);
        let ancestor = "4".repeat(40);
        // Promise resolution may be the executor even though an external run
        // joins later and is the participant that requires durable publication.
        let owner = match join_flight(&request, std::slice::from_ref(&ancestor)) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };
        let (rx, guard) = match join_flight(&request, &[]) {
            Flight::Waiter(rx, guard) => (rx, guard),
            _ => panic!("second arrival did not wait"),
        };

        // A caught worker failure is itself a valid tree result, but is not
        // cached. A retry may therefore produce a later success. While the
        // earlier result is being published, that retry must still be a waiter
        // rather than a new owner that could publish first.
        let caught_failure = format!("tree {}", "6".repeat(40));
        let mut published = None;
        let outcome = owner.finish_with(Ok(caught_failure.clone()), |result| {
            let (late_rx, late_guard) = match join_flight(&request, &[]) {
                Flight::Waiter(rx, guard) => (rx, guard),
                _ => panic!("flight was released before result publication"),
            };
            drop(late_rx);
            drop(late_guard);
            published = Some(result.to_string());
            Ok(())
        });
        assert_eq!(outcome, Ok(caught_failure.clone()));
        assert_eq!(published.as_deref(), Some(caught_failure.as_str()));
        assert_eq!(
            rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            Ok(caught_failure)
        );
        drop(guard);

        // Only after publication completes may the retry become owner and
        // replace that result with its successful outcome.
        let successor = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("published flight did not admit a successor"),
        };
        let success = format!("tree {}", "5".repeat(40));
        let outcome = successor.finish_with(Ok(success.clone()), |result| {
            published = Some(result.to_string());
            Ok(())
        });
        assert_eq!(outcome, Ok(success.clone()));
        assert_eq!(published.as_deref(), Some(success.as_str()));
    }

    #[test]
    fn publication_failure_is_broadcast_before_a_retry_can_own() {
        let request = "3".repeat(40);
        let ancestor = "2".repeat(40);
        let owner = match join_flight(&request, std::slice::from_ref(&ancestor)) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };
        let (rx, guard) = match join_flight(&request, &[]) {
            Flight::Waiter(rx, guard) => (rx, guard),
            _ => panic!("external arrival did not wait"),
        };

        let outcome = owner.finish_with(Ok(format!("tree {}", "1".repeat(40))), |_| {
            Err(HttpError::new(503, "pin failed"))
        });
        assert_eq!(outcome, Err((503, "pin failed".to_string())));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), outcome);
        drop(guard);

        let replacement = match join_flight(&request, std::slice::from_ref(&ancestor)) {
            Flight::Owner(owner) => owner,
            _ => panic!("publication failure did not release the flight"),
        };
        drop(replacement);
    }

    #[test]
    fn a_stale_cache_miss_rereads_after_becoming_owner() {
        let request = "9".repeat(40);
        let first_owner = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };

        // This arrival observes a miss while the first owner is live, then is
        // descheduled until that owner has cached and left the flight table.
        let mut cached = None;
        assert!(cached.is_none());
        let cached_result = format!("blob {}", "8".repeat(40));
        cached = Some(cached_result.clone());
        first_owner.finish(&Ok(cached_result.clone()));

        let mut reread_saw_new_owner = false;
        let disposition = claim_flight_after_miss(&request, &[], || {
            // The re-read happens only after this stale arrival has claimed a
            // new flight, so another arrival must observe it as a waiter.
            match join_flight(&request, &[]) {
                Flight::Waiter(rx, guard) => {
                    reread_saw_new_owner = true;
                    drop(rx);
                    drop(guard);
                }
                _ => panic!("cache re-read ran before flight ownership"),
            }
            Ok(cached.clone())
        });

        assert!(reread_saw_new_owner);
        match disposition {
            FlightDisposition::Complete {
                outcome,
                cache_hit,
                owner,
            } => {
                assert!(cache_hit);
                assert_eq!(outcome, Ok(cached_result));
                owner
                    .expect("post-claim cache hit must retain its owner")
                    .finish(&outcome);
            }
            FlightDisposition::Run(owner) => {
                drop(owner);
                panic!("stale cache miss dispatched duplicate work");
            }
        }

        let replacement = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("cache-filled flight was not released"),
        };
        drop(replacement);
    }

    #[test]
    fn losing_an_owner_wakes_waiters_and_allows_a_new_owner() {
        let request = "e".repeat(40);
        let owner = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };
        let (rx, guard) = match join_flight(&request, &[]) {
            Flight::Waiter(rx, guard) => (rx, guard),
            _ => panic!("second arrival did not wait"),
        };
        drop(owner);
        let error = rx
            .recv_timeout(Duration::from_secs(1))
            .unwrap()
            .unwrap_err();
        assert_eq!(error.0, 500);
        assert!(error.1.contains("owner"), "{}", error.1);
        drop(guard);

        let replacement = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("proven owner loss did not release the flight"),
        };
        drop(replacement);
    }

    #[test]
    fn completed_flight_removes_wait_edges_before_waiters_wake() {
        let request = "f".repeat(40);
        let ancestor = "1".repeat(40);
        let owner = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };
        let (rx, guard) = match join_flight(&request, std::slice::from_ref(&ancestor)) {
            Flight::Waiter(rx, guard) => (rx, guard),
            _ => panic!("second arrival did not wait"),
        };
        assert!(park_would_deadlock(
            &ancestor,
            std::slice::from_ref(&request)
        ));

        let outcome = Ok(format!("blob {}", "b".repeat(40)));
        owner.finish(&outcome);

        // Deliberately leave the result unread and the guard alive: completion
        // itself, rather than waiter scheduling, owns removal of the edge.
        assert!(!park_would_deadlock(
            &ancestor,
            std::slice::from_ref(&request)
        ));
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)).unwrap(), outcome);
        drop(guard);
    }

    #[test]
    fn old_waiter_guard_cannot_remove_a_new_flights_edge() {
        let request = "a".repeat(40);
        let ancestor = "2".repeat(40);
        let first_owner = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("first arrival was not the owner"),
        };
        let (first_rx, first_guard) = match join_flight(&request, std::slice::from_ref(&ancestor)) {
            Flight::Waiter(rx, guard) => (rx, guard),
            _ => panic!("second arrival did not wait"),
        };
        let first_outcome = Ok(format!("blob {}", "c".repeat(40)));
        first_owner.finish(&first_outcome);

        let second_owner = match join_flight(&request, &[]) {
            Flight::Owner(owner) => owner,
            _ => panic!("completed flight did not admit a new owner"),
        };
        let (second_rx, second_guard) = match join_flight(&request, std::slice::from_ref(&ancestor))
        {
            Flight::Waiter(rx, guard) => (rx, guard),
            _ => panic!("new flight's second arrival did not wait"),
        };
        assert!(park_would_deadlock(
            &ancestor,
            std::slice::from_ref(&request)
        ));

        // The first guard is deliberately late. Its edge was already cleared
        // by first-flight completion; dropping it must not remove the identical
        // edge registered by the second flight.
        drop(first_guard);
        assert!(park_would_deadlock(
            &ancestor,
            std::slice::from_ref(&request)
        ));

        let second_outcome = Ok(format!("blob {}", "d".repeat(40)));
        second_owner.finish(&second_outcome);
        assert_eq!(
            first_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            first_outcome
        );
        assert_eq!(
            second_rx.recv_timeout(Duration::from_secs(1)).unwrap(),
            second_outcome
        );
        drop(second_guard);
    }
}

#[cfg(test)]
mod continuation_shape_tests {
    use super::*;
    use std::io::Write;
    use std::process::Stdio;

    fn shape(
        has_input: bool,
        has_map: bool,
        has_run: bool,
        has_request: bool,
        has_then: bool,
        catch: bool,
    ) -> Result<(), HttpError> {
        validate_continuation_shape(
            "test-continuation",
            has_input,
            has_map,
            has_run,
            has_request,
            false,
            false,
            has_then,
            catch,
        )
    }

    /// The `ref` middle step (`caos ref-then`): exclusive with the others,
    /// carries no `in`, and a `catch` needs a `then`.
    fn ref_shape(
        has_input: bool,
        has_other_middle: bool,
        has_then: bool,
        catch: bool,
    ) -> Result<(), HttpError> {
        validate_continuation_shape(
            "test-continuation",
            has_input,
            has_other_middle,
            false,
            false,
            false,
            true,
            has_then,
            catch,
        )
    }

    #[test]
    fn ref_waits_on_a_name_and_obeys_the_middle_step_rules() {
        ref_shape(false, false, false, false).unwrap();
        ref_shape(false, false, true, true).unwrap();
        assert!(ref_shape(true, false, true, false)
            .unwrap_err()
            .message()
            .contains("both 'ref' and 'in'"));
        assert!(ref_shape(false, true, true, false)
            .unwrap_err()
            .message()
            .contains("mutually exclusive"));
        assert!(ref_shape(false, false, false, true)
            .unwrap_err()
            .message()
            .contains("without 'then'"));
    }

    /// The `eval` middle step obeys the same shape rules as `run`: exclusive
    /// with the other middle forms, needs `in`, and a `catch` needs a `then`.
    fn eval_shape(
        has_input: bool,
        has_other_middle: bool,
        has_then: bool,
        catch: bool,
    ) -> Result<(), HttpError> {
        validate_continuation_shape(
            "test-continuation",
            has_input,
            has_other_middle,
            false,
            false,
            true,
            false,
            has_then,
            catch,
        )
    }

    #[test]
    fn eval_is_exclusive_with_the_other_middle_steps() {
        let error = eval_shape(true, true, false, false).unwrap_err();
        assert!(
            error.message().contains("mutually exclusive"),
            "{}",
            error.message()
        );
    }

    #[test]
    fn eval_runs_alone_or_with_a_callback() {
        assert!(eval_shape(true, false, false, false).is_ok());
        assert!(eval_shape(true, false, true, false).is_ok());
    }

    #[test]
    fn eval_catch_requires_a_callback() {
        let error = eval_shape(true, false, false, true).unwrap_err();
        assert!(
            error.message().contains("without 'then'"),
            "{}",
            error.message()
        );
        assert!(eval_shape(true, false, true, true).is_ok());
    }

    #[test]
    fn exact_request_is_exclusive_with_input_map_and_run() {
        for (input, map, run) in [
            (true, false, false),
            (false, true, false),
            (false, false, true),
        ] {
            let error = shape(input, map, run, true, false, false).unwrap_err();
            assert!(
                error.message().contains("mutually exclusive")
                    || error.message().contains("both 'request' and 'in'"),
                "{}",
                error.message()
            );
        }
    }

    #[test]
    fn exact_request_allows_a_result_callback_or_plain_tail_call() {
        assert!(shape(false, false, false, true, false, false).is_ok());
        assert!(shape(false, false, false, true, true, false).is_ok());
    }

    #[test]
    fn exact_request_catch_requires_a_callback() {
        let error = shape(false, false, false, true, false, true).unwrap_err();
        assert!(error.message().contains("without 'then'"));
        assert!(shape(false, false, false, true, true, true).is_ok());
    }

    #[test]
    fn result_pin_retries_a_transient_ref_lock() {
        let git_dir = std::env::temp_dir().join(format!(
            "caos-pin-result-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        let init = Command::new("git")
            .args(["init", "--bare", git_dir.to_str().unwrap()])
            .output()
            .unwrap();
        assert!(
            init.status.success(),
            "{}",
            String::from_utf8_lossy(&init.stderr)
        );

        let mut hash_object = Command::new("git")
            .args([
                "-C",
                git_dir.to_str().unwrap(),
                "hash-object",
                "-w",
                "--stdin",
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()
            .unwrap();
        hash_object
            .stdin
            .take()
            .unwrap()
            .write_all(b"result")
            .unwrap();
        let object = hash_object.wait_with_output().unwrap();
        assert!(object.status.success());
        let hash = String::from_utf8(object.stdout).unwrap().trim().to_string();

        let refname = "refs/caos/res/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa";
        let lock = git_dir.join(format!("{refname}.lock"));
        std::fs::create_dir_all(lock.parent().unwrap()).unwrap();
        std::fs::write(&lock, b"held").unwrap();
        let unlock = std::thread::spawn({
            let lock = lock.clone();
            move || {
                std::thread::sleep(Duration::from_millis(25));
                std::fs::remove_file(lock).unwrap();
            }
        });

        if let Err(error) = pin_result_in(git_dir.to_str().unwrap(), refname, &hash) {
            panic!("{}", error.message());
        }
        unlock.join().unwrap();
        let pinned = Command::new("git")
            .args(["-C", git_dir.to_str().unwrap(), "rev-parse", refname])
            .output()
            .unwrap();
        assert!(pinned.status.success());
        assert_eq!(String::from_utf8(pinned.stdout).unwrap().trim(), hash);
        std::fs::remove_dir_all(git_dir).unwrap();
    }
}

/// What a `GET /run` reports about ONE invocation (README, "Run receipts"):
/// whether it executed or was served a result, and the image it ran on. Driven
/// through [`serve_request`] with an in-memory cache and a counting executor, so
/// no redis, registry or runner is needed — the receipt is decided entirely by
/// the cache/flight logic, which is what these exercise.
#[cfg(test)]
mod receipt_tests {
    use super::*;
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;

    const DIGEST: &str = "sha256:0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";

    /// One in-memory "redis" plus a count of worker runs.
    #[derive(Default)]
    struct World {
        cache: Mutex<HashMap<String, String>>,
        runs: AtomicUsize,
    }

    impl World {
        /// An invocation of `arg_tree` like `run_work_request_receipt`'s: the
        /// cache is the lookup, the re-read AND the executor's store target.
        /// `cacheable` false models a result that is not stored.
        fn call(
            &self,
            arg_tree: &str,
            cacheable: bool,
            during_run: impl FnOnce(),
        ) -> (String, Origin) {
            let get = || Ok(self.cache.lock().unwrap().get(arg_tree).cloned());
            serve_request(
                arg_tree,
                &[],
                get,
                get,
                || {
                    self.runs.fetch_add(1, Ordering::SeqCst);
                    during_run();
                    let result = format!("tree {}", "e".repeat(40));
                    if cacheable {
                        self.cache
                            .lock()
                            .unwrap()
                            .insert(arg_tree.to_string(), result.clone());
                    }
                    Ok(result)
                },
                |_| Ok(()),
            )
            .expect("run")
        }
    }

    fn response(origin: Origin) -> RunResponse {
        // Real ArgTree decoding and production response assembly, with only
        // the worker/cache pipeline injected (no registry or runner required).
        let dir = std::env::temp_dir().join(format!(
            "caos-receipt-{}-{}",
            std::process::id(),
            TEMP_COUNTER.fetch_add(1, Ordering::Relaxed)
        ));
        assert!(Command::new("git")
            .args(["init", "--bare"])
            .arg(&dir)
            .output()
            .unwrap()
            .status
            .success());
        let repo = gix::open(&dir).unwrap();
        let base = repo
            .write_blob(format!("docker://registry:5000/caos/img@{DIGEST}"))
            .unwrap()
            .detach();
        let tree = gix::objs::Tree {
            entries: vec![gix::objs::tree::Entry {
                mode: gix::objs::tree::EntryKind::Blob.into(),
                filename: "base".into(),
                oid: base,
            }],
        };
        let arg_tree = repo.write_object(&tree).unwrap().to_string();
        let config = Config {
            registry_push_url: "http://127.0.0.1:1".into(),
            registry_pull_host: "registry:5000".into(),
            redis_addr: "127.0.0.1:1".into(),
            cache_namespace: "receipt-test".into(),
            trace_root: String::new(),
            git_dir: dir.to_str().unwrap().into(),
            secrets_git: dir.to_str().unwrap().into(),
            blacklist: dir.join("blacklist").to_str().unwrap().into(),
            repo: repo.into_sync(),
            rocaos: None,
            metrics: std::sync::Arc::default(),
        };
        let answer = run_with(&config, &format!("req={arg_tree}"), |actual| {
            assert_eq!(actual, arg_tree);
            Ok(("tree x".into(), origin, None))
        })
        .unwrap();
        std::fs::remove_dir_all(dir).unwrap();
        answer
    }

    #[test]
    fn receipt_image_cache_eviction_never_converts() {
        let image = "a".repeat(40);
        assert_eq!(
            receipt_image(&image, |key| {
                assert_eq!(key, format!("caos:image:{image}"));
                None
            }),
            None
        );
        let reference = format!("registry:5000/caos/img@{DIGEST}");
        assert_eq!(
            receipt_image(&image, |_| Some(reference.clone())),
            Some(reference)
        );
    }

    fn header<'a>(response: &'a RunResponse, name: &str) -> Option<&'a str> {
        response
            .headers
            .iter()
            .find(|(n, _)| *n == name)
            .map(|(_, v)| v.as_str())
    }

    fn assert_receipt(response: &RunResponse, cache: &str) {
        assert_eq!(header(response, "X-Caos-Cache"), Some(cache));
        let wire = crate::run_http_response(RunResponse {
            body: response.body.clone(),
            headers: response.headers.clone(),
        });
        assert_eq!(wire.status_code().0, 200);
        for (name, expected) in [
            (CACHE_HEADER, cache.to_string()),
            (IMAGE_HEADER, format!("registry:5000/caos/img@{DIGEST}")),
        ] {
            assert_eq!(
                wire.headers()
                    .iter()
                    .find(|h| h.field.equiv(name))
                    .map(|h| h.value.as_str()),
                Some(expected.as_str())
            );
        }
        let image = header(response, "X-Caos-Image").expect("image header");
        assert!(
            image.ends_with(&format!("@{DIGEST}")),
            "image is not digest-pinned: {image}"
        );
    }

    #[test]
    fn receipt_cold_call_reports_executed_with_image_digest() {
        let world = World::default();
        let (_, origin) = world.call(&format!("{:f<40}", "receipt1"), true, || {});
        assert_eq!(origin, Origin::Executed);
        assert_eq!(world.runs.load(Ordering::SeqCst), 1);
        assert_receipt(&response(origin), "miss");
    }

    #[test]
    fn receipt_warm_call_reports_cache_hit_with_image_digest() {
        let world = World::default();
        let key = format!("{:f<40}", "receipt2");
        world.call(&key, true, || {});
        let (_, origin) = world.call(&key, true, || {});
        assert_eq!(origin, Origin::CacheHit);
        assert_eq!(world.runs.load(Ordering::SeqCst), 1, "the hit ran nothing");
        assert_receipt(&response(origin), "hit");
    }

    #[test]
    fn receipt_concurrent_identical_calls_one_executed_one_hit() {
        let world = Arc::new(World::default());
        let key = format!("{:f<40}", "receipt3");
        let (owner_world, owner_key) = (world.clone(), key.clone());
        let owner = std::thread::spawn(move || {
            let waiting = owner_key.clone();
            owner_world.call(&owner_key, true, move || {
                // Hold the run open until the second call has parked on it.
                let deadline = std::time::Instant::now() + Duration::from_secs(10);
                while !flights()
                    .lock()
                    .unwrap()
                    .get(&waiting)
                    .is_some_and(|flight| flight.waiters.len() == 1)
                {
                    assert!(std::time::Instant::now() < deadline, "no waiter joined");
                    std::thread::sleep(Duration::from_millis(5));
                }
            })
        });
        // The second call arrives only once the first is in flight.
        let deadline = std::time::Instant::now() + Duration::from_secs(10);
        while !flights().lock().unwrap().contains_key(&key) {
            assert!(std::time::Instant::now() < deadline, "owner never started");
            std::thread::sleep(Duration::from_millis(5));
        }
        let (_, waiter) = world.call(&key, true, || panic!("the waiter must not run"));
        let (_, owner) = owner.join().unwrap();
        assert_eq!(world.runs.load(Ordering::SeqCst), 1);
        assert_eq!((owner, waiter), (Origin::Executed, Origin::CacheHit));
        assert_receipt(&response(owner), "miss");
        assert_receipt(&response(waiter), "hit");
    }

    #[test]
    fn receipt_nocache_call_reports_executed() {
        // A call that must not be answered from the cache is one whose ArgTree
        // is new (a fresh `salt`), or whose result is not stored (a caught
        // failure). Either way every call runs, and each says so.
        let world = World::default();
        let key = format!("{:f<40}", "receipt4");
        for _ in 0..2 {
            let (_, origin) = world.call(&key, false, || {});
            assert_eq!(origin, Origin::Executed);
            assert_receipt(&response(origin), "miss");
        }
        let salted = format!("{:f<40}", "receipt5");
        world.call(&format!("{:f<40}", "receipt6"), true, || {});
        let (_, origin) = world.call(&salted, true, || {});
        assert_eq!(origin, Origin::Executed);
        assert_eq!(world.runs.load(Ordering::SeqCst), 4);
    }

    #[test]
    fn an_unresolvable_image_omits_only_the_image_header() {
        let response = RunResponse::new("tree x".into(), Origin::Executed, None);
        assert_eq!(header(&response, "X-Caos-Cache"), Some("miss"));
        assert_eq!(header(&response, "X-Caos-Image"), None);
        assert_eq!(response.body, b"tree x\n");
    }
}

#[cfg(test)]
mod trace_label_tests {
    use super::trace_label;

    #[test]
    fn a_label_is_the_verb_then_its_arguments() {
        assert_eq!(
            trace_label("run", ["path", "dev/run-tests"]),
            "run path dev/run-tests"
        );
    }

    #[test]
    fn a_full_hash_is_cut_to_eight_characters() {
        let rev = "475c978a7f0ac48aebdd92851d60aa3bb1f0c0de";
        assert_eq!(
            trace_label(
                "run",
                [format!("--base:@@=git+http://x/y?rev={rev}&dir=dev/run-tests").as_str()]
            ),
            "run --base:@@=git+http://x/y?rev=475c978a&dir=dev/run-tests"
        );
        // Shorter runs of hex are words and numbers, and stay.
        assert_eq!(
            trace_label("run", ["--add=deadbeef", "cafe"]),
            "run --add=deadbeef cafe"
        );
    }

    #[test]
    fn a_long_label_is_cut_on_a_character_boundary() {
        let long = "é".repeat(200);
        let label = trace_label("eval", [long.as_str()]);
        assert_eq!(label.chars().count(), 81);
        assert!(label.ends_with('…'));
    }
}
