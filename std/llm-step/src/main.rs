//! The agent turn driver for the v3 session protocol.
//!
//! A session is a flat transcript of facts: prompts, assistant messages,
//! tool calls and their results. The driver keeps no turn state in it, and
//! derives what to do from the transcript every time it looks: the latest
//! assistant message's `tool_use` blocks with no terminal record are the calls
//! still to run; once there are none, an assistant message with no `tool_use`
//! after the prompt (and no newer prompt after that) means the turn is done;
//! otherwise the model is called and its message appended. A round is only a
//! message's position, and "running" is a fact about this process, not about
//! the session.

mod model;
use model::*;
mod tool_results;
use tool_results::*;
mod agent_calls;
use agent_calls::*;
mod async_work;
mod progress;
mod record;
#[cfg(test)]
mod result_abi_tests;
mod root;
mod source_trees;
mod subagents;
mod timing;
mod tools;

use std::collections::{HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use llm_client::{post_messages, DEFAULT_BASE_URL};
use serde_json::{json, Value};
use session_protocol::v3::apply::{apply, inherited_signature, mint, Transition};
use session_protocol::v3::canonical::canonical_bytes;
use session_protocol::v3::ids;
use session_protocol::v3::paths;
use session_protocol::v3::view::Session;
use session_protocol::v3::{
    reconcile, validate_spine, AsyncRecord, Block, CallRecord, CallStatus, ChildRecord, CodeOps,
    FilesOutcome, Identity, IdentityKind, Mode, ObjectStore, Oid, Owner, Role,
    SourceTreeResolution, SpawnIntent, TaskStatus, ToolResult, TranscriptEntry,
};
use worker_common::{
    arg, caos, caos_curry, caos_recurry, cas_hash, cas_kind, eval_then_catching, link,
    own_args_tree, path, prepare_request, read_arg, read_arg_opt, run_request_then_catching,
    run_worker, scratch, secret, Arg,
};

const MAX_TOKENS: u64 = 64000;
const MAX_CONTINUATIONS: u32 = 8;

fn main() -> std::process::ExitCode {
    timing::start();
    let exit = run_worker("llm-step", run);
    timing::phase("exit");
    exit
}

#[derive(Clone)]
struct Config {
    api_key: String,
    system: String,
    run_and_update_ref_image: Option<String>,
    /// Run one call and STOP -- do not call the model.
    ///
    /// For a harness that drives the model ITSELF and wants only the tools:
    /// `caos mcp` hands over the call Claude Code is making, this runs it, and
    /// the observation goes back. Without it the step would answer a model that
    /// already answered.
    ///
    /// The value is the id of the call. It is the call's identity in the
    /// session (a call is keyed by its id alone), and it separates one
    /// dispatch from the next: every other argument is the same for every call of
    /// a session, so without it a second call would name the first's ArgTree and
    /// be answered from the memo.
    tools_only: Option<String>,
    /// With `tools_only`: the call to run, as a tool name and its arguments,
    /// instead of one a harness declared beforehand. The step declares it -- an
    /// assistant message carrying the `tool_use` -- and then runs it, so a caller
    /// needs only this ArgTree, with no session access of its own. A call
    /// already declared under the id is not declared twice, so a retry runs it
    /// rather than failing.
    tool_call: Option<(String, Value)>,
    /// With `tools_only`: a completed call whose text is longer than this many
    /// characters is also saved in the session, and the run's result says
    /// where (`spilled`). 0 saves nothing. See [`spill_oversized`].
    max_result_chars: usize,
    /// Record a harness's event (a prompt, the end of a turn, a failure) on the
    /// session and stop: no model, no tool. See `record`.
    record: Option<record::Request>,
    /// Describe the tools and stop, writing the registry as JSON. A harness
    /// that drives the model itself has to publish these declarations to it,
    /// and they belong to the step that implements them.
    list_tools: bool,
    model: String,
    base_url: String,
    session: String,
}

fn image_arg(name: &str) -> Result<Option<String>, String> {
    let value = arg(name);
    if Path::new(&value).exists() {
        cas_hash(&value).map(Some)
    } else {
        Ok(None)
    }
}

impl Config {
    fn read() -> Result<Self, String> {
        let run_and_update_ref_image = if read_arg_opt("subagent")?.is_some() {
            None
        } else {
            image_arg("run-and-update-ref-image")?
        };
        let tools_only = read_arg_opt("tools-only")?;
        let tool_call = match (read_arg_opt("tool")?, read_arg_opt("arguments")?) {
            (Some(_), _) | (_, Some(_)) if tools_only.is_none() => {
                return Err("--tool and --arguments need --tools-only=<call id>".to_string())
            }
            (Some(name), arguments) => {
                let arguments = match arguments {
                    Some(text) => serde_json::from_str(&text)
                        .map_err(|error| format!("--arguments is not JSON: {error}"))?,
                    None => json!({}),
                };
                Some((name, arguments))
            }
            (None, Some(_)) => return Err("--arguments needs --tool".to_string()),
            (None, None) => None,
        };
        let max_result_chars = match read_arg_opt("max-result-chars")? {
            Some(text) => text
                .trim()
                .parse()
                .map_err(|_| format!("--max-result-chars is not a count: {text:?}"))?,
            None => 0,
        };
        let list_tools = read_arg_opt("list-tools")?.is_some();
        let record = record::Request::read()?;
        // None of those modes reaches the model, so none may DEMAND what a
        // model call takes. The key especially: `caos mcp` runs Claude Code's
        // tools for a session whose model is Claude Code's own, and requiring
        // an Anthropic key of it would refuse a turn over a call nothing makes.
        let answers_model = tools_only.is_none() && !list_tools && record.is_none();
        Ok(Self {
            api_key: match answers_model {
                true => secret("anthropic-api-key")?,
                false => secret("anthropic-api-key").unwrap_or_default(),
            },
            system: match answers_model {
                true => read_arg("system")?,
                false => String::new(),
            },
            run_and_update_ref_image,
            tools_only,
            tool_call,
            max_result_chars,
            record,
            list_tools,
            model: match answers_model {
                true => read_arg("model")?,
                false => String::new(),
            },
            base_url: read_arg_opt("base-url")?.unwrap_or_else(|| DEFAULT_BASE_URL.to_string()),
            // A listing describes tools, which no session owns.
            session: match (
                read_arg_opt("session")?.or(read_arg_opt("conversation")?),
                list_tools,
            ) {
                (Some(session), _) => session,
                (None, true) => String::new(),
                (None, false) => return Err("llm-step requires --session".to_string()),
            },
        })
    }
}

/// What this run of the step is doing: its own identity, and the prompt it
/// answers. Nothing of it is in the session.
struct Turn {
    /// The step's own request, the ArgTree its callbacks are curried with
    /// (`run`), so that a callback is the same run picking up where it left off.
    request: Oid,
    /// The transcript ordinal of the prompt this step answers: the last entry of
    /// the commit it was asked about (`head`). `None` for a tools-only run, which
    /// answers nothing and runs one call.
    prompt: Option<u64>,
}

fn run() -> Result<(), String> {
    let cfg = Config::read()?;
    if cfg.list_tools {
        return list_tools(&cfg);
    }
    if let Some(request) = &cfg.record {
        return record::run(&cfg.session, request);
    }
    let mut state = progress::State::open(&cfg.session)?;
    timing::phase("state.open");
    let run_text = read_arg_opt("run")?.unwrap_or(own_args_tree()?);
    let request = Oid::parse(&run_text, "session request")?;
    let prompt = match (&cfg.tools_only, &cfg.tool_call) {
        (Some(call), Some((name, arguments))) => {
            declare_requested_call(&mut state, call, name, arguments)?;
            None
        }
        // A call a harness declared beforehand.
        (Some(_), None) => None,
        (None, _) => {
            let head = Oid::parse(&cas_hash(&arg("head"))?, "request head")?;
            Some(admit(&mut state, &head)?)
        }
    };
    let turn = Turn { request, prompt };
    let outcome = if Path::new(&arg("result")).exists() || Path::new(&arg("error")).exists() {
        callback(&cfg, &mut state, &turn)
    } else {
        start(&cfg, &mut state, &turn)
    };
    if let Err(error) = &outcome {
        if let Err(record_error) = record_failure(&cfg, &mut state, &turn, error) {
            eprintln!("llm-step: additionally failed to record failure: {record_error}");
        }
    }
    outcome
}

fn start(cfg: &Config, state: &mut progress::State, turn: &Turn) -> Result<(), String> {
    reconcile_background_tasks(state)?;
    announce_background_tasks(&cfg.session, state)?;
    resume(cfg, state, turn)
}

/// Check that `head`, the commit the step was asked to answer, is on this
/// session's spine, and say where its prompt is: the last entry it holds.
fn admit(state: &mut progress::State, head: &Oid) -> Result<u64, String> {
    let identity = state.session()?.identity()?;
    if identity.id != state_session_id(state)? {
        return Err(format!(
            "session identity {:?} does not match its ref",
            identity.id
        ));
    }
    if !state.store().is_ancestor(head, state.head())? {
        return Err(format!("request head {head} is not on the session spine"));
    }
    state
        .session_at(head)?
        .transcript_len()?
        .checked_sub(1)
        .ok_or_else(|| format!("request head {head} holds no prompt to answer"))
}

fn state_session_id(state: &progress::State) -> Result<String, String> {
    session_protocol::v3::refs::parse_head_ref(state.refname())
}

fn last_matching<T>(
    view: &Session<'_>,
    mut select: impl FnMut(u64, TranscriptEntry) -> Option<T>,
) -> Result<Option<T>, String> {
    for ordinal in (0..view.transcript_len()?).rev() {
        let (_, entry) = view
            .transcript_entry(ordinal)?
            .ok_or_else(|| format!("missing transcript ordinal {ordinal}"))?;
        if let Some(result) = select(ordinal, entry) {
            return Ok(Some(result));
        }
    }
    Ok(None)
}

fn callback(cfg: &Config, state: &mut progress::State, turn: &Turn) -> Result<(), String> {
    let id = read_arg("current-id")?;
    let tool = read_arg_opt("current-tool")?.unwrap_or_else(|| "bash".to_string());
    timing::phase(&format!("tool wait {tool}"));

    // WHICH LEG. `run_tool`/`tool_help` carry `tool-lookup` only while they are
    // waiting for their own EVALUATION -- `self_curry` unbinds it before the
    // evaluated tool is dispatched -- so its presence is what tells a tool's two
    // legs apart. `eval_path` has one leg and binds nothing of its own, so it
    // routes by name.
    if tool == tools::EVAL_PATH || read_arg_opt("tool-lookup")?.is_some() {
        if Path::new(&arg("error")).exists() {
            let mut error = read_arg("error")?;
            let target = pending_call_target(state, &id)?;
            if let Some(path) = read_arg_opt("tool-lookup")? {
                let path = target
                    .as_ref()
                    .map_or(path.clone(), |(name, _)| format!("{name}/{path}"));
                error = format!("{path}: {error}");
            }
            let block = failed_run_block(&id, &tool, &error);
            let declaration = declaration_message(&state.session()?, &id)?;
            let call = Call {
                id,
                name: tool,
                input: Value::Null,
            };
            CallSite::at(&turn.request, &call, &declaration).failed(state, &block, target)?;
            return resume(cfg, state, turn);
        }
        return launch_resolved_tool(cfg, state, turn, &id);
    }

    let record = state
        .session()?
        .tool(&id)?
        .ok_or_else(|| format!("callback for call {id} has no tool.start"))?;
    if record.is_terminal() {
        return resume(cfg, state, turn);
    }
    if record.name != tool {
        return Err(format!(
            "callback tool {tool:?} does not match recorded tool {:?}",
            record.name
        ));
    }
    if Path::new(&arg("error")).exists() {
        let error = read_arg("error")?;
        let block = failed_run_block(&id, &tool, &error);
        complete_started_failed(state, &record, &block)?;
        return resume(cfg, state, turn);
    }

    let (mut block, proposal) = callback_result(state, &record)?;
    append_trace_key(&mut block, &record);
    complete_compute(state, &record, block, proposal)?;
    resume(cfg, state, turn)
}

fn pending_call_target(state: &progress::State, id: &str) -> Result<Option<(String, Oid)>, String> {
    let view = state.session()?;
    let Some(declaration) = declaration_of(&view, id)? else {
        return Ok(None);
    };
    let Some(call) = declaration.pending.iter().find(|call| call.id == id) else {
        return Ok(None);
    };
    Ok(match resolve_target(&view, call)? {
        Target::SourceTree { name, commit } => Some((name, commit)),
        Target::Files => None,
    })
}

fn resume(cfg: &Config, state: &mut progress::State, turn: &Turn) -> Result<(), String> {
    loop {
        if !state.take_fresh_after_append() {
            state.reload()?;
        }
        if interrupted(&state.session()?, turn)? {
            return drain(cfg, state, turn);
        }
        if let Some(declaration) = working_declaration(cfg, &state.session()?)? {
            if let Some(call) = declaration.pending.first() {
                if drive_call(cfg, state, &turn.request, &declaration, call)? {
                    continue;
                }
                return Ok(());
            }
        }

        reconcile_background_tasks(state)?;
        announce_background_tasks(&cfg.session, state)?;
        state.reload()?;
        let view = state.session()?;
        if interrupted(&view, turn)?
            || working_declaration(cfg, &view)?
                .is_some_and(|declaration| !declaration.pending.is_empty())
        {
            continue;
        }
        drop(view);
        // Nothing left to run. A tools-only run is finished, and its result is
        // its call's own record.
        if let Some(call) = &cfg.tools_only {
            require_completed_call(state, call)?;
            return forward_tool_result(cfg, state, call);
        }
        let prompt = turn
            .prompt
            .ok_or("a step that answers the model needs a prompt")?;
        if answered(&state.session()?, prompt)? {
            reconcile_background_tasks(state)?;
            return forward_result(state.head());
        }
        let messages = context_messages(&state.session()?)?;
        let source_trees = source_tree_paths(state)?;
        let previous = state.head().clone();
        // Appended or not -- the transcript may have moved under the model, a
        // prompt or an interruption arriving -- the next look decides.
        llm_round(cfg, state, messages, &source_trees, &previous)?;
    }
}

/// Whether someone interrupted this turn: an interruption after its prompt.
fn interrupted(view: &Session<'_>, turn: &Turn) -> Result<bool, String> {
    let Some(prompt) = turn.prompt else {
        return Ok(false);
    };
    for ordinal in (prompt + 1..view.transcript_len()?).rev() {
        let (_, entry) = view
            .transcript_entry(ordinal)?
            .ok_or_else(|| format!("missing transcript ordinal {ordinal}"))?;
        if entry.is_interrupt() {
            return Ok(true);
        }
    }
    Ok(false)
}

/// Whether the prompt at `prompt` has its answer: the newest assistant message
/// after it declares no call, and no newer prompt came after that message.
fn answered(view: &Session<'_>, prompt: u64) -> Result<bool, String> {
    for ordinal in (prompt + 1..view.transcript_len()?).rev() {
        let (_, entry) = view
            .transcript_entry(ordinal)?
            .ok_or_else(|| format!("missing transcript ordinal {ordinal}"))?;
        match entry.role {
            Role::User => return Ok(false),
            Role::Assistant => return Ok(entry.tool_uses().next().is_none()),
            Role::System => {}
        }
    }
    Ok(false)
}

/// Check that the call a tools-only run was dispatched for actually ran.
///
/// An empty queue is not on its own evidence that this call was among it -- a
/// caller whose declaration lost a race would otherwise be handed a result with
/// nothing of its own in it.
fn require_completed_call(state: &mut progress::State, call: &str) -> Result<(), String> {
    match state.session()?.tool(call)? {
        Some(tool) if tool.is_terminal() => Ok(()),
        Some(tool) => Err(format!("call {call} is {:?}, not complete", tool.status)),
        None => Err(format!("no call {call} is recorded")),
    }
}

#[derive(Clone)]
struct Call {
    id: String,
    name: String,
    input: Value,
}

impl Call {
    fn value(&self) -> Value {
        json!({"type":"tool_use", "id":self.id, "name":self.name, "input":self.input})
    }
}

/// An assistant message that declared calls, and those of them that have not
/// finished: declared with no record, or started with no result.
struct Declaration {
    message_id: String,
    pending: Vec<Call>,
}

struct CallSite<'a> {
    /// The step's own request, which its callbacks are curried with.
    request: &'a Oid,
    call: &'a Call,
    declaration: &'a str,
}

