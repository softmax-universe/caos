//! Inline file tools — `read`, `ls`, `write`, `edit` — executed in-process by
//! the step worker (design/agent-harness.md, "Tool classes"): hash-level
//! source tree operations that need no sub-run, no container, no dispatch.
//! Reads materialize only the path they touch; writes rebuild the tree by
//! symlinking every untouched entry and `caos put`ting the result (staging
//! resolves links by recorded hash — the same surgery `mint_step` does for
//! `.caos`), so the never-materialize rule holds throughout.
//!
//! A failed call — missing file, non-unique `old-string`, a file where a
//! directory was expected — is an `is_error` tool_result the model reacts to,
//! never a worker error. Parameter shapes mirror Claude Code's file tools
//! (`file-path`, `content`, `old-string`/`new-string`/`replace-all`), which
//! models know well.

use std::fs;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};
use worker_common::{caos, entries, file_name, path, scratch, Arg};

use crate::{fresh, fresh_name, result_block};

/// Reads larger than this are truncated (with a note) unless `offset`/`limit`
/// narrow them; `ls` listings cap at [`MAX_ENTRIES`] the same way.
const MAX_READ_BYTES: usize = 100_000;
const MAX_ENTRIES: usize = 1_000;

/// The `eval_path` tool's name. It is neither inline nor a tree tool: it is
/// answered by a server-side evaluation the worker tail-calls, so `main` routes
/// on this name in several places and a literal in each would drift.
pub const EVAL_PATH: &str = "eval_path";

/// True if `name` is one of the inline tools this module executes.
pub fn is_inline(name: &str) -> bool {
    matches!(
        name,
        "read"
            | "ls"
            | "write"
            | "edit"
            | "copy"
            | "move"
            | "remove"
    )
}

/// Help text for the built-in tools, authored exactly like a caos-tools
/// `.caos-expr`'s `HELP` here-string (SPEC, "Tools"): free description text,
/// then dashed `@param` tags. They are parsed by the same `parse_help` the tree
/// tools use, so a built-in and a project tool are described one way — the docs
/// live with the tool, not inside a hand-written JSON schema.
const READ_HELP: &str = "Read a file's contents. Paths start in the session tree and traverse code references, for example feature/dirty/README.md. With an explicit source tree they are relative to its code tree; pass `root` — a commit, tree, or blob hash (one printed by `log`/`show`/`diff`/`eval_path`, or a stage oid from `.caos/conflicts`) — to read as of another revision or inside an evaluated result such as caos-std/. With a commit or tree `root`, `file-path` names the file within it; with a blob `root`, omit `file-path` to read the blob directly. Prefer this over `cat` via bash — it is immediate and needs no `paths` declaration. Large files are truncated; use `offset`/`limit` (line-based) to page.
@param [file-path] Session path, such as feature/dirty/README.md; code-relative when source tree is explicit.
@param [root] Optional commit/tree/blob hash to read from — an older revision, or a bare blob (e.g. a `.caos/conflicts` stage oid). Omit for the current session tree.
@param [offset] 1-based first line to return.
@param [limit] Number of lines to return.";

const LS_HELP: &str = "List a directory: one entry per line, directories with a trailing `/`. Paths start in the session tree and traverse code references, for example feature/dirty/README.md. With an explicit source tree they are relative to its code tree; pass `root` (a commit or tree hash, such as one `eval_path` printed) to list it as of another revision or inside an evaluated result, and `path` to descend within that root. Prefer this over `ls` via bash.
@param [path] Directory to list (relative to `root`, or to the session root unless source tree is explicit); omit for the root itself.
@param [root] Optional commit or tree hash to list as of another revision. Omit for the current session tree.";

const WRITE_HELP: &str = "Write a file at a session path or beneath a code reference (creating parent directories, overwriting an existing file). Prefer this over heredocs/redirection via bash.
@param file-path Session path, such as feature/dirty/README.md; code-relative when source tree is explicit.
@param content The full new file content.";

const EDIT_HELP: &str = "Replace text in a session file or beneath a code reference. `old-string` must match the file content exactly and (unless `replace-all`) appear exactly once — include surrounding context to disambiguate. Prefer this over sed via bash.
@param file-path Session path, such as feature/dirty/README.md; code-relative when source tree is explicit.
@param old-string Exact text to replace.
@param new-string Replacement text.
@param [replace-all] Replace every occurrence (default false).";

const COPY_HELP: &str = "Copy a file or directory to a new session path, creating any missing parent directories. The destination must not exist. The copy is the entry itself: a source tree stays a source tree, with its history. Prefer this over cp via bash — it needs no `paths` declaration.
@param from Session path to copy, such as sources/repo/00-base.
@param to Session path of the copy, such as feature/01-change.";

const MOVE_HELP: &str = "Move or rename a file or directory to a new session path, creating any missing parent directories. The destination must not exist. A source tree stays a source tree, with its history. Prefer this over mv via bash — it needs no `paths` declaration.
@param from Session path to move, such as feature/01-change.
@param to New session path, such as feature/02-change.";

const REMOVE_HELP: &str = "Remove a file or directory, and everything under it, from the session. Removing a source tree removes the whole tree from the session. Prefer this over rm via bash — it needs no `paths` declaration.
@param file-path Session path to remove, such as feature/01-change/old.txt.";

const TOOL_HELP_HELP: &str = "Describe the repository tool at a session path: what it does and which parameters `run_tool` accepts for it. A tool is a directory carrying a `.caos-expr` that binds a `help`, such as feature/01-change/caos-tools/test. Tools are NOT listed for you; they are documented in each repository's own docs (AGENTS.md, README, and so on), and this tool is the authoritative description of what one takes. Call it before `run_tool` whenever you have not been told a tool's parameters, or the docs might be stale. It reads the help from the tool's own `.caos-expr` and builds nothing; only a path that exists solely in the evaluated tree (such as caos-std/<name>) is evaluated to find its help, which may build that tool. It never invokes the tool.
@param path Session-relative directory of the tool, such as feature/01-change/caos-tools/test.";

const GREP_HELP: &str = "Search the session tree, including code references, with a regular expression (Rust regex syntax, line-based). Returns matches as `path:linenum:line`. Scope with `path` (a directory or file) to narrow the search; results are cached per unchanged subtree, so repeated and scoped greps are cheap. Pass `root` (a commit or tree hash, such as one `eval_path` printed) to search as of another revision or inside an evaluated result. Prefer this over grep/find via bash.
@param pattern The regular expression to search for.
@param [path] Directory or file to search (relative to `root`, or to the session root); omit for everything.
@param [root] Optional commit or tree hash to search as of another revision. Omit for the current session tree.";

const EVAL_PATH_HELP: &str = "Evaluate a path and return the hash of what it produces — the BUILD PRODUCT of a tree, without having to know which tool makes it. Every `.caos-expr` from the root down to the path is applied, so a directory that declares a build evaluates to the built thing and a directory that declares none evaluates to itself. Paths are session-relative, and a source-tree prefix selects that tree with the rest evaluated against its own root: feature/dirty/tests/hello evaluates tests/hello inside feature/dirty. The answer is a `<kind> <hash>` line — pass that hash as `root` to `read`, `ls` or `grep` to look inside the result, or back to this tool to evaluate a path within it.
@param [path] Session-relative path to evaluate, such as feature/dirty/tests/hello. Omit to evaluate the root itself.
@param [root] Optional tree or commit hash to evaluate within instead of the session tree — one this tool printed, or any object hash. `path` is then relative to it.";

/// Build a built-in tool's registry entry from its help text, through the very
/// same `parse_help` → `tree_tool_declaration` path a discovered caos-tools
/// tool takes.
///
/// A built-in's help is a constant of this file, so a defect in it is a bug in
/// the harness, caught by `every_builtin_help_parses` before it ships.
pub(crate) fn builtin_tool(name: &str, help: &str) -> TreeTool {
    match parse_help(&format!("built-in {name}"), help) {
        Ok(parsed) => TreeTool::new(name, parsed),
        Err(error) => panic!("{error}"),
    }
}

fn builtin_declaration(name: &str, help: &str) -> Value {
    tree_tool_declaration(&builtin_tool(name, help))
}

/// The inline tools' registry entries, alongside `bash`'s.
pub fn declarations() -> Vec<Value> {
    [
        ("read", READ_HELP),
        ("ls", LS_HELP),
        ("write", WRITE_HELP),
        ("edit", EDIT_HELP),
        ("copy", COPY_HELP),
        ("move", MOVE_HELP),
        ("remove", REMOVE_HELP),
        ("tool_help", TOOL_HELP_HELP),
        (EVAL_PATH, EVAL_PATH_HELP),
    ]
    .iter()
    .map(|(name, help)| builtin_declaration(name, help))
    .collect()
}

/// The grep tool's registry entry (present only when a `grep-image` is
/// curried — see `Config`). It runs as the rgrep fold sub-run; this module
/// contributes the declaration, the pre-launch validation, and the
/// transcript-boundary rendering of its sparse result tree.
pub fn grep_declaration() -> Value {
    builtin_declaration("grep", GREP_HELP)
}

// ---- Repository tools (SPEC "CaosTools") -----------------------------------
//
// A repository tool is ANY directory in the session whose `.caos-expr`
// binds a `help` -- there is no registry and no reserved directory name. The
// model names its path: `tool_help` describes it, `run_tool` invokes it.
//
// Nothing enumerates them, and that is the design. Enumeration meant injecting
// every source tree's tools into the system prompt, so a session that
// gains a tree mid-run re-keyed the prompt and grew it per tree. Naming a path
// instead makes the tool list tree-INDEPENDENT (see `mcp::declarations`), at
// the price of discovery being documentation: an undocumented tool is
// invisible, which is the trade.

/// Arg names a tree tool may not declare: the interpreter binds these itself
/// on every tool run, and `caos curry` errors on a rebind (SPEC, "Currying").
/// `in`, `wc`, `refs` and `call` left with the tags that bound them (`@in`,
/// `@git`, `@call`; design/tool-contract.md, "Tags").
///
/// EVERY NAME HERE IS ONE SOMETHING BINDS. `std` used to be on this list and is
/// not any more: there is no `std` arg, a dependency rides inside the tree as a
/// `DEEP-DEPS/<name>` mount, so nothing would ever have collided with a tool
/// declaring one. Reserving a name for its history costs a tool author a
/// perfectly good parameter and tells the next reader that something binds it.
const RESERVED_ARGS: &[&str] = &[
    "worker1", "base", "salt",
    // The tool's own ArgTree binds `help` (SPEC, "Tools"), and `caos curry`
    // refuses to rebind — so a tool declaring `@param help` would fail at
    // invocation rather than here, where the model can be told why.
    "help",
];

/// One tree tool as the registry sees it: its name, its description, and the
/// parameters it accepts — parsed from its javadoc `help` (SPEC, "Tools").
pub struct TreeTool {
    pub name: String,
    pub doc: String,
    pub args: Vec<TreeArg>,
    /// The tool declared `@writer`: its result is a PROPOSED CHANGE to the tree
    /// it was run on, not a value. Nothing reads this yet — the harness still
    /// decides writer-ness by tool name (`callback_result`); this carries the
    /// declaration so that match can be replaced by it.
    pub writer: bool,
    /// The tool declared `@request-id`: an optional `request-id` parameter that
    /// the harness fills with the tool call's id when the caller omits it. See
    /// [`Help::request_id`].
    pub request_id: bool,
    /// The tool declared `@root`: it takes a required `root` path and is given
    /// the object there (design/tool-contract.md, "`root`"). See [`Help::root`].
    pub root: bool,
    /// The tool declared `@op <name>`: the step performs this operation itself.
    /// See [`Help::op`].
    pub op: Option<String>,
}

/// What `@request-id` offers the model (design/tool-contract.md, "`@request-id`").
/// Leaving it out is the normal case: the harness fills in the call's own id.
pub const REQUEST_ID: &str = "request-id";

/// The parameter `@root` adds: the path the tool works on.
pub const ROOT: &str = "root";
const REQUEST_ID_DOC: &str = "Leave this out: each call is then its own run, \
                              never answered from an earlier call's cached result. \
                              Pass a value only to share one result between calls \
                              on purpose.";

impl TreeTool {
    /// A named tool from its parsed help.
    fn new(name: &str, help: Help) -> TreeTool {
        let mut args = help.args;
        if help.root && !args.iter().any(|a| a.name == ROOT) {
            // First, because it is what the call is about.
            args.insert(
                0,
                TreeArg {
                    name: ROOT.to_string(),
                    doc: crate::root::ROOT_DOC.to_string(),
                    required: true,
                    ty: ArgType::Text,
                },
            );
        }
        if help.request_id && !args.iter().any(|a| a.name == REQUEST_ID) {
            args.push(TreeArg {
                name: REQUEST_ID.to_string(),
                doc: REQUEST_ID_DOC.to_string(),
                required: false,
                ty: ArgType::Text,
            });
        }
        TreeTool {
            name: name.to_string(),
            doc: help.doc,
            args,
            writer: help.writer,
            request_id: help.request_id,
            root: help.root,
            op: help.op,
        }
    }

