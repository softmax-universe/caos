//! Recording a Claude Code session as an ordinary CAOS session.
//!
//! Claude Code drives the model; CAOS keeps the durable log. Every hook Claude
//! Code fires arrives here as one JSON object on stdin, so the whole surface is
//! a single `caos mcp hook` command and `.claude/settings.json` needs no shell
//! at all — no `jq`, no quoting, none of the constructs CLAUDE.md catalogs as
//! this tree's most reliable source of bugs. The payload names its own event
//! (`hook_event_name`), so one command serves every hook.
//!
//! The session these events build is an ordinary one: the same head ref,
//! the same append-only spine, the same transitions `caos tui` already replays
//! (design/chat.md). Its id is derived from the Claude Code session id rather
//! than stored in a side table, so there is no local state to lose or corrupt:
//! the ref is the whole record.
//!
//! NOTHING HERE READS A CHECKOUT. A process knows the server it talks to (from
//! the global `caos-cli --server=<url> mcp ...`), the step that runs tools
//! (`--llm-step:@@=<locator>`) and, for a session's first prompt, where its
//! content comes from (`--base:@@=<locator>`); the rest is a request to the
//! server. A harness that wants uncommitted files in a session commits and
//! pushes them first, and names the commit.
//!
//! AND THE TOOLS ARE ORDINARY TOOLS. Nothing here implements one. A call is
//! one request to the server: `llm-step` in its tools-only mode, given the call,
//! declares it as the model's own and runs it exactly as it runs a call in a
//! turn it drives itself, and answers with what the tool said — so `caos mcp`
//! offers whatever that step offers, and a tool reads one way wherever a model
//! meets it.
//!
//! What Claude Code keeps is the MODEL. It chose the call and will read the
//! result; the request a prompt admits is claimed by the step in the same
//! write, because the turn is already running by the time the hook fires.

mod diag;
mod fork;
mod serve;
mod session_base;

use std::io::Read;

use serde_json::{json, Value};

use caos::HttpTransport;
use caos_world::mcp::session_id_for;
use session_protocol::v3::oid::Oid;
use session_protocol::v3::refs;

use crate::{session_ref, TurnOptions, LLM_STEP_ARG};

/// Claude Code names an MCP tool `mcp__<server>__<tool>`. Only calls to our own
/// server get a session injected; everything else this hook sees is left
/// exactly as the model wrote it.
const TOOL_PREFIX: &str = "mcp__caos__";

/// The model a recorded prompt and closing message name. Claude Code chooses the model and
/// does not tell a hook which, so naming the harness is the honest answer --
/// better than a plausible-looking model string nothing verified.
const CLAUDE_CODE_MODEL: &str = "claude-code";

/// What a `caos mcp` process is told, by its arguments: where the server is,
/// which step runs the tools, and where a new session's content comes from.
#[derive(Clone, Debug, Default)]
pub struct Config {
    /// The global `caos-cli --server=<url>` ahead of `mcp`
    /// ([`caos::server_override`]); nothing else names it.
    server: Option<String>,
    /// The `--llm-step:@@=<locator>` argument, verbatim.
    step: Option<String>,
    /// `--base:@@=<locator>`: the content a new session starts with.
    base: Option<String>,
    /// `--max-result-chars=<n>`: sent to the server with every call, which keeps a
    /// longer tool text in the session and answers with a preview. Absent
    /// means the server's default (50000); 0 for no limit.
    max_result_chars: Option<usize>,
    /// `--agents-md`: give the model the session's own `AGENTS.md` when the
    /// first prompt creates it. Claude Code stands in a checkout of the client
    /// repo and reads it there, so only a harness that does not (Hermes) asks.
    agents_md: bool,
}

impl Config {
    fn parse(args: &[String]) -> Result<(Self, Vec<&str>), String> {
        let mut config = Config {
            server: caos::server_override().map(String::from),
            ..Config::default()
        };
        let mut turn = TurnOptions::default();
        let mut rest = Vec::new();
        for argument in args {
            if argument.starts_with("--secret-readers=") {
                // Read by `secret_store::reader_keys`, before any command runs.
            } else if let Some(count) = argument.strip_prefix("--max-result-chars=") {
                config.max_result_chars = Some(count.parse().map_err(|_| {
                    format!("--max-result-chars must be a non-negative integer, not {count:?}")
                })?);
            } else if argument == "--agents-md" {
                config.agents_md = true;
            } else if argument == "--server" || argument.starts_with("--server=") {
                return Err(format!(
                    "{argument}: the server is a global flag, named before the command: \
                     `caos-cli --server=<url> mcp ...`"
                ));
            } else if let Some(locator) = argument.strip_prefix("--base:@@=") {
                config.base = Some(locator.to_string());
            } else if argument.starts_with("--base=") || argument.starts_with("--base:") {
                return Err(format!(
                    "{argument}: a session's content is named by locator, \
                     `--base:@@=<git locator>`, and the commit it names is pushed first"
                ));
            } else if !turn.take_image_arg(argument) {
                rest.push(argument.as_str());
            }
        }
        config.step = turn.llm_step;
        Ok((config, rest))
    }

