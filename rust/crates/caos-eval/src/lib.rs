//! `.caos-expr`: evaluable trees, factored behind `EvalHost` (design/caos-expr.md).
//!
//! A `.caos-expr` file makes its directory *evaluable*: instead of being taken
//! verbatim, the directory's contents are computed by running the expression the
//! file holds. `eval_path` walks a tree from the root down to a path, and
//! wherever a `.caos-expr` sits it evaluates that expression — with the
//! directory's own subtree as the input — and continues descending into the
//! *result*.
//!
//! ## One walk, behind a host
//!
//! Evaluation dispatches `run`s and BLOCKS on their results, which is fine for
//! the server (a request thread) and never for a worker. The walk is generic
//! over `EvalHost` — CAS read/write plus a blocking `EvalHost::dispatch` — and
//! the server is the host that runs it: a client asks rather than walking
//! (SPEC, "Submitting work"), because evaluation is where secrets are granted.
//!
//! `EvalHost::eval_remote` (`:@@=`) turns a locator into an oid before the
//! request is formed, or the URL would sit inside the cache key and two
//! consumers pinning the same rev through different URLs would key
//! differently. The default refuses.
//!
//! ## Grammar
//!
//! One `.caos-expr` is a sequence of lines. Blank lines and `#` comments are
//! ignored. Any line but the last may bind a variable; the last line is the
//! file's *value*:
//!
//! ```text
//! NAME=run   --base:<type>=<image> [--k=v | --k:@=path]
//! NAME=curry --base:<type>=<image> [--k=v | --k:@=path]
//! NAME=<<TERM … TERM                        # a here-string: NAME is a literal blob
//! NAME=graft [--in:<type>=<tree>] --name[:<type>]=value …
//! NAME=mount [--in:<type>=<tree>] --name[:<type>]=value …
//! curry --base=$NAME --worker1:@=path       # the value (any verb, or a bare $NAME)
//! ```
//!
//! Variable names are `[A-Z][A-Z0-9_]*`; the verbs (`run`, `curry`, `graft`,
//! `mount`) are lowercase, so a line is an assignment iff it starts
//! `NAME=<verb>`. A `run` value evaluates to the run's result; a `curry` value
//! to the curried ArgTree; a `graft` value to `--in` with the named entries set;
//! a `mount` value to the same, with the names also recorded in `.caos-mounts`.
//! `--base=$NAME` names the object a prior line produced, and `$NAME/<path>`
//! (anywhere `$NAME` may appear) the object at `<path>` inside it, reached
//! through evaluation like any other descent.
//!
//! `$CAOS_EXPR` is pre-bound to the `.caos-expr`'s OWN blob and is reserved: an
//! expression cannot reach its own text by path (the directive is stripped from
//! the tree it is evaluated against), so a worker that must VERIFY the
//! expression which launched it has no other route.
//!
//! A `NAME=<<TERM` line opens a HERE-STRING: the lines up to a line equal to
//! `TERM` are a literal blob (that terminator line excluded, ending in a
//! trailing newline), and `NAME` binds that blob — usable as `--k=$NAME` (a
//! literal blob arg, byte-identical to `--k:@=file`), an error in `--base`
//! position.
//!
//! ## Argument resolution
//!
//! Paths in args are relative to the directory containing the `.caos-expr`
//! (i.e. resolved against the input subtree), NOT the host or `/cas`. Every
//! token parses through [`parse_arg`], the one arg-type vocabulary this crate
//! owns and the client shares.

use std::collections::HashMap;

use gix::objs::tree::{Entry, EntryKind, EntryMode};

pub const DOCKER_SCHEME: &str = "docker://";
pub const CURRY_MARKER: &str = ".caos-curry";
/// The reserved arg naming the worker an ArgTree runs — there is no positional
/// image in any surface, so the base is named like every other argument.
pub const BASE_ARG: &str = "base";
/// The reserved variable naming a `.caos-expr`'s OWN blob (see [`eval_path`]).
pub const EXPR_VAR: &str = "CAOS_EXPR";
/// `graft`'s reserved arg naming the tree it grafts into.
pub const GRAFT_IN_ARG: &str = "in";
/// The file, at a tree's root, listing the paths in it that were MOUNTED —
/// grafted in as finished values (by the `mount` verb, or by
/// `std/flake-input-loader`) rather than checked in. One path per line, relative to that root, sorted. A
/// tree transform that rewrites a tree (deep-deps) treats each as opaque.
pub const MOUNTS_FILE: &str = ".caos-mounts";

/// The **type tag** of a `--name[:type]=value` argument — the operator's
/// explicit choice of how the value is read (never sniffed from the value's
/// shape, so a value may start with anything, no escaping). Bare `=` is a
/// literal; `:@=` a path; `:commit=` a commit; `:hash=` an object by oid;
/// `:docker=` a docker ref; `:@@=` a tree in another repo.
///
/// This is the ONE arg-type vocabulary, shared by the CLI/worker arg builder,
/// the map-then image args, and the `.caos-expr` evaluator
/// (`eval_expr_args`), so all of them accept exactly the same types and
/// emit the same errors. A resolver may still support only a subset, but they
/// all *parse* through [`parse_arg`]. The grammar is extensible: a new type adds
/// a variant here, a case in [`parse_arg`], and an arm in each resolver.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArgType {
    /// `--name=value` — the value verbatim, stored as a blob.
    Literal,
    /// `--name:@=path` — the value names a path to resolve/ingest (a host path
    /// on the CLI, a `/cas` path in a worker, a tree path in the evaluator).
    Path,
    /// `--name:commit=value` — the value names a *commit*, passed **unpeeled**
    /// as a gitlink entry: a commit hash, a `/cas` path recorded as a commit
    /// (worker), or a revspec like `HEAD` (CLI). The explicit opt-in exists
    /// because the default forms peel commits to trees (which image refs rely
    /// on); see the client's `resolve_commit_arg`.
    Commit,
    /// `--name:hash=oid` — the value is the hash of an object the *server*
    /// already holds (typically an earlier run's result), referenced directly
    /// by oid with no content round-trip: a **tree** or a **blob**. This is how
    /// results compose into new requests: e.g. a source-tree-build job's `bin`
    /// tree feeding a downstream job as `--bins:hash=<oid>`. (Generalizes the
    /// former `:tree=`, which was tree-only.)
    Hash,
    /// `--name:docker=ref` — a docker image ref, stored as the blob
    /// `docker://<ref>` (the representation the server expects). The typed form
    /// is how a docker image is named without sniffing a bare token for a
    /// `docker://` prefix.
    Docker,
    /// `--name:@@=ref` — a tree in ANOTHER repo, named by a nix-style locator
    /// and pinned by a commit sha. The CLIENT fetches it at eval time and the
    /// arg entry is the resulting oid, byte-for-byte as if it had come from a
    /// local `:@=` — so the URL is a fetch coordinate and never enters an
    /// ArgTree or a cache key (design/flake-inputs.md).
    ///
    /// The sibling of [`ArgType::Path`], not a replacement: `:@=` stays a bare
    /// path because that is the common case, and `:@@=` carries the full ref
    /// grammar for the rare one.
    Remote,
    /// `--base:nix=v1` — the NIX PRIMITIVE (design/nix-bootstrap.md): build a
    /// flake attribute (`--in`, `--attr`) with the stack's own nix, adding
    /// nothing. Only a base. Stored as the blob `nix:v1`, which the server
    /// runs in its configured nix image; the stack is deliberately NOT in the
    /// key, and `v1` versions the output format so a change misses cleanly.
    Nix,
}

/// The prefix of the base blob that names the nix primitive (`nix:v1`).
pub const NIX_SCHEME: &str = "nix:";

/// The base ref for `--base:nix=<version>`, refusing a version this caos
/// does not know: an unknown one would be run with today's format and answer
/// wrongly rather than miss.
pub fn nix_base(version: &str) -> Result<String, String> {
    match version {
        "v1" => Ok(format!("{NIX_SCHEME}{version}")),
        other => Err(format!(
            "--base:nix={other:?} is not a nix primitive this caos knows; use --base:nix=v1"
        )),
    }
}

/// Split a `--name[:type]=value` argument into its name, [`ArgType`] and raw
/// value, validating that the name is a single path component (it becomes a
/// tree-entry filename). Shared by every arg resolver so the type vocabulary and
/// its errors are defined exactly once.
pub fn parse_arg(kv: &str) -> Result<(&str, ArgType, &str), String> {
    let body = kv
        .strip_prefix("--")
        .ok_or_else(|| format!("argument must look like --name=value, got: {kv}"))?;
    let (key, value) = body
        .split_once('=')
        .ok_or_else(|| format!("argument must look like --name[:type]=value, got: {kv}"))?;
    // The key is `name` (literal) or `name:type` (typed); the type sits before `=`.
    let (name, ty) = match key.split_once(':') {
        None => (key, ArgType::Literal),
        Some((name, "@")) => (name, ArgType::Path),
        Some((name, "@@")) => (name, ArgType::Remote),
        Some((name, "commit")) => (name, ArgType::Commit),
        Some((name, "hash")) => (name, ArgType::Hash),
        Some((name, "docker")) => (name, ArgType::Docker),
        Some((name, "nix")) => (name, ArgType::Nix),
        Some((_, ty)) => {
            return Err(format!(
                "unknown argument type {ty:?} in {kv:?}; use --name=value (literal), \
                 --name:@=path, --name:@@=<git ref>, --name:commit=rev, --name:hash=oid \
                 (a tree/blob the server holds), --name:docker=ref, or --base:nix=v1"
            ))
        }
    };
    if name.is_empty() || name.contains('/') {
        return Err(format!(
            "argument name must be a single path component, got: {name:?}"
        ));
    }
    Ok((name, ty, value))
}