impl<'a> CallSite<'a> {
    fn new(request: &'a Oid, declaration: &'a Declaration, call: &'a Call) -> Self {
        Self::at(request, call, &declaration.message_id)
    }

    fn at(request: &'a Oid, call: &'a Call, declaration: &'a str) -> Self {
        Self {
            request,
            call,
            declaration,
        }
    }

    fn stub(&self, target: Option<(String, Oid)>) -> CallRecord {
        let (source_tree_name, input_commit) = match target {
            Some((name, commit)) => (Some(name), Some(commit)),
            None => (None, None),
        };
        CallRecord {
            id: self.call.id.clone(),
            name: self.call.name.clone(),
            declaration_message: self.declaration.to_string(),
            source_tree_name,
            input_commit,
            status: CallStatus::Complete,
            task: None,
            result: None,
            source_tree_resolution: None,
            files: Vec::new(),
            files_outcome: None,
        }
    }

    fn finish(
        &self,
        state: &mut progress::State,
        block: &Value,
        target: Option<(String, Oid)>,
        resolution: Option<SourceTreeResolution>,
        task: Option<Oid>,
        result: impl FnOnce(&CallRecord) -> ToolResult,
    ) -> Result<(), String> {
        let mut stub = self.stub(target);
        stub.task = task;
        let record = completed_record(&stub, result(&stub), resolution);
        let expected = state.head().clone();
        let _ = state.try_append_at(
            &expected,
            tool_complete_transition(record, block, Vec::new())?,
        )?;
        Ok(())
    }