    /// The server this process talks to.
    fn server(&self) -> Result<String, String> {
        self.server.clone().ok_or_else(|| {
            "no caos server: pass it before the command, `caos-cli --server=<url> mcp ...`"
                .to_string()
        })
    }
}

/// `--llm-step:@@=<locator>` names the step that runs this session's tools,
/// exactly as `tui` and `chat` take it. It has to be a locator (or a hash): a
/// path names a file in a checkout, and nothing here has one.
pub fn cli_mcp(args: &[String]) -> Result<(), String> {
    let (config, rest) = Config::parse(args)?;
    match rest.first().copied() {
        Some("hook") => {
            // The calling/main thread exits only after hook() has logged the
            // worker's final result and reported the failure.
            if hook(&config)? == HookOutcome::Block {
                use std::io::Write;
                let _ = std::io::stdout().flush();
                let _ = std::io::stderr().flush();
                std::process::exit(2);
            }
            Ok(())
        }
        Some("diag") => diag::cli(&rest[1..]),
        Some("serve") => serve::serve(config),
        _ => Err(usage()),
    }
}

fn usage() -> String {
    format!(
        "usage:\n  \
         caos --server=<url> mcp hook    (reads one Claude Code hook payload on stdin)\n  \
         caos --server=<url> mcp serve   (workspace tool server; JSON-RPC on stdio)\n\n\
         Both need the server, as the global --server=<url> before `mcp`, and name the \
         step that runs this session's tools:\n  \
         {}\n\
         and the hook takes `--base:@@=<git locator>` for what a new session starts from, \
         and `--agents-md` to answer the prompt that creates it with the session's \
         AGENTS.md as additionalContext.\n\
         `serve` takes `--max-result-chars=<n>`: a tool result longer than that is kept in \
         the session and answered with a preview (default 50000; 0 for no limit).",
        crate::missing_image_arg(LLM_STEP_ARG)
    )
}

/// A request to run the step, ready to send: where, with what parameters, and
/// presenting which secrets.
struct StepRequest {
    server: String,
    params: Vec<(String, String)>,
    secrets: caos::Secrets,
}

impl StepRequest {
    fn params(&self) -> Vec<(&str, &str)> {
        self.params
            .iter()
            .map(|(name, value)| (name.as_str(), value.as_str()))
            .collect()
    }
}

/// The request that runs the step on a session, ready to send: the server,
/// the parameters (`params` are the step's own arguments for this call -- a tool
/// call, a recorded event -- and the step and the session are added), and
/// the secrets to present.
///
/// EVERYTHING a tool call or a hook does to a session goes through here, so
/// that is the whole of the client's part: nothing is read from disk, written, or
/// pushed first.
fn step_request(config: &Config, id: &str, params: &[(&str, &str)]) -> Result<StepRequest, String> {
    let server = config.server()?;
    let secrets = caos::Secrets::current().for_session(id);
    // REACHABLE FIRST, in front of everything below. Resolving the step talks
    // to the server, and in a cloud session that server is reached through a
    // tunnel whose far end, when gone, accepts and swallows: the wait is
    // unbounded, and this is the path a HOOK takes. A `UserPromptSubmit` hook
    // that never returns takes the session's prompt with it, which presents as
    // Claude Code hanging on the first thing you type, with nothing saying why.
    wait_server_reachable(&server)?;
    let step = step_image(config, &server, &secrets)?;
    let mut all: Vec<(String, String)> = vec![
        ("base:hash".to_string(), step),
        ("session".to_string(), id.to_string()),
    ];
    all.extend(
        params
            .iter()
            .map(|(name, value)| (name.to_string(), value.to_string())),
    );
    let salt = std::env::var("CAOS_SALT").unwrap_or_default();
    if !salt.is_empty() {
        all.push(("salt".to_string(), salt));
    }
    Ok(StepRequest {
        server,
        params: all,
        secrets,
    })
}

/// Run the step on a session and wait: the result's `(kind, hash)`.
fn run_step(
    config: &Config,
    id: &str,
    params: &[(&str, &str)],
) -> Result<(String, String), String> {
    let request = step_request(config, id, params)?;
    let all = request.params();
    caos::eval_line_request(&request.server, "run", &all, &request.secrets)
}

/// The step, resolved by the server from its locator.
///
/// A path (`--llm-step:@=std/llm-step`) names a file in a checkout, and a
/// process with no checkout cannot answer it: it is refused by name rather than
/// resolved against whatever directory the harness happened to start in.
fn step_image(config: &Config, server: &str, secrets: &caos::Secrets) -> Result<String, String> {
    if config
        .step
        .as_deref()
        .is_some_and(|argument| argument.starts_with(&format!("--{LLM_STEP_ARG}:@=")))
    {
        return Err(format!(
            "--{LLM_STEP_ARG}:@=<path> names a file in a checkout, and `caos mcp` reads none; \
             name the step by locator: --{LLM_STEP_ARG}:@@=git+https://…?rev=<sha>&dir=std/{LLM_STEP_ARG}"
        ));
    }
    crate::resolve_image_arg(
        &HttpTransport::new(server),
        config.step.as_deref(),
        LLM_STEP_ARG,
        secrets,
        None,
    )
}