/// The host a `.caos-expr` walk runs against: CAS read/write plus a BLOCKING run
/// dispatch. A client implements it over its `Transport` + `request_compute`; the
/// server over its git object database + `run_image`. Workers never implement it
/// — they request eval through the `eval` continuation, which the server resolves.
pub trait EvalHost {
    /// `(kind, bytes)` of a stored object (`kind` one of `blob`/`tree`/`commit`).
    fn get_object(&self, oid: &str) -> Result<(String, Vec<u8>), String>;
    /// Store a blob/commit/... and return its oid. In this walk `kind` is always
    /// `"blob"` (literal args, here-strings).
    fn post_object(&self, kind: &str, bytes: &[u8]) -> Result<gix::ObjectId, String>;
    /// The entries of a tree, or `None` if `tree` is not a tree object.
    fn fetch_tree_entries(&self, tree: &str) -> Result<Option<Vec<Entry>>, String>;
    /// Store a tree and return its oid.
    fn post_tree(&self, entries: Vec<Entry>) -> Result<gix::ObjectId, String>;
    /// Assemble the ArgTree from `image` + `entries` and COMPUTE it, blocking,
    /// returning the result's `(kind, hash)`. The client uses `request_compute`,
    /// the server `run_image`; both build a byte-identical ArgTree. `line` is
    /// the `run` as the expression wrote it, for a trace to show.
    fn dispatch(
        &self,
        line: &str,
        image: &str,
        entries: Vec<Entry>,
    ) -> Result<(String, String), String>;
    /// Resolve a `:@@=` locator to the object it names, descending `dir=`
    /// through evaluation. A locator must become an oid *before* the request is
    /// formed, or its URL would sit in the cache key. The server overrides it.
    fn eval_remote(&self, value: &str) -> Result<(EntryMode, gix::ObjectId), String> {
        Err(format!(
            "cannot resolve {value:?}: a `:@@=` locator is resolved by the caos server, \
             so it must already be an oid by the time this host evaluates it"
        ))
    }
    /// A previously computed answer for `key` at this granularity, if the host
    /// keeps one. Every key the walk builds is CONTENT — object hashes and a
    /// path within them — so an entry cannot go stale and there is nothing to
    /// invalidate; what a host adds is its own SCOPE (the client folds in its
    /// secret store, whose readers change what a `curry` evaluates to).
    ///
    /// Not memoizing is always correct, which is why the default is `None`: the
    /// client keeps a process-wide map, and the server — whose salt and stack
    /// vary per request — opts out until it has a key that says so.
    fn memo_get(&self, _kind: MemoKind, _key: &str) -> Option<(String, String)> {
        None
    }
    /// Record `value` as the answer for `key`. Paired with [`EvalHost::memo_get`];
    /// a host that keeps no memo ignores it.
    fn memo_put(&self, _kind: MemoKind, _key: &str, _value: &(String, String)) {}
    /// Called with each value a `.caos-expr` produced and the tree it was
    /// applied at: the directory as the walk had it in hand, every parent's
    /// expression applied and its own not yet. That tree is what a secrets
    /// reader approves (design/secrets.md), and it says everything about the
    /// value, because an expression reads only its own tree. What this returns
    /// replaces the value; it may only mark, never change what the value
    /// computes.
    fn evaluated(&self, _node: &str, value: (String, String)) -> Result<(String, String), String> {
        Ok(value)
    }
    /// This host, if it may be used from several threads at once: then a
    /// command's `:@=` args are evaluated concurrently.
    /// `None` keeps them in order, on this thread.
    fn concurrent(&self) -> Option<&(dyn EvalHost + Sync)> {
        None
    }
}

/// Stack for a thread that evaluates an arg: evaluation recurses by the depth of
/// the tree it walks (the server gives its own evaluating threads the same).
const ARG_EVAL_STACK_BYTES: usize = 64 * 1024 * 1024;

/// Which question a memoized answer answers. The two are *different* questions
/// and both pay, which is why the walk asks at both granularities:
///
/// * [`MemoKind::Node`] — "what does this tree evaluate to", keyed on the tree
///   alone. This is the one that pays. One expression asks many questions that
///   share a PREFIX: a consumer mounting caos writes two locators over one pin
///   (`dir=std` and `dir=std/flake-input-loader`), and both descend through
///   evaluation, so both apply caos' root `.caos-expr` — a deep-deps run over
///   the whole repo, itself preceded by the seeded-sentinel run — and then
///   `std/.caos-expr`. Those are different [`MemoKind::Path`] questions, so only
///   the node transforms can join them.
/// * [`MemoKind::Path`] — "what does this path under this tree evaluate to",
///   for a repeat of the whole question.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum MemoKind {
    /// Keyed on `<tree>`: one node transform.
    Node,
    /// Keyed on `<start tree>\0<path>`: a whole walk.
    Path,
}

/// Walk `start_tree` from its root down to `path`, evaluating every `.caos-expr`
/// encountered (each in the tree its parent produced) and returning the final
/// object's `(kind, oid)`. `node` is the object at the prefix walked so far: a
/// `.caos-expr` at the root of a tree node replaces the node with its result
/// before the next segment is resolved within it.
///
/// **An expression is evaluated against its directory MINUS the `.caos-expr`
/// itself** (`strip_caos_expr`) — the directive is not part of the input it
/// describes.
///
/// Memoized through the host at both granularities ([`MemoKind`]): here for a
/// repeat of the WHOLE question, and in `eval_node` for each transform along
/// the way, which is where two different paths under one root share their work.
pub fn eval_path(
    host: &dyn EvalHost,
    start_tree: &str,
    path: &str,
) -> Result<(String, String), String> {
    let key = format!("{start_tree}\0{path}");
    if let Some(hit) = host.memo_get(MemoKind::Path, &key) {
        return Ok(hit);
    }
    let result = eval_path_uncached(host, start_tree, path)?;
    host.memo_put(MemoKind::Path, &key, &result);
    Ok(result)
}

/// [`eval_path`]'s body — the actual walk, run once per distinct question.
fn eval_path_uncached(
    host: &dyn EvalHost,
    start_tree: &str,
    path: &str,
) -> Result<(String, String), String> {
    let comps: Vec<&str> = path
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    let mut node_kind = String::from("tree");
    let mut node_oid = start_tree.to_string();
    let mut i = 0usize;
    loop {
        // A gitlink stays a commit value unless the path enters its tree.
        if node_kind == "commit" && i < comps.len() {
            node_oid = commit_tree(host, &node_oid)?;
            node_kind = "tree".into();
        }
        // A `.caos-expr` at the root of this tree node transforms the node — from
        // the node's contents WITHOUT the directive (see `strip_caos_expr`).
        if node_kind == "tree" {
            if let Some(value) = eval_node(host, &node_oid)? {
                let marked = host.evaluated(&node_oid, value)?;
                (node_kind, node_oid) = marked;
            }
        }
        if i == comps.len() {
            break;
        }
        if node_kind != "tree" {
            return Err(format!(
                "eval-path: cannot descend into {:?}: the prefix evaluated to a {node_kind}",
                comps[i]
            ));
        }
        let entries = host
            .fetch_tree_entries(&node_oid)?
            .ok_or_else(|| format!("{node_oid} is not a tree while resolving {path}"))?;
        let Some(entry) = entries
            .iter()
            .find(|entry| entry_name(entry) == comps[i].as_bytes())
        else {
            let directories: Vec<_> = entries
                .iter()
                .filter(|entry| entry.mode.is_tree())
                .take(50)
                .map(|entry| String::from_utf8_lossy(entry_name(entry)))
                .collect();
            let parent = if i == 0 {
                ".".into()
            } else {
                comps[..i].join("/")
            };
            return Err(format!(
                "eval-path: no such path: {path:?}. Directories in {parent}: {}. {:?} not found in {node_oid}",
                directories.join(" "), comps[i]
            ));
        };
        let (mode, oid) = (entry.mode, entry.oid);
        node_kind = kind_of_mode(mode).to_string();
        node_oid = oid.to_string();
        i += 1;
    }
    Ok((node_kind, node_oid))
}

/// What the tree `tree` evaluates to: the value of the `.caos-expr` at its root,
/// or `None` when it carries none (a tree without a directive is its own value).
///
/// **This is the memo that pays**, and the granularity is the reason — see
/// [`MemoKind::Node`] for the measurement. Keyed on the tree alone because a
/// transform is a function of its input and nothing else: a `.caos-expr` reaches
/// only what its own tree holds, by construction.
///
/// The lookup of the directive is deliberately OUTSIDE the memo: it is one
/// cheap tree read, and doing it first means a tree with no `.caos-expr` — the
/// common case, every ordinary directory the walk descends — never touches the
/// map at all.
fn eval_node(host: &dyn EvalHost, tree: &str) -> Result<Option<(String, String)>, String> {
    let Some((mode, expr)) = lookup_in_tree(host, tree, ".caos-expr")? else {
        return Ok(None);
    };
    if mode.is_tree() {
        return Ok(None);
    }
    if let Some(hit) = host.memo_get(MemoKind::Node, tree) {
        return Ok(Some(hit));
    }
    let input = strip_caos_expr(host, tree)?;
    let result = eval_expr(host, &input, &expr.to_string())?;
    host.memo_put(MemoKind::Node, tree, &result);
    Ok(Some(result))
}

/// `tree` without its own `.caos-expr` entry — the input an expression is
/// evaluated against.
///
/// **A `.caos-expr` computes a replacement for its directory from the
/// directory's contents excluding the directive itself.** That is the
/// definition, not an optimization, and three things fall out of it:
///
/// - **A self-reference is inert.** `--in:@=.` resolves to the stripped tree,
///   which carries no `.caos-expr`, so evaluating it is the identity. Without
///   this, evaluating a `:@=` target re-runs the very expression doing the
///   evaluating — unbounded recursion, at every nesting level.
/// - **Worker-vs-data becomes a real signal.** A `:@=` target *with* a
///   `.caos-expr` is an expression; one *without* evaluates to itself.
/// - **The directive stops keying its own input.** Editing a comment in
///   `std/bash/.caos-expr` no longer re-keys the flake build it describes.
///
/// A tree with no `.caos-expr` is returned unchanged, so this costs nothing on
/// the common path.
fn strip_caos_expr(host: &dyn EvalHost, tree: &str) -> Result<String, String> {
    let entries = host
        .fetch_tree_entries(tree)?
        .ok_or_else(|| format!("eval-path: {tree} is not a tree"))?;
    let kept: Vec<Entry> = entries
        .into_iter()
        .filter(|e| entry_name(e) != b".caos-expr")
        .collect();
    Ok(host.post_tree(kept)?.to_string())
}