    fn complete(
        &self,
        state: &mut progress::State,
        block: Value,
        target: Option<(String, Oid)>,
        proposal: Option<Oid>,
        resolution: Option<SourceTreeResolution>,
    ) -> Result<(), String> {
        self.finish(state, &block, target, resolution, None, |stub| {
            ToolResult::Complete {
                observation: observation_path(stub),
                proposal,
            }
        })
    }

    fn fail(&self, state: &mut progress::State, text: &str) -> Result<(), String> {
        self.complete(state, error_block(&self.call.id, text), None, None, None)
    }

    fn failed(
        &self,
        state: &mut progress::State,
        block: &Value,
        target: Option<(String, Oid)>,
    ) -> Result<(), String> {
        self.finish(state, block, target, None, None, |stub| {
            ToolResult::Failed {
                error: observation_path(stub),
            }
        })
    }
}

fn close_pending_call(
    state: &mut progress::State,
    request: &Oid,
    declaration: &Declaration,
    call: &Call,
    block: &Value,
    result: impl FnOnce(&CallRecord) -> ToolResult,
) -> Result<(), String> {
    let existing = state.session()?.tool(&call.id)?;
    let target = existing
        .as_ref()
        .and_then(|record| {
            record
                .source_tree_name
                .clone()
                .zip(record.input_commit.clone())
        })
        .or_else(
            || match resolve_target(&state.session().ok()?, call).ok()? {
                Target::SourceTree { name, commit } => Some((name, commit)),
                Target::Files => None,
            },
        );
    let stub = existing.unwrap_or_else(|| CallSite::new(request, declaration, call).stub(target));
    let record = completed_record(&stub, result(&stub), None);
    let expected = state.head().clone();
    let _ = state.try_append_at(
        &expected,
        tool_complete_transition(record, block, Vec::new())?,
    )?;
    Ok(())
}

/// The declaration this run works on. A step that drives the model works on
/// the LATEST assistant message, since it finishes one message's calls before
/// it asks for the next. A tools-only run works on its own call, wherever it was
/// declared: a harness that drives the model itself (Claude Code, through
/// `caos mcp`) can move a slow call to the background and declare more calls
/// while it runs.
fn working_declaration(cfg: &Config, view: &Session<'_>) -> Result<Option<Declaration>, String> {
    if let Some(call) = &cfg.tools_only {
        return Ok(declaration_of(view, call)?.map(|mut declaration| {
            declaration.pending.retain(|pending| pending.id == *call);
            declaration
        }));
    }
    last_matching(view, |ordinal, entry| {
        (entry.role == Role::Assistant).then_some((ordinal, entry))
    })?
    .map(|(_, entry)| declaration(view, entry))
    .transpose()
}

/// The declaration that carries call `id`, if a message declared it.
fn declaration_of(view: &Session<'_>, id: &str) -> Result<Option<Declaration>, String> {
    last_matching(view, |_, entry| {
        (entry.role == Role::Assistant && entry.tool_uses().any(|(call, _, _)| call == id))
            .then_some(entry)
    })?
    .map(|entry| declaration(view, entry))
    .transpose()
}

fn declaration_message(view: &Session<'_>, id: &str) -> Result<String, String> {
    declaration_of(view, id)?
        .map(|declaration| declaration.message_id)
        .ok_or_else(|| format!("no message declares call {id}"))
}

/// The calls an assistant message declared, and which of them have not finished.
fn declaration(view: &Session<'_>, entry: TranscriptEntry) -> Result<Declaration, String> {
    let mut pending = Vec::new();
    for (id, name, arguments) in entry.tool_uses() {
        if view.tool(id)?.is_some_and(|tool| tool.is_terminal()) {
            continue;
        }
        let input = serde_json::from_slice(&view.payload(arguments)?)
            .map_err(|error| format!("parsing tool arguments {arguments}: {error}"))?;
        pending.push(Call {
            id: id.to_string(),
            name: name.to_string(),
            input,
        });
    }
    Ok(Declaration {
        message_id: entry.message_id,
        pending,
    })
}

#[derive(Clone, Debug)]
enum Target {
    SourceTree { name: String, commit: Oid },
    Files,
}

/// The call a step OPERATION sees: the declared `run_tool` call with its
/// `arguments` as its input, which is where an operation reads its parameters.
/// The NAME stays `run_tool`, because that is what the session declared and
/// what the call's records must say.
fn op_call(call: &Call) -> Call {
    let mut inner = call.clone();
    inner.input = call
        .input
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    inner
}

/// Perform a step operation (`@op` in a tool's help). Each owns its call's
/// lifecycle: it writes the call's start, the records it exists for, and the
/// call's completion itself. `started` is the call's record when the step picks
/// up an `agent-wait` that began in an earlier invocation; no other operation is
/// ever run a second time (design/tool-contract.md, "No automatic resume").
///
/// Returns whether the step should carry on at once. The one that does not is
/// `agent-wait`, which dispatches a join on the child's relay and waits for its
/// callback.
fn run_op(
    cfg: &Config,
    op: &str,
    state: &mut progress::State,
    site: &CallSite<'_>,
    started: Option<&CallRecord>,
) -> Result<bool, String> {
    match (op, started) {
        ("agent-spawn", _) => spawn_agent_call(cfg, state, site),
        ("agent-harvest", _) => harvest_agent_call(state, site).map(|()| true),
        ("run-async", _) => run_async_call(cfg, state, site).map(|()| true),
        ("agent-wait", None) => wait_agent_call(state, site),
        ("agent-wait", Some(record)) => {
            dispatch_wait_started(state, site.request, site.call, record)?;
            Ok(false)
        }
        (other, _) => site
            .fail(state, &format!("unknown step operation {other:?}"))
            .map(|()| true),
    }
}

/// The payload an operation's start carries to say what it is, so a resume knows
/// without evaluating the tool's path. Only a call reached by `run_tool` needs one:
/// a call made by the operation's own name already says.
fn op_marker(call: &Call, op: &str) -> Result<Vec<(String, Vec<u8>)>, String> {
    if call.name != "run_tool" {
        return Ok(Vec::new());
    }
    Ok(vec![(
        "op.json".to_string(),
        canonical_payload_bytes(&json!(op))?,
    )])
}

/// Where a started operation names itself, for the ones that pin nothing else.
fn op_marker_path(site: &CallSite<'_>) -> String {
    format!("{}/op.json", paths::call_payload_dir(&site.call.id))
}

/// The operation a STARTED `run_tool` call is in the middle of, as the marker in
/// its start says. Only `agent-wait` is ever picked up again from here (a join
/// spans step invocations); re-evaluating the tool's path to learn the operation
/// would be a build, which is why the start carries it.
fn started_op(view: &Session<'_>, site: &CallSite<'_>) -> Option<String> {
    let bytes = view.payload(&op_marker_path(site)).ok()?;
    match serde_json::from_slice::<Value>(&bytes) {
        Ok(Value::String(op)) => Some(op),
        _ => None,
    }
}