/// Wait, bounded, for the caos server to answer -- the hook's counterpart to
/// the serve resolver's retry loop.
///
/// The budget is a compromise between the two ways this hurts. Too short and
/// the first prompt races tunnel bringup and loses (the bug this exists for);
/// too long and a genuinely-down server hangs the prompt, since a
/// `UserPromptSubmit` hook blocks the turn until it returns. Each attempt is
/// `check_server_reachable`'s own 5s round trip, so `HOOK_REACH_ATTEMPTS`
/// probes plus the interstitial sleeps is the ceiling -- ~35s, which outlasts
/// tunnel bringup. The common case returns on the first probe.
///
/// THE HOOK'S OWN TIMEOUT IS SET, in `shared/settings.json`, because Claude
/// Code's 60s default is not enough over iroh: this wait plus the first
/// prompt's content fetch exceeded it in a cloud session, and a killed hook
/// lets the prompt through with no session and no reason given.
const HOOK_REACH_ATTEMPTS: u32 = 6;
const HOOK_REACH_INTERVAL: std::time::Duration = std::time::Duration::from_secs(1);

pub(super) fn wait_server_reachable(server: &str) -> Result<(), String> {
    let mut last = caos::check_server_reachable(server);
    let mut attempt = 1;
    while last.is_err() && attempt < HOOK_REACH_ATTEMPTS {
        std::thread::sleep(HOOK_REACH_INTERVAL);
        last = caos::check_server_reachable(server);
        attempt += 1;
    }
    last
}

/// Dispatch one hook payload. An event we do not record is not an error: Claude
/// Code fires many, and a settings file that routes extra ones here should keep
/// working rather than failing a turn.
///
/// A prompt with no server to record into is refused outright (exit 2): the
/// diagnostics go first (stderr and the diag journal), because exit 2 is the
/// one status with which Claude Code shows the reason, and a session that runs
/// on with nothing recorded is worse than one that stops. The same holds for a
/// prompt the server failed to record, and every failure is bounded in time and
/// reported where the person sees it ([`report_failure`]).
#[derive(Debug, PartialEq, Eq)]
enum HookOutcome {
    Continue,
    Block,
}

fn hook(config: &Config) -> Result<HookOutcome, String> {
    let mut input = String::new();
    std::io::stdin()
        .read_to_string(&mut input)
        .map_err(|error| format!("reading hook payload: {error}"))?;
    let payload: Value =
        serde_json::from_str(&input).map_err(|error| format!("parsing hook payload: {error}"))?;
    let event = string_field(&payload, "hook_event_name")?;
    if !matches!(
        event,
        "UserPromptSubmit" | "PreToolUse" | "Stop" | "StopFailure"
    ) {
        return Ok(HookOutcome::Continue);
    }
    // Logged at the START too, so a hook killed mid-run (its process gone before
    // the end line) is distinguishable from one that never fired.
    debug_log_hook("start", event, &payload, None);
    let started = std::time::Instant::now();
    let session = string_field(&payload, "session_id")?;
    let result = if event == "UserPromptSubmit" && config.server().is_err() {
        config.server().map(|_| ())
    } else {
        run_bounded(config, &payload, event, HOOK_BUDGET)
    };
    debug_log_hook("end", event, &payload, Some((started.elapsed(), &result)));
    match result {
        Ok(()) => Ok(HookOutcome::Continue),
        Err(error) => report_failure(event, &payload, session, &error),
    }
}

/// How long a hook may take before it gives up and says so. Shorter than the
/// 300s `timeout` `integrations/claude-code/shared/settings.json` gives the
/// hooks that talk to the server, so the hook always outlives its own budget and
/// reports why: a hook that Claude Code kills lets the prompt through and says
/// nothing. It cannot be much shorter: a session's first prompt (a fork, or a
/// cold content fetch over iroh) has taken over 60s.
const HOOK_BUDGET: std::time::Duration = std::time::Duration::from_secs(240);

/// Run one hook event on a thread and wait for it, at most `budget`.
///
/// The work is a chain of server requests, several with no timeout of their
/// own (`eval_line_request` waits for the step), so the bound is on the whole
/// event rather than on any one request. On timeout the thread is abandoned:
/// the caller reports the failure and the process exits with it.
fn run_bounded(
    config: &Config,
    payload: &Value,
    event: &str,
    budget: std::time::Duration,
) -> Result<(), String> {
    let config = config.clone();
    let payload = payload.clone();
    let event = event.to_string();
    bounded(budget, move || match event.as_str() {
        "UserPromptSubmit" => on_user_prompt(&config, &payload),
        "PreToolUse" => on_pre_tool_use(&payload),
        "Stop" => on_stop(&config, &payload),
        _ => on_stop_failure(&config, &payload),
    })
}