/// Evaluate one `.caos-expr` blob against `input_tree` (the subtree the file
/// sits at the root of, minus the file — see [`strip_caos_expr`]), returning
/// the value's `(kind, oid)`.
fn eval_expr(
    host: &dyn EvalHost,
    input_tree: &str,
    expr_oid: &str,
) -> Result<(String, String), String> {
    let (kind, content) = host.get_object(expr_oid)?;
    if kind != "blob" {
        return Err(format!(".caos-expr {expr_oid} is a {kind}, not a blob"));
    }
    let text =
        String::from_utf8(content).map_err(|e| format!(".caos-expr {expr_oid} not UTF-8: {e}"))?;

    let mut env: HashMap<String, (String, String)> = HashMap::new();
    // `$CAOS_EXPR` — THIS `.caos-expr`'s own blob, pre-bound so it reads like any
    // other variable. It exists because [`strip_caos_expr`] removes the
    // directive from the tree the expression is evaluated against, so an
    // expression cannot reach its own text by path: `--in:@=.` is deliberately
    // inert. A worker that must VERIFY the expression that launched it — the
    // consumer-input expander checking that its locators agree with
    // `flake.lock` (design/flake-inputs.md) — therefore has no other way to see
    // it.
    //
    // Hermetic, unlike passing `:@@=path:.caos-expr`: this blob comes from the
    // tree being evaluated, so it is still the right file under
    // `eval-path --tree=<oid>` and when a THIRD repo pins this one by locator,
    // where a host path would read whatever the working directory happened to
    // hold.
    //
    // The cost is opt-in and worth stating: an expression that passes `$CAOS_EXPR`
    // puts its own bytes in the arg tree, so editing a COMMENT in it re-keys
    // that run — exactly what stripping otherwise buys. That is correct for a
    // caller whose worker inspects the text: then the text is an input.
    env.insert(
        EXPR_VAR.to_string(),
        ("blob".to_string(), expr_oid.to_string()),
    );
    let mut value: Option<(String, String)> = None;
    let lines: Vec<&str> = text.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let raw = lines[i];
        i += 1;
        let line = raw.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // A DIRECTIVE IS ONE LINE. There are no backslash continuations here,
        // and saying so is worth a branch because the failure otherwise names
        // the wrong thing entirely: the `\` survives as a token, reaches the
        // argument parser, and comes back as
        // `argument must look like --name=value, got: \` -- which reads as a
        // malformed argument on a line whose arguments are all well formed, and
        // sends the reader hunting through the part of the line that is right.
        //
        // Cost of not saying it, measured: a client repo whose root expression
        // was written across four lines (copied from a doc that wraps it for
        // the page) failed every resolution of its mounted `caos-std/`, which
        // surfaced as a cloud session that recorded the prompt and then never
        // took a turn -- the `UserPromptSubmit` hook cannot form a request
        // without resolving the step, so it retried and gave up in silence.
        if line.ends_with('\\') {
            return Err(format!(
                "eval-path: .caos-expr line {} ends in a backslash, and a directive is \
                 ONE LINE -- there are no continuations. Join it onto a single line: {line:?}",
                i
            ));
        }
        if value.is_some() {
            return Err("eval-path: .caos-expr has content after its final expression".to_string());
        }
        if let Some((name, term)) = parse_heredoc(line) {
            // A here-string binds a BLOB-valued variable: the lines up to a line
            // equal to TERM are its content (that terminator line excluded),
            // ending in a trailing newline — byte-identical to a `:@=` file of
            // the same text. Its bytes never ride the command tokenizer (only
            // the `$NAME` that references it does), so it may hold the spaces and
            // newlines a `--k=value` literal cannot.
            reserved_check(name)?;
            let mut body: Vec<&str> = Vec::new();
            let mut closed = false;
            while i < lines.len() {
                let bl = lines[i];
                i += 1;
                if bl.trim() == term {
                    closed = true;
                    break;
                }
                body.push(bl);
            }
            if !closed {
                return Err(format!(
                    "eval-path: here-string ${name} is not closed by a {term:?} line"
                ));
            }
            let content = if body.is_empty() {
                String::new()
            } else {
                format!("{}\n", body.join("\n"))
            };
            let oid = host.post_object("blob", content.as_bytes())?;
            env.insert(name.to_string(), ("blob".to_string(), oid.to_string()));
        } else if let Some((name, cmd)) = parse_assignment(line) {
            reserved_check(name)?;
            let v = eval_command(host, input_tree, cmd, &env)?;
            env.insert(name.to_string(), v);
        } else {
            value = Some(eval_value(host, input_tree, line, &env)?);
        }
    }
    value.ok_or_else(|| "eval-path: .caos-expr has no final expression".to_string())
}

/// `$CAOS_EXPR` is reserved, like `base` and `unbind` on the verbs: a binding
/// that shadowed it would silently change what a verifier sees.
fn reserved_check(name: &str) -> Result<(), String> {
    if name == EXPR_VAR {
        return Err(format!(
            "eval-path: ${EXPR_VAR} is reserved (this .caos-expr's own blob) \
             and cannot be assigned"
        ));
    }
    Ok(())
}

/// A variable name is `[A-Z][A-Z0-9_]*` — uppercase so it never blurs with the
/// lowercase verbs (`run`, `curry`) or a here-string terminator.
fn valid_var_name(name: &str) -> bool {
    matches!(name.chars().next(), Some(c) if c.is_ascii_uppercase())
        && name
            .chars()
            .all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
}

/// An assignment line `NAME=<run|curry …>` → `(NAME, "<run|curry …>")`; any
/// other line (a bare command or `$NAME`) → `None`.
fn parse_assignment(line: &str) -> Option<(&str, &str)> {
    let eq = line.find('=')?;
    let (name, rest) = (&line[..eq], &line[eq + 1..]);
    if !valid_var_name(name) {
        return None;
    }
    match rest.split_whitespace().next() {
        Some("run") | Some("curry") | Some("graft") | Some("mount") => Some((name, rest)),
        _ => None,
    }
}

/// A here-string opener `NAME=<<TERM` → `(NAME, TERM)`; any other line → `None`.
/// Binds a BLOB, not an object.
fn parse_heredoc(line: &str) -> Option<(&str, &str)> {
    let eq = line.find('=')?;
    let (name, rest) = (&line[..eq], &line[eq + 1..]);
    if !valid_var_name(name) {
        return None;
    }
    let term = rest.strip_prefix("<<")?;
    (!term.is_empty() && !term.chars().any(char::is_whitespace)).then_some((name, term))
}

/// Evaluate the file's value line: a `run`/`curry` command, or a bare `$NAME`
/// that names a previously bound variable.
fn eval_value(
    host: &dyn EvalHost,
    input_tree: &str,
    line: &str,
    env: &HashMap<String, (String, String)>,
) -> Result<(String, String), String> {
    if let Some(var) = line.strip_prefix('$') {
        if var.is_empty() || var.split_whitespace().count() != 1 {
            return Err(format!("eval-path: malformed variable reference {line:?}"));
        }
        return lookup_var(host, env, var);
    }
    eval_command(host, input_tree, line, env)
}

/// The object a `$VAR` or `$VAR/<path>` reference names (`reference` is what
/// follows the `$`).
///
/// `$VAR/<path>` is the object at `<path>` inside `$VAR`'s result, reached by
/// [`eval_path`] — so it descends THROUGH EVALUATION, exactly as a `:@@=`
/// locator's `dir=` does: a `.caos-expr` met on the way is applied. This is what
/// lets a line name something inside what an earlier line produced, without
/// repeating how that was reached: a consumer that mounted caos names
/// `$T/caos-core/deep-deps` instead of writing its pin a third time
/// (design/nix-bootstrap.md).
fn lookup_var(
    host: &dyn EvalHost,
    env: &HashMap<String, (String, String)>,
    reference: &str,
) -> Result<(String, String), String> {
    let (var, path) = match reference.split_once('/') {
        Some((var, path)) => (var, Some(path)),
        None => (reference, None),
    };
    let (kind, oid) = env
        .get(var)
        .ok_or_else(|| format!("eval-path: undefined variable ${var}"))?;
    let Some(path) = path else {
        return Ok((kind.clone(), oid.clone()));
    };
    if path.split('/').any(|c| c == "..") {
        return Err(format!(
            "eval-path: ${reference} climbs out of ${var} with `..`; a path inside a \
             variable names only what is in it"
        ));
    }
    let tree = match kind.as_str() {
        "tree" => oid.clone(),
        "commit" => commit_tree(host, oid)?,
        other => {
            return Err(format!(
                "eval-path: ${reference} looks inside ${var}, which is a {other}, not a tree"
            ))
        }
    };
    eval_path(host, &tree, path).map_err(|e| format!("eval-path: ${reference}: {e}"))
}

/// Evaluate a single `run --base:<t>=<image> …` or `curry --base:<t>=<image> …`
/// command against `input_tree`, returning the result's `(kind, oid)`. A `curry`
/// yields the curried ArgTree (a tree); a `run` triggers compute and yields its
/// result.
fn eval_command(
    host: &dyn EvalHost,
    input_tree: &str,
    cmd: &str,
    env: &HashMap<String, (String, String)>,
) -> Result<(String, String), String> {
    let tokens: Vec<&str> = cmd.split_whitespace().collect();
    let verb = tokens.first().copied().unwrap_or("");
    eval_command_args(
        host,
        input_tree,
        verb,
        tokens.get(1..).unwrap_or(&[]),
        env,
        true,
    )
}

/// Evaluate ONE expression line — `verb` is `run` or `curry`, `args` its
/// `--name[:type]=value` tokens, already split — with no local tree and no
/// variables. This is the surface an HTTP caller has: nothing to name with
/// `:@=`, no earlier line to bind a `$VAR`, and a value free to contain
/// whitespace or to start with `$`.
pub fn eval_line(
    host: &dyn EvalHost,
    verb: &str,
    args: &[&str],
) -> Result<(String, String), String> {
    for &arg in args {
        if let (name, ArgType::Path, _) = parse_arg(arg)? {
            return Err(format!(
                "--{name}:@= names a path in a local tree, and there is none here; \
                 use :@@= (a pinned git ref) or :hash= (an object the server holds)"
            ));
        }
    }
    eval_command_args(host, "", verb, args, &HashMap::new(), false)
}