fn drive_call(
    cfg: &Config,
    state: &mut progress::State,
    request: &Oid,
    declaration: &Declaration,
    call: &Call,
) -> Result<bool, String> {
    let site = CallSite::new(request, declaration, call);
    if let Some(existing) = state.session()?.tool(&call.id)? {
        if existing.status == CallStatus::Started {
            // A subagent join spans step invocations by design: the step
            // dispatches a join on the child's relay and is called back when
            // the child finishes, so finding one started is the normal case.
            if existing.name == subagents::WAIT_TOOL {
                dispatch_wait_started(state, request, call, &existing)?;
                return Ok(false);
            }
            if existing.name == "run_tool" {
                let inner = op_call(call);
                let op_site = CallSite::new(request, declaration, &inner);
                if started_op(&state.session()?, &op_site).as_deref() == Some("agent-wait") {
                    return run_op(cfg, "agent-wait", state, &op_site, Some(&existing));
                }
            }
            // Anything else found started was being run by a step that stopped
            // before it finished. It is never run again behind the agent's back
            // (design/tool-contract.md, "No automatic resume"): it is answered
            // as unfinished, and the agent decides whether to call again.
            close_unfinished(state, &existing)?;
            return Ok(true);
        }
        return Ok(true);
    }

    if call.name == subagents::SPAWN_TOOL {
        return spawn_agent_call(cfg, state, &site);
    }
    if call.name == subagents::WAIT_TOOL {
        return wait_agent_call(state, &site);
    }
    if call.name == subagents::HARVEST_TOOL {
        harvest_agent_call(state, &site)?;
        return Ok(true);
    }
    if call.name == async_work::TOOL_NAME {
        run_async_call(cfg, state, &site)?;
        return Ok(true);
    }

    if matches!(
        call.name.as_str(),
        "read"
            | "ls"
            | "write"
            | "edit"
            | "copy"
            | "move"
            | "remove"
            | "grep"
            | "log"
            | "show"
            | "diff"
            | "bash"
    ) {
        let path = if call.name == "bash" {
            "bash-tool"
        } else {
            &call.name
        };
        site.failed(
            state,
            &error_block(
                &call.id,
                &format!(
                    "{} is a path tool now; use tool_help and run_tool at caos-std/{path}",
                    call.name
                ),
            ),
            None,
        )?;
        return Ok(true);
    }

    let target = match resolve_target(&state.session()?, call) {
        Ok(target) => target,
        Err(error) => {
            let block = error_block(&call.id, &error);
            site.failed(state, &block, None)?;
            return Ok(true);
        }
    };

    let (name, commit, scoped) = match target {
        Target::SourceTree { name, commit } => {
            let scoped = cfg.clone();
            (Some(name), commit, scoped)
        }
        Target::Files => (None, state.head().clone(), cfg.clone()),
    };
    let (ws, wc) = materialize_source_tree(&commit)?;
    let mut scoped_call = call.clone();
    if path_is_scoped(&call.name) {
        scoped_call.input["path"] = json!(tool_path_in_scope(call, name.as_deref())?);
    }
    // `tool_help` reads the tool's own `.caos-expr` and builds nothing. Only a
    // path that is not in the tree (a mount such as caos-std/) falls through to
    // `prepare_compute`, which evaluates it.
    if call.name == "tool_help" {
        let relative = scoped_call.input["path"].as_str().unwrap_or("");
        let display = call.input["path"].as_str().unwrap_or(relative);
        let block = match tools::static_tool(&ws, relative, display) {
            Ok(None) => None,
            Ok(Some(tool)) => Some(result_block(
                &call.id,
                &tools::describe(&tool, display),
                false,
            )),
            Err(error) => Some(error_block(&call.id, &error)),
        };
        if let Some(block) = block {
            site.complete(state, block, name.map(|name| (name, commit)), None, None)?;
            return Ok(true);
        }
    }
    let session = state.session()?.tree().clone();
    match prepare_compute(&scoped, &scoped_call, &ws, &wc, session.as_str(), request)? {
        Prepared::Result(block) => {
            site.complete(state, block, name.map(|name| (name, commit)), None, None)?;
            Ok(true)
        }
        Prepared::Evaluation => Ok(false),
    }
}

fn resolve_target(view: &Session<'_>, call: &Call) -> Result<Target, String> {
    let requested = call
        .input
        .get("source_tree")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    if requested.is_none() && path_is_scoped(&call.name) {
        // `eval_path` reads its own `root`: when the model gave one, that
        // object IS the thing evaluated and no source tree selects it.
        if call.name == tools::EVAL_PATH && eval_root(call).is_some() {
            return Ok(Target::Files);
        }
        let path = scoped_path(call)?;
        if path.is_empty() {
            return Ok(Target::Files);
        }
        paths::validate_tree_path(&path)?;
        for name in view.source_tree_names()?.into_iter().rev() {
            // The bare name is a match for `eval_path` and only for it:
            // evaluating a source tree's own root is a question worth
            // asking, while running the tree as a tool is not.
            if path.starts_with(&format!("{name}/"))
                || (path == name && call.name == tools::EVAL_PATH)
            {
                let commit = view
                    .source_tree(&name)?
                    .ok_or("reference disappeared")?
                    .commit;
                return Ok(Target::SourceTree { name, commit });
            }
        }
        return Ok(Target::Files);
    }
    let (name, commit) = source_tree_target(view, requested)?
        .ok_or_else(|| "this session has no source tree".to_string())?;
    Ok(Target::SourceTree { name, commit })
}

fn source_tree_target(
    view: &Session<'_>,
    requested: Option<&str>,
) -> Result<Option<(String, Oid)>, String> {
    let source_trees = view.source_trees()?;
    let name = requested
        .ok_or("specify the source_tree path for this Git operation")?
        .to_string();
    let Some(source_tree) = source_trees.get(&name) else {
        return Err(format!(
            "unknown source tree {name:?}; available source trees: {}",
            if source_trees.is_empty() {
                "(none)".to_string()
            } else {
                source_trees.keys().cloned().collect::<Vec<_>>().join(", ")
            }
        ));
    };
    Ok(Some((name, source_tree.commit.clone())))
}

/// A `run_tool` call's tool path WITHIN the tree it will run against: the
/// session path the model gave, minus the source-tree prefix that selected
/// that tree.
///
/// Both halves matter, and dropping either breaks a different thing. The prefix
/// has to go because the remainder is EVALUATED AGAINST THAT TREE'S OWN ROOT —
/// evaluate a session-relative path against the session root instead
/// and a repository's root `.caos-expr` never runs, so `--base:@=DEEP-DEPS/<x>`
/// inside the tool resolves to nothing. And it is what makes a human's
/// `run-tool` land on the same ArgTree: one source tree, empty prefix, whole
/// path (SPEC, "CaosTools" — Resolution).
///
/// `None` scope is the session tree, where there is no prefix to strip.
fn tool_path_in_scope(call: &Call, source_tree: Option<&str>) -> Result<String, String> {
    let path = scoped_path(call)?;
    match source_tree {
        // The tree's own root: the prefix WAS the whole path, so what is left
        // to evaluate within it is nothing. Only `eval_path` gets here — see
        // `resolve_target`.
        Some(name) if path == name => Ok(String::new()),
        Some(name) => path
            .strip_prefix(&format!("{name}/"))
            .map(str::to_string)
            .ok_or_else(|| "tool path is outside its source tree".to_string()),
        None => Ok(path),
    }
}

/// The tools whose `path` is SESSION-relative and therefore has a source
/// tree to be scoped into: `run_tool`/`tool_help` name a tool, `eval_path`
/// names anything at all.
fn path_is_scoped(name: &str) -> bool {
    matches!(name, "run_tool" | "tool_help") || name == tools::EVAL_PATH
}

/// A scoped tool's `path` argument. Required for `run_tool`/`tool_help`, which
/// have nothing to do without one; optional for `eval_path`, whose empty path
/// is the root.
///
/// The normalization is `eval_path`'s alone, deliberately: it is the one of the
/// three with a meaningful empty path, so it is the one that has to recognize
/// every shape a model writes for "the root" — absent, empty, whitespace, `/`.
/// Applying it to a tool path would quietly start accepting `main/tool/`, which
/// `validate_tree_path` refuses today.
fn scoped_path(call: &Call) -> Result<String, String> {
    match call.input.get("path").and_then(Value::as_str) {
        Some(path) if call.name == tools::EVAL_PATH => {
            Ok(path.trim().trim_matches('/').to_string())
        }
        Some(path) => Ok(path.to_string()),
        None if call.name == tools::EVAL_PATH => Ok(String::new()),
        None => Err(format!("{} requires path", call.name)),
    }
}

/// `eval_path`'s `root`: the object to evaluate instead of the session
/// tree, if the model named one.
fn eval_root(call: &Call) -> Option<&str> {
    call.input
        .get("root")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|hash| !hash.is_empty())
}

fn materialize_source_tree(commit: &Oid) -> Result<(String, String), String> {
    static MATERIALIZED: OnceLock<Mutex<HashMap<Oid, (String, String)>>> = OnceLock::new();
    let mut memo = MATERIALIZED
        .get_or_init(Default::default)
        .lock()
        .map_err(|_| "source tree materialization cache is poisoned".to_string())?;
    if let Some(paths) = memo.get(commit).cloned() {
        return Ok(paths);
    }
    // `resolve` peels the commit to its tree over the object API. A git fetch
    // of the commit would bring its whole history along just to read one
    // commit object; whatever needs ancestry later fetches it for itself.
    let ws = fresh("source_tree");
    caos(["resolve", commit.as_str(), ".", &ws])?;
    let wc = fresh("source-tree-commit");
    caos(["get-hash", commit.as_str(), &wc])?;
    memo.insert(commit.clone(), (ws.clone(), wc.clone()));
    Ok((ws, wc))
}