/// `work` on a thread, its answer if it comes within `budget`, else an error.
fn bounded(
    budget: std::time::Duration,
    work: impl FnOnce() -> Result<(), String> + Send + 'static,
) -> Result<(), String> {
    let (sender, receiver) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let _ = sender.send(work());
    });
    match receiver.recv_timeout(budget) {
        Ok(result) => result,
        Err(std::sync::mpsc::RecvTimeoutError::Timeout) => Err(format!(
            "the caos server did not finish recording within {}s",
            budget.as_secs()
        )),
        Err(std::sync::mpsc::RecvTimeoutError::Disconnected) => {
            Err("the hook's worker stopped without an answer (it panicked)".to_string())
        }
    }
}

/// Make a failed hook VISIBLE. Claude Code shows a hook's reason only for exit 2
/// (or in a `systemMessage`); any other failure is a bare "hook error" at
/// most, and for `UserPromptSubmit` nothing at all, so a session whose
/// recording broke ran on for hours with every turn missing from caos and no
/// one told why.
///
/// - `UserPromptSubmit`: refused, exit 2, as for a session with no server: a
///   prompt caos did not record is a session running on with nothing behind
///   it. The person sees the reason and can send the prompt again.
/// - `Stop` / `StopFailure`: a `systemMessage` with the reason, exit 0. Exit 2
///   on `Stop` would force the turn to continue.
/// - `PreToolUse`: unchanged; its failure is the tool call's.
///
/// Every one goes to the diag journal first, so `help` can show it later.
fn report_failure(
    event: &str,
    payload: &Value,
    session: &str,
    error: &str,
) -> Result<HookOutcome, String> {
    if event == "PreToolUse" {
        return Err(error.to_string());
    }
    diag::emit(&diag::Context {
        event,
        source: payload.get("source").and_then(Value::as_str),
        session: Some(session),
        reason: Some(error),
    });
    if event == "UserPromptSubmit" {
        eprintln!(
            "caos: this prompt was NOT recorded, so it was not sent: {error}\n\
             Send it again once caos answers. If it keeps failing, this session can no longer \
             record: fork its last recorded head into a new session."
        );
        return Ok(HookOutcome::Block);
    }
    announce(&format!(
        "caos did NOT record the end of this turn: {error}"
    ))
    .map(|_| HookOutcome::Continue)
}

/// The hook debug log, when `CAOS_CC_HOOK_LOG` names one -- OFF by default.
///
/// The hooks are the one part of this that runs in a process nobody watches:
/// Claude Code spawns them and keeps only a pass/fail. So when a session's
/// session is unexpectedly absent, or its first turn is slow, set this to a
/// path and every hook writes a start line, an end line (session, elapsed,
/// ok/ERR) and its `record_prompt` phase timings. `None` -- unset -- makes all
/// of `debug_log_hook`/`cc_timing` no-ops, so production writes nothing.
fn hook_log_path() -> Option<std::path::PathBuf> {
    match std::env::var("CAOS_CC_HOOK_LOG") {
        Ok(path) if !path.is_empty() => Some(std::path::PathBuf::from(path)),
        _ => None,
    }
}