    /// The same, with a placeholder description when the help gave none — a
    /// tool with no prose still has to be describable.
    fn named(name: &str, mut help: Help, placeholder: &str) -> TreeTool {
        if help.doc.is_empty() {
            help.doc = placeholder.to_string();
        }
        TreeTool::new(name, help)
    }
}

/// One `@param` tag: `@param <name> <description>` is required, `@param
/// [<name>] <description>` optional. The name becomes the script's `--<name>`
/// arg, readable at `/cas/args/<name>`.
pub struct TreeArg {
    pub name: String,
    pub doc: String,
    pub required: bool,
    pub ty: ArgType,
}

/// The JSON type a parameter accepts, declared as `@param {<type>} <name>`.
///
/// A bare `@param <name>` is a STRING, which is what nearly everything wants:
/// a curried arg reaches the script as a blob whatever it left the model as.
/// The type exists for the cases where narrowing the model to a string would
/// narrow the TOOL — `bash`'s `paths` is a list, and saying "string" would
/// have quietly taken that away.
#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ArgType {
    Text,
    /// An array of strings. Curried as a blob of NEWLINE-SEPARATED elements,
    /// which is the encoding `bash` already gave its `paths` by hand.
    Lines,
    /// A TREE, bound as the object itself rather than as bytes naming it. The
    /// model sends a session-relative path or a tree oid; either way the
    /// script finds a real directory at `/cas/args/<name>`.
    Tree,
    /// A COMMIT. An oid only — a session path cannot denote one, because
    /// `caos resolve` traverses a gitlink to the tree inside it. The oids a
    /// model has are the ones `log`/`show`/`diff` printed.
    Commit,
}

impl ArgType {
    fn parse(name: &str) -> Option<ArgType> {
        match name {
            "string" => Some(ArgType::Text),
            "array" => Some(ArgType::Lines),
            "tree" => Some(ArgType::Tree),
            "commit" => Some(ArgType::Commit),
            _ => None,
        }
    }

    /// This type's JSON Schema fragment, with `doc` as the description.
    ///
    /// A tree or a commit is a STRING to the model: it names one, and the
    /// harness turns that name into the object. The naming rule is appended to
    /// the description, because the model cannot see this enum — and the
    /// difference between "a path" and "a hash" is the only part it has to get
    /// right.
    fn schema(self, doc: &str) -> Value {
        let text = |hint: &str| json!({"type": "string", "description": format!("{doc} {hint}")});
        match self {
            ArgType::Text => json!({"type": "string", "description": doc}),
            ArgType::Lines => {
                json!({"type": "array", "items": {"type": "string"}, "description": doc})
            }
            ArgType::Tree => text(
                "Give a session-relative path (such as feature/01-change/src) \
                 or a tree hash.",
            ),
            ArgType::Commit => text("Give a commit hash, such as one printed by log or diff."),
        }
    }

    /// The object kind this type binds, or `None` when it binds bytes.
    fn object(self) -> Option<&'static str> {
        match self {
            ArgType::Text | ArgType::Lines => None,
            ArgType::Tree => Some("tree"),
            ArgType::Commit => Some("commit"),
        }
    }
}

/// One bound argument, carrying HOW it binds as well as what to.
///
/// An object is held as an OID rather than a `/cas` path because the oid is
/// what checking the kind produces and what identifies the object anywhere; a
/// path is made from it at bind time, by [`Bound::ready`].
#[derive(Clone, PartialEq, Eq, Debug)]
pub enum Bound {
    /// Bytes: the literal the model sent.
    Lit(String),
    Tree(String),
    Commit(String),
}

/// A [`Bound`] made ready to curry, holding whatever string the argument needs.
///
/// It exists because a COMMIT binds by PATH: `:@=` on a materialized CAS path
/// preserves the object's kind, which is how `merge` already binds `ours`, and
/// it means no new `Arg` variant — and so no change to `worker-common`, which
/// is spliced into the seeded rustc image and therefore part of the stack's
/// scaffolding rather than of this tool.
pub enum ReadyArg {
    Lit(String),
    Hash(String),
    Path(String),
}

impl ReadyArg {
    pub fn arg(&self) -> Arg<'_> {
        match self {
            ReadyArg::Lit(value) => Arg::Lit(value),
            ReadyArg::Hash(oid) => Arg::Hash(oid),
            ReadyArg::Path(path) => Arg::Path(path),
        }
    }
}

impl Bound {
    /// Make this binding curryable, materializing a commit on the way.
    ///
    /// The materialization happens HERE rather than at validation time because
    /// a `/cas` path does not survive a tail call, while the oid inside
    /// [`Bound::Commit`] does.
    pub fn ready(&self) -> Result<ReadyArg, String> {
        Ok(match self {
            Bound::Lit(value) => ReadyArg::Lit(value.clone()),
            Bound::Tree(oid) => ReadyArg::Hash(oid.clone()),
            Bound::Commit(oid) => {
                let at = fresh("arg-commit");
                caos(["get-hash", oid, &at])?;
                ReadyArg::Path(at)
            }
        })
    }

    /// The literal text, for a caller whose parameters are all `{string}`.
    /// `None` for an object binding, which has no text form.
    pub fn text(&self) -> Option<&str> {
        match self {
            Bound::Lit(value) => Some(value),
            _ => None,
        }
    }

}

/// Parse one `@param` tag's payload (everything after the tag) into a
/// parameter. `None` — reported by the caller — for a malformed name, so a
/// typo costs a visible skip rather than an arg the model can't use.
fn parse_arg(payload: &str) -> Option<TreeArg> {
    // An optional leading `{type}`. An UNKNOWN type fails the whole tag rather
    // than falling back to a string: a typo that silently narrowed an array
    // parameter would take a capability away with no error anywhere.
    let (ty, payload) = match payload.strip_prefix('{') {
        Some(rest) => {
            let (name, rest) = rest.split_once('}')?;
            (ArgType::parse(name.trim())?, rest.trim_start())
        }
        None => (ArgType::Text, payload),
    };
    let (token, doc) = match payload.split_once(char::is_whitespace) {
        Some((t, d)) => (t, d.trim()),
        None => (payload, ""),
    };
    let (name, required) = match token.strip_prefix('[').and_then(|t| t.strip_suffix(']')) {
        Some(inner) => (inner, false),
        None => (token, true),
    };
    let ok = !name.is_empty()
        && !RESERVED_ARGS.contains(&name)
        && name.starts_with(|c: char| c.is_ascii_lowercase())
        && name
            .chars()
            .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    ok.then(|| TreeArg {
        name: name.to_string(),
        doc: doc.to_string(),
        required,
        ty,
    })
}

/// One tool's parsed `help`: what it does, what it takes, and the flag tags.
pub struct Help {
    /// Free text before the first block tag; empty for the caller to
    /// placeholder.
    pub doc: String,
    pub args: Vec<TreeArg>,
    /// `@writer`: this tool PROPOSES A CHANGE to the tree it is run on, rather
    /// than returning a value. Absent means read-only, which is the default
    /// precisely because it is the safe answer for a tool that forgot to say.
    pub writer: bool,
    /// `@request-id`: the tool reads or changes something outside caos, so a
    /// result must never be reused by a later call that merely has the same
    /// arguments. It gets an optional `request-id` parameter, which the harness
    /// fills with the tool call's id when the caller leaves it out
    /// (design/tool-contract.md, "`@request-id`"). The call id rather than a
    /// random value because it is just as unique and it is in the transcript.
    /// It replaced `@call`.
    pub request_id: bool,
    /// `@root`: the tool takes a REQUIRED `root` parameter, a path relative to
    /// the session root, and is given the object there as `/cas/args/root` (a
    /// blob, a tree or a gitlink's commit; absent when nothing is there) and
    /// nothing else. Where the tool sits never decides what it runs over. Its
    /// result is `{stdout, failed?}`, and a writer's adds `root` or `deleted`,
    /// and `commit-message`; the harness puts a writer's new object back and
    /// rewrites everything above it (design/tool-contract.md, "`root`").
    /// It replaced `@in`, `@git` and `@scope`.
    pub root: bool,
    /// `@op <name>`: the tool is an OPERATION OF THE STEP, not a worker. The entry
    /// that declares it exists to give the operation a path, a help and a place in
    /// `tool_help`/`run_tool`; running it is the step doing the work in process,
    /// because the operation writes the session's own records (a child
    /// session, an async task) and owns its call's lifecycle.
    pub op: Option<String>,
}

/// If `line` opens a javadoc BLOCK TAG, its name without the `@`.
///
/// Tag-shaped means the first token is `@` followed only by lowercase letters
/// and hyphens, which is what keeps an `@` inside prose from reading as a tag:
/// `caos@caos` and `github.com@evil.example` both fail it, and both appear in
/// help text today.
fn block_tag(line: &str) -> Option<&str> {
    let tag = line.split_whitespace().next()?.strip_prefix('@')?;
    let shaped = !tag.is_empty() && tag.chars().all(|c| c.is_ascii_lowercase() || c == '-');
    shaped.then_some(tag)
}

/// Parse a tool's `help` string as a JAVADOC comment (SPEC, "CaosTools"): the
/// free text before the first block tag is the description, `@param <name>` /
/// `@param [<name>]` tags declare the parameters, the bare tags `@writer`,
/// `@root` and `@request-id` set flags, and `@op <name>` names an operation of
/// the step.
///
/// **A tag this parser cannot act on FAILS THE TOOL.** A misspelled `@writer`
/// would otherwise leave a writer silently read-only — and then its proposal is
/// discarded as a value, so the edit simply does not happen, with no error
/// anywhere. It used to be reported on the worker's stderr, which nobody reads
/// mid-session, and the tool loaded anyway. Now an unknown or removed tag, an
/// unusable `@param` and a malformed `@op` are all an `Err` naming every
/// defect at once, so the registry refuses the tool and `tool_help`/`run_tool`
/// answer the model with what to fix. A tag that was removed is reported with
/// what replaced it.
fn parse_help(ctx: &str, text: &str) -> Result<Help, String> {
    let mut doc: Vec<&str> = Vec::new();
    let mut args = Vec::new();
    let mut writer = false;
    let mut request_id = false;
    let mut root = false;
    let mut op: Option<String> = None;
    let mut in_tags = false;
    let mut defects: Vec<String> = Vec::new();
    for line in text.lines() {
        let trimmed = line.trim();
        // `@param` must END there: `strip_prefix` alone would read `@params x`
        // as `@param` with `s x` after it and mint an arg named `s`, which is
        // exactly the silent mis-parse the tags below are guarded against.
        let param = trimmed
            .strip_prefix("@param")
            .filter(|rest| rest.is_empty() || rest.starts_with(char::is_whitespace));
        if let Some(rest) = param {
            in_tags = true;
            match parse_arg(rest.trim()) {
                Some(a) => args.push(a),
                None => defects.push(format!(
                    "unusable @param tag {trimmed:?} (a lowercase name, optionally \
                     [bracketed] and preceded by a known {{type}}; not one of {RESERVED_ARGS:?})"
                )),
            }
        } else if trimmed == "@writer" {
            in_tags = true;
            writer = true;
        } else if trimmed == "@request-id" {
            in_tags = true;
            request_id = true;
        } else if trimmed == "@root" {
            in_tags = true;
            root = true;
        } else if let Some(rest) = trimmed
            .strip_prefix("@op")
            .filter(|rest| rest.starts_with(char::is_whitespace))
        {
            in_tags = true;
            let name = rest.trim();
            if name.is_empty() || name.contains(char::is_whitespace) {
                defects.push(format!("@op names one operation, got {rest:?}"));
            } else {
                op = Some(name.to_string());
            }
        } else if let Some(tag) = block_tag(trimmed) {
            in_tags = true;
            defects.push(
                match REMOVED_TAGS.iter().find(|(removed, _)| *removed == tag) {
                    Some((_, instead)) => {
                        format!("@{tag} was removed; {instead} (design/tool-contract.md, \"Tags\")")
                    }
                    None => format!(
                        "unknown block tag @{tag} (known: @param, @root, @writer, \
                         @request-id, @op)"
                    ),
                },
            );
        } else if !in_tags {
            // Description text — everything before the first block tag.
            doc.push(trimmed);
        }
    }
    if !defects.is_empty() {
        return Err(format!("{ctx}: bad help: {}", defects.join("; ")));
    }
    Ok(Help {
        doc: doc.join(" ").trim().to_string(),
        args,
        writer,
        request_id,
        root,
        op,
    })
}