/// [`eval_command`]'s body over split tokens. `vars` says whether a value
/// starting with `$` names a variable: true inside a `.caos-expr`, false for
/// [`eval_line`], where nothing could have bound one and `$5` is a literal.
fn eval_command_args(
    host: &dyn EvalHost,
    input_tree: &str,
    verb: &str,
    tokens: &[&str],
    env: &HashMap<String, (String, String)>,
    vars: bool,
) -> Result<(String, String), String> {
    if verb == "graft" || verb == "mount" {
        return eval_graft(host, input_tree, verb, tokens, env, vars);
    }
    if verb != "run" && verb != "curry" {
        return Err(format!(
            "eval-path: expected `run`, `curry`, `graft` or `mount`, got {verb:?}"
        ));
    }
    // No positional image and no `--`: every token after the verb is a
    // `--name[:type]=value` arg. Exactly one names the reserved `base` — the
    // worker to run (or curry onto); the rest are its args.
    let mut base: Option<(ArgType, &str)> = None;
    let mut arg_toks: Vec<&str> = Vec::new();
    for &tok in tokens {
        let (name, ty, value) = parse_arg(tok)?;
        if name == BASE_ARG {
            if base.replace((ty, value)).is_some() {
                return Err(format!("eval-path: `{verb}` given --base twice"));
            }
        } else {
            arg_toks.push(tok);
        }
    }
    let (bty, bval) =
        base.ok_or_else(|| format!("eval-path: `{verb}` needs a --base:<type>=<image> arg"))?;
    let image_ref = eval_expr_base(host, input_tree, bty, bval, env, vars)?;
    let entries = eval_expr_args(host, input_tree, &arg_toks, env, vars)?;

    if verb == "curry" {
        let oid = build_curry(host, &image_ref, entries)?;
        return Ok(("tree".to_string(), oid.to_string()));
    }
    host.dispatch(&format!("{verb} {}", tokens.join(" ")), &image_ref, entries)
}

/// `graft|mount [--in:<t>=<tree>] --<name>[:<t>]=<value> …` — the tree `--in`
/// (the empty tree when absent) with each `<name>` entry set to `<value>`,
/// replacing an entry of that name. PURE TREE ASSEMBLY, like `curry`: it dispatches
/// nothing of its own, so it is available before any worker exists. That is
/// what the repo root needs to put a freshly built core into its own tree before
/// anything can be built WITH that core (design/nix-bootstrap.md); a worker such
/// as `std/flake-input-loader` cannot do it there, because it is built by the core.
///
/// Values resolve exactly like a command's args (`$VAR`, `:@=` — evaluated if
/// it is an expression —, `:@@=`, `:hash=`, a literal blob), and `--in` like
/// one too, so `--in:@=.` is the expression's own tree.
///
/// `mount` is `graft` that also RECORDS what it set: each name is added to
/// [`MOUNTS_FILE`] at the result's root, saying the entry is a FINISHED value,
/// already evaluated where it came from, so a later tree transform (deep-deps)
/// must not descend into it. The two are separate verbs because assembling a
/// tree (an image layer, the core itself) must not leave a `.caos-mounts` file
/// in what it assembles.
fn eval_graft(
    host: &dyn EvalHost,
    input_tree: &str,
    verb: &str,
    tokens: &[&str],
    env: &HashMap<String, (String, String)>,
    vars: bool,
) -> Result<(String, String), String> {
    let mut base: Option<&str> = None;
    let mut toks: Vec<&str> = Vec::new();
    for &tok in tokens {
        let (name, _, _) = parse_arg(tok)?;
        if name == GRAFT_IN_ARG {
            if base.replace(tok).is_some() {
                return Err(format!("eval-path: `{verb}` given --in twice"));
            }
            continue;
        }
        if name == "." || name == ".." || name == MOUNTS_FILE || name == ".caos-expr" {
            return Err(format!("eval-path: `{verb}` cannot set the entry {name:?}"));
        }
        if toks
            .iter()
            .any(|t| parse_arg(t).map(|(n, _, _)| n == name).unwrap_or(false))
        {
            return Err(format!("eval-path: `{verb}` given --{name} twice"));
        }
        toks.push(tok);
    }
    if toks.is_empty() {
        return Err(format!(
            "eval-path: `{verb}` needs at least one --<name>=<value> entry"
        ));
    }
    let mut entries = match base {
        None => Vec::new(),
        Some(tok) => {
            let input = eval_expr_args(host, input_tree, &[tok], env, vars)?
                .pop()
                .ok_or("eval-path: --in resolved to nothing")?;
            if !input.mode.is_tree() {
                return Err(format!("eval-path: `{verb}` --in must name a tree"));
            }
            host.fetch_tree_entries(&input.oid.to_string())?
                .ok_or("eval-path: --in is not a tree")?
        }
    };
    let grafted = eval_expr_args(host, input_tree, &toks, env, vars)?;
    entries.retain(|e| !grafted.iter().any(|g| g.filename == e.filename));
    if verb == "mount" {
        let mut mounts = std::collections::BTreeSet::new();
        if let Some(existing) = entries
            .iter()
            .find(|e| entry_name(e) == MOUNTS_FILE.as_bytes())
        {
            for line in fetch_blob_string(host, &existing.oid.to_string())?.lines() {
                let line = line.trim();
                if !line.is_empty() {
                    mounts.insert(line.to_string());
                }
            }
        }
        for g in &grafted {
            mounts.insert(String::from_utf8_lossy(entry_name(g)).into_owned());
        }
        let list: String = mounts.iter().map(|m| format!("{m}\n")).collect();
        entries.retain(|e| entry_name(e) != MOUNTS_FILE.as_bytes());
        entries.push(Entry {
            mode: EntryKind::Blob.into(),
            filename: MOUNTS_FILE.as_bytes().to_vec().into(),
            oid: host.post_object("blob", list.as_bytes())?,
        });
    }
    entries.extend(grafted);
    Ok(("tree".to_string(), host.post_tree(entries)?.to_string()))
}

/// Resolve a command's `--base` arg to an image ref string, dispatched on its
/// explicit type (never sniffed from the value's shape): `$VAR` (an object a
/// prior line produced), `:@=<path>` (a path naming an image tree in
/// `input_tree` — a flake dir, a git-docker image, or an evaluable dir, resolved
/// through its own `.caos-expr`), `:@@=<ref>` (a tree in another repo),
/// `:docker=<ref>` (a registry image), or `:hash=<oid>` (an object already in
/// the store). A path is the only way to name another tree in THIS repo — there
/// is no by-name lookup, so an expression reaches only what its own tree holds.
fn eval_expr_base(
    host: &dyn EvalHost,
    input_tree: &str,
    ty: ArgType,
    value: &str,
    env: &HashMap<String, (String, String)>,
    vars: bool,
) -> Result<String, String> {
    // A `$VAR` base names an object a prior assignment produced, whatever its
    // declared type — matched first, exactly as `eval_expr_args` does.
    if let Some(var) = value.strip_prefix('$').filter(|_| vars) {
        let (kind, oid) = lookup_var(host, env, var)?;
        // A here-string is bytes, not a worker: naming one as the base would
        // form an ArgTree whose image is a text blob.
        if kind == "blob" {
            return Err(format!(
                "eval-path: ${var} is a blob (a here-string or a file), not an image"
            ));
        }
        return Ok(oid);
    }
    match ty {
        // `:docker=<ref>` — a registry image, carried as the blob
        // `docker://<ref>`. The formed arg-tree carries the ref as a blob.
        ArgType::Docker => Ok(format!("{DOCKER_SCHEME}{value}")),
        // `:nix=v1` — the nix primitive: nothing to resolve here, the server
        // runs it.
        ArgType::Nix => nix_base(value),
        // `:hash=<oid>` — an object already in the store (a git image or a curry
        // node), referenced as-is. Location-independent.
        ArgType::Hash => {
            if !is_hex_hash(value) {
                return Err(format!(
                    "eval-path: --base:hash= wants an object hash, got {value:?}"
                ));
            }
            Ok(value.to_string())
        }
        // `:@=<path>` — a path naming an image tree within `input_tree`.
        ArgType::Path => {
            let (mode, oid) = lookup_in_tree(host, input_tree, value)?
                .ok_or_else(|| format!("eval-path: base path {value:?} not found in tree"))?;
            if !mode.is_tree() {
                return Err(format!("eval-path: base path {value:?} is not a directory"));
            }
            // Evaluate the subtree's own `.caos-expr` (if any) to the image it
            // builds — so a path to an EVALUABLE dependency (a `DEEP-DEPS/<name>`
            // mount) resolves to its image, not its raw source; a subtree with no
            // `.caos-expr` evaluates to itself. For a worker built here this
            // dispatches its build, so forming a `run` expr's key needs that
            // worker built first (design/caos-expr.md).
            let (_kind, hash) = eval_path(host, &oid.to_string(), "")?;
            Ok(hash)
        }
        // `:@@=<ref>` — the base lives in ANOTHER repo. Fetched by the CLIENT
        // (never a worker, and not the server) and resolved by DESCENT THROUGH
        // EVALUATION, so a pinned consumer reaches `dir=std/<x>` exactly as caos
        // reaches its own entries (design/flake-inputs.md).
        ArgType::Remote => {
            let (mode, oid) = host.eval_remote(value)?;
            if !mode.is_tree() {
                return Err(format!(
                    "eval-path: git ref {value:?} names a file, not an image tree"
                ));
            }
            Ok(oid.to_string())
        }
        ArgType::Literal => Err(
            "eval-path: --base needs a type: use :@= (path), :@@= (a git ref), :docker=, \
             :hash=, or =$VAR"
                .to_string(),
        ),
        ArgType::Commit => Err("eval-path: a commit is not an image base".to_string()),
    }
}