/// Append one line to the hook debug log, if it is enabled.
fn append_hook_log(line: &str) {
    let Some(path) = hook_log_path() else {
        return;
    };
    use std::io::Write as _;
    if let Ok(mut file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(path)
    {
        let _ = file.write_all(line.as_bytes());
    }
}

/// One indented `timing <phase> <secs>` line under the hook's own, so a slow or
/// wedged hook shows which of `record_prompt`'s phases owns the time (or, by the
/// missing line, hangs). No-op unless the log is enabled.
fn cc_timing(phase: &str, elapsed: std::time::Duration) {
    append_hook_log(&format!("  timing {phase} {:.2}s\n", elapsed.as_secs_f64()));
}

/// A start/end line per hook invocation. The start line, logged before the work,
/// distinguishes a hook killed mid-run (start, no end) from one that never fired.
fn debug_log_hook(
    phase: &str,
    event: &str,
    payload: &Value,
    done: Option<(std::time::Duration, &Result<(), String>)>,
) {
    if hook_log_path().is_none() {
        return;
    }
    let session = payload
        .get("session_id")
        .and_then(Value::as_str)
        .unwrap_or("?");
    let prompt_len = payload
        .get("prompt")
        .and_then(Value::as_str)
        .map(str::len)
        .unwrap_or(0);
    let tail = match done {
        None => String::new(),
        Some((elapsed, Ok(()))) => format!(" {:.1}s ok", elapsed.as_secs_f64()),
        Some((elapsed, Err(error))) => {
            format!(
                " {:.1}s ERR {}",
                elapsed.as_secs_f64(),
                error.replace('\n', " ")
            )
        }
    };
    append_hook_log(&format!(
        "{phase} {event} session={session} prompt_len={prompt_len}{tail}\n"
    ));
}
/// EXIT 2, the one status with which Claude Code blocks a prompt and shows the
/// hook's stderr. Any other failure lets the prompt through and drops the
/// reason, and for a failed fork or resume that is a session running on with
/// no session behind it: the model, following the command's text, calls a
/// tool that answers `no session ... to record into`, and the actual
/// refusal (not the head, not on this server) is never seen by anyone.
fn refuse_prompt(error: &str) -> String {
    format!("this Claude Code session is NOT attached to that caos session: {error}. Nothing was recorded; fix the command and send it again.")
}

/// The user's prompt, and the only event allowed to create the session:
/// the first prompt of a session establishes its base and fallback title
/// exactly as the TUI's first message does.
fn on_user_prompt(config: &Config, payload: &Value) -> Result<(), String> {
    let prompt = string_field(payload, "prompt")?;
    if prompt.trim().is_empty() {
        return Ok(());
    }
    // `/fork-caos-session <hash>` makes the caos session this Claude Code session records
    // into, as a fork of that commit. The step does it with the first prompt, and
    // does nothing once the Claude Code session has its caos session.
    //
    // A refusal exits 2, the one status with which Claude Code blocks the prompt
    // and shows the reason: a Claude Code session that ran on would have no caos session
    // behind it, and a tool call would fail with a reason nobody sees.
    let from = match fork::parse_command(prompt) {
        Ok(from) => from,
        Err(error) => return Err(refuse_prompt(&error)),
    };
    let id = recorded_session(payload)?;
    let readers = crate::secret_store::reader_summary();
    let recorded = match record_prompt(
        config,
        &id,
        prompt,
        from.as_ref(),
        &hook_message_id(payload)?,
    ) {
        Ok(recorded) => recorded,
        Err(error) if from.is_some() => return Err(refuse_prompt(&error)),
        Err(error) => return Err(error),
    };
    let trace = session_trace_ticket(&id)?;
    let text = match (recorded.status.as_str(), &from) {
        ("forked", Some(from)) => format!(
            "caos session ref {} forked from {from}; {readers}; trace {trace}",
            session_ref(&id)?
        ),
        ("created", _) => format!(
            "caos session ref {}; {readers}; trace {trace} (caos-cli watch {trace})",
            session_ref(&id)?
        ),
        _ => return Ok(()),
    };
    let mut message = json!({ "systemMessage": text });
    if config.agents_md {
        if let Some(context) = agents_md(config, &recorded.head)? {
            message["hookSpecificOutput"] = json!({
                "hookEventName": "UserPromptSubmit",
                "additionalContext": context,
            });
        }
    }
    println!(
        "{}",
        serde_json::to_string(&message)
            .map_err(|error| format!("encoding hook response: {error}"))?
    );
    Ok(())
}

/// The trace ticket of the caos session `id`: the root its tool calls are
/// listed under, which `caos-cli watch` follows. The server records under the
/// same oid (`compute::session_trace_root`), both hashing
/// `caos_world::session_trace_material`, so naming it needs no round trip.
fn session_trace_ticket(id: &str) -> Result<String, String> {
    gix::objs::compute_hash(
        gix::hash::Kind::Sha1,
        gix::objs::Kind::Blob,
        &caos_world::session_trace_material(id),
    )
    .map(|oid| oid.to_string())
    .map_err(|error| format!("hashing the session trace ticket: {error}"))
}

/// The `AGENTS.md` at the root of the session `head`, introduced for the
/// model; `None` when the session has none. Bounded as `llm-step` bounds a
/// source tree's (`std/llm-step/src/source_trees.rs`).
fn agents_md(config: &Config, head: &str) -> Result<Option<String>, String> {
    let transport = HttpTransport::new(&config.server()?);
    let object = |oid: &str| caos::Transport::get_object(&transport, oid);
    let (kind, bytes) = object(head)?;
    if kind != "commit" {
        return Err(format!("session head {head} is a {kind}, not a commit"));
    }
    let commit = gix::objs::CommitRef::from_bytes(&bytes, gix::hash::Kind::Sha1)
        .map_err(|error| format!("invalid commit {head}: {error}"))?;
    let tree = commit.tree().to_string();
    let (_, bytes) = object(&tree)?;
    let entries = gix::objs::TreeRef::from_bytes(&bytes, gix::hash::Kind::Sha1)
        .map_err(|error| format!("malformed tree {tree}: {error}"))?;
    let Some(entry) = entries
        .entries
        .iter()
        .find(|entry| entry.filename == "AGENTS.md" && entry.mode.is_blob())
    else {
        return Ok(None);
    };
    let (_, bytes) = object(&entry.oid.to_string())?;
    let text: String = String::from_utf8_lossy(&bytes)
        .chars()
        .take(64_000)
        .collect();
    Ok(Some(format!(
        "The session's AGENTS.md, its instructions for this Claude Code session:\n\n{text}"
    )))
}

/// What the step answered to a recorded event: which of its outcomes it was
/// (`created`, `forked`, `recorded`, `nothing`) and the head it left.
struct Recorded {
    status: String,
    head: String,
}

/// Send one event to the step (`llm-step --record=<kind>`) and read its answer.
///
/// A hook is one request: the step makes the transitions on the server, so this
/// process needs no checkout of the session, writes nothing, and a repeated
/// event (a retried hook) names the message id it already recorded and writes
/// nothing twice.
fn record_event(
    config: &Config,
    id: &str,
    kind: &str,
    extra: &[(&str, &str)],
    message_id: &str,
) -> Result<Recorded, String> {
    let username = username()?;
    let mut params = vec![
        ("record", kind),
        ("message-id", message_id),
        ("actor", username.as_str()),
    ];
    params.extend_from_slice(extra);
    let (answer, tree) = run_step(config, id, &params)?;
    if answer != "tree" {
        return Err(format!("the step answered a {answer}, not a record"));
    }
    let files = caos::tree_blobs(&HttpTransport::new(&config.server()?), &tree)?;
    let text = |file: &str| {
        files
            .get(file)
            .map(|bytes| String::from_utf8_lossy(bytes).trim().to_string())
            .ok_or_else(|| format!("the step's answer {tree} has no {file}"))
    };
    Ok(Recorded {
        status: text("status")?,
        head: text("head")?,
    })
}

/// Content-address the complete hook payload, including event/session and any
/// harness event identity. Sort keys recursively so JSON key order is immaterial.
/// Two truly identical payloads cannot be distinguished without a harness event id.
fn hook_message_id(payload: &Value) -> Result<String, String> {
    fn canonical(value: &Value) -> Value {
        match value {
            Value::Object(object) => {
                let sorted: std::collections::BTreeMap<_, _> = object
                    .iter()
                    .map(|(key, value)| (key.clone(), canonical(value)))
                    .collect();
                Value::Object(sorted.into_iter().collect())
            }
            Value::Array(values) => Value::Array(values.iter().map(canonical).collect()),
            other => other.clone(),
        }
    }
    let bytes = serde_json::to_vec(&json!(["caos-hook-v1", canonical(payload)]))
        .map_err(|error| format!("encoding hook identity: {error}"))?;
    // A message id is a session-protocol client key: exactly 32 lowercase hex
    // (validate_client_key), so keep the first 128 bits of the digest.
    let mut id = gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, &bytes)
        .map(|oid| oid.to_string())
        .map_err(|error| format!("hashing hook identity: {error}"))?;
    id.truncate(32);
    Ok(id)
}