/// The tags design/tool-contract.md removed, each with what a tool declares
/// instead.
const REMOVED_TAGS: &[(&str, &str)] = &[
    ("in", "declare @root and take the path to work on as `root`"),
    ("git", "declare @root: a gitlink `root` gives the commit"),
    ("scope", "declare @root: the source tree is the `root` path"),
    ("call", "declare @request-id"),
];

/// The `help` string a tool's `.caos-expr` binds, read from the EXPRESSION'S
/// OWN TEXT: a `HELP=<<END … END` here-string whose variable the value line
/// passes as `--help=$HELP`, or a one-line `--help=<literal>`.
///
/// **Read, not evaluated, and that is the point.** Evaluating a tool would
/// dispatch the runs its expression names (a compiled tool builds), and asking
/// what a tool takes must not cost its build. So `tool_help` reads the bytes
/// the expression authors (`static_tool`), and only INVOCATION evaluates
/// (`eval-path-then`). The two agree because they read the same here-string:
/// the arg tree's `--help` is this text.
///
/// `None` when the expression binds no `help` — a directory that is not a tool,
/// or a tool whose docs went missing; the caller says which and skips it.
fn expr_help(expr: &str) -> Option<String> {
    let mut here: Vec<(String, String)> = Vec::new();
    let mut value_lines: Vec<&str> = Vec::new();
    let lines: Vec<&str> = expr.lines().collect();
    let mut i = 0;
    while i < lines.len() {
        let line = lines[i].trim();
        i += 1;
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // `NAME=<<TERM` opens a here-string: the body runs to a line equal to
        // TERM, exactly as the evaluator reads it (design/caos-expr.md).
        if let Some((name, term)) = line.split_once("=<<") {
            if !term.is_empty() && !term.contains(char::is_whitespace) {
                let mut body: Vec<&str> = Vec::new();
                while i < lines.len() && lines[i].trim() != term {
                    body.push(lines[i]);
                    i += 1;
                }
                i += 1; // the terminator
                here.push((name.to_string(), body.join("\n")));
                continue;
            }
        }
        value_lines.push(lines[i - 1]);
    }
    // `--help=…` on any command line: a `$VAR` names a here-string above, and
    // anything else is the literal itself.
    for line in value_lines {
        for tok in line.split_whitespace() {
            let Some(value) = tok.strip_prefix("--help=") else {
                continue;
            };
            return match value.strip_prefix('$') {
                Some(var) => here
                    .iter()
                    .find(|(name, _)| name == var)
                    .map(|(_, body)| body.clone()),
                None => Some(value.to_string()),
            };
        }
    }
    None
}

/// `tool_help` WITHOUT BUILDING: the tool at `relative` (within the source tree
/// materialized at `ws`), described from its own `.caos-expr`'s text.
///
/// `Ok(None)` when there is nothing to read — no `.caos-expr` at that path, or
/// one that binds no `help` literally — which is a path only EVALUATION
/// produces (a mount such as `caos-std/`, or a generated tool), and the caller
/// falls back to evaluating it. A help that is there but malformed is `Err`:
/// the tool would fail the same way when run, and saying so now is the answer.
pub fn static_tool(ws: &str, relative: &str, display: &str) -> Result<Option<TreeTool>, String> {
    let hash = worker_common::cas_hash(ws)?;
    let expr = if relative.is_empty() {
        ".caos-expr".to_string()
    } else {
        format!("{}/.caos-expr", relative.trim_end_matches('/'))
    };
    let destination = fresh("tool-expr");
    let found = std::process::Command::new("caos")
        .args(["resolve", &hash, &expr, &destination])
        .output()
        .map_err(|e| format!("launching caos resolve: {e}"))?;
    if !found.status.success() || !Path::new(&destination).is_file() {
        return Ok(None);
    }
    let text = fs::read_to_string(&destination)
        .map_err(|e| format!("reading {display}/.caos-expr: {e}"))?;
    tool_from_expr(display, &text)
}

/// The tool an expression's text declares, if it binds a `help` literally.
fn tool_from_expr(display: &str, expr: &str) -> Result<Option<TreeTool>, String> {
    let Some(help) = expr_help(expr) else {
        return Ok(None);
    };
    Ok(Some(TreeTool::named(
        display,
        parse_help(display, &help)?,
        &format!("Tool {display} (no description)."),
    )))
}

/// A harness-provided std tool (std/caos-build, std/caos-test), described by the
/// `help` its curried IMAGE carries — read the same way a tree tool's help is,
/// so a built-in std tool and a project caos-tools tool are one mechanism, just
/// sourced differently. `dir` is the materialized arg-tree path
/// (`/cas/args/<name>-image`).
///
/// `None` when the image carries no `help` — a configuration error, since the
/// harness itself curried the image, and its callers now say so.
///
/// BOTH ARGTREE SHAPES ARE ACCEPTED, because both occur. An ArgTree has three
/// equivalent forms — a curry node `{base, args/<name>…, .caos-curry}`, a flat
/// args tree `{base, <name>…}`, or a bare image — and `caos::caos_curry`
/// normalizes whichever it is given. A tool image can be either of the first
/// two: `tests/exec-bit` evaluates to a curry node, and
/// `integrations/claude-code/drive` to a flat one carrying `secret-hash`, which
/// is the shape `assemble_arg_tree` builds ("the request object IS the args
/// tree").
///
/// Reading only `args/help` finds nothing in the flat form and refuses the tool
/// as "not a tool" — over its SHAPE rather than over anything it declares.
pub fn std_tool(name: &str, dir: &str) -> Result<Option<TreeTool>, String> {
    caos(["get", dir])?;
    let args = format!("{dir}/args");
    if Path::new(&args).exists() {
        caos(["get", &args])?;
        return tool_from_help(name, &format!("{args}/help"));
    }
    tool_from_help(name, &format!("{dir}/help"))
}

/// The tool a FLAT REQUEST runs, described by the `help` the request carries.
///
/// `help` is a TOP-LEVEL arg of a request, not `base/args/help`, and the
/// difference is not cosmetic: currying FLATTENS, so building a request from a
/// curried image leaves `base` a plain docker/git image with no `args` at all
/// (`caos_curry`: "`base` stays a plain (docker/git) image"). Reading the
/// curry-node path here finds nothing and silently answers "not a writer",
/// which turns every built-in into a reader — measured as six failing tests
/// whose only symptom was bash's result rendering as a tree listing.
pub fn request_tool(name: &str, request_dir: &str) -> Result<Option<TreeTool>, String> {
    caos(["get", request_dir])?;
    tool_from_help(name, &format!("{request_dir}/help"))
}

/// A tool described by the `help` blob at `help_path`, or `None` when there is
/// none there — which is how a non-tool image and a tool are told apart.
fn tool_from_help(name: &str, help_path: &str) -> Result<Option<TreeTool>, String> {
    if !Path::new(help_path).exists() {
        return Ok(None);
    }
    caos(["get", help_path])?;
    let help = fs::read_to_string(help_path).map_err(|e| format!("reading {help_path}: {e}"))?;
    Ok(Some(TreeTool::named(
        name,
        parse_help(name, &help)?,
        &format!("Built-in tool {name} (no description)."),
    )))
}

/// One discovered tool's registry entry. A tool with no `@param` tags takes
/// no parameters — the source tree IS its input — and one with them takes
/// them as strings, since every arg reaches the script as a `/cas/args/<name>`
/// blob whatever JSON type it left the model as.
pub fn tree_tool_declaration(tool: &TreeTool) -> Value {
    let mut props = serde_json::Map::new();
    let mut required = Vec::new();
    for a in &tool.args {
        props.insert(a.name.clone(), a.ty.schema(&a.doc));
        if a.required {
            required.push(Value::String(a.name.clone()));
        }
    }
    let mut schema = json!({"type": "object", "properties": Value::Object(props)});
    if !required.is_empty() {
        schema["required"] = Value::Array(required);
    }
    json!({
        "name": tool.name,
        "description": tool.doc,
        "input_schema": schema
    })
}

/// Describe an evaluated tool using the same help binding as a std tool.
pub fn evaluated_tool(image: &str, display: &str) -> Result<TreeTool, String> {
    if worker_common::cas_kind(image)? != "tree" {
        return Err(format!("{display} did not evaluate to a tool ArgTree"));
    }
    std_tool(display, image)?
        .ok_or_else(|| format!("{display} is not a tool: its evaluated image binds no `--help`"))
}

/// `eval_path`'s answer: the evaluated object's identity, plus the one thing the
/// model has to be told to make use of it — that the hash goes in `root`.
///
/// The first line is the `<kind> <hash>` shape `caos-cli eval-path` and
/// `caos-cli run` print, so a hash the model reports is one a human can paste
/// straight back into either.
pub fn eval_path_report(kind: &str, hash: &str) -> String {
    let inside = match kind {
        "blob" => format!("read it with root={hash} and no file-path"),
        _ => format!("ls, read or grep it with root={hash}"),
    };
    format!("{kind} {hash}\n\n{inside}.")
}

/// `tool_help`'s description of one tool, as prose rather than JSON: the model
/// reads this, and a schema dump is the registry we just stopped keeping.
pub fn describe(tool: &TreeTool, path: &str) -> String {
    let mut out = format!("{path}\n\n{}\n", tool.doc);
    // Stated for readers too, not just writers. "Will this change my tree?" is
    // the second most important fact about a tool, and an absent line would
    // leave the model unable to tell a reader from a description that simply
    // did not mention it.
    out.push_str(if tool.writer {
        "\nWrites: proposes a change to the tree it is run on.\n"
    } else {
        "\nRead-only: returns a value and changes nothing.\n"
    });
    out.push_str(if tool.root {
        "Works on the path its `root` parameter names, and sees nothing else.\n"
    } else {
        "Does not read the tree: its arguments are its whole input.\n"
    });
    if tool.args.is_empty() {
        out.push_str("\nParameters: none.\n");
        return out;
    }
    out.push_str("\nParameters (pass under `arguments`, every value a string):\n");
    for a in &tool.args {
        let need = if a.required { "required" } else { "optional" };
        out.push_str(&format!("  {} ({need}) — {}\n", a.name, a.doc));
    }
    out
}

/// A WRITER tool's result value: `{prop, out, message?, failed?}` (SPEC,
/// "CaosTools").
pub struct WriterResult {
    /// CAS path of the proposal. A TREE — the harness mints the commit — or a
    /// COMMIT, used as-is, which only a tool needing a second parent (merge)
    /// has any reason to build.
    pub prop: String,
    /// `"tree"` or `"commit"`, from the entry's own kind rather than its name:
    /// one entry that says what it is beats two entries named after kinds,
    /// where `prop/tree` holding a commit would be a lie.
    pub kind: String,
    /// The text the model reads.
    pub out: String,
    /// An optional commit message, used when the harness mints. Without it the
    /// mint falls back to the tool's path, which is why a session's source
    /// history is otherwise a column of identical one-word messages.
    pub message: Option<String>,
    /// The `failed` entry is PRESENT, so the call is an error. A marker rather
    /// than a banner in `out`, because `out` is arbitrary logs and a build that
    /// printed `FAILED` in passing would condemn a perfectly good proposal.
    pub failed: bool,
}

/// Read a writer's result.
///
/// Every failure here is the TOOL's defect, and it is reported to the model
/// naming the tool rather than failing the worker: a repository tool is code
/// the model may have just written, so a malformed result has to be
/// correctable within the turn instead of taking the turn down.
pub fn writer_result(result: &str) -> Result<WriterResult, String> {
    caos(["get", result])?;
    let dir = Path::new(result);
    if !dir.is_dir() {
        return Err("a writer's result must be a tree of {prop, out}, not a blob".to_string());
    }
    let blob = |name: &str| -> Result<Option<String>, String> {
        let file = dir.join(name);
        if !file.exists() {
            return Ok(None);
        }
        caos(["get", path(&file)])?;
        let bytes = fs::read(&file).map_err(|e| format!("reading {name}: {e}"))?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    };
    let prop = dir.join("prop");
    if !prop.exists() {
        return Err(
            "a writer's result has no `prop` entry — the proposed tree or commit".to_string(),
        );
    }
    let prop = path(&prop).to_string();
    let kind = worker_common::cas_kind(&prop)?;
    if kind != "tree" && kind != "commit" {
        return Err(format!("a writer's `prop` must be a tree or a commit, not a {kind}"));
    }
    // `out` is REQUIRED. Substituting a generic line for a tool that forgot it
    // would hide the tool's silence behind the harness's voice, and the whole
    // point of the entry is that the model learns what happened.
    let out = blob("out")?
        .ok_or("a writer's result has no `out` entry — the text for the model")?;
    Ok(WriterResult {
        prop,
        kind,
        out,
        message: blob("message")?,
        failed: dir.join("failed").exists(),
    })
}