/// Resolve a command's `--name:type=value` args to tree entries, against
/// `input_tree`. Shares the [`parse_arg`] vocabulary: `$VAR`, a literal blob
/// (`=`), a `:@=` path (within the tree, relative to the `.caos-expr`'s
/// directory), a `:@@=` locator, a `:docker=` ref, or a `:hash=` object already
/// in the store. (The reserved `base` arg is pulled out by [`eval_command`]
/// before this.)
fn eval_expr_args(
    host: &dyn EvalHost,
    input_tree: &str,
    toks: &[&str],
    env: &HashMap<String, (String, String)>,
    vars: bool,
) -> Result<Vec<Entry>, String> {
    // THE `:@=` ARGS AT ONCE, when the host allows it. Each names a tree that
    // may be an expression, and evaluating one can mean building a tool: a test
    // naming llm-step, a stub and a test tool waited for three ~20s builds one
    // after another. They are independent, so on a concurrent host they are
    // evaluated together first, and the loop below takes their answers in order.
    let mut paths: HashMap<usize, Result<(EntryMode, gix::ObjectId), String>> = HashMap::new();
    if let Some(shared) = host.concurrent() {
        let pending: Vec<(usize, &str)> = toks
            .iter()
            .enumerate()
            .filter_map(|(i, tok)| match parse_arg(tok) {
                Ok((_, ArgType::Path, value)) if !(vars && value.starts_with('$')) => {
                    Some((i, value))
                }
                _ => None,
            })
            .collect();
        if pending.len() > 1 {
            std::thread::scope(|scope| {
                let handles: Vec<_> = pending
                    .iter()
                    .map(|&(i, value)| {
                        let handle = std::thread::Builder::new()
                            .stack_size(ARG_EVAL_STACK_BYTES)
                            .spawn_scoped(scope, move || eval_expr_path(shared, input_tree, value))
                            .map_err(|e| format!("eval-path: spawning an arg's evaluation: {e}"));
                        (i, handle)
                    })
                    .collect();
                for (i, handle) in handles {
                    let outcome = handle.and_then(|h| {
                        h.join().unwrap_or_else(|_| {
                            Err("eval-path: an arg's evaluation panicked".to_string())
                        })
                    });
                    paths.insert(i, outcome);
                }
            });
        }
    }
    let mut entries = Vec::new();
    for (i, &tok) in toks.iter().enumerate() {
        let (name, ty, value) = parse_arg(tok)?;
        let (mode, oid) = if let Some(var) = value.strip_prefix('$').filter(|_| vars) {
            // `$VAR` names an object a prior assignment produced (or a
            // here-string's blob), whatever the declared type — matched first.
            // `$VAR/<path>` names one inside it.
            let (kind, oid) = lookup_var(host, env, var)?;
            (mode_of_kind(&kind), parse_oid(&oid)?)
        } else {
            match ty {
                ArgType::Literal => (
                    EntryKind::Blob.into(),
                    host.post_object("blob", value.as_bytes())?,
                ),
                ArgType::Path => match paths.remove(&i) {
                    Some(evaluated) => evaluated?,
                    None => eval_expr_path(host, input_tree, value)?,
                },
                // `:@@=<ref>` — a tree from ANOTHER repo. The client's resolver
                // descends `dir=` through evaluation, so this is already the
                // same rule `:@=` applies (an expression is evaluated, data is
                // referenced raw) — just to a tree that arrived from elsewhere.
                ArgType::Remote => host.eval_remote(value)?,
                // `:docker=<ref>` — the blob `docker://<ref>`.
                ArgType::Docker => (
                    EntryKind::Blob.into(),
                    host.post_object("blob", format!("{DOCKER_SCHEME}{value}").as_bytes())?,
                ),
                // `:hash=<oid>` — an object already in the store, by oid (tree
                // or blob).
                ArgType::Hash => {
                    let (kind, _) = host.get_object(value)?;
                    (mode_of_kind(&kind), parse_oid(value)?)
                }
                ArgType::Commit => {
                    return Err(format!(
                        "eval-path: :commit= is not supported in .caos-expr yet: {tok:?}"
                    ))
                }
                ArgType::Nix => {
                    return Err(format!(
                        "eval-path: :nix= names the nix primitive and is only a --base: {tok:?}"
                    ))
                }
            }
        };
        entries.push(Entry {
            mode,
            filename: name.as_bytes().to_vec().into(),
            oid,
        });
    }
    Ok(entries)
}

/// Resolve a `:@=` path value: a path within `input_tree`, relative to the
/// `.caos-expr`'s directory. Paths only — a `:@=` value cannot name anything
/// outside the tree being evaluated.
///
/// **A target carrying a `.caos-expr` is an EXPRESSION and is evaluated; one
/// without is DATA and is referenced raw.** The two cases are told apart
/// structurally, not guessed, because [`strip_caos_expr`] has already removed
/// the directive from `input_tree` — so a self-reference like `--in:@=.` lands
/// on a tree with no `.caos-expr` and evaluates to itself. Nothing recurses.
///
/// Evaluating is what closes caller-propagation (design/secrets.md): an
/// embedded worker is no longer referenced raw, so the embedder binds whatever
/// eval produced — a `curry` result already marked, or a `run` result computed
/// under a marked arg tree. Marking *here* would be wrong: an expression may be
/// `run`-valued, and folding a `secret-hash` entry into a *data* tree would
/// corrupt it.
fn eval_expr_path(
    host: &dyn EvalHost,
    input_tree: &str,
    value: &str,
) -> Result<(EntryMode, gix::ObjectId), String> {
    let (mode, oid) = lookup_in_tree(host, input_tree, value)?
        .ok_or_else(|| format!("eval-path: path {value:?} not found in tree"))?;
    eval_if_evaluable(host, mode, oid)
}

/// The worker-vs-data rule, applied to an object an arg resolved to: a TREE
/// carrying a `.caos-expr` is an expression and is evaluated; anything else — a
/// blob, or a tree without one — is data and is referenced raw.
///
/// Shared by `:@=` (`eval_expr_path`) and the client's `:@@=` resolver, so
/// where the tree CAME FROM makes no difference to what naming it means.
pub fn eval_if_evaluable(
    host: &dyn EvalHost,
    mode: EntryMode,
    oid: gix::ObjectId,
) -> Result<(EntryMode, gix::ObjectId), String> {
    if !mode.is_tree() {
        return Ok((mode, oid));
    }
    let tree = oid.to_string();
    match lookup_in_tree(host, &tree, ".caos-expr")? {
        Some((m, _)) if !m.is_tree() => {
            let (kind, hash) = eval_path(host, &tree, "")?;
            Ok((mode_of_kind(&kind), parse_oid(&hash)?))
        }
        _ => Ok((mode, oid)),
    }
}

/// Look up `rel` (a `/`-separated path) within the tree `tree_oid`, returning
/// the entry's `(mode, oid)` — `None` if any component is missing or a non-final
/// component isn't a directory. An empty `rel` (or `.`) is the tree itself.
pub fn lookup_in_tree(
    host: &dyn EvalHost,
    tree_oid: &str,
    rel: &str,
) -> Result<Option<(EntryMode, gix::ObjectId)>, String> {
    let comps: Vec<&str> = rel
        .split('/')
        .filter(|s| !s.is_empty() && *s != ".")
        .collect();
    if comps.is_empty() {
        return Ok(Some((EntryKind::Tree.into(), parse_oid(tree_oid)?)));
    }
    let mut current = tree_oid.to_string();
    for (idx, comp) in comps.iter().enumerate() {
        let entries = host
            .fetch_tree_entries(&current)?
            .ok_or_else(|| format!("{current} is not a tree while resolving {rel}"))?;
        let Some(e) = entries
            .into_iter()
            .find(|e| entry_name(e) == comp.as_bytes())
        else {
            return Ok(None);
        };
        if idx == comps.len() - 1 {
            return Ok(Some((e.mode, e.oid)));
        }
        current = match e.mode.kind() {
            EntryKind::Tree => e.oid.to_string(),
            EntryKind::Commit => commit_tree(host, &e.oid.to_string())?,
            _ => return Ok(None),
        };
    }
    unreachable!("loop returns on the last component")
}

/// Peel a typed commit entry; blob contents never imply traversal.
fn commit_tree(host: &dyn EvalHost, oid: &str) -> Result<String, String> {
    let (kind, bytes) = host.get_object(oid)?;
    if kind != "commit" {
        return Err(format!("expected commit {oid}, got {kind}"));
    }
    let commit = gix::objs::CommitRef::from_bytes(&bytes, gix::hash::Kind::Sha1)
        .map_err(|e| format!("invalid commit {oid}: {e}"))?;
    Ok(commit.tree().to_string())
}

// ---- Curry assembly (byte-identical to crates/caos's `curry_from_entries`) ---

/// Build a curry ArgTree `{base, args, .caos-curry}` from a resolved `image_ref`
/// and `entries`, peeling any curry/args layers off `image_ref` first so a
/// `curry --base=$VAR …` over a prior curry flattens into one layer. This mirrors
/// the client's `curry_from_entries` (unbind-free) exactly, so an expression
/// curries to the same object whichever host walks it.
/// Bind `new` onto `image_ref`, exactly as a `curry` expression does.
pub fn curry(
    host: &dyn EvalHost,
    image_ref: &str,
    new: Vec<Entry>,
) -> Result<gix::ObjectId, String> {
    build_curry(host, image_ref, new)
}

fn build_curry(
    host: &dyn EvalHost,
    image_ref: &str,
    new: Vec<Entry>,
) -> Result<gix::ObjectId, String> {
    let (base, bound) = unwrap_curry(host, image_ref)?;
    for e in &new {
        if bound.iter().any(|b| b.filename == e.filename) {
            return Err(format!(
                "curry: arg {:?} is already bound in {image_ref}; rename one of them",
                String::from_utf8_lossy(&e.filename)
            ));
        }
    }
    let args = merge_entries(bound, new);
    let args_tree = host.post_tree(args)?;
    let entries = vec![
        Entry {
            mode: EntryKind::Blob.into(),
            filename: BASE_ARG.as_bytes().to_vec().into(),
            oid: host.post_object("blob", base.as_bytes())?,
        },
        Entry {
            mode: EntryKind::Tree.into(),
            filename: b"args".to_vec().into(),
            oid: args_tree,
        },
        Entry {
            mode: EntryKind::Blob.into(),
            filename: CURRY_MARKER.as_bytes().to_vec().into(),
            oid: host.post_object("blob", b"1")?,
        },
    ];
    host.post_tree(entries)
}

// ---- Unwrapping: the ONE implementation ------------------------------------
//
// The client (`caos`), the server and this evaluator all decompose an image ref
// into `(base image, bound args)` before forming an ArgTree or a curry node, and
// the ArgTree's hash is the cache key — so they must agree bit for bit. They
// used to carry three copies that had drifted apart (the server's did not peel
// a flat args tree at all, and swallowed a missing object as "a plain image").
// Every host now calls [`unwrap_curry`] here, through the narrow
// [`ObjectReader`] each of them can provide.

/// Read-only access to the object store: all that unwrapping needs. Any
/// [`EvalHost`] is one; the client and the server wrap their own stores.
///
/// The method names differ from [`EvalHost`]'s on purpose — a blanket impl with
/// the same names would make every `host.get_object(…)` call ambiguous.
pub trait ObjectReader {
    /// `(kind, bytes)` of a stored object. An absent object is an ERROR, not a
    /// `None`: a hash that names nothing is broken input, and treating it as a
    /// plain image only moves the failure to a runner that cannot fetch it.
    fn read_object(&self, oid: &str) -> Result<(String, Vec<u8>), String>;

    /// The entries of `oid` if it is a tree, `None` if it is some other kind.
    fn read_tree(&self, oid: &str) -> Result<Option<Vec<Entry>>, String> {
        let (kind, bytes) = self.read_object(oid)?;
        if kind != "tree" {
            return Ok(None);
        }
        let tree = gix::objs::TreeRef::from_bytes(&bytes, gix::hash::Kind::Sha1)
            .map_err(|e| format!("malformed tree {oid}: {e}"))?;
        Ok(Some(tree.entries.iter().map(|e| (*e).into()).collect()))
    }
}