fn username() -> Result<String, String> {
    Ok(crate::ambient_username(std::env::var("USER"))?.unwrap_or_else(|| "user".to_string()))
}

/// Record a user's prompt, creating the caos session on the Claude Code session's first one;
/// the step's status says what happened (`created`, `forked`, `recorded`, ...).
///
/// The step appends the message and nothing else: a session keeps no turn
/// state, so there is no request to open before Claude Code's calls are
/// recorded.
///
/// A NEW session needs where it starts from, which the step cannot find for
/// itself: `from`, the commit it forks, and the locator naming its content. With
/// `from` alone the fork keeps its source's content; with both, the content
/// commit is merged into the fork, which is how a Claude Code session picks a caos session
/// up on a newer client repo. Both go with every prompt and the step uses them
/// only when the session does not exist yet.
fn record_prompt(
    config: &Config,
    id: &str,
    prompt: &str,
    from: Option<&Oid>,
    message_id: &str,
) -> Result<Recorded, String> {
    let mut extra = vec![("text", prompt), ("model", CLAUDE_CODE_MODEL)];
    let from = from.map(|from| from.to_string());
    let content = session_base::content_locator(config.base.as_deref(), prompt);
    // Both go: a root is seeded from the content, a fork merges it into the
    // forked session (`std/llm-step/src/record.rs`). The step imports the
    // commit the locator names, so the hook resolves nothing.
    if let Some(from) = &from {
        extra.push(("from", from));
    }
    if let Some(content) = &content {
        extra.push(("content-locator", content));
    }
    let phase = std::time::Instant::now();
    let recorded = record_event(config, id, "prompt", &extra, message_id)?;
    cc_timing("record", phase.elapsed());
    Ok(recorded)
}

/// Tell a caos workspace tool which session it is working in.
///
/// The tool server is spawned once per session and is otherwise stateless, so
/// this is the only thing that attributes a call to a session. Both values
/// are declared in every tool's schema rather than smuggled in, so the model's
/// own call stays schema-valid and this hook only fills in values the tool
/// already accepted.
///
/// No `permissionDecision` is emitted. Injection and permission are separate
/// concerns: allowing these tools without a prompt is a choice for
/// `permissions.allow`, not something a hook should decide on the user's behalf
/// just because it happened to be in the call path.
fn on_pre_tool_use(payload: &Value) -> Result<(), String> {
    let tool = string_field(payload, "tool_name")?;
    if !tool.starts_with(TOOL_PREFIX) {
        return Ok(());
    }
    let session = string_field(payload, "session_id")?;
    let mut input = payload
        .get("tool_input")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let Some(object) = input.as_object_mut() else {
        return Err(format!("{tool} was called with a non-object tool_input"));
    };
    object.insert("caos_session".to_string(), json!(session));
    if let Some(id) = payload.get("tool_use_id").and_then(Value::as_str) {
        object.insert("caos_tool_use_id".to_string(), json!(id));
    }
    // The prompt this call belongs to. The session keys a call by its id
    // alone and records no turn, so the server strips it with the other
    // injected values.
    if let Some(prompt) = payload.get("prompt_id").and_then(Value::as_str) {
        object.insert("caos_prompt_id".to_string(), json!(prompt));
    }
    let response = json!({
        "hookSpecificOutput": {
            "hookEventName": "PreToolUse",
            "updatedInput": input,
        }
    });
    println!(
        "{}",
        serde_json::to_string(&response)
            .map_err(|error| format!("encoding hook response: {error}"))?
    );
    Ok(())
}