enum Prepared {
    Result(Value),
    Evaluation,
}

#[allow(clippy::too_many_arguments)]
fn prepare_compute(
    _cfg: &Config,
    call: &Call,
    ws: &str,
    wc: &str,
    // The session tree oid: what a `{tree}`/`{commit}` ARGUMENT's path
    // resolves against, which is not the source tree the tool runs in.
    _session: &str,
    request: &Oid,
) -> Result<Prepared, String> {
    let clean = call_without_source_tree(call);
    match call.name.as_str() {
        "run_tool" | "tool_help" => {
            let relative = clean["input"]["path"].as_str().unwrap_or("");
            let me = self_curry(
                Some(wc),
                request,
                &call.id,
                &[
                    ("current-tool", Arg::Lit(&call.name)),
                    ("tool-lookup", Arg::Lit(relative)),
                ],
            )?;
            // SERVER-SIDE, like every other evaluation this worker asks for.
            // There used to be a client handoff here — `caos mcp serve`
            // pre-resolved the tool's path against the session's checkout and
            // sent the evaluated tree — and it existed for exactly one reason:
            // the server refused a `:@@=` locator, so a repository that pins
            // caos could not be evaluated where the walk actually happens. The
            // server resolves locators now (`server::locator`), so the handoff
            // was a second resolver that could disagree with this one about
            // which version of a tool runs.
            eval_then_catching(ws, relative, Arg::Hash(&me))?;
            Ok(Prepared::Evaluation)
        }
        // `eval_path`: the SERVER walks `.caos-expr` and hands the answer back,
        // exactly as a tool's own resolution does -- a worker cannot evaluate.
        // `--catch` is what makes an unevaluatable path the MODEL's error
        // instead of the worker's, which matters more here than for a tool: the
        // model is asking what a path evaluates to, so "it doesn't" is an
        // answer.
        name if name == tools::EVAL_PATH => {
            // Already scoped into its source tree by `tool_path_in_scope`, so
            // this is relative to whatever root the walk starts from.
            let relative = clean["input"]["path"].as_str().unwrap_or("").to_string();
            let root = clean["input"]["root"]
                .as_str()
                .map(str::trim)
                .filter(|hash| !hash.is_empty());
            // `eval-path-then` starts the walk at its input's tree, so a
            // commit-valued root has to be dereferenced first. `caos resolve`
            // with an empty relative path is exactly that, and the identity on a
            // tree. A hash the server does not hold is the model's mistake, not
            // this worker's, so it comes back as a tool error.
            let start = match root {
                Some(hash) => {
                    let at = fresh("eval-root");
                    if let Err(error) = caos(["resolve", hash, "", &at]) {
                        return Ok(Prepared::Result(error_block(
                            &call.id,
                            &format!("root {hash}: {error}"),
                        )));
                    }
                    at
                }
                None => ws.to_string(),
            };
            // `tool-lookup` is bound for the ERROR MESSAGE: `callback` prefixes
            // a failed evaluation with it, turning the server's report of the
            // scoped `tests/nope` into the `main/tests/nope` the model wrote.
            // Only when there is one -- an empty literal is a shape nothing else
            // in this file relies on, and the root needs no prefix anyway.
            let mut extras = vec![("current-tool", Arg::Lit(name))];
            if !relative.is_empty() {
                extras.push(("tool-lookup", Arg::Lit(&relative)));
            }
            let me = self_curry(Some(wc), request, &call.id, &extras)?;
            eval_then_catching(&start, &relative, Arg::Hash(&me))?;
            Ok(Prepared::Evaluation)
        }
        name => Ok(Prepared::Result(error_block(
            &call.id,
            &format!("unavailable tool {name:?}; use run_tool with its session-relative path"),
        ))),
    }
}

/// Resume with the evaluated tool image; describe it or validate and invoke it.
fn launch_resolved_tool(
    cfg: &Config,
    state: &mut progress::State,
    turn: &Turn,
    id: &str,
) -> Result<(), String> {
    // The call this evaluation was for, if nothing has finished it since.
    let Some(current) = declaration_of(&state.session()?, id)? else {
        return Err(format!("resolved tool {id} has no declaration"));
    };
    let Some(call) = current.pending.iter().find(|call| call.id == id).cloned() else {
        return resume(cfg, state, turn);
    };
    let target = resolve_target(&state.session()?, &call)?;
    let (name, current_input) = match target {
        Target::SourceTree { name, commit } => (Some(name), commit),
        Target::Files => (None, state.head().clone()),
    };
    let commit = Oid::parse(&cas_hash(&arg("wc"))?, "tool lookup input commit")?;
    if current_input != commit {
        return resume(cfg, state, turn);
    }
    // `eval_path` asked for the evaluated object's IDENTITY, not for a tool, so
    // it answers here -- ahead of `materialize_source_tree`, which this answer
    // does not need, and ahead of `evaluated_tool`, which would reject every
    // result that is not a tool ArgTree.
    if call.name == tools::EVAL_PATH {
        let result = arg("result");
        let report = tools::eval_path_report(&cas_kind(&result)?, &cas_hash(&result)?);
        let site = CallSite::at(&turn.request, &call, &current.message_id);
        site.complete(
            state,
            result_block(id, &report, false),
            name.map(|name| (name, commit)),
            None,
            None,
        )?;
        return resume(cfg, state, turn);
    }
    let relative = read_arg("tool-lookup")?;
    let image = arg("result");
    let site = CallSite::at(&turn.request, &call, &current.message_id);
    let tool = match tools::evaluated_tool(&image, call.input["path"].as_str().unwrap_or(&relative))
    {
        Ok(tool) => tool,
        Err(error) => {
            site.failed(
                state,
                &error_block(id, &error),
                name.map(|name| (name, commit)),
            )?;
            return resume(cfg, state, turn);
        }
    };
    if call.name == "tool_help" {
        let block = result_block(
            id,
            &tools::describe(&tool, call.input["path"].as_str().unwrap_or(&relative)),
            false,
        );
        site.complete(state, block, name.map(|name| (name, commit)), None, None)?;
        return resume(cfg, state, turn);
    }
    // An operation of the step: the entry gave it a path and a help, and the step
    // does the work here, in process.
    if let Some(op) = tool.op.as_deref() {
        let inner = op_call(&call);
        let op_site = CallSite::at(&turn.request, &inner, &current.message_id);
        return if run_op(cfg, op, state, &op_site, None)? {
            resume(cfg, state, turn)
        } else {
            Ok(())
        };
    }
    if tool.root {
        return launch_root_tool(cfg, state, turn, &call, &tool, &image, &current.message_id);
    }
    // A tool without `@root` reads nothing of the session: its arguments are its
    // whole input (design/tool-contract.md, "Tags").
    let nested = json!({"id": id, "input":
        call.input.get("arguments").cloned().unwrap_or_else(|| json!({}))});
    let session = state.session()?.tree().clone();
    let bound = match tools::tree_tool_args(&nested, &tool, Some(session.as_str())) {
        Ok(bound) => bound,
        Err(block) => {
            site.failed(state, &block, name.map(|name| (name, commit)))?;
            return resume(cfg, state, turn);
        }
    };
    let tool_tree = cas_hash(&image)?;
    let source_tree_name = name;
    // Each argument binds at its OWN kind: a literal as bytes, a tree by hash,
    // a commit as a materialized path (which preserves the kind).
    let ready: Vec<(String, tools::ReadyArg)> = bound
        .iter()
        .map(|(key, value)| Ok((key.clone(), value.ready()?)))
        .collect::<Result<_, String>>()?;
    let mut args: Vec<(&str, Arg)> = ready
        .iter()
        .map(|(name, value)| (name.as_str(), value.arg()))
        .collect();
    // `@request-id` the caller left out: the call's own id, so this call is its
    // own run and the transcript says which key it used.
    if tool.request_id && !args.iter().any(|(name, _)| *name == tools::REQUEST_ID) {
        args.push((tools::REQUEST_ID, Arg::Lit(&call.id)));
    }
    let task = (|| {
        let curried = caos_curry(Arg::Hash(&tool_tree), &args)?;
        let task_text = prepare_request(Arg::Hash(&curried), &[])?;
        Oid::parse(&task_text, "tree tool task")
    })();
    let task = match task {
        Ok(task) => task,
        Err(error) => {
            let site = CallSite::at(&turn.request, &call, &current.message_id);
            site.failed(
                state,
                &error_block(id, &error),
                source_tree_name.map(|name| (name, commit)),
            )?;
            return resume(cfg, state, turn);
        }
    };
    let started = CallRecord {
        id: id.to_string(),
        name: call.name.clone(),
        declaration_message: current.message_id,
        source_tree_name,
        input_commit: Some(commit),
        status: CallStatus::Started,
        task: Some(task),
        result: None,
        source_tree_resolution: None,
        files: Vec::new(),
        files_outcome: None,
    };
    let expected = state.head().clone();
    match state.try_append_at(
        &expected,
        Transition::ToolStart {
            payloads: Vec::new(),
            record: started.clone(),
        },
    )? {
        progress::TryAppend::HeadChanged(_) => resume(cfg, state, turn),
        progress::TryAppend::Appended(_) => dispatch_started(&turn.request, &call, &started),
    }
}