impl<T: EvalHost + ?Sized> ObjectReader for T {
    fn read_object(&self, oid: &str) -> Result<(String, Vec<u8>), String> {
        self.get_object(oid)
    }
    fn read_tree(&self, oid: &str) -> Result<Option<Vec<Entry>>, String> {
        self.fetch_tree_entries(oid)
    }
}

/// Peel every curry / args-tree layer off `image` (a resolved ref: `docker://…`
/// or a git object id), returning the underlying plain image and the args
/// bound into it. An outer layer's binding wins over an inner one's for the
/// same name; a caller merges the result *under* its own call args.
///
/// Two layer shapes are recognized, in any nesting (a layered
/// `curry_client_object` node can sit over a flat args tree and vice versa):
/// - a **curry node** `{base, args/…, .caos-curry}` ([`CURRY_MARKER`]);
/// - a **flat args tree** `{base, …args}` — a formed ArgTree, what the server
///   materializes at `/cas/args` — so a whole request can be carried forward
///   and re-bound, not just a bare image.
///
/// Anything else — a `docker://` ref, a git-docker or flake image tree, a
/// blob, a commit — is the plain image and ends the walk. Only a 40-hex id
/// (the SHA-1 store's object ids) is looked up; any other string is a ref.
pub fn unwrap_curry<R: ObjectReader + ?Sized>(
    store: &R,
    image: &str,
) -> Result<(String, Vec<Entry>), String> {
    let mut image = image.to_string();
    let mut bound: Vec<Entry> = Vec::new();
    while is_object_id(&image) {
        let Some((inner_image, inner_args)) = peel_layer(store, &image)? else {
            break;
        };
        // `bound` holds outer layers, which win over this deeper one.
        bound = merge_entries(inner_args, bound);
        image = inner_image;
    }
    Ok((image, bound))
}

/// One layer of [`unwrap_curry`]: `Some((inner ref, its bound args))` if
/// `hash` is a curry node or a flat args tree, `None` if it is a plain image.
fn peel_layer<R: ObjectReader + ?Sized>(
    store: &R,
    hash: &str,
) -> Result<Option<(String, Vec<Entry>)>, String> {
    let Some(entries) = store.read_tree(hash)? else {
        return Ok(None); // a blob or commit: not a layer
    };
    let find = |name: &[u8]| entries.iter().find(|e| entry_name(e) == name);
    if find(CURRY_MARKER.as_bytes()).is_some() {
        // A curry node: `base` is a blob naming the inner ref, `args` a tree.
        let oid_of = |name: &str| {
            find(name.as_bytes())
                .map(|e| e.oid)
                .ok_or_else(|| format!("curry node {hash} missing {name:?}"))
        };
        let base_ref = read_blob_string(store, &oid_of(BASE_ARG)?.to_string())?;
        let args = store
            .read_tree(&oid_of("args")?.to_string())?
            .ok_or_else(|| format!("curry node {hash} 'args' is not a tree"))?;
        return Ok(Some((base_ref, args)));
    }
    // `base` ALONE DOES NOT SAY "args tree": a git-docker image tree carries its
    // own `base` — the `docker://` ref its `layer<NN>`s are a delta over (SPEC,
    // "Git-tree image"). Peeling one scatters `config.json`/`layer<NN>` into the
    // caller's args and sends the run to the raw registry ref. `config.json` is
    // the discriminator: the converter requires it on every image tree, and it
    // can never be an arg name (arg names are `[a-z][a-z0-9-]*` — no dot).
    if find(b"config.json").is_some() {
        return Ok(None);
    }
    let Some(base) = find(BASE_ARG.as_bytes()) else {
        return Ok(None); // no reserved `base` entry — a plain image tree
    };
    // A git image rides embedded (the entry IS its tree, so the ref is the
    // oid); a `docker://` ref rides as a blob naming the registry ref.
    let base_ref = if base.mode.is_tree() {
        base.oid.to_string()
    } else {
        read_blob_string(store, &base.oid.to_string())?
    };
    let bound = entries
        .into_iter()
        .filter(|e| entry_name(e) != BASE_ARG.as_bytes())
        .collect();
    Ok(Some((base_ref, bound)))
}

/// A blob holding a ref, as a string. Trimmed: a ref never carries whitespace,
/// and a hand-written blob's trailing newline must not change the ref.
fn read_blob_string<R: ObjectReader + ?Sized>(store: &R, oid: &str) -> Result<String, String> {
    let (kind, bytes) = store.read_object(oid)?;
    if kind != "blob" {
        return Err(format!("expected a blob at {oid}, got {kind}"));
    }
    let text = String::from_utf8(bytes).map_err(|e| format!("blob {oid} is not UTF-8: {e}"))?;
    Ok(text.trim().to_string())
}

/// Merge two entry sets by filename; entries in `high` override those in `low`.
/// Order is irrelevant — a tree is sorted before it is encoded.
pub fn merge_entries(low: Vec<Entry>, high: Vec<Entry>) -> Vec<Entry> {
    let mut by_name = std::collections::BTreeMap::new();
    for e in low.into_iter().chain(high) {
        by_name.insert(e.filename.to_vec(), e);
    }
    by_name.into_values().collect()
}

/// A git object id in this (SHA-1) store. Unlike [`is_hex_hash`], which also
/// admits a 64-hex `:hash=` value, this decides what [`unwrap_curry`] looks up.
fn is_object_id(s: &str) -> bool {
    s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit())
}

// ---- small helpers ----------------------------------------------------------

fn entry_name(e: &Entry) -> &[u8] {
    e.filename.as_ref()
}

fn parse_oid(hex: &str) -> Result<gix::ObjectId, String> {
    gix::ObjectId::from_hex(hex.as_bytes()).map_err(|e| format!("bad object id {hex:?}: {e}"))
}

fn is_hex_hash(s: &str) -> bool {
    (s.len() == 40 || s.len() == 64) && s.bytes().all(|b| b.is_ascii_hexdigit())
}

/// The result-kind string for a tree-entry mode.
pub fn kind_of_mode(mode: EntryMode) -> &'static str {
    match mode.kind() {
        EntryKind::Tree => "tree",
        EntryKind::Commit => "commit",
        _ => "blob",
    }
}

/// The tree-entry mode for a result kind — the inverse of [`kind_of_mode`], used
/// to place a `$NAME` variable's object into an args tree at its own kind.
pub fn mode_of_kind(kind: &str) -> EntryMode {
    match kind {
        "tree" => EntryKind::Tree.into(),
        "commit" => EntryKind::Commit.into(),
        _ => EntryKind::Blob.into(),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_arg, parse_assignment, parse_heredoc, valid_var_name, ArgType};

    #[test]
    fn var_names() {
        assert!(valid_var_name("NAME"));
        assert!(valid_var_name("A1_B"));
        assert!(!valid_var_name("name"));
        assert!(!valid_var_name("1A"));
        assert!(!valid_var_name(""));
        assert!(!valid_var_name("A-B"));
    }

    #[test]
    fn assignment_vs_heredoc_vs_value() {
        assert_eq!(
            parse_assignment("W=run --base:@=img --x=y"),
            Some(("W", "run --base:@=img --x=y"))
        );
        assert_eq!(
            parse_assignment("C=curry --base:@=img"),
            Some(("C", "curry --base:@=img"))
        );
        assert_eq!(parse_assignment("H=<<END"), None);
        assert_eq!(parse_assignment("curry --base=$W --help=$H"), None);

        assert_eq!(parse_heredoc("H=<<END"), Some(("H", "END")));
        assert_eq!(parse_heredoc("W=run --base:@=img"), None);
        assert_eq!(parse_heredoc("H=<<"), None);
        assert_eq!(parse_heredoc("H=<<A B"), None);
        assert_eq!(parse_heredoc("curry --base=$W --help=$H"), None);
    }

    #[test]
    fn arg_types() {
        assert_eq!(
            parse_arg("--base:@=std/bash").unwrap(),
            ("base", ArgType::Path, "std/bash")
        );
        assert_eq!(
            parse_arg("--in:@@=git+https://x?rev=abc").unwrap(),
            ("in", ArgType::Remote, "git+https://x?rev=abc")
        );
        assert_eq!(
            parse_arg("--help=$HELP").unwrap(),
            ("help", ArgType::Literal, "$HELP")
        );
        assert_eq!(
            parse_arg("--base:nix=v1").unwrap(),
            ("base", ArgType::Nix, "v1")
        );
        assert_eq!(super::nix_base("v1").unwrap(), "nix:v1");
        assert!(super::nix_base("v2").is_err());
        assert!(parse_arg("--k:nope=v").is_err());
        assert!(parse_arg("--a/b=v").is_err());
        assert!(parse_arg("no-dashes=v").is_err());
    }
}

#[cfg(test)]
mod evaluated_tests {
    use super::{eval_path, EvalHost};
    use gix::objs::tree::{Entry, EntryKind};
    use std::cell::RefCell;
    use std::collections::HashMap;

    #[derive(Default)]
    struct Memory {
        objects: RefCell<HashMap<String, (String, Vec<u8>)>>,
        seen: RefCell<Vec<String>>,
    }

    impl Memory {
        fn put(&self, kind: gix::objs::Kind, bytes: Vec<u8>) -> gix::ObjectId {
            let oid = gix::objs::compute_hash(gix::hash::Kind::Sha1, kind, &bytes).unwrap();
            self.objects
                .borrow_mut()
                .insert(oid.to_string(), (kind.to_string(), bytes));
            oid
        }
        fn tree(&self, entries: Vec<(&str, bool, gix::ObjectId)>) -> gix::ObjectId {
            let entries = entries
                .into_iter()
                .map(|(name, is_tree, oid)| Entry {
                    mode: if is_tree {
                        EntryKind::Tree
                    } else {
                        EntryKind::Blob
                    }
                    .into(),
                    filename: name.into(),
                    oid,
                })
                .collect();
            self.post_tree(entries).unwrap()
        }
    }