/// What a `@root` tool's result says (design/tool-contract.md, "The result"):
/// `{stdout, failed?}`, and for a writer one of `root` (the new object for its
/// root path) and `deleted`, and an optional `commit-message`.
pub struct RootResult {
    /// The text the model reads.
    pub stdout: String,
    /// The `failed` marker is present: the call failed, and a writer's result
    /// is not applied, whatever else it holds.
    pub failed: bool,
    /// A writer returned `root`; its mode and object are read from the result
    /// tree itself, which says exactly what the tool meant.
    pub has_root: bool,
    /// A writer returned `deleted`: remove whatever is at the root path.
    pub deleted: bool,
    pub commit_message: Option<String>,
}

/// Read a `@root` tool's result. Every mistake here is the TOOL's, answered to
/// the model rather than failing the worker, as for [`writer_result`]. A writer
/// that has not failed must say exactly one of `root` and `deleted`, so one
/// that forgets its output can never delete its root.
pub fn root_result(result: &str, writer: bool) -> Result<RootResult, String> {
    caos(["get", result])?;
    let dir = Path::new(result);
    if !dir.is_dir() {
        return Err("a result must be a tree holding `stdout`, not a blob".to_string());
    }
    let blob = |name: &str| -> Result<Option<String>, String> {
        let file = dir.join(name);
        if !file.exists() {
            return Ok(None);
        }
        caos(["get", path(&file)])?;
        let bytes = fs::read(&file).map_err(|e| format!("reading {name}: {e}"))?;
        Ok(Some(String::from_utf8_lossy(&bytes).into_owned()))
    };
    let stdout =
        blob("stdout")?.ok_or("the result has no `stdout` entry — the text for the model")?;
    let failed = dir.join("failed").exists();
    let has_root = dir.join("root").exists();
    let deleted = dir.join("deleted").exists();
    if !writer && (has_root || deleted) {
        return Err(
            "the result holds `root` or `deleted`, but the tool does not declare @writer"
                .to_string(),
        );
    }
    if writer && !failed {
        match (has_root, deleted) {
            (true, true) => return Err("the result holds both `root` and `deleted`".to_string()),
            (false, false) => {
                return Err(
                    "the result holds neither `root` (the new object for its root path) \
                     nor `deleted`"
                        .to_string(),
                )
            }
            _ => {}
        }
    }
    Ok(RootResult {
        stdout,
        failed,
        has_root,
        deleted,
        commit_message: blob("commit-message")?,
    })
}

/// The text a model reads, cut to [`MAX_READ_BYTES`] by keeping the TAIL:
/// reports and diagnostics put the summary last.
pub fn keep_tail(text: &str) -> String {
    if text.len() <= MAX_READ_BYTES {
        return text.trim_end().to_string();
    }
    let mut cut = text.len() - MAX_READ_BYTES;
    while !text.is_char_boundary(cut) {
        cut += 1;
    }
    format!("[... truncated ...]\n{}", text[cut..].trim_end())
}

/// Bind a tree-tool call's inputs to the parameters the script declared,
/// returning the `--<name>=<value>` pairs for the curry. A missing required
/// arg, an undeclared one, or a non-scalar value is the model's mistake, so it
/// comes back as a ready-made `is_error` tool_result rather than a worker
/// error — the same contract `grep_precheck` uses.
/// `session` is the tree oid a PATH-valued argument resolves against, and
/// `None` for a caller that runs without one (the in-process history tools).
///
/// THE SESSION TREE, not the source tree the tool runs in. A `{tree}`
/// argument is how the model names a tree, and what it has to name one with is
/// a session-relative path — the same vocabulary as the tool's own path,
/// and the only one that can reach a tree OTHER than the one the tool runs in.
/// Resolving against the source tree instead silently rejects
/// `main/caos-tools/x` while accepting `caos-tools/x`, which is the opposite of
/// what the parameter's description promises.
///
/// An object parameter given an oid needs no tree either way; one given a path
/// and no tree is told exactly that, rather than resolving against a stand-in.
pub fn tree_tool_args(
    call: &Value,
    tool: &TreeTool,
    session: Option<&str>,
) -> Result<Vec<(String, Bound)>, Value> {
    let id = call["id"].as_str().unwrap_or("");
    let fail = |msg: String| Err(result_block(id, &msg, true));
    let empty = serde_json::Map::new();
    let input = call["input"].as_object().unwrap_or(&empty);
    for key in input.keys() {
        if !tool.args.iter().any(|a| &a.name == key) {
            let known: Vec<&str> = tool.args.iter().map(|a| a.name.as_str()).collect();
            return fail(format!(
                "{} takes no {key:?} argument (declared: {})",
                tool.name,
                if known.is_empty() {
                    "none".to_string()
                } else {
                    known.join(", ")
                }
            ));
        }
    }
    let mut out = Vec::new();
    for a in &tool.args {
        let value = match input.get(&a.name) {
            None | Some(Value::Null) => {
                if a.required {
                    return fail(format!("{} needs a {:?} argument", tool.name, a.name));
                }
                continue;
            }
            Some(Value::String(s)) => s.clone(),
            Some(v @ (Value::Number(_) | Value::Bool(_))) => v.to_string(),
            // An `{array}` parameter arrives as a list and is curried as one
            // NEWLINE-SEPARATED blob, because that is all an arg can be by the
            // time the script reads it. A lone string is accepted as a
            // one-element list rather than refused on a technicality.
            Some(Value::Array(items)) if a.ty == ArgType::Lines => {
                let mut lines = Vec::with_capacity(items.len());
                for item in items {
                    match item.as_str() {
                        Some(line) => lines.push(line.to_string()),
                        None => {
                            return fail(format!(
                                "every entry of {}'s {:?} must be a string",
                                tool.name, a.name
                            ))
                        }
                    }
                }
                lines.join("\n")
            }
            Some(_) => {
                let wanted = match a.ty {
                    ArgType::Text => "a string",
                    ArgType::Lines => "an array of strings",
                    ArgType::Tree => "a string naming a tree: a session path or a hash",
                    ArgType::Commit => "a string naming a commit: a hash",
                };
                return fail(format!("{}'s {:?} must be {wanted}", tool.name, a.name));
            }
        };
        // An OBJECT parameter names a tree or a commit; everything else is
        // bytes. Resolving here — not at bind time — is deliberate: the
        // binding happens in a later worker invocation, so the answer has to
        // be an oid rather than a `/cas` path.
        let bound = match a.ty.object() {
            None => Bound::Lit(value),
            Some(kind) => match resolve_object(&value, kind, session) {
                Ok(bound) => bound,
                Err(why) => {
                    return fail(format!("{}'s {:?}: {why}", tool.name, a.name));
                }
            },
        };
        out.push((a.name.clone(), bound));
    }
    Ok(out)
}

/// An oid, as git writes them: the only shape that cannot also be a path.
fn is_oid(value: &str) -> bool {
    matches!(value.len(), 40 | 64) && value.chars().all(|c| c.is_ascii_hexdigit())
}

/// Turn what the model wrote into the object a `{tree}` or `{commit}`
/// parameter promises, and CHECK ITS KIND.
///
/// A hex string of oid length is an oid; anything else is a
/// session-relative path, resolved the way a tool's own path is. The
/// heuristic is safe in the direction that matters: a path component of
/// exactly 40 or 64 hex characters would have to be deliberate.
///
/// A path cannot name a commit, because `caos resolve` traverses a gitlink to
/// the tree inside it — so `{commit}` takes an oid, and says so when it does
/// not get one.
pub fn resolve_object(
    value: &str,
    want: &str,
    session: Option<&str>,
) -> Result<Bound, String> {
    let materialized = fresh("arg-object");
    if is_oid(value) {
        caos(["get-hash", value, &materialized])
            .map_err(|_| format!("no object {value} — is the hash right, and pushed?"))?;
    } else if want == "commit" {
        // A path cannot name a commit in general, because `caos resolve` walks
        // THROUGH a code reference to the tree inside it. But the entry itself,
        // as stored, IS a commit, and a source tree is exactly a code
        // reference: `sources/repo/00-base-2` names the commit that was imported.
        // So a path is accepted when it names one, and nothing else.
        let not_a_commit = || {
            format!(
                "{value:?} is not a commit hash or the path of a source tree (a code \
                 reference in the session). A path to anything else names a tree, \
                 not a commit; use a hash such as one printed by log, show or diff"
            )
        };
        let Some(tree) = session else {
            return Err(not_a_commit());
        };
        let comps: Vec<&str> = value
            .trim()
            .trim_start_matches('/')
            .split('/')
            .filter(|c| !c.is_empty() && *c != ".")
            .collect();
        let Some((last, ancestors)) = comps.split_last() else {
            return Err(not_a_commit());
        };
        if comps.contains(&"..") {
            return Err(not_a_commit());
        }
        let parent = fresh("arg-parent");
        caos(["resolve", tree, &ancestors.join("/"), &parent])
            .map_err(|_| format!("no such path: {value}"))?;
        let entry = Path::new(&parent).join(last);
        if !entry.exists() {
            return Err(format!("no such path: {value}"));
        }
        if worker_common::cas_kind(path(&entry))? != "commit" {
            return Err(not_a_commit());
        }
        return Ok(Bound::Commit(worker_common::cas_hash(path(&entry))?));
    } else {
        let Some(tree) = session else {
            return Err(format!(
                "{value:?} is a path, and this tool runs without a tree to resolve \
                 one against. Pass a tree hash instead"
            ));
        };
        caos(["resolve", tree, value, &materialized])
            .map_err(|_| format!("no such path: {value}"))?;
    }
    let got = worker_common::cas_kind(&materialized)?;
    if got != want {
        return Err(format!("{value} is a {got}, not a {want}"));
    }
    let oid = worker_common::cas_hash(&materialized)?;
    Ok(match want {
        "commit" => Bound::Commit(oid),
        _ => Bound::Tree(oid),
    })
}

/// The tool_result block for a tree tool's result — a VALUE whose shape the
/// tool chose, rendered by `caos-cli run-tool`'s conventions: a tree with a
/// `report` shows the report (`is_error` when the tree carries a `failed`
/// marker beside it — the verdict is that file, never a word in the report;
/// SPEC, "CaosTools"); a plain blob shows its text; any other tree shows its
/// top-level listing.
pub fn tree_tool_result_block(id: &str, result: &str) -> Result<Value, String> {
    caos(["get", result])?;
    let p = Path::new(result);
    let (mut text, is_err) = if p.is_dir() {
        let report = p.join("report");
        if report.exists() {
            caos(["get", path(&report)])?;
            let text = fs::read_to_string(&report)
                .map_err(|e| format!("reading {}: {e}", report.display()))?;
            let marker = p.join("failed");
            (text, marker.exists() || marker.is_symlink())
        } else {
            let mut names: Vec<String> = fs::read_dir(p)
                .map_err(|e| format!("reading {}: {e}", p.display()))?
                .filter_map(|e| e.ok())
                .filter_map(|e| e.file_name().to_str().map(str::to_string))
                .collect();
            names.sort();
            (format!("result tree: {}", names.join(" ")), false)
        }
    } else {
        let bytes = fs::read(p).map_err(|e| format!("reading {}: {e}", p.display()))?;
        (String::from_utf8_lossy(&bytes).into_owned(), false)
    };
    if text.len() > MAX_READ_BYTES {
        // Keep the tail: reports and diagnostics put the summary last.
        let mut cut = text.len() - MAX_READ_BYTES;
        while !text.is_char_boundary(cut) {
            cut += 1;
        }
        text = format!("[... truncated ...]\n{}", &text[cut..]);
    }
    Ok(result_block(id, text.trim_end(), is_err))
}

/// Validate a grep call before its sub-run launches: the pattern must compile
/// and the scope must exist. Returns the scope's CAS path and its
/// source-tree-relative prefix (`""` for the root) — or, on a user mistake, the
/// ready-made `is_error` tool_result.
pub fn grep_precheck(call: &Value, ws: &str) -> Result<(String, String), Value> {
    let id = call["id"].as_str().unwrap_or("");
    let fail = |msg: String| Err(result_block(id, &msg, true));
    let Some(pattern) = call["input"]["pattern"].as_str() else {
        return fail("grep needs a string `pattern`".to_string());
    };
    if let Err(e) = regex::Regex::new(pattern) {
        return fail(format!("invalid pattern: {e}"));
    }
    let root = opt_hash(call, "root");
    let comps = match components_opt(call, "path") {
        Ok(c) => c,
        Err(User(msg)) => return fail(msg),
        Err(Infra(e)) => return fail(e),
    };
    // `resolve` handles all four cases: no root + no path is the source tree
    // root; a `root` hash roots the search at another revision's tree.
    match resolve(root.as_deref(), ws, &comps) {
        Ok(p) => Ok((p.to_string_lossy().into_owned(), comps.join("/"))),
        Err(User(msg)) => fail(msg),
        Err(Infra(e)) => fail(e),
    }
}