/// Launch a `@root` tool (design/tool-contract.md, "`root`"): it is given the
/// object at its `root` path in the session as it is now, and nothing else.
/// Where the tool sits decided which definition runs, never what it runs
/// over. The session commit is the call's input, so a writer's result is put
/// back against exactly what it was given.
fn launch_root_tool(
    cfg: &Config,
    state: &mut progress::State,
    turn: &Turn,
    call: &Call,
    tool: &tools::TreeTool,
    image: &str,
    declaration: &str,
) -> Result<(), String> {
    let id = call.id.as_str();
    let site = CallSite::at(&turn.request, call, declaration);
    let arguments = call
        .input
        .get("arguments")
        .cloned()
        .unwrap_or_else(|| json!({}));
    let nested = json!({"id": id, "input": arguments});
    let session = state.session()?.tree().clone();
    let bound = match tools::tree_tool_args(&nested, tool, Some(session.as_str())) {
        Ok(bound) => bound,
        Err(block) => {
            site.failed(state, &block, None)?;
            return resume(cfg, state, turn);
        }
    };
    let root_path = nested["input"][tools::ROOT].as_str().unwrap_or_default();
    let base = state.head().clone();
    let located = match root::locate(root_path) {
        Ok(root::Located::Session(components)) => state
            .store()
            .tree_of(&base)
            .and_then(|tree| root::resolve(state.store(), &tree, &components)),
        Ok(root::Located::Object(..)) if tool.writer => Err(format!(
            "root {root_path:?} names an object outside the session; a writer's root is a \
             path in the session, such as sources/<repo>/<layer>/<file>"
        )),
        Ok(root::Located::Object(oid, components)) => {
            root::resolve_object(state.store(), &oid, &components)
        }
        Err(error) => Err(error),
    };
    let object = match located {
        Ok(object) => object,
        Err(error) => {
            site.failed(state, &error_block(id, &error), None)?;
            return resume(cfg, state, turn);
        }
    };
    let ready: Vec<(String, tools::ReadyArg)> = bound
        .iter()
        .filter(|(key, _)| key.as_str() != tools::ROOT)
        .map(|(key, value)| Ok((key.clone(), value.ready()?)))
        .collect::<Result<_, String>>()?;
    let mut args: Vec<(&str, Arg)> = ready
        .iter()
        .map(|(name, value)| (name.as_str(), value.arg()))
        .collect();
    // The object itself, materialized so it binds at its own kind: a blob, a
    // tree, or a gitlink's commit. Nothing there binds nothing.
    let materialized = fresh("root");
    if let Some((_, oid)) = &object {
        caos(["get-hash", oid.as_str(), &materialized])?;
        args.push((tools::ROOT, Arg::Path(&materialized)));
    }
    if tool.request_id && !args.iter().any(|(name, _)| *name == tools::REQUEST_ID) {
        args.push((tools::REQUEST_ID, Arg::Lit(id)));
    }
    let tool_tree = cas_hash(image)?;
    let task = (|| {
        let curried = caos_curry(Arg::Hash(&tool_tree), &args)?;
        let task_text = prepare_request(Arg::Hash(&curried), &[])?;
        Oid::parse(&task_text, "root tool task")
    })();
    let task = match task {
        Ok(task) => task,
        Err(error) => {
            site.failed(state, &error_block(id, &error), None)?;
            return resume(cfg, state, turn);
        }
    };
    let started = CallRecord {
        id: id.to_string(),
        name: call.name.clone(),
        declaration_message: declaration.to_string(),
        source_tree_name: None,
        input_commit: Some(base),
        status: CallStatus::Started,
        task: Some(task),
        result: None,
        source_tree_resolution: None,
        files: Vec::new(),
        files_outcome: None,
    };
    let expected = state.head().clone();
    match state.try_append_at(
        &expected,
        Transition::ToolStart {
            payloads: Vec::new(),
            record: started.clone(),
        },
    )? {
        progress::TryAppend::HeadChanged(_) => resume(cfg, state, turn),
        progress::TryAppend::Appended(_) => dispatch_started(&turn.request, call, &started),
    }
}

fn dispatch_started(request: &Oid, call: &Call, record: &CallRecord) -> Result<(), String> {
    let commit = record
        .input_commit
        .as_ref()
        .ok_or("compute tool.start has no input source tree")?;
    let (ws, wc) = materialize_source_tree(commit)?;
    let mut extras = vec![
        ("current-tool", Arg::Lit(call.name.as_str())),
        ("ws", Arg::Path(ws.as_str())),
    ];
    // A repository tool that declared `@writer` — carried as its PATH, so
    // presence is the bit and the value is what an error message can name.
    // Read from the declaration here, at dispatch, because by the time the
    // result comes back the tool's own path is no longer bound (`self_curry`
    // unbinds it) and `record.name` is only ever `run_tool`.
    let (writer_storage, root_storage) = declared_contract(call, record)?;
    if let Some(declared) = &writer_storage {
        extras.push(("tool-writer", Arg::Lit(declared)));
    }
    if let Some(root) = &root_storage {
        extras.push(("tool-root", Arg::Lit(root)));
    }
    let me = self_curry(Some(&wc), request, &call.id, &extras)?;
    let task = record.task.as_ref().ok_or("started tool has no task")?;
    let dispatched = run_request_then_catching(task.as_str(), Arg::Hash(&me));
    timing::phase(&format!("tool dispatch {}", call.name));
    dispatched
        .map_err(|error| format!("launching recorded task {task} for {}: {error}", call.name))?;
    Ok(())
}

/// The name to report a writer by, if the TASK's own image declares `@writer`.
///
/// READ FROM THE TASK, not from the call, because the task IS the thing about
/// to run and carries its tool's `help` — for a repository tool and a built-in
/// alike. Reading it from the call would mean re-resolving the tool's path, and
/// a tool's help now comes from its EVALUATED image, so that would mean
/// evaluating it twice.
///
/// The second, for a task whose tool declares `@root`: the root path the call
/// named (design/tool-contract.md, "`root`"), which its result is read against.
///
/// `None` for a task whose tool carries no help, which is every reader.
fn declared_contract(
    call: &Call,
    record: &CallRecord,
) -> Result<(Option<String>, Option<String>), String> {
    let Some(task) = record.task.as_ref() else {
        return Ok((None, None));
    };
    let at = fresh("task-image");
    caos(["get-hash", task.as_str(), &at])?;
    let described = match tools::request_tool(&record.name, &at) {
        Ok(Some(tool)) => tool,
        // A malformed or absent help is not this function's business: the call
        // has already run and its result is about to be read.
        _ => return Ok((None, None)),
    };
    // Name it the way the model named it, so an error about the proposal points
    // back at what it called.
    let writer = described.writer.then(|| {
        call.input["path"]
            .as_str()
            .unwrap_or(&record.name)
            .to_string()
    });
    let root = described.root.then(|| {
        call.input["arguments"][tools::ROOT]
            .as_str()
            .unwrap_or_default()
            .to_string()
    });
    Ok((writer, root))
}

fn dispatch_wait_started(
    state: &mut progress::State,
    request: &Oid,
    call: &Call,
    record: &CallRecord,
) -> Result<(), String> {
    if record.source_tree_name.is_some() || record.input_commit.is_some() {
        return Err("wait_agent tool.start unexpectedly names a source tree".to_string());
    }
    let value = call.value();
    let child_id = subagents::required_string(&value, "child", subagents::WAIT_TOOL)?;
    let child = state
        .session()?
        .child(child_id)?
        .ok_or_else(|| format!("wait_agent child {child_id:?} disappeared"))?;
    let relay = record
        .task
        .as_ref()
        .ok_or("wait_agent tool.start has no relay task")?;
    if child.relay != *relay {
        return Err(format!(
            "wait_agent child {child_id:?} records relay {}, not {relay}",
            child.relay
        ));
    }
    validate_child_relay(state, &child)?;
    let mut extras = vec![("current-tool", Arg::Lit(call.name.as_str()))];
    if call.name == "run_tool" {
        extras.push(("op", Arg::Lit("agent-wait")));
    }
    let me = self_curry(None, request, &call.id, &extras)?;
    let dispatched = run_request_then_catching(relay.as_str(), Arg::Hash(&me));
    timing::phase(&format!("tool dispatch {}", call.name));
    dispatched.map_err(|error| format!("joining subagent relay {relay}: {error}"))
}