    impl EvalHost for Memory {
        fn get_object(&self, oid: &str) -> Result<(String, Vec<u8>), String> {
            self.objects
                .borrow()
                .get(oid)
                .cloned()
                .ok_or(format!("no {oid}"))
        }
        fn post_object(&self, _kind: &str, bytes: &[u8]) -> Result<gix::ObjectId, String> {
            Ok(self.put(gix::objs::Kind::Blob, bytes.to_vec()))
        }
        fn fetch_tree_entries(&self, tree: &str) -> Result<Option<Vec<Entry>>, String> {
            let (kind, bytes) = self.get_object(tree)?;
            if kind != "tree" {
                return Ok(None);
            }
            let parsed = gix::objs::TreeRef::from_bytes(&bytes, gix::hash::Kind::Sha1).unwrap();
            Ok(Some(parsed.entries.iter().map(|e| (*e).into()).collect()))
        }
        fn post_tree(&self, mut entries: Vec<Entry>) -> Result<gix::ObjectId, String> {
            use gix::objs::WriteTo;
            entries.sort();
            let mut bytes = Vec::new();
            gix::objs::Tree { entries }.write_to(&mut bytes).unwrap();
            Ok(self.put(gix::objs::Kind::Tree, bytes))
        }
        fn dispatch(&self, _: &str, _: &str, _: Vec<Entry>) -> Result<(String, String), String> {
            Err("no runs here".into())
        }
        fn evaluated(
            &self,
            node: &str,
            value: (String, String),
        ) -> Result<(String, String), String> {
            self.seen.borrow_mut().push(node.to_string());
            Ok(value)
        }
    }

    #[test]
    fn evaluated_is_given_the_directory_the_expression_was_applied_at() {
        let host = Memory::default();
        let expr = host.put(
            gix::objs::Kind::Blob,
            b"curry --base:docker=img@sha256:00 --x=1\n".to_vec(),
        );
        let tool = host.tree(vec![(".caos-expr", false, expr)]);
        let mounted = host.tree(vec![("tool", true, tool)]);
        let root = host.tree(vec![("sub", true, mounted)]);

        // The same directory reached two ways is one question to the host:
        // by path from a root, and as a walk's own start.
        eval_path(&host, &root.to_string(), "sub/tool").unwrap();
        eval_path(&host, &tool.to_string(), "").unwrap();
        let seen = host.seen.borrow();
        assert_eq!(seen.as_slice(), &[tool.to_string(), tool.to_string()]);
    }

    /// Evaluate `expr` as the `.caos-expr` of a tree holding `files` (blobs).
    fn eval_in(host: &Memory, files: &[(&str, &str)], expr: &str) -> Result<String, String> {
        let mut entries = vec![(
            ".caos-expr",
            false,
            host.put(gix::objs::Kind::Blob, expr.as_bytes().to_vec()),
        )];
        for &(name, body) in files {
            entries.push((
                name,
                false,
                host.put(gix::objs::Kind::Blob, body.as_bytes().to_vec()),
            ));
        }
        let root = host.tree(entries);
        let (kind, oid) = eval_path(host, &root.to_string(), "")?;
        assert_eq!(kind, "tree");
        Ok(oid)
    }

    /// `name -> blob text` (or `"<tree>"`) for each entry of `tree`.
    fn listing(host: &Memory, tree: &str) -> Vec<(String, String)> {
        host.fetch_tree_entries(tree)
            .unwrap()
            .unwrap()
            .into_iter()
            .map(|e| {
                let name = String::from_utf8_lossy(e.filename.as_ref()).into_owned();
                let body = if e.mode.is_tree() {
                    "<tree>".to_string()
                } else {
                    String::from_utf8(host.get_object(&e.oid.to_string()).unwrap().1).unwrap()
                };
                (name, body)
            })
            .collect()
    }

    #[test]
    fn graft_assembles_and_records_nothing() {
        let host = Memory::default();
        let out = eval_in(&host, &[("a", "A")], "graft --in:@=. --b=B\n").unwrap();
        assert_eq!(
            listing(&host, &out),
            [
                ("a".to_string(), "A".to_string()),
                ("b".to_string(), "B".to_string()),
            ]
        );
    }

    #[test]
    fn mount_adds_entries_to_the_expressions_own_tree_and_records_them() {
        let host = Memory::default();
        let out = eval_in(
            &host,
            &[("a", "A")],
            "C=curry --base:docker=img@sha256:00 --x=1\nmount --in:@=. --core=$C --note=hi\n",
        )
        .unwrap();
        let got = listing(&host, &out);
        let names: Vec<&str> = got.iter().map(|(n, _)| n.as_str()).collect();
        assert_eq!(names, [".caos-mounts", "a", "core", "note"]);
        assert_eq!(got[0].1, "core\nnote\n");
        assert_eq!(got[1].1, "A");
        assert_eq!(got[2].1, "<tree>");
        assert_eq!(got[3].1, "hi");
    }

    #[test]
    fn mount_without_in_starts_from_the_empty_tree() {
        let host = Memory::default();
        let out = eval_in(&host, &[("a", "A")], "mount --y=2 --x=1\n").unwrap();
        let got = listing(&host, &out);
        assert_eq!(
            got,
            [
                (".caos-mounts".to_string(), "x\ny\n".to_string()),
                ("x".to_string(), "1".to_string()),
                ("y".to_string(), "2".to_string()),
            ]
        );
    }

    #[test]
    fn mount_replaces_an_entry_and_keeps_earlier_mounts() {
        let host = Memory::default();
        let out = eval_in(
            &host,
            &[("a", "old"), (".caos-mounts", "m\n")],
            "mount --in:@=. --a=new\n",
        )
        .unwrap();
        let got = listing(&host, &out);
        assert_eq!(
            got,
            [
                (".caos-mounts".to_string(), "a\nm\n".to_string()),
                ("a".to_string(), "new".to_string()),
            ]
        );
    }

    #[test]
    fn a_path_inside_a_variable_descends_through_evaluation() {
        let host = Memory::default();
        let tool_expr = host.put(
            gix::objs::Kind::Blob,
            b"curry --base:docker=img@sha256:00 --x=1\n".to_vec(),
        );
        let tool = host.tree(vec![(".caos-expr", false, tool_expr)]);
        let f = host.put(gix::objs::Kind::Blob, b"F".to_vec());
        let sub = host.tree(vec![("f", false, f)]);
        let expr = host.put(
            gix::objs::Kind::Blob,
            b"T=graft --in:@=. --z=1\ngraft --file=$T/sub/f --got=$T/tool --want:@=tool\n".to_vec(),
        );
        let root = host.tree(vec![
            (".caos-expr", false, expr),
            ("sub", true, sub),
            ("tool", true, tool),
        ]);
        let (_, out) = eval_path(&host, &root.to_string(), "").unwrap();
        let got = listing(&host, &out);
        let by_name = |n: &str| got.iter().find(|(name, _)| name == n).unwrap().1.clone();
        assert_eq!(by_name("file"), "F");
        let oid_of = |n: &str| {
            host.fetch_tree_entries(&out)
                .unwrap()
                .unwrap()
                .into_iter()
                .find(|e| e.filename == n.as_bytes())
                .unwrap()
                .oid
        };
        // `$T/tool` was EVALUATED on the way down, like `:@=tool`: both are the
        // curry node, not the source directory.
        assert_eq!(oid_of("got"), oid_of("want"));
        assert_ne!(oid_of("got"), tool);
    }

    #[test]
    fn a_path_inside_a_variable_refuses_what_it_cannot_mean() {
        let host = Memory::default();
        for (expr, why) in [
            ("T=graft --x=1\ngraft --y=$T/../a\n", "`..`"),
            ("B=<<END\nhi\nEND\ngraft --y=$B/x\n", "not a tree"),
            ("T=graft --x=1\ngraft --y=$T/nope\n", "no such path"),
            ("graft --y=$NOPE/x\n", "undefined variable $NOPE"),
        ] {
            let err = eval_in(&host, &[("a", "A")], expr).unwrap_err();
            assert!(err.contains(why), "{expr:?}: {err}");
        }
    }

    #[test]
    fn nix_is_only_a_base() {
        let host = Memory::default();
        let err = eval_in(&host, &[], "graft --x:nix=v1\n").unwrap_err();
        assert!(err.contains("only a --base"), "{err}");
        let err = eval_in(&host, &[], "curry --base:nix=v9 --x=1\n").unwrap_err();
        assert!(err.contains("use --base:nix=v1"), "{err}");
        // A curry over the primitive keeps the `nix:v1` blob as its base, which
        // is what the server dispatches on.
        let out = eval_in(&host, &[], "curry --base:nix=v1 --attr=hello\n").unwrap();
        let base = listing(&host, &out)
            .into_iter()
            .find(|(n, _)| n == "base")
            .unwrap()
            .1;
        assert_eq!(base, "nix:v1");
    }

    #[test]
    fn graft_refuses_what_it_cannot_mean() {
        let host = Memory::default();
        for (expr, why) in [
            ("graft --in:@=.\n", "at least one"),
            ("graft --x=1 --x=2\n", "twice"),
            ("graft --in:@=. --in:@=. --x=1\n", "twice"),
            ("mount --.caos-mounts=x\n", "cannot set"),
            ("graft --in:@=a --x=1\n", "must name a tree"),
        ] {
            let err = eval_in(&host, &[("a", "A")], expr).unwrap_err();
            assert!(err.contains(why), "{expr:?}: {err}");
        }
    }
}

/// [`unwrap_curry`] is the one implementation the client, the server and this
/// evaluator share. Each test pins a behavior on which the three former copies
/// disagreed (named in the test), or one all three relied on.
#[cfg(test)]
mod unwrap_tests {
    use super::{merge_entries, unwrap_curry, ObjectReader, BASE_ARG, CURRY_MARKER};
    use gix::objs::tree::{Entry, EntryKind};
    use std::cell::RefCell;
    use std::collections::HashMap;

    /// A bare object store: only `read_object`, so the trait's default
    /// `read_tree` is what these tests exercise (the client's and the server's
    /// readers provide exactly that much).
    #[derive(Default)]
    struct Store(RefCell<HashMap<String, (String, Vec<u8>)>>);

    impl ObjectReader for Store {
        fn read_object(&self, oid: &str) -> Result<(String, Vec<u8>), String> {
            self.0
                .borrow()
                .get(oid)
                .cloned()
                .ok_or(format!("no object {oid}"))
        }
    }