/// The tool_result block for a finished grep: walk the sparse result tree and
/// render classic `path:linenum:line` lines while they fit the transcript
/// budget; past it, count the remaining matching files and say how to narrow.
pub fn grep_result_block(id: &str, result: &str, scope: &str) -> Result<Value, String> {
    let _ = caos(["get", result]);
    let p = Path::new(result);

    // A file-scoped grep's result is the match blob itself.
    if p.is_file() {
        let text = fs::read_to_string(p).map_err(|e| format!("reading {result}: {e}"))?;
        if text.is_empty() {
            return Ok(result_block(id, "no matches", false));
        }
        let rendered: String = text.lines().map(|l| format!("{scope}:{l}\n")).collect();
        return Ok(result_block(id, rendered.trim_end(), false));
    }

    let mut render = GrepRender {
        out: String::new(),
        overflow_files: 0,
    };
    let prefix = if scope.is_empty() {
        String::new()
    } else {
        format!("{scope}/")
    };
    render.walk(p, &prefix)?;
    if render.out.is_empty() && render.overflow_files == 0 {
        return Ok(result_block(id, "no matches", false));
    }
    let mut text = render.out;
    if render.overflow_files > 0 {
        text += &format!(
            "\n[truncated — {} more matching file(s); narrow the pattern or grep a \
             subdirectory]",
            render.overflow_files
        );
    }
    Ok(result_block(id, text.trim_end(), false))
}

struct GrepRender {
    out: String,
    /// Matching files not rendered once the budget was hit.
    overflow_files: usize,
}

impl GrepRender {
    /// Depth-first over the sparse tree: files are match blobs (`linenum:line`
    /// per line), subtrees recurse. Past [`MAX_READ_BYTES`] of output, stop
    /// reading contents and just count matching files.
    fn walk(&mut self, dir: &Path, prefix: &str) -> Result<(), String> {
        let _ = caos(["get", path(dir)]);
        for child in entries(path(dir))? {
            let name = file_name(&child);
            if child.is_dir() {
                self.walk(&child, &format!("{prefix}{name}/"))?;
                continue;
            }
            if self.out.len() >= MAX_READ_BYTES {
                self.overflow_files += 1;
                continue;
            }
            let _ = caos(["get", path(&child)]);
            let text = fs::read_to_string(&child)
                .map_err(|e| format!("reading {}: {e}", child.display()))?;
            for line in text.lines() {
                self.out.push_str(&format!("{prefix}{name}:{line}\n"));
            }
        }
        Ok(())
    }
}

/// A tool call's failure mode: `User` becomes an `is_error` tool_result the
/// model reacts to; `Infra` fails the worker (CAS/transport trouble).
enum Fail {
    User(String),
    Infra(String),
}

use Fail::{Infra, User};

impl Fail {
    fn from_infra(e: String) -> Fail {
        Infra(e)
    }
}

/// Arguments the hook or an older client may add to any call; they are plumbing,
/// not the model's, so they are never a mistake to refuse.
const PLUMBING_ARGS: &[&str] = &[
    "source_tree",
    "caos_session",
    "caos_prompt_id",
    "caos_tool_use_id",
];

/// The refusal for a call to a file tool that carries an argument the tool does
/// not declare, in the words `run_tool` uses for a repository tool. Without it a
/// misspelled optional argument (`replace_all`) is silently ignored, and a
/// misspelled required one (`old_string`) is reported as MISSING, which sends
/// the model hunting for a value it already gave.
fn unknown_argument(call: &Value, name: &str) -> Option<String> {
    let help = match name {
        "read" => READ_HELP,
        "ls" => LS_HELP,
        "write" => WRITE_HELP,
        "edit" => EDIT_HELP,
        "copy" => COPY_HELP,
        "move" => MOVE_HELP,
        "remove" => REMOVE_HELP,
        _ => return None,
    };
    let tool = builtin_tool(name, help);
    let declared: Vec<&str> = tool.args.iter().map(|a| a.name.as_str()).collect();
    let input = call["input"].as_object()?;
    let key = input
        .keys()
        .find(|k| !declared.contains(&k.as_str()) && !PLUMBING_ARGS.contains(&k.as_str()))?;
    Some(format!(
        "{name} takes no {key:?} argument (declared: {})",
        declared.join(", ")
    ))
}

/// Execute one inline call against the source tree at CAS path `ws`. Returns the
/// tool_result block and, for a mutation, the new source tree CAS path.
pub fn execute(call: &Value, ws: &str) -> Result<(Value, Option<String>), String> {
    let id = call["id"].as_str().unwrap_or("");
    let name = call["name"].as_str().unwrap_or("");
    if let Some(refusal) = unknown_argument(call, name) {
        return Ok((result_block(id, &refusal, true), None));
    }
    let outcome = match name {
        "read" => read(call, ws).map(|text| (text, None)),
        "ls" => ls(call, ws).map(|text| (text, None)),
        "write" => write(call, ws).map(|(text, new_ws)| (text, Some(new_ws))),
        "edit" => edit(call, ws).map(|(text, new_ws)| (text, Some(new_ws))),
        "copy" => copy(call, ws).map(|(text, new_ws)| (text, Some(new_ws))),
        "move" => move_entry(call, ws).map(|(text, new_ws)| (text, Some(new_ws))),
        "remove" => remove(call, ws).map(|(text, new_ws)| (text, Some(new_ws))),
        other => Err(User(format!("unknown inline tool {other:?}"))),
    };
    match outcome {
        Ok((text, new_ws)) => Ok((result_block(id, &text, false), new_ws)),
        Err(User(msg)) => Ok((result_block(id, &msg, true), None)),
        Err(Infra(e)) => Err(e),
    }
}

// ---------------------------------------------------------------------------
// The four tools.
// ---------------------------------------------------------------------------

fn read(call: &Value, ws: &str) -> Result<String, Fail> {
    let root = opt_hash(call, "root");
    let comps = components_opt(call, "file-path")?;
    if root.is_none() && comps.is_empty() {
        return Err(User(
            "read needs a `file-path` (or a `root` blob hash to read directly)".to_string(),
        ));
    }
    let p = resolve(root.as_deref(), ws, &comps)?;
    if p.is_dir() {
        let what = if comps.is_empty() {
            "that root is a tree".to_string()
        } else {
            format!("{} is a directory", comps.join("/"))
        };
        return Err(User(format!("{what}; use ls")));
    }
    let bytes = fs::read(&p).map_err(|e| Infra(format!("reading {}: {e}", p.display())))?;
    bounded(&bytes, call)
}

/// Resolve `(root, path)` to a materialized node. `root` `None` reads the
/// current source tree `ws`; a `root` hash may name a TREE (navigate into
/// it), a COMMIT (navigate into its tree), or a BLOB (a leaf — valid only with
/// no `path`). This is the one place history reads root elsewhere; `read` and
/// `ls` share it, then each checks the node is the kind it wants.
fn resolve(root: Option<&str>, ws: &str, comps: &[String]) -> Result<PathBuf, Fail> {
    let hash = match root {
        Some(hash) => hash.to_string(),
        None => worker_common::cas_hash(ws).map_err(Infra)?,
    };
    let destination = fresh("resolved");
    let relative = comps.join("/");
    worker_common::note_command();
    let output = std::process::Command::new("caos")
        .args(["resolve", &hash, &relative, &destination])
        .output()
        .map_err(|e| Infra(format!("launching caos resolve: {e}")))?;
    if !output.status.success() {
        let stderr = String::from_utf8_lossy(&output.stderr);
        return Err(User(resolve_failure(
            root.is_some(),
            &relative,
            stderr.trim_end(),
        )));
    }
    Ok(PathBuf::from(destination))
}

/// What a failed lookup tells the model. A path missing from the session
/// tree is most often one that only EVALUATION produces — `caos-std/` is a
/// mount in the evaluated tree, never in the recorded one — and the raw
/// `caos resolve` exit status said none of that, so a model that tried
/// `read caos-std/README.md` had no way to learn `eval_path` was the answer.
/// The lookup stays a lookup: it names the tool that evaluates rather than
/// evaluating, since that can build.
fn resolve_failure(rooted: bool, relative: &str, stderr: &str) -> String {
    if !rooted && stderr.contains("no such path") {
        format!(
            "{relative} is not in the session tree. Check the path first: `ls` its \
             parent, and note an import lives where `caos-std/import-source` put it (e.g. \
             sources/<repo>/00-base). Only if an expression produces it (a mount \
             such as caos-std/ exists only in the evaluated tree) call eval_path with \
             that path or a parent of it, then pass the hash it prints as `root` with \
             the rest of the path."
        )
    } else {
        let reason = stderr.strip_prefix("caos: ").unwrap_or(stderr);
        format!("resolving {relative}: {reason}")
    }
}

/// An optional hash-valued input (`root`): trimmed, empty treated as absent.
fn opt_hash(call: &Value, key: &str) -> Option<String> {
    call["input"][key]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_string)
}