/// The caos session a hook payload's Claude Code session records into.
fn recorded_session(payload: &Value) -> Result<String, String> {
    session_id_for(
        string_field(payload, "session_id")?,
        refs::validate_session_id,
    )
}

fn string_field<'a>(payload: &'a Value, key: &str) -> Result<&'a str, String> {
    payload
        .get(key)
        .and_then(Value::as_str)
        .ok_or_else(|| format!("hook payload has no string {key}"))
}

/// The assistant's closing message. A call still running in the background is
/// unaffected: its result is recorded whenever it arrives.
fn on_stop(config: &Config, payload: &Value) -> Result<(), String> {
    let id = recorded_session(payload)?;
    let message = payload
        .get("last_assistant_message")
        .and_then(Value::as_str)
        .unwrap_or("");
    let recorded = record_event(
        config,
        &id,
        "stop",
        &[("text", message), ("model", CLAUDE_CODE_MODEL)],
        &hook_message_id(payload)?,
    )?;
    announce(&format!("caos head {}", recorded.head))
}

/// Show the person running the session where it is recorded: the session's
/// ref once, when the first prompt creates it, and its head after every turn.
///
/// A `systemMessage` goes to the USER, not the model. Without it the head is
/// reachable only by asking the model to call `help`, and the id itself
/// (`cc/<Claude Code's internal session id>`) appears in no URL.
fn announce(text: &str) -> Result<(), String> {
    let message = json!({ "systemMessage": text });
    println!(
        "{}",
        serde_json::to_string(&message)
            .map_err(|error| format!("encoding hook response: {error}"))?
    );
    Ok(())
}