    impl Store {
        fn blob(&self, bytes: &[u8]) -> gix::ObjectId {
            let oid = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, bytes)
                .unwrap();
            self.0
                .borrow_mut()
                .insert(oid.to_string(), ("blob".into(), bytes.to_vec()));
            oid
        }
        /// A tree of `(name, is_tree, oid)`.
        fn tree(&self, entries: &[(&str, bool, gix::ObjectId)]) -> gix::ObjectId {
            use gix::objs::WriteTo;
            let mut entries: Vec<Entry> = entries
                .iter()
                .map(|(name, is_tree, oid)| Entry {
                    mode: if *is_tree {
                        EntryKind::Tree
                    } else {
                        EntryKind::Blob
                    }
                    .into(),
                    filename: name.as_bytes().to_vec().into(),
                    oid: *oid,
                })
                .collect();
            entries.sort();
            let mut bytes = Vec::new();
            gix::objs::Tree { entries }.write_to(&mut bytes).unwrap();
            let oid = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Tree, &bytes)
                .unwrap();
            self.0
                .borrow_mut()
                .insert(oid.to_string(), ("tree".into(), bytes));
            oid
        }
        /// A curry node `{base: <base_ref blob>, args/…, .caos-curry}`.
        fn curry(&self, base_ref: &str, args: &[(&str, bool, gix::ObjectId)]) -> String {
            let args = self.tree(args);
            let base = self.blob(base_ref.as_bytes());
            let marker = self.blob(b"1");
            self.tree(&[
                (BASE_ARG, false, base),
                ("args", true, args),
                (CURRY_MARKER, false, marker),
            ])
            .to_string()
        }
    }

    /// `(name, content)` of each bound arg, for blobs the test made.
    fn named(store: &Store, bound: &[Entry]) -> Vec<(String, String)> {
        bound
            .iter()
            .map(|e| {
                let (_, bytes) = store.read_object(&e.oid.to_string()).unwrap();
                (
                    String::from_utf8_lossy(&e.filename).into_owned(),
                    String::from_utf8(bytes).unwrap(),
                )
            })
            .collect()
    }

    fn pairs(v: &[(&str, &str)]) -> Vec<(String, String)> {
        v.iter()
            .map(|(a, b)| (a.to_string(), b.to_string()))
            .collect()
    }

    const DOCKER: &str = "docker://img@sha256:00";

    #[test]
    fn a_plain_ref_is_its_own_image() {
        let store = Store::default();
        assert_eq!(
            unwrap_curry(&store, DOCKER).unwrap(),
            (DOCKER.into(), vec![])
        );
    }

    #[test]
    fn nested_curry_nodes_flatten_with_the_outer_binding_winning() {
        let store = Store::default();
        let (a1, b1, b2) = (store.blob(b"a1"), store.blob(b"b1"), store.blob(b"b2"));
        let inner = store.curry(DOCKER, &[("a", false, a1), ("b", false, b1)]);
        let outer = store.curry(&inner, &[("b", false, b2)]);
        let (image, bound) = unwrap_curry(&store, &outer).unwrap();
        assert_eq!(image, DOCKER);
        assert_eq!(named(&store, &bound), pairs(&[("a", "a1"), ("b", "b2")]));
    }

    /// The server's copy peeled curry nodes only, so a formed ArgTree named as
    /// a base became the IMAGE there and was peeled on the client: the same
    /// expression formed two different requests.
    #[test]
    fn a_flat_args_tree_is_peeled_with_an_embedded_git_image() {
        let store = Store::default();
        let image = store.tree(&[("worker", false, store.blob(b"#!/bin/sh"))]);
        let x = store.blob(b"x");
        let argtree = store.tree(&[(BASE_ARG, true, image), ("x", false, x)]);
        let (base, bound) = unwrap_curry(&store, &argtree.to_string()).unwrap();
        assert_eq!(base, image.to_string());
        assert_eq!(named(&store, &bound), pairs(&[("x", "x")]));
    }

    #[test]
    fn a_flat_args_tree_is_peeled_with_a_docker_ref_blob() {
        let store = Store::default();
        let argtree = store.tree(&[
            (BASE_ARG, false, store.blob(DOCKER.as_bytes())),
            ("x", false, store.blob(b"x")),
        ]);
        let (base, bound) = unwrap_curry(&store, &argtree.to_string()).unwrap();
        assert_eq!(base, DOCKER);
        assert_eq!(named(&store, &bound), pairs(&[("x", "x")]));
    }

    /// A git-docker image carries its own `base`; `config.json` says it is an
    /// image, never an args tree.
    #[test]
    fn a_git_docker_image_is_not_an_args_tree() {
        let store = Store::default();
        let image = store
            .tree(&[
                (BASE_ARG, false, store.blob(DOCKER.as_bytes())),
                ("config.json", false, store.blob(b"{}")),
                ("layer00", false, store.blob(b"tar")),
            ])
            .to_string();
        assert_eq!(unwrap_curry(&store, &image).unwrap(), (image, vec![]));
    }

    /// `curry_client_object` LAYERS a node over a base the server formed, so a
    /// curry node over a flat args tree must peel through both — which the
    /// server's copy could not.
    #[test]
    fn layers_of_both_shapes_peel_through_each_other() {
        let store = Store::default();
        let image = store.tree(&[("worker", false, store.blob(b"#!/bin/sh"))]);
        let inner = store.curry(DOCKER, &[("a", false, store.blob(b"a0"))]);
        let flat = store.tree(&[
            (BASE_ARG, false, store.blob(inner.as_bytes())),
            ("a", false, store.blob(b"a1")),
        ]);
        let outer = store.curry(&flat.to_string(), &[("c", false, store.blob(b"c"))]);
        let (base, bound) = unwrap_curry(&store, &outer).unwrap();
        assert_eq!(base, DOCKER);
        assert_eq!(named(&store, &bound), pairs(&[("a", "a1"), ("c", "c")]));

        let over_git = store.curry(&image.to_string(), &[]);
        let flat = store.tree(&[(BASE_ARG, false, store.blob(over_git.as_bytes()))]);
        let (base, bound) = unwrap_curry(&store, &flat.to_string()).unwrap();
        assert_eq!((base, bound), (image.to_string(), vec![]));
    }

    /// A blob or commit named as the image is a plain image, not an error.
    #[test]
    fn a_non_tree_object_is_a_plain_image() {
        let store = Store::default();
        let blob = store.blob(b"not a tree").to_string();
        assert_eq!(unwrap_curry(&store, &blob).unwrap(), (blob, vec![]));
    }

    /// The server's copy treated an object it could not read as a plain image,
    /// deferring the failure to a runner that cannot fetch it either.
    #[test]
    fn a_missing_object_is_an_error() {
        let store = Store::default();
        let absent = "0123456789abcdef0123456789abcdef01234567";
        let err = unwrap_curry(&store, absent).unwrap_err();
        assert!(err.contains(absent), "{err}");
    }

    /// The evaluator's copy did not trim a `base` blob; the client's and the
    /// server's did, so a hand-written ref with a newline differed by host.
    #[test]
    fn a_base_ref_blob_is_trimmed() {
        let store = Store::default();
        let node = store.curry(&format!("{DOCKER}\n"), &[]);
        assert_eq!(unwrap_curry(&store, &node).unwrap().0, DOCKER);
    }

    /// The evaluator's copy looked up 64-hex refs too; this store is SHA-1, so
    /// such a ref is never an object here and passes through as the client and
    /// server treated it.
    #[test]
    fn only_a_sha1_object_id_is_looked_up() {
        let store = Store::default();
        let wide = "ab".repeat(32);
        assert_eq!(unwrap_curry(&store, &wide).unwrap(), (wide, vec![]));
    }

    #[test]
    fn a_curry_node_without_args_is_an_error() {
        let store = Store::default();
        let node = store
            .tree(&[
                (BASE_ARG, false, store.blob(DOCKER.as_bytes())),
                (CURRY_MARKER, false, store.blob(b"1")),
            ])
            .to_string();
        let err = unwrap_curry(&store, &node).unwrap_err();
        assert!(err.contains("missing \"args\""), "{err}");
    }

    #[test]
    fn malformed_curry_fields_are_errors() {
        let store = Store::default();
        let marker = store.blob(b"1");
        let args = store.tree(&[]);
        let without_base = store.tree(&[(CURRY_MARKER, false, marker), ("args", true, args)]);
        assert!(unwrap_curry(&store, &without_base.to_string())
            .unwrap_err()
            .contains("missing \"base\""));

        let non_tree_args = store.tree(&[
            (CURRY_MARKER, false, marker),
            (BASE_ARG, false, store.blob(DOCKER.as_bytes())),
            ("args", false, marker),
        ]);
        assert!(unwrap_curry(&store, &non_tree_args.to_string())
            .unwrap_err()
            .contains("'args' is not a tree"));

        let non_blob_base = store.tree(&[
            (CURRY_MARKER, false, marker),
            (BASE_ARG, true, args),
            ("args", true, args),
        ]);
        assert!(unwrap_curry(&store, &non_blob_base.to_string())
            .unwrap_err()
            .contains("expected a blob"));

        let invalid_utf8 = store.tree(&[(BASE_ARG, false, store.blob(&[0xff]))]);
        assert!(unwrap_curry(&store, &invalid_utf8.to_string())
            .unwrap_err()
            .contains("not UTF-8"));
    }

    #[test]
    fn call_args_override_bound_args_without_changing_entry_modes() {
        let store = Store::default();
        let subtree = store.tree(&[("file", false, store.blob(b"contents"))]);
        let node = store.curry(
            DOCKER,
            &[("input", true, subtree), ("x", false, store.blob(b"bound"))],
        );
        let (_, bound) = unwrap_curry(&store, &node).unwrap();
        let replacement = Entry {
            mode: EntryKind::BlobExecutable.into(),
            filename: b"x".to_vec().into(),
            oid: store.blob(b"call"),
        };
        let merged = merge_entries(bound, vec![replacement.clone()]);
        assert_eq!(merged.len(), 2);
        assert_eq!(merged[0].filename.as_slice(), b"input");
        assert_eq!(merged[0].mode, EntryKind::Tree.into());
        assert_eq!(merged[0].oid, subtree);
        assert_eq!(merged[1], replacement);
    }

    #[test]
    fn merge_lets_high_win() {
        let store = Store::default();
        let (lo, hi) = (store.blob(b"lo"), store.blob(b"hi"));
        let e = |name: &str, oid| Entry {
            mode: EntryKind::Blob.into(),
            filename: name.as_bytes().to_vec().into(),
            oid,
        };
        let merged = merge_entries(vec![e("k", lo), e("only-lo", lo)], vec![e("k", hi)]);
        assert_eq!(
            named(&store, &merged),
            pairs(&[("k", "hi"), ("only-lo", "lo")])
        );
    }
}