struct FilePlan {
    files: FileEdits,
    conflicts: Vec<String>,
    source_resolution: Option<SourceTreeResolution>,
}

fn plan_file_changes<S: ObjectStore + CodeOps>(
    store: &mut S,
    changes: &[session_protocol::v3::tree::Change],
    current_tree: &Oid,
    source: Option<&str>,
) -> Result<FilePlan, String> {
    use session_protocol::v3::tree::Snapshot;
    let mut files = Vec::new();
    let mut conflicts = Vec::new();
    let mut source_resolution = None;
    for change in changes {
        let current = Snapshot::new(store, current_tree.clone())
            .entry(&change.path)
            .map(|entry| entry.map(|e| (e.mode, e.oid)));
        let current = match current {
            Ok(current) => current,
            Err(error) if error.starts_with("path ") && error.ends_with(" is a file") => {
                conflicts.push(change.path.clone());
                continue;
            }
            Err(error) => return Err(error),
        };
        if current == change.after && source != Some(change.path.as_str()) {
            continue;
        }
        let mut after = change.after.clone();
        if current != change.before || source == Some(change.path.as_str()) {
            if let (
                Some((Mode::Commit, before)),
                Some((Mode::Commit, proposed)),
                Some((Mode::Commit, current)),
            ) = (&change.before, &after, &current)
            {
                let signature = inherited_signature(store, before)?;
                let resolution = reconcile(store, before, proposed, Some(current), &signature)?;
                if source == Some(change.path.as_str()) {
                    source_resolution = Some(resolution.clone());
                }
                match resolution.new_pointer() {
                    Some(output) => {
                        let output = output.clone();
                        after = Some((Mode::Commit, output));
                    }
                    None if matches!(resolution, SourceTreeResolution::Conflict { .. }) => {
                        conflicts.push(change.path.clone());
                        continue;
                    }
                    None => continue,
                }
            } else {
                conflicts.push(change.path.clone());
                continue;
            }
        }
        let value = after
            .map(|(mode, oid)| {
                let bytes = if matches!(mode, Mode::Commit | Mode::Tree) {
                    oid.encode_line()
                } else {
                    store.read_blob(&oid).map_err(String::from)?
                };
                Ok::<_, String>((mode, bytes))
            })
            .transpose()?;
        files.push((change.path.clone(), value));
    }
    // Apply the command atomically: a conflicting rename or edit must not
    // leave half the shell operation installed.
    if !conflicts.is_empty() {
        files.clear();
    }
    if let Some(source) = source {
        if source_resolution.is_none() {
            return Err(format!(
                "source tree {source:?} was removed or replaced while the tool ran"
            ));
        }
    }
    Ok(FilePlan {
        files,
        conflicts,
        source_resolution,
    })
}

fn completed_record(
    started: &CallRecord,
    result: ToolResult,
    resolution: Option<SourceTreeResolution>,
) -> CallRecord {
    CallRecord {
        status: CallRecord::expected_status(&result, resolution.as_ref()),
        result: Some(result),
        source_tree_resolution: resolution,
        files: Vec::new(),
        files_outcome: None,
        ..started.clone()
    }
}

/// What a call left started by a step that stopped is answered with.
const UNFINISHED: &str =
    "this call did not finish: the step running it stopped before it completed. \
It was not run again. Call it again if you still need its result; for anything that changes \
something outside caos (a push, an import, a GitHub request), look at the remote first.";

/// Close a call that a previous step left started, as failed with
/// [`UNFINISHED`]. Concurrent completion wins: a call that is terminal by the
/// time this looks again is left alone.
fn close_unfinished<S: progress::RefStore>(
    state: &mut progress::State<S>,
    started: &CallRecord,
) -> Result<(), String> {
    let block = error_block(&started.id, UNFINISHED);
    for _ in 0..progress::MAX_APPEND_ATTEMPTS {
        state.reload()?;
        if state
            .session()?
            .tool(&started.id)?
            .is_some_and(|record| record.is_terminal())
        {
            return Ok(());
        }
        let record = completed_record(
            started,
            ToolResult::Failed {
                error: observation_path(started),
            },
            None,
        );
        let expected = state.head().clone();
        let transition = tool_complete_transition(record, &block, Vec::new())?;
        if let progress::TryAppend::Appended(_) = state.try_append_at(&expected, transition)? {
            return Ok(());
        }
    }
    Err("session kept changing while closing an unfinished call".into())
}

fn complete_started_failed(
    state: &mut progress::State,
    started: &CallRecord,
    block: &Value,
) -> Result<(), String> {
    let record = completed_record(
        started,
        ToolResult::Failed {
            error: observation_path(started),
        },
        None,
    );
    state.append(tool_complete_transition(record, block, Vec::new())?)?;
    Ok(())
}

fn observation_path(record: &CallRecord) -> String {
    format!("{}/observation.json", paths::call_payload_dir(&record.id))
}

#[allow(clippy::type_complexity)]
fn tool_complete_transition(
    record: CallRecord,
    block: &Value,
    files: Vec<(String, Option<(Mode, Vec<u8>)>)>,
) -> Result<Transition, String> {
    Ok(Transition::ToolComplete {
        record,
        payloads: vec![(
            "observation.json".to_string(),
            canonical_payload_bytes(block)?,
        )],
        files,
    })
}

/// Strip the scope selector before validating a path-dispatch call.
fn call_without_source_tree(call: &Call) -> Value {
    let mut input = call.input.clone();
    if let Some(object) = input.as_object_mut() {
        object.remove("source_tree");
    }
    json!({"type":"tool_use", "id":call.id, "name":call.name, "input":input})
}

fn drain(cfg: &Config, state: &mut progress::State, turn: &Turn) -> Result<(), String> {
    loop {
        state.reload()?;
        let declaration = working_declaration(cfg, &state.session()?)?;
        let Some((declaration, call)) = declaration
            .as_ref()
            .and_then(|declaration| Some((declaration, declaration.pending.first()?)))
        else {
            reconcile_background_tasks(state)?;
            return forward_result(state.head());
        };
        let reason = "interrupted before this tool ran";
        let block = error_block(&call.id, reason);
        close_pending_call(state, &turn.request, declaration, call, &block, |_| {
            ToolResult::Cancelled {
                reason: reason.to_string(),
            }
        })?;
    }
}

/// The step failed. Every call it was running is closed as failed, so nothing
/// is left waiting for a result that will not come, and a step that answers a
/// prompt says why in the transcript. A tools-only run leaves that to its
/// harness, which reports the failure of its own call.
fn record_failure(
    cfg: &Config,
    state: &mut progress::State,
    turn: &Turn,
    error: &str,
) -> Result<(), String> {
    loop {
        state.reload()?;
        let declaration = working_declaration(cfg, &state.session()?)?;
        let Some((declaration, call)) = declaration
            .as_ref()
            .and_then(|declaration| Some((declaration, declaration.pending.first()?)))
        else {
            break;
        };
        let text = format!("the turn stopped before this tool completed: {error}");
        let block = error_block(&call.id, &text);
        close_pending_call(state, &turn.request, declaration, call, &block, |stub| {
            ToolResult::Failed {
                error: observation_path(stub),
            }
        })?;
    }
    if cfg.tools_only.is_none() {
        state.append(Transition::MessageAppend {
            entry: TranscriptEntry {
                message_id: client_key()?,
                session: cfg.session.clone(),
                role: Role::System,
                actor: "llm-step".to_string(),
                model: None,
                blocks: vec![Block::Text {
                    text: error.to_string(),
                }],
                proposal: None,
                source_tree_resolution: None,
            },
            payloads: Vec::new(),
        })?;
    }
    reconcile_background_tasks(state)
}

fn forward_result(terminal: &Oid) -> Result<(), String> {
    let dir = scratch("llm-step-result")?;
    let session_path = fresh("terminal-session");
    caos(["get-hash", terminal.as_str(), &session_path])?;
    link(&session_path, dir.join("session"))?;
    caos(["put", path(&dir), "/cas/out"])
}