fn on_stop_failure(config: &Config, payload: &Value) -> Result<(), String> {
    let id = recorded_session(payload)?;
    let kind = payload
        .get("error_type")
        .and_then(Value::as_str)
        .unwrap_or("error");
    let detail = payload
        .get("error_message")
        .and_then(Value::as_str)
        .unwrap_or("");
    let error = match detail.trim().is_empty() {
        true => kind.to_string(),
        false => format!("{kind}: {detail}"),
    };
    record_event(
        config,
        &id,
        "failure",
        &[("text", &error)],
        &hook_message_id(payload)?,
    )
    .map(|_| ())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hook_ids_are_stable_and_cover_event_session_and_content() {
        let input = json!({"session_id":"a", "hook_event_name":"UserPromptSubmit", "prompt":"hello", "prompt_id":"p1"});
        let id = hook_message_id(&input).unwrap();
        // llm-step rejects any --message-id that is not a valid client key.
        session_protocol::v3::ids::validate_client_key(&id).unwrap();
        let reordered: Value = serde_json::from_str(r#"{"prompt_id":"p1","prompt":"hello","hook_event_name":"UserPromptSubmit","session_id":"a"}"#).unwrap();
        assert_eq!(id, hook_message_id(&reordered).unwrap());
        for (key, value) in [
            ("session_id", "b"),
            ("hook_event_name", "Stop"),
            ("prompt", "bye"),
            ("prompt_id", "p2"),
        ] {
            let mut changed = input.clone();
            changed[key] = json!(value);
            assert_ne!(id, hook_message_id(&changed).unwrap());
        }
    }

    #[test]
    fn worker_refusal_is_an_error_return_not_a_process_exit() {
        let payload = json!({"session_id":"refusal-test", "hook_event_name":"UserPromptSubmit", "prompt":"/fork-caos-session invalid"});
        let error = run_bounded(
            &Config::default(),
            &payload,
            "UserPromptSubmit",
            std::time::Duration::from_secs(5),
        )
        .unwrap_err();
        assert!(error.contains("NOT attached"), "{error}");
        assert_eq!(
            report_failure("UserPromptSubmit", &payload, "refusal-test", &error).unwrap(),
            HookOutcome::Block
        );
    }

    /// A hook's work that answers in time is passed through, error included.
    #[test]
    fn bounded_passes_the_answer_through() {
        let budget = std::time::Duration::from_secs(5);
        assert_eq!(bounded(budget, || Ok(())), Ok(()));
        assert_eq!(
            bounded(budget, || Err("no record".to_string())),
            Err("no record".to_string())
        );
    }

    /// Work that outlasts the budget is an error naming it, returned when the
    /// budget runs out rather than when the work ends.
    #[test]
    fn bounded_gives_up_at_the_budget() {
        let started = std::time::Instant::now();
        let error = bounded(std::time::Duration::from_millis(100), || {
            std::thread::sleep(std::time::Duration::from_secs(30));
            Ok(())
        })
        .unwrap_err();
        assert!(started.elapsed() < std::time::Duration::from_secs(10));
        assert!(error.contains("did not finish recording within"), "{error}");
    }

    /// A panic in the work is an error, not a hang or a silent success.
    #[test]
    fn bounded_reports_a_panic() {
        let error = bounded(std::time::Duration::from_secs(5), || panic!("boom")).unwrap_err();
        assert!(error.contains("panicked"), "{error}");
    }

    /// The limit is an argument, not an environment variable, and it is the
    /// server that applies it; this process only forwards it.
    #[test]
    fn the_limit_is_an_argument_and_zero_means_none() {
        let parse = |list: &[&str]| -> Result<Config, String> {
            let given: Vec<String> = list.iter().map(|s| s.to_string()).collect();
            Config::parse(&given).map(|(config, _)| config)
        };
        assert_eq!(parse(&["serve"]).unwrap().max_result_chars, None);
        assert_eq!(
            parse(&["serve", "--max-result-chars=0"])
                .unwrap()
                .max_result_chars,
            Some(0)
        );
        assert_eq!(
            parse(&["serve", "--max-result-chars=800"])
                .unwrap()
                .max_result_chars,
            Some(800)
        );
        assert!(parse(&["serve", "--max-result-chars=lots"]).is_err());
    }

    #[test]
    fn claude_session_ids_become_valid_session_ids() {
        let payload = json!({"session_id": "88888abc-9ae5-4d07-a44d-54b366776bdc"});
        assert_eq!(
            recorded_session(&payload).unwrap(),
            "cc/88888abc-9ae5-4d07-a44d-54b366776bdc"
        );
    }

    /// A Claude Code session id is the one part of a caos session id we do not author.
    /// v3 puts the id in its ref path HEX-ENCODED, so a hostile one cannot
    /// escape the namespace or name a directory -- which is what this pins,
    /// rather than a rejection the protocol deliberately does not perform.
    #[test]
    fn hostile_session_ids_cannot_escape_the_ref_namespace() {
        for hostile in ["../../etc", "a/../b", "with space", "head", "a.lock"] {
            let payload = json!({ "session_id": hostile });
            let id = recorded_session(&payload).unwrap();
            let refname = session_ref(&id).unwrap();
            assert!(
                refname.starts_with("refs/caos/v4/sessions/"),
                "session id {hostile:?} named {refname}"
            );
            assert_eq!(refs::parse_head_ref(&refname).unwrap(), id);
        }
    }

    #[test]
    fn a_payload_without_its_event_name_is_an_error() {
        assert!(string_field(&json!({}), "hook_event_name").is_err());
        assert!(string_field(&json!({"hook_event_name": 2}), "hook_event_name").is_err());
    }
}

#[cfg(test)]
mod config_tests {
    use super::*;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|s| s.to_string()).collect()
    }

    #[test]
    fn the_arguments_name_the_step_and_the_base() {
        let given = args(&[
            "hook",
            "--llm-step:@@=github:o/r?rev=abc",
            "--base:@@=github:o/c?rev=def",
        ]);
        let (config, rest) = Config::parse(&given).unwrap();
        assert_eq!(rest, ["hook"]);
        assert_eq!(
            config.step.as_deref(),
            Some("--llm-step:@@=github:o/r?rev=abc")
        );
        assert_eq!(config.base.as_deref(), Some("github:o/c?rev=def"));
        assert!(!config.agents_md);
        let given = args(&["hook", "--agents-md"]);
        let (config, rest) = Config::parse(&given).unwrap();
        assert_eq!(rest, ["hook"]);
        assert!(config.agents_md);
    }

    /// The server is the global flag, ahead of `mcp`; one after it is refused
    /// with the form that works, rather than ignored.
    #[test]
    fn a_server_after_mcp_is_refused_with_the_global_form() {
        for given in [
            args(&["hook", "--server=http://s"]),
            args(&["serve", "--server", "http://s"]),
        ] {
            let error = Config::parse(&given).unwrap_err();
            assert!(error.contains("caos-cli --server=<url> mcp"), "{error}");
        }
    }

    /// `--base=<sha>` named a commit in a checkout, and nothing reads one now.
    #[test]
    fn a_base_that_is_not_a_locator_is_refused_with_the_replacement() {
        for old in [
            "--base=0123456789abcdef0123456789abcdef01234567",
            "--base:@=std",
        ] {
            let error = Config::parse(&args(&["hook", old])).unwrap_err();
            assert!(error.contains("--base:@@=<git locator>"), "{error}");
        }
    }
    #[test]
    fn a_missing_server_names_the_global_flag() {
        let named = Config {
            server: Some("http://arg".into()),
            ..Config::default()
        };
        assert_eq!(named.server().unwrap(), "http://arg");
        let error = Config::default().server().unwrap_err();
        assert!(error.contains("--server=<url>"), "{error}");
    }
}