/// Apply `read`'s bounds to raw bytes: a line window when `offset`/`limit` is
/// set, else a head-truncation at [`MAX_READ_BYTES`].
/// Read an integer arg tolerantly — the model may send it as a JSON number or,
/// since the built-in tools' `@param`s are untyped strings, as a numeric
/// string. `None` when absent or unparseable.
fn num(call: &Value, key: &str) -> Option<u64> {
    let v = &call["input"][key];
    v.as_u64()
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

/// Read a boolean arg tolerantly — a JSON bool, or a `"true"`/`"1"`/`"yes"`
/// string. Anything else (including absent) is false.
fn flag(call: &Value, key: &str) -> bool {
    let v = &call["input"][key];
    v.as_bool()
        .or_else(|| v.as_str().map(|s| matches!(s.trim(), "true" | "1" | "yes")))
        .unwrap_or(false)
}

fn bounded(bytes: &[u8], call: &Value) -> Result<String, Fail> {
    let total = bytes.len();
    let text = String::from_utf8_lossy(bytes);
    let offset = num(call, "offset").map(|n| n.max(1) as usize);
    let limit = num(call, "limit").map(|n| n as usize);
    if offset.is_some() || limit.is_some() {
        let start = offset.unwrap_or(1) - 1;
        let lines: Vec<&str> = text.lines().collect();
        let end = limit.map_or(lines.len(), |l| (start + l).min(lines.len()));
        if start >= lines.len() {
            return Err(User(format!(
                "offset {} is past the end ({} lines)",
                start + 1,
                lines.len()
            )));
        }
        return Ok(lines[start..end].join("\n"));
    }
    if total > MAX_READ_BYTES {
        let cut = text
            .char_indices()
            .take_while(|(i, _)| *i < MAX_READ_BYTES)
            .count();
        let head: String = text.chars().take(cut).collect();
        return Ok(format!(
            "{head}\n[truncated: first {MAX_READ_BYTES} of {total} bytes — use offset/limit]"
        ));
    }
    Ok(text.into_owned())
}

fn ls(call: &Value, ws: &str) -> Result<String, Fail> {
    let root = opt_hash(call, "root");
    let comps = components_opt(call, "path")?;
    let dir = resolve(root.as_deref(), ws, &comps)?;
    if !dir.is_dir() {
        return Err(User(format!("{} is not a directory", dir.display())));
    }
    let children = entries(path(&dir)).map_err(Fail::from_infra)?;
    let mut lines: Vec<String> = children
        .iter()
        .map(|c| {
            let name = file_name(c);
            let directory = c.is_dir()
                || (!c.is_symlink()
                    && worker_common::cas_kind(path(c)).map_err(Infra)? == "commit");
            Ok(if directory { format!("{name}/") } else { name })
        })
        .collect::<Result<Vec<_>, Fail>>()?;
    let total = lines.len();
    if total > MAX_ENTRIES {
        lines.truncate(MAX_ENTRIES);
        lines.push(format!(
            "[truncated: first {MAX_ENTRIES} of {total} entries]"
        ));
    }
    if lines.is_empty() {
        return Ok("(empty directory)".to_string());
    }
    Ok(lines.join("\n"))
}

fn write(call: &Value, ws: &str) -> Result<(String, String), Fail> {
    let comps = components(call, "file-path")?;
    let content = call["input"]["content"]
        .as_str()
        .ok_or_else(|| User("write needs a string `content`".to_string()))?;
    let new_ws = rebuild(ws, &comps, content.as_bytes(), None)?;
    Ok((
        format!("wrote {} ({} bytes)", comps.join("/"), content.len()),
        new_ws,
    ))
}

fn edit(call: &Value, ws: &str) -> Result<(String, String), Fail> {
    let comps = components(call, "file-path")?;
    let old = call["input"]["old-string"]
        .as_str()
        .filter(|s| !s.is_empty())
        .ok_or_else(|| User("edit needs a non-empty `old-string`".to_string()))?;
    let new = call["input"]["new-string"]
        .as_str()
        .ok_or_else(|| User("edit needs a string `new-string`".to_string()))?;
    let replace_all = flag(call, "replace-all");

    let p = materialize(ws, &comps)?;
    if p.is_dir() {
        return Err(User(format!("{} is a directory", comps.join("/"))));
    }
    let bytes = fs::read(&p).map_err(|e| Infra(format!("reading {}: {e}", p.display())))?;
    let mode = fs::metadata(&p)
        .map(|m| m.permissions().mode())
        .map_err(|e| Infra(format!("stat {}: {e}", p.display())))?;
    let text = String::from_utf8(bytes).map_err(|_| {
        User(format!(
            "{} is not valid UTF-8; edit only text files",
            comps.join("/")
        ))
    })?;

    let count = text.matches(old).count();
    let replaced = match (count, replace_all) {
        (0, _) => {
            return Err(User(
                "old-string not found in the file (it must match exactly, including \
                 whitespace)"
                    .to_string(),
            ))
        }
        (n, false) if n > 1 => {
            return Err(User(format!(
                "old-string appears {n} times; include more surrounding context to make it \
                 unique, or set replace-all"
            )))
        }
        (_, true) => text.replace(old, new),
        (_, false) => text.replacen(old, new, 1),
    };
    let new_ws = rebuild(ws, &comps, replaced.as_bytes(), Some(mode))?;
    let n = if replace_all { count } else { 1 };
    Ok((
        format!(
            "edited {} ({n} replacement{})",
            comps.join("/"),
            if n == 1 { "" } else { "s" }
        ),
        new_ws,
    ))
}

/// `.caos` at the session root is protocol metadata, for the same reason
/// `write` and `edit` refuse it (see `execute_inline` in main.rs, which only
/// sees the one `file-path` argument and so cannot guard `from` and `to`).
fn reject_protocol(comps: &[String]) -> Result<(), Fail> {
    if comps.first().is_some_and(|c| c == ".caos") {
        return Err(User(
            ".caos is protocol metadata; use session commands to change it".to_string(),
        ));
    }
    Ok(())
}

fn copy(call: &Value, ws: &str) -> Result<(String, String), Fail> {
    let from = components(call, "from")?;
    let to = components(call, "to")?;
    reject_protocol(&to)?;
    let new_ws = copy_entry(ws, &from, &to)?;
    Ok((
        format!("copied {} to {}", from.join("/"), to.join("/")),
        new_ws,
    ))
}

fn move_entry(call: &Value, ws: &str) -> Result<(String, String), Fail> {
    let from = components(call, "from")?;
    let to = components(call, "to")?;
    reject_protocol(&from)?;
    reject_protocol(&to)?;
    if from == to {
        return Err(User(format!(
            "`from` and `to` are the same path: {}",
            from.join("/")
        )));
    }
    // A copy of a directory into itself is a fine thing (it copies what was
    // there), but a MOVE into itself would delete the only copy.
    if to.len() > from.len() && to[..from.len()] == from[..] {
        return Err(User(format!(
            "cannot move {} into itself ({})",
            from.join("/"),
            to.join("/")
        )));
    }
    let copied = copy_entry(ws, &from, &to)?;
    let new_ws = remove_entry(&copied, &from)?;
    Ok((
        format!("moved {} to {}", from.join("/"), to.join("/")),
        new_ws,
    ))
}

fn remove(call: &Value, ws: &str) -> Result<(String, String), Fail> {
    let comps = components(call, "file-path")?;
    reject_protocol(&comps)?;
    let new_ws = remove_entry(ws, &comps)?;
    Ok((format!("removed {}", comps.join("/")), new_ws))
}

/// Put the entry at `from` at `to`, creating missing parent directories, and
/// refusing an existing `to`.
///
/// THE ENTRY IS LINKED, NOT READ. `from` resolves to an object in /cas and the
/// scratch tree gets a link to it, which `caos put` records by hash -- the same
/// way `rebuild` carries every untouched sibling. So nothing under `from` is
/// fetched however large it is, and a source tree (a commit) arrives as the
/// same commit: there is no "preserve history" switch because there is no
/// copy of bytes to lose it in. The path TO `to` is materialized as `rebuild`
/// does, which is what restores a source tree boundary when `to` lies inside
/// one.
fn copy_entry(ws: &str, from: &[String], to: &[String]) -> Result<String, Fail> {
    // THE ENTRY ITSELF, NOT WHAT `resolve` MAKES OF IT. Resolving `from` walks
    // THROUGH a source tree (a commit entry) to its code tree, and a link to
    // that would copy the files but not the commit: the copy would not be a
    // source tree, and `log`, `diff` and `caos-std/publish-source` would not know it.
    // The child of the parent directory is the entry as stored -- which is
    // also how `ls` tells a commit from a directory.
    resolve(None, ws, from)?; // a path that is not there is the model's mistake
    let parent = resolve(None, ws, &from[..from.len() - 1])?;
    let source = parent.join(&from[from.len() - 1]);
    match resolve(None, ws, to) {
        Ok(_) => {
            return Err(User(format!(
                "{} already exists; remove it first or choose another destination",
                to.join("/")
            )))
        }
        Err(Infra(e)) => return Err(Infra(e)),
        Err(User(_)) => {} // not there: the case this wants
    }
    let work = scratch(&fresh_name("inline")).map_err(Infra)?;
    let relative = to.join("/");
    worker_common::files::materialize(ws, &work, std::slice::from_ref(&relative)).map_err(Infra)?;
    let mut ancestor = work.clone();
    for component in &to[..to.len() - 1] {
        ancestor.push(component);
        if ancestor.is_symlink() {
            return Err(User(
                "copy/move cannot follow a symlink; use bash to replace it explicitly".into(),
            ));
        }
    }
    let target = work.join(&relative);
    fs::create_dir_all(target.parent().unwrap())
        .map_err(|e| User(format!("cannot create the parents of {relative}: {e}")))?;
    worker_common::link(&source, target).map_err(Infra)?;
    let out = fresh("files-inline");
    caos(["put", path(&work), &out]).map_err(Infra)?;
    Ok(out)
}

/// Drop the entry at `comps`, and everything under it, from the tree.
///
/// The way TO the entry is materialized and the entry itself is not: asking
/// for a name that cannot exist beside it makes every directory above it real
/// (so a source tree boundary is restored by `caos put`) while the entry stays
/// a link, which is then removed without ever having been fetched.
fn remove_entry(ws: &str, comps: &[String]) -> Result<String, Fail> {
    resolve(None, ws, comps)?; // a path that is not there is the model's mistake, not a no-op
    let work = scratch(&fresh_name("inline")).map_err(Infra)?;
    let mut probe: Vec<String> = comps[..comps.len() - 1].to_vec();
    probe.push(".caos-remove-probe".to_string());
    worker_common::files::materialize(ws, &work, &[probe.join("/")]).map_err(Infra)?;
    let mut ancestor = work.clone();
    for component in &comps[..comps.len() - 1] {
        ancestor.push(component);
        if ancestor.is_symlink() {
            return Err(User(
                "remove cannot follow a symlink; use bash to replace it explicitly".into(),
            ));
        }
    }
    let target = work.join(comps.join("/"));
    let is_dir = fs::symlink_metadata(&target)
        .map_err(|e| User(format!("{} cannot be removed: {e}", comps.join("/"))))?
        .is_dir();
    let removal = if is_dir {
        fs::remove_dir_all(&target)
    } else {
        fs::remove_file(&target)
    };
    removal.map_err(|e| Infra(format!("removing {}: {e}", target.display())))?;
    let out = fresh("files-inline");
    caos(["put", path(&work), &out]).map_err(Infra)?;
    Ok(out)
}

// ---------------------------------------------------------------------------
// SourceTree plumbing.
// ---------------------------------------------------------------------------

/// Like [`components`] but for an OPTIONAL path: anything that names no
/// component — absent, blank, `/`, `.` — is the ROOT, not a parse failure.
///
/// **`.` is the case that matters**, because nothing sends it deliberately:
/// `normalize_inline_call` substitutes it when an `ls` names no path at all. So
/// routing it through [`components`] made the two shapes that have no path to
/// name fail with "`path` names no path: \".\"" — `ls` at the session root,
/// and `ls` of a `root` hash, which is every build product, since a product
/// exists at no path in any tree.
fn components_opt(call: &Value, key: &str) -> Result<Vec<String>, Fail> {
    match call["input"][key].as_str() {
        None => Ok(Vec::new()),
        Some(raw) => {
            let comps = split_path(raw);
            reject_parent(&comps)?;
            Ok(comps)
        }
    }
}

/// Validate and split a REQUIRED source-tree-relative path argument. A leading
/// `/` is tolerated (treated as the source tree root); `..` and the reserved
/// `.caos` are refused.
fn components(call: &Value, key: &str) -> Result<Vec<String>, Fail> {
    let raw = call["input"][key]
        .as_str()
        .ok_or_else(|| User(format!("missing string `{key}`")))?;
    let comps = split_path(raw);
    if comps.is_empty() {
        return Err(User(format!("`{key}` names no path: {raw:?}")));
    }
    reject_parent(&comps)?;
    Ok(comps)
}

/// A path argument's components: a leading `/` is tolerated, and empty and `.`
/// segments drop out. Whether an empty result is an error is the CALLER's
/// question — the two callers above answer it differently.
fn split_path(raw: &str) -> Vec<String> {
    raw.trim()
        .trim_start_matches('/')
        .split('/')
        .filter(|c| !c.is_empty() && *c != ".")
        .map(str::to_string)
        .collect()
}

fn reject_parent(comps: &[String]) -> Result<(), Fail> {
    if comps.iter().any(|c| c == "..") {
        return Err(User("`..` is not allowed in source tree paths".to_string()));
    }
    Ok(())
}

/// Walk `comps` down from the source tree root, materializing each level (`caos
/// get` — a no-op when already fetched, hence the ignored result) and
/// returning the leaf path. Missing entries and file-as-directory are user
/// errors.
fn materialize(ws: &str, comps: &[String]) -> Result<PathBuf, Fail> {
    resolve(None, ws, comps)
}

/// Rebuild the source tree with `comps` holding `content` (mode `mode`, default
/// 0644): at each level every untouched entry is symlinked (staging resolves
/// links by recorded hash — nothing else materializes) and the target
/// component is descended into or written. Returns the new source tree CAS path.
fn rebuild(ws: &str, comps: &[String], content: &[u8], mode: Option<u32>) -> Result<String, Fail> {
    let work = scratch(&fresh_name("inline")).map_err(Infra)?;
    let relative = comps.join("/");
    worker_common::files::materialize(ws, &work, std::slice::from_ref(&relative)).map_err(Infra)?;
    let target = work.join(&relative);
    let mut ancestor = work.clone();
    for component in comps {
        ancestor.push(component);
        if ancestor.is_symlink() {
            return Err(User(
                "write/edit cannot follow a symlink; use bash to replace it explicitly".into(),
            ));
        }
    }
    fs::create_dir_all(target.parent().unwrap()).map_err(|e| Infra(e.to_string()))?;
    fs::write(&target, content).map_err(|e| Infra(e.to_string()))?;
    if let Some(mode) = mode {
        fs::set_permissions(&target, fs::Permissions::from_mode(mode))
            .map_err(|e| Infra(e.to_string()))?;
    }
    let out = fresh("files-inline");
    caos(["put", path(&work), &out]).map_err(Infra)?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    /// A help this test expects to parse.
    fn parse_help_ok(ctx: &str, text: &str) -> Help {
        parse_help(ctx, text).unwrap_or_else(|error| panic!("{error}"))
    }

    #[test]
    fn every_builtin_help_parses() {
        // `builtin_tool` panics on a defect, so building them all is the test.
        assert!(!declarations().is_empty());
        let _ = grep_declaration();
    }

    use super::*;

    #[test]
    fn a_path_missing_from_the_session_names_eval_path() {
        let m = resolve_failure(
            false,
            "caos-std/README.md",
            "caos: no such path: caos-std/README.md",
        );
        assert!(m.starts_with("caos-std/README.md is not in the session tree"));
        assert!(m.contains("eval_path"), "{m}");
        assert!(m.contains("`root`"), "{m}");
    }

    #[test]
    fn other_resolve_failures_carry_the_reason() {
        // With an explicit root the model already holds a hash, so pointing it
        // at eval_path would be noise: it gets the plain reason instead.
        let rooted = resolve_failure(true, "a/b", "caos: no such path: a/b");
        assert_eq!(rooted, "resolving a/b: no such path: a/b");
        let broken = resolve_failure(false, "a", "caos: \"a\" traverses a non-directory");
        assert_eq!(broken, "resolving a: \"a\" traverses a non-directory");
    }

    #[test]
    fn parse_help_splits_description_and_params() {
        let help = "Print one test's record.\n\
                    A second description line.\n\
                    @param hash The record hash.\n\
                    @param [log] Which inner-stack log.";
        let h = parse_help_ok("t", help);
        assert_eq!(h.doc, "Print one test's record. A second description line.");
        assert!(!h.writer, "a tool is read-only unless it says otherwise");
        assert_eq!(h.args.len(), 2);
        assert_eq!(h.args[0].name, "hash");
        assert!(h.args[0].required);
        assert_eq!(h.args[0].doc, "The record hash.");
        assert_eq!(h.args[1].name, "log");
        assert!(!h.args[1].required);
    }

    #[test]
    fn removed_tags_are_ignored_and_no_params() {
        // `@in`, `@git`, `@scope` and `@call` are gone (design/tool-contract.md,
        // "Tags"): reported, and they add neither a flag nor a parameter.
        for (tag, instead) in [
            ("@in", "declare @root"),
            ("@git", "gitlink"),
            ("@scope src", "source tree"),
            ("@call", "@request-id"),
        ] {
            let error = parse_help("t", &format!("Just a description.\n{tag}"))
                .err()
                .unwrap_or_else(|| panic!("{tag} was accepted"));
            assert!(error.contains("was removed"), "{error}");
            assert!(error.contains(instead), "names the replacement: {error}");
        }
        assert!(REMOVED_TAGS.iter().any(|(tag, _)| *tag == "in"));

        // Empty help → empty description (the caller placeholders it) and no args.
        let h = parse_help_ok("t", "");
        assert!(h.doc.is_empty());
        assert!(h.args.is_empty());
        assert!(!h.writer);
    }

    #[test]
    fn object_types_are_strings_to_the_model_and_survive_a_tail_call() {
        let h = parse_help_ok(
            "t",
            "Test a tree.\n@param {tree} src The tree to test.\n\
             @param {commit} [against] What to compare with.",
        );
        assert_eq!(h.args[0].ty, ArgType::Tree);
        assert_eq!(h.args[1].ty, ArgType::Commit);

        // A tree or a commit is a STRING to the model: it names one. The naming
        // rule rides in the description, which is all the model can see.
        let d = tree_tool_declaration(&TreeTool::new("t", h));
        assert_eq!(d["input_schema"]["properties"]["src"]["type"], "string");
        let doc = d["input_schema"]["properties"]["src"]["description"]
            .as_str()
            .unwrap();
        assert!(doc.contains("The tree to test."), "keeps the author's text");
        assert!(doc.contains("session-relative path"), "says how to name one");
        let doc = d["input_schema"]["properties"]["against"]["description"]
            .as_str()
            .unwrap();
        assert!(doc.contains("commit hash"), "a commit takes a hash: {doc}");

        // An oid is recognized by SHAPE, which is the only thing a path cannot
        // also be. Both git hash widths count.
        assert!(is_oid(&"a".repeat(40)));
        assert!(is_oid(&"0".repeat(64)));
        assert!(!is_oid(&"a".repeat(39)));
        assert!(!is_oid("feature/01-change/src"));
        assert!(!is_oid(&"g".repeat(40)), "not hex");

        // A literal and a tree bind straight from the oid; a commit binds by
        // PATH, which is what preserves its kind without a new `Arg` variant.
        assert!(matches!(
            Bound::Lit("x".into()).ready().unwrap().arg(),
            Arg::Lit("x")
        ));
        assert!(matches!(
            Bound::Tree("abc".into()).ready().unwrap().arg(),
            Arg::Hash("abc")
        ));
        assert!(matches!(
            ReadyArg::Path("/cas/x".into()).arg(),
            Arg::Path("/cas/x")
        ));
    }

    #[test]
    fn a_tool_without_root_reads_only_its_arguments() {
        // Nothing binds the tree for it, so it is not in the cache key of a tool
        // whose whole input is its arguments.
        let reader = TreeTool::new(
            "caos-test-result",
            parse_help_ok("t", "Print a record.\n@param hash The hash."),
        );
        assert_eq!(reader.args.len(), 1);
        let text = describe(&reader, "std/caos-test-result");
        assert!(text.contains("Does not read the tree"), "{text}");
    }

    #[test]
    fn a_declared_type_reaches_the_schema_and_the_binding() {
        let h = parse_help_ok(
            "t",
            "Run a command.\n@param cmd The command.\n\
             @param {array} [paths] Paths to materialize.\n\
             @param {string} [cwd] Working directory.",
        );
        assert_eq!(h.args.len(), 3);
        // Bare is a string; `{string}` is the same thing said out loud.
        assert_eq!(h.args[0].ty, ArgType::Text);
        assert_eq!(h.args[2].ty, ArgType::Text);
        assert_eq!(h.args[1].ty, ArgType::Lines);
        assert_eq!(h.args[1].name, "paths");
        assert!(!h.args[1].required, "the bracket still marks it optional");
        assert_eq!(h.args[1].doc, "Paths to materialize.");

        let tool = TreeTool::new("bash", h);
        let d = tree_tool_declaration(&tool);
        assert_eq!(d["input_schema"]["properties"]["cmd"]["type"], "string");
        assert_eq!(d["input_schema"]["properties"]["paths"]["type"], "array");
        assert_eq!(
            d["input_schema"]["properties"]["paths"]["items"]["type"],
            "string"
        );
        assert_eq!(d["input_schema"]["required"], json!(["cmd"]));

        // An array binds as ONE newline-separated blob -- all an arg can be by
        // the time a script reads it -- and a lone string is one element.
        let call = json!({"id":"c","input":{"cmd":"ls","paths":["a","b/c"]}});
        let bound = tree_tool_args(&call, &tool, None).expect("array accepted");
        let lines = Bound::Lit("a\nb/c".to_string());
        assert!(bound.contains(&("paths".to_string(), lines)));
        let call = json!({"id":"c","input":{"cmd":"ls","paths":"solo"}});
        let bound = tree_tool_args(&call, &tool, None).expect("lone string accepted");
        assert!(bound.contains(&("paths".to_string(), Bound::Lit("solo".to_string()))));

        // A non-string entry is the model's mistake, named as such.
        let call = json!({"id":"c","input":{"cmd":"ls","paths":[1]}});
        let block = tree_tool_args(&call, &tool, None).expect_err("number refused");
        assert_eq!(block["is_error"], true);

        // An UNKNOWN type fails the whole tag rather than defaulting to a
        // string: silently narrowing an array parameter removes a capability.
        let error = parse_help("t", "d\n@param {nope} x The x.").err().unwrap();
        assert!(error.contains("unusable @param"), "{error}");
    }

    #[test]
    fn writer_is_opt_in_and_independent_of_root() {
        let h = parse_help_ok("t", "Merges a branch in.\n@writer");
        assert!(h.writer);
        assert!(!h.root);
        assert_eq!(h.doc, "Merges a branch in.");

        // Both tags, in either order, and the description still stops at the
        // first one.
        let h = parse_help_ok("t", "Walks history and edits.\n@writer\n@root");
        assert!(h.writer && h.root);
        assert_eq!(h.doc, "Walks history and edits.");
        let h = parse_help_ok("t", "d\n@root\n@writer");
        assert!(h.writer && h.root);
    }

    #[test]
    fn root_is_a_required_first_parameter() {
        let h = parse_help_ok("t", "Edits a file.\n@param text The text.\n@writer\n@root");
        assert!(h.root && h.writer);
        let tool = TreeTool::new("t", h);
        assert_eq!(tool.args[0].name, ROOT);
        assert!(tool.args[0].required);
        assert_eq!(tool.args.len(), 2, "no `in` is offered");
        let described = describe(&tool, "caos-std/t");
        assert!(described.contains("`root` parameter"), "{described}");
    }

    #[test]
    fn request_id_is_an_optional_parameter_offered_once() {
        let h = parse_help_ok("t", "Talks to GitHub.\n@param path The path.\n@request-id");
        assert!(h.request_id);
        let tool = TreeTool::new("t", h);
        let offered: Vec<_> = tool.args.iter().filter(|a| a.name == REQUEST_ID).collect();
        assert_eq!(offered.len(), 1);
        assert!(!offered[0].required);
        // A tool that already declared it by hand is not offered it twice.
        let h = parse_help_ok("t", "d\n@param [request-id] Its own words.\n@request-id");
        let tool = TreeTool::new("t", h);
        assert_eq!(tool.args.len(), 1);
        assert_eq!(tool.args[0].doc, "Its own words.");
        assert!(!parse_help_ok("t", "d\n@param path The path.").request_id);
    }

    #[test]
    fn a_tag_this_parser_cannot_act_on_is_never_absorbed() {
        // A misspelled `@writer` must not leave a writer silently read-only:
        // the proposal would be discarded as a value and the edit would just
        // not happen. It FAILS the tool, naming the tag, and every other
        // defect in the same help is named in the same error.
        let error = parse_help("t", "A tool.\n@wrter\n@param x The x.\n@nope")
            .err()
            .expect("a misspelled tag fails the tool");
        assert!(error.starts_with("t: bad help: "), "{error}");
        assert!(error.contains("unknown block tag @wrter"), "{error}");
        assert!(
            error.contains("unknown block tag @nope"),
            "all defects: {error}"
        );

        // `@params x` is NOT `@param` with `s x` after it — that once minted an
        // arg named `s` and silently lost the real one.
        let error = parse_help("t", "d\n@params hash The hash.").err().unwrap();
        assert!(error.contains("@params"), "{error}");

        // A malformed `@op` is a defect too, not an operation-less tool.
        assert!(parse_help("t", "d\n@op two words").is_err());

        // An `@` inside prose is not a tag. Both of these appear in help and
        // commit text today.
        let h = parse_help_ok("t", "Mail caos@caos or see github.com@evil.example");
        assert_eq!(h.doc, "Mail caos@caos or see github.com@evil.example");
    }

    #[test]
    fn parse_help_refuses_reserved_and_malformed_params() {
        // `salt` is reserved; `Bad` is not a lowercase name → both refused,
        // in one error, rather than skipped behind the model's back.
        let error = parse_help("t", "d\n@param salt nope\n@param Bad nope\n@param ok yes")
            .err()
            .unwrap();
        assert!(
            error.contains("salt nope") && error.contains("Bad nope"),
            "{error}"
        );
        assert!(!error.contains("ok yes"), "{error}");
    }

    #[test]
    fn expr_help_reads_the_here_string_the_value_line_names() {
        let expr = "# a comment\n\
                    HELP=<<END\n\
                    A tool.\n\
                    @param x The x.\n\
                    END\n\
                    curry --base:@=DEEP-DEPS/bash --worker1:@=worker.sh --help=$HELP\n";
        assert_eq!(expr_help(expr).as_deref(), Some("A tool.\n@param x The x."));
    }

    #[test]
    fn expr_help_takes_a_literal_and_reports_none() {
        assert_eq!(
            expr_help("curry --base:@=DEEP-DEPS/bash --help=terse\n").as_deref(),
            Some("terse")
        );
        // A directory whose expression binds no help is not a tool.
        assert_eq!(expr_help("run --base:@=DEEP-DEPS/bash --in:@=.\n"), None);
        // A `$VAR` naming no here-string is not help either.
        assert_eq!(expr_help("curry --base:@=x --help=$NOPE\n"), None);
    }

    #[test]
    fn tool_help_is_read_from_the_expression_not_built() {
        // The help a `tool_help` describes is the expression's own text: a
        // compiled tool's `run --base:@=DEEP-DEPS/rustc` line is never
        // dispatched to learn what it takes.
        let expr = "HELP=<<END\nBuild and greet.\n@param word The word.\n@writer\n@root\nEND\n\
                    STEP=run --base:@=DEEP-DEPS/rustc --src:@=.\n\
                    curry --base=$STEP --help=$HELP\n";
        let tool = tool_from_expr("main/caos-tools/greet", expr)
            .unwrap()
            .expect("a literal help is a tool");
        assert!(tool.writer && tool.root);
        let text = describe(&tool, "main/caos-tools/greet");
        assert!(text.contains("Build and greet."), "{text}");
        assert!(text.contains("word (required)"), "{text}");

        // No literal help: not answerable by reading, so the caller evaluates.
        assert!(tool_from_expr("x", "curry --base:@=DEEP-DEPS/bash\n")
            .unwrap()
            .is_none());

        // A defective help is the answer, not a reason to go build the tool.
        let error = tool_from_expr(
            "x",
            "HELP=<<END\nd\n@wrtier\nEND\ncurry --base:@=b --help=$HELP\n",
        )
        .err()
        .expect("a misspelled tag fails");
        assert!(error.contains("@wrtier"), "{error}");
    }

    #[test]
    fn describe_renders_the_help_a_model_reads() {
        let tool = TreeTool::new(
            "hello",
            parse_help_ok(
                "t",
                "Say hello from the tree.\n@param word The word to echo.\n\
                 @param [suffix] An optional suffix.",
            ),
        );
        let text = describe(&tool, "main/caos-tools/hello");
        // Read-only is STATED, not left to an absent line.
        assert!(text.contains("Read-only"));
        assert!(text.starts_with("main/caos-tools/hello\n"));
        assert!(text.contains("Say hello from the tree."));
        // Requiredness is stated in words, not a JSON `required` array: this is
        // read by a model, and a schema dump is the registry we stopped keeping.
        assert!(text.contains("word (required) — The word to echo."));
        assert!(text.contains("suffix (optional) — An optional suffix."));

        // No `@param` means the source tree IS the input, and saying so is the
        // whole answer — an empty parameter list reads like a missing one.
        let bare = TreeTool::new("t", parse_help_ok("t", "Test everything."));
        let text = describe(&bare, "main/caos-tools/t");
        assert!(text.contains("Parameters: none."));

        // A writer says so, in the one place a model is guaranteed to look.
        let w = TreeTool::new("m", parse_help_ok("t", "Merge a branch.\n@writer"));
        let text = describe(&w, "main/caos-tools/m");
        assert!(text.contains("Writes:"));
        assert!(!text.contains("Read-only"));
    }

    #[test]
    fn read_and_ls_are_inline_and_declared() {
        // Routed in-process (no sub-run). A repository tool cannot shadow them:
        // it is named by path, never by name.
        for t in ["read", "ls", "copy", "move", "remove"] {
            assert!(is_inline(t));
            assert!(declarations().iter().any(|d| d["name"] == t));
        }
        assert!(!is_inline("tool_help"));
        assert!(declarations().iter().any(|d| d["name"] == "tool_help"));
        // read-oid is gone — folded into `read` via `root`.
        assert!(!is_inline("read-oid"));
        assert!(!declarations().iter().any(|d| d["name"] == "read-oid"));
        // read's file-path is no longer required (a blob `root` reads with none).
        let read = declarations()
            .into_iter()
            .find(|d| d["name"] == "read")
            .unwrap();
        assert!(read["input_schema"].get("required").is_none());
    }

    /// The message of a refusal the model is meant to read. These guards run
    /// before anything touches /cas, so `ws` is never looked at.
    fn refused(result: Result<(String, String), Fail>) -> String {
        match result {
            Err(User(message)) => message,
            Err(Infra(message)) => panic!("expected a user error, got infra: {message}"),
            Ok((text, _)) => panic!("expected a refusal, got: {text}"),
        }
    }

    #[test]
    fn copy_and_move_refuse_what_cannot_work_before_touching_the_tree() {
        let call = |from: &str, to: &str| json!({"input": {"from": from, "to": to}});

        // The protocol directory is refused as a destination of a copy and as
        // either end of a move; `execute_inline` only sees `file-path`.
        let m = refused(copy(&call("main/a", ".caos/a"), "ws"));
        assert!(m.contains(".caos is protocol metadata"), "{m}");
        let m = refused(move_entry(&call("main/a", ".caos/a"), "ws"));
        assert!(m.contains(".caos is protocol metadata"), "{m}");
        let m = refused(move_entry(&call(".caos/a", "main/a"), "ws"));
        assert!(m.contains(".caos is protocol metadata"), "{m}");

        // A move onto itself, however the path is spelled, would delete it.
        let m = refused(move_entry(&call("main/a", "/main/./a"), "ws"));
        assert!(m.contains("same path"), "{m}");

        // A move into itself would delete the only copy.
        let m = refused(move_entry(&call("main/dir", "main/dir/inner"), "ws"));
        assert!(m.contains("into itself"), "{m}");
        let m = refused(move_entry(&call("main/dir", "main/dir/a/b/c"), "ws"));
        assert!(m.contains("into itself"), "{m}");

        // Missing and malformed arguments are the model's mistake, named.
        assert!(refused(copy(&json!({"input": {"to": "main/a"}}), "ws")).contains("`from`"));
        assert!(refused(copy(&json!({"input": {"from": "main/a"}}), "ws")).contains("`to`"));
        assert!(refused(move_entry(&call("main/a", ".."), "ws")).contains(".."));
        assert!(refused(copy(&call("main/../a", "main/b"), "ws")).contains(".."));
        assert!(refused(copy(&call("", "main/b"), "ws")).contains("names no path"));
    }

    #[test]
    fn a_file_tool_refuses_an_argument_it_does_not_declare() {
        // `old_string` for `old-string` used to reach `edit`, which said
        // "needs a non-empty `old-string`" about a value the model had sent.
        let call = json!({"id": "t", "name": "edit",
            "input": {"file-path": "a", "old_string": "x", "new-string": "y"}});
        let (block, new_ws) = execute(&call, "ws").unwrap();
        assert!(new_ws.is_none());
        assert_eq!(block["is_error"], json!(true));
        let text = block["content"][0]["text"].as_str().unwrap();
        assert!(text.contains("edit takes no \"old_string\" argument"), "{text}");
        assert!(text.contains("declared: file-path, old-string, new-string, replace-all"), "{text}");
        // Plumbing the hook adds is not the model's mistake.
        let plumbing = json!({"name": "read",
            "input": {"file-path": "a", "caos_session": "s", "source_tree": "main"}});
        assert!(unknown_argument(&plumbing, "read").is_none());
        // A tool that is not a file tool is not this check's business.
        assert!(unknown_argument(&json!({"input": {"x": 1}}), "run_tool").is_none());
    }

    #[test]
    fn remove_refuses_the_protocol_directory_and_bad_paths() {
        let call = |p: &str| json!({"input": {"file-path": p}});
        for p in [".caos", ".caos/x", "/.caos/conflicts"] {
            let m = refused(remove(&call(p), "ws"));
            assert!(m.contains(".caos is protocol metadata"), "{p}: {m}");
        }
        assert!(refused(remove(&json!({"input": {}}), "ws")).contains("`file-path`"));
        assert!(refused(remove(&call("."), "ws")).contains("names no path"));
        assert!(refused(remove(&call("main/../.."), "ws")).contains(".."));
    }

    #[test]
    fn the_direct_tools_are_declared_with_the_arguments_the_worker_reads() {
        let find = |name: &str| {
            declarations()
                .into_iter()
                .find(|d| d["name"] == name)
                .unwrap_or_else(|| panic!("{name} is not declared"))
        };
        for (name, required) in [
            ("copy", json!(["from", "to"])),
            ("move", json!(["from", "to"])),
            ("remove", json!(["file-path"])),
        ] {
            let d = find(name);
            assert_eq!(d["input_schema"]["required"], required, "{name}");
            let props = d["input_schema"]["properties"].as_object().unwrap();
            // No `paths` and no commit message: the commit comes from the tool
            // name, as for write and edit.
            assert!(!props.contains_key("paths"), "{name}");
            assert!(!props.contains_key("message"), "{name}");
            assert!(props.keys().all(|k| required.as_array().unwrap().contains(&json!(k))));
        }
    }

    #[test]
    fn a_dot_path_is_the_root_rather_than_a_parse_failure() {
        // `.` is EVERY `ls` of a root hash, because `normalize_inline_call`
        // substitutes it when an `ls` names no path -- and a build product is
        // reached only by hash, since it exists at no path in any tree. It used
        // to be rejected with "`path` names no path".
        // `Fail` is deliberately not `Debug` (it carries a message for the
        // model, not for a panic), so these read through `ok()`.
        for blank in [".", "", "  ", "/", "./", "././", "/."] {
            let call = json!({"input": {"path": blank}});
            assert_eq!(
                components_opt(&call, "path").ok(),
                Some(Vec::new()),
                "{blank:?} should be the root"
            );
        }
        assert_eq!(
            components_opt(&json!({"input": {}}), "path").ok(),
            Some(Vec::new())
        );
        // A REQUIRED path stays required: `write` cannot target a root.
        assert!(components(&json!({"input": {"path": "."}}), "path").is_err());
        assert_eq!(
            components(&json!({"input": {"path": "/a/./b"}}), "path").ok(),
            Some(vec!["a".to_string(), "b".to_string()])
        );
        // `..` is refused whichever way in.
        let up = json!({"input": {"path": "a/../b"}});
        assert!(components_opt(&up, "path").is_err());
        assert!(components(&up, "path").is_err());
    }

    #[test]
    fn eval_path_is_declared_with_both_arguments_optional() {
        // Not inline: a worker cannot evaluate, so the answer comes from a
        // server-side walk the step tail-calls.
        assert!(!is_inline(EVAL_PATH));
        let declared = declarations()
            .into_iter()
            .find(|d| d["name"] == EVAL_PATH)
            .expect("eval_path is offered");
        // Nothing is required: no path is the root, and no root is the
        // session tree.
        assert!(declared["input_schema"].get("required").is_none());
        for param in ["path", "root"] {
            assert!(declared["input_schema"]["properties"][param]["type"] == "string");
        }
    }

    #[test]
    fn eval_path_report_names_the_kind_and_where_the_hash_goes() {
        let tree = eval_path_report("tree", "c0ffee");
        assert!(tree.starts_with("tree c0ffee\n"));
        assert!(tree.contains("root=c0ffee"));
        // A blob has nothing to list and no file within it.
        let blob = eval_path_report("blob", "dec0de");
        assert!(blob.starts_with("blob dec0de\n"));
        assert!(blob.contains("no file-path"));
    }

    #[test]
    fn arg_lines_parse() {
        let required = parse_arg("hash The record hash.").unwrap();
        assert_eq!(required.name, "hash");
        assert_eq!(required.doc, "The record hash.");
        assert!(required.required);

        let optional = parse_arg("[log] Which log.").unwrap();
        assert_eq!(optional.name, "log");
        assert!(!optional.required);

        // A name with no description is still a usable parameter.
        assert_eq!(parse_arg("bare").unwrap().name, "bare");

        // Rejected: an arg the interpreter already binds (curry errors on a
        // rebind), and anything that isn't a plain lower-case flag name.
        assert!(parse_arg("salt The salt.").is_none());
        assert!(parse_arg("worker1 The script.").is_none());
        assert!(parse_arg("Hash The record hash.").is_none());
        assert!(parse_arg("--hash The record hash.").is_none());
        assert!(parse_arg("").is_none());
    }

    #[test]
    fn declaration_matches_the_declared_args() {
        let tool = TreeTool {
            name: "test-result".to_string(),
            doc: "Print a record.".to_string(),
            args: vec![
                TreeArg {
                    name: "hash".to_string(),
                    doc: "The record hash.".to_string(),
                    required: true,
                    ty: ArgType::Text,
                },
                TreeArg {
                    name: "log".to_string(),
                    doc: "Which log.".to_string(),
                    required: false,
                    ty: ArgType::Text,
                },
            ],
            writer: false,
            request_id: false,
            root: false,
            op: None,
        };
        let d = tree_tool_declaration(&tool);
        assert_eq!(d["input_schema"]["properties"]["hash"]["type"], "string");
        assert_eq!(
            d["input_schema"]["properties"]["log"]["description"],
            "Which log."
        );
        // Only the required ones are listed, so an optional arg can be omitted.
        assert_eq!(d["input_schema"]["required"], json!(["hash"]));

        // No @param tags: an empty properties object and NO `required` key —
        // an empty required array is not valid JSON Schema for the API.
        let bare = TreeTool {
            name: "build".to_string(),
            doc: "Build.".to_string(),
            args: Vec::new(),
            writer: false,
            request_id: false,
            root: false,
            op: None,
        };
        let d = tree_tool_declaration(&bare);
        assert_eq!(
            d["input_schema"],
            json!({"type": "object", "properties": {}})
        );
    }

    #[test]
    fn bad_calls_become_is_error_results() {
        let tool = TreeTool {
            name: "echo-arg".to_string(),
            doc: String::new(),
            args: vec![
                TreeArg {
                    name: "word".to_string(),
                    doc: String::new(),
                    required: true,
                    ty: ArgType::Text,
                },
                TreeArg {
                    name: "suffix".to_string(),
                    doc: String::new(),
                    required: false,
                    ty: ArgType::Text,
                },
            ],
            writer: false,
            request_id: false,
            root: false,
            op: None,
        };
        let call = |input: Value| json!({"id": "toolu_01", "name": "echo-arg", "input": input});

        let lit = |value: &str| Bound::Lit(value.to_string());
        let bound = tree_tool_args(&call(json!({"word": "banana"})), &tool, None).unwrap();
        assert_eq!(bound, vec![("word".to_string(), lit("banana"))]);

        // Scalars are stringified, since a `{string}` arg reaches the script as
        // a blob.
        let bound =
            tree_tool_args(&call(json!({"word": 7, "suffix": true})), &tool, None).unwrap();
        assert_eq!(
            bound,
            vec![
                ("word".to_string(), lit("7")),
                ("suffix".to_string(), lit("true"))
            ]
        );

        for bad in [
            json!({}),                             // required arg missing
            json!({"word": "x", "color": "red"}), // undeclared arg
            json!({"word": ["banana"]}),           // non-scalar value
        ] {
            let block = tree_tool_args(&call(bad), &tool, None).unwrap_err();
            assert_eq!(block["is_error"], true);
            assert_eq!(block["tool_use_id"], "toolu_01");
        }
    }
}