fn source_tree_paths(state: &mut progress::State) -> Result<Vec<String>, String> {
    let source_trees = state.session()?.source_trees()?;
    let mut paths = Vec::with_capacity(source_trees.len());
    for source_tree in source_trees.values() {
        paths.push(materialize_source_tree(&source_tree.commit)?.0);
    }
    Ok(paths)
}

fn registry(cfg: &Config) -> Result<Vec<Value>, String> {
    // WHAT IS REGISTERED IS WHAT HAS NO PATH. A tool that lives in `std/` is
    // reachable as `caos-std/<name>` from any session whose tree mounts
    // caos, so `tool_help` describes it and `run_tool` runs it; registering it
    // as well is a second way to call one thing, and the two can disagree about
    // which version runs. `std/README.md` is the index a model reads instead.
    //
    // Everything below implements no entry and has no path, so declaring it here
    // is the only way to reach it at all.
    let mut registry = tools::declarations();
    if cfg.run_and_update_ref_image.is_some() {
        registry.extend(subagents::declarations());
        registry.push(async_work::declaration());
    }
    registry.push(json!({
        "name":"run_tool",
        "description":"Run a repository tool by session-relative path, e.g. feature/dirty/caos-tools/test. The tool runs with the containing source tree as its input. Nothing lists the available tools: each repository documents its own, and `tool_help` at a path gives that tool's parameters. Pass them under `arguments` as strings.",
        "input_schema":{"type":"object","properties":{
            "path":{"type":"string"}, "arguments":{"type":"object"}
        },"required":["path"]}
    }));
    Ok(registry)
}

/// Write the tool registry as JSON and stop.
///
/// A harness that drives the model itself (`caos mcp`) has to publish these
/// declarations to it. Nothing here reads a session: a listing describes
/// what the step CAN run, and is asked for before there is a session to
/// run it in. Repository tools are reached by PATH, through `tool_help` and
/// `run_tool`, and are not enumerated here — which is what makes this listing
/// TREE-INDEPENDENT, so it is the same answer whatever source trees a
/// session gains, and a client that ignores `tools/list_changed` stays
/// correct.
fn list_tools(cfg: &Config) -> Result<(), String> {
    let registry = registry(cfg)?;
    let dir = scratch("llm-step-tools")?;
    let file = dir.join("tools.json");
    let json = serde_json::to_vec(&registry)
        .map_err(|error| format!("encoding the tool registry: {error}"))?;
    fs::write(&file, json).map_err(|error| format!("writing {}: {error}", file.display()))?;
    caos(["put", path(&file), "/cas/out"])
}

fn failed_run_block(id: &str, tool: &str, error: &str) -> Value {
    error_block(
        id,
        &format!(
            "the `{tool}` tool failed to run: {}\n\nThe source tree is unchanged. This is the tool itself failing, not a non-zero exit from your command.",
            error.trim_end()
        ),
    )
}

fn result_block(id: &str, text: &str, is_error: bool) -> Value {
    let mut block = json!({
        "type":"tool_result",
        "tool_use_id":id,
        "content":[{"type":"text","text":text}],
    });
    if is_error {
        block["is_error"] = Value::Bool(true);
    }
    block
}

/// Tell the model which ArgTree the tool ran as: it is the key of
/// `GET /status/<hash>?all=1`, so it is how an agent looks at the tool's timing.
fn append_trace_key(block: &mut Value, record: &CallRecord) {
    let (Some(task), Some(content)) = (&record.task, block["content"].as_array_mut()) else {
        return;
    };
    content.push(json!({"type":"text","text":format!("trace: {task}")}));
}

fn error_block(id: &str, text: &str) -> Value {
    result_block(id, text, true)
}

fn literal_args(
    request: &str,
    oid: &Oid,
    what: &str,
    names: &[&str],
) -> Result<Vec<String>, String> {
    names
        .iter()
        .map(|name| {
            let argument = Path::new(request).join(name);
            if !argument.exists() {
                return Err(format!("{what} {oid} has no {name}"));
            }
            caos(["get", path(&argument)])?;
            if argument.is_dir() {
                return Err(format!("{what} {oid} has a tree-valued {name}"));
            }
            fs::read_to_string(&argument)
                .map(|value| value.trim().to_string())
                .map_err(|error| format!("reading {what} {oid} {name}: {error}"))
        })
        .collect()
}

fn literal_arg_tree(oid: &Oid, what: &str, names: &[&str]) -> Result<Vec<String>, String> {
    let materialized = fresh("literal-arg-tree");
    caos(["get-hash", oid.as_str(), &materialized])?;
    caos(["get", &materialized])?;
    if !Path::new(&materialized).is_dir() {
        return Err(format!("{what} {oid} is not an ArgTree"));
    }
    literal_args(&materialized, oid, what, names)
}

fn message(role: &str, content: Value) -> Value {
    json!({"role":role, "content":content})
}

fn canonical_payload_bytes(value: &Value) -> Result<Vec<u8>, String> {
    const PREFIX: &[u8] = b"{\"payload\":";
    let wrapped = canonical_bytes(&json!({"payload": value}))?;
    if !wrapped.starts_with(PREFIX) || !wrapped.ends_with(b"}\n") {
        return Err("canonical payload wrapper had an unexpected shape".to_string());
    }
    let mut bytes = wrapped[PREFIX.len()..wrapped.len() - 2].to_vec();
    bytes.push(b'\n');
    Ok(bytes)
}

fn user_text(text: &str) -> Value {
    message("user", Value::String(text.trim_end().to_string()))
}

fn response_text(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|block| block["type"] == "text")
        .filter_map(|block| block["text"].as_str())
        .collect::<Vec<_>>()
        .join("\n\n")
}

fn validated_tool_calls(
    stop_reason: &str,
    tool_uses: &[Value],
) -> Result<Option<Vec<Value>>, String> {
    match stop_reason {
        "tool_use" => durable_tool_calls(tool_uses).map(Some),
        "end_turn" if !tool_uses.is_empty() => {
            Err("stop_reason end_turn but response contains tool_use blocks".to_string())
        }
        _ => Ok(None),
    }
}

fn durable_tool_calls(tool_uses: &[Value]) -> Result<Vec<Value>, String> {
    if tool_uses.is_empty() {
        return Err("stop_reason tool_use but no tool_use blocks".to_string());
    }
    let mut ids = HashSet::new();
    tool_uses
        .iter()
        .enumerate()
        .map(|(index, call)| {
            let id = call
                .get("id")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("model tool_use block {index} has no string id"))?;
            if !ids.insert(id) {
                return Err(format!("model response repeats tool_use id {id:?}"));
            }
            let name = call
                .get("name")
                .and_then(Value::as_str)
                .ok_or_else(|| format!("model tool_use block {index} has no string name"))?;
            Ok(json!({
                "id":id,
                "name":name,
                "args":call.get("input").cloned().unwrap_or(Value::Null),
            }))
        })
        .collect()
}

fn client_key() -> Result<String, String> {
    let mut bytes = [0u8; 16];
    fs::File::open("/dev/urandom")
        .and_then(|mut file| file.read_exact(&mut bytes))
        .map_err(|error| format!("minting transcript message id: {error}"))?;
    let key = session_protocol::v3::oid::hex_lower(&bytes);
    ids::validate_client_key(&key)?;
    Ok(key)
}

fn self_curry(
    wc: Option<&str>,
    request: &Oid,
    current_id: &str,
    extras: &[(&str, Arg<'_>)],
) -> Result<String, String> {
    const MANAGED: &[&str] = &[
        "wc",
        "run",
        "base-head",
        "current-id",
        "current-tool",
        "ws",
        "scope",
        "tool-eval",
        "tool-lookup",
        "tool-args",
        "tool-git",
        "tool-in",
        "tool-writer",
        "tool-root",
        "op",
        "in",
        "result",
        "error",
    ];
    let unbind: Vec<&str> = MANAGED
        .iter()
        .copied()
        .filter(|name| Path::new(&arg(name)).exists())
        .collect();
    let mut bindings = Vec::new();
    if let Some(wc) = wc {
        bindings.push(("wc", Arg::Path(wc)));
    }
    bindings.extend([
        ("run", Arg::Lit(request.as_str())),
        ("current-id", Arg::Lit(current_id)),
    ]);
    bindings.extend_from_slice(extras);
    caos_recurry(Arg::Hash(&own_args_tree()?), &unbind, &bindings)
}

pub(crate) fn fresh_name(prefix: &str) -> String {
    static COUNTER: AtomicU32 = AtomicU32::new(0);
    let counter = COUNTER.fetch_add(1, Ordering::Relaxed);
    format!("{prefix}-{counter}")
}

pub(crate) fn fresh(prefix: &str) -> String {
    format!("/cas/{}", fresh_name(prefix))
}

#[cfg(test)]
mod tests;
