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

mod async_work;
mod cas_git;
mod githist;
mod progress;
mod record;
mod root;
mod source_trees;
mod subagents;
mod timing;
mod tools;

use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs;
use std::io::Read;
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Mutex, OnceLock};

use session_protocol::v3::apply::{apply, inherited_signature, mint, Transition};
use session_protocol::v3::canonical::canonical_bytes;
use session_protocol::v3::ids;
use session_protocol::v3::paths;
use session_protocol::v3::view::Session;
use session_protocol::v3::{
    reconcile, validate_spine, AsyncRecord, Block, CallRecord, CallStatus, ChildRecord, CodeOps,
    FilesOutcome, Identity, IdentityKind, Mode, ObjectStore, Oid, Owner, Role,
    SourceTreeRecord, SourceTreeResolution, SpawnIntent, TaskStatus, ToolResult, TranscriptEntry,
};
use serde_json::{json, Value};
use worker_common::{
    arg, caos, caos_curry, caos_recurry, cas_hash, cas_kind, eval_then_catching, link,
    own_args_tree, path, prepare_request, read_arg, read_arg_opt, run_request_then_catching,
    scratch, Arg,
};

const MAX_TOKENS: u64 = 64000;

/// One step, or every step of one session.
///
/// A job that names an `affinity` (its caller passes the session) on an image
/// that declares itself resident (std/git-runtime, the image this binary is baked onto) is answered by a
/// process that STAYS: it finishes with `caos next`, and the server hands the
/// session's next step to it rather than to a new container
/// (design/daemons.md). A tool call is three steps, so that is three starts
/// saved, and what the last step read of the session is already in hand
/// (`CasStore::new`).
///
/// What is kept between jobs is objects, by the hash of their content, and
/// nothing else: every job opens the session from its own arguments, as a new
/// process would. The program is part of the image (std/image-with-worker), so a
/// caller that names a session's affinity gets this code and no other.
///
/// A step that fails ends the process, as it always has. The job fails, and
/// the session's next step starts a new one.
fn main() -> std::process::ExitCode {
    use std::process::ExitCode;
    let mut job = 0u32;
    loop {
        job += 1;
        timing::start();
        // Which of this process's jobs this is: what shows, in a step's
        // timing, that it was answered by a process that had stayed.
        timing::phase(&format!("job {job}"));
        let outcome = run();
        if let Err(error) = &outcome {
            eprintln!("llm-step: {error}");
        }
        timing::phase("exit");
        timing::leave();
        if outcome.is_err() {
            return ExitCode::FAILURE;
        }
        if !stays() {
            return ExitCode::SUCCESS;
        }
        // `caos next` posts this job's result and returns with the next job's
        // arguments at /cas/args: 0 for a job, 10 to leave.
        match std::process::Command::new("caos").arg("next").status() {
            Ok(status) if status.success() => {}
            Ok(status) if status.code() == Some(10) => return ExitCode::SUCCESS,
            Ok(status) => {
                eprintln!("llm-step: caos next: {status}");
                return ExitCode::FAILURE;
            }
            Err(error) => {
                eprintln!("llm-step: running caos next: {error}");
                return ExitCode::FAILURE;
            }
        }
    }
}

/// Whether to stay for the session's next step: the image allows it and the
/// job is keyed. `caos next` is refused otherwise, and a refusal would fail a
/// job that had succeeded.
fn stays() -> bool {
    std::env::var_os("CAOS_RESIDENT").is_some_and(|value| value == "1")
        && std::path::Path::new(&arg("affinity")).exists()
}

#[derive(Clone)]
struct Config {
    system: String,
    grep_image: Option<String>,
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
    merge_refs: Option<String>,
    model: String,
    /// The model: the request this step runs for each round, its
    /// `model-request`. A template that takes `{message, request-id}` and
    /// returns the API's response JSON as a blob, with whatever arguments of
    /// its own its caller bound: the model's name as `model`, which the step
    /// reads off it (`model_name`), and for std/model-http the API's address
    /// as `base-url`. The step calls no API itself and binds no model of its
    /// own. `None` only for a run that answers no model. See
    /// [`dispatch_model_round`].
    model_request: Option<String>,
    session: String,
}

/// Where a model request's arg tree at `dir` keeps its binding of `name`,
/// whether or not it has one. Both shapes of an arg tree are read, the curry
/// node `{base, args/<name>}` and the flat `{base, <name>}`, as a tool's `help`
/// is (tools.rs, `std_tool`).
fn model_request_arg(dir: &str, name: &str) -> Result<String, String> {
    caos(["get", dir])?;
    let args = format!("{dir}/args");
    if Path::new(&args).exists() {
        caos(["get", &args])?;
        return Ok(format!("{args}/{name}"));
    }
    Ok(format!("{dir}/{name}"))
}

/// The model's name, read off a model request's arg tree at `dir`: its `model`
/// binding. The step puts it in every round's request body and signs the
/// model's entries with it, so the name travels with the worker that answers
/// to it and a step is told one thing, not two.
///
/// It does not matter how the binding got there: a caller curried it on, or
/// the worker's own expression binds one.
fn model_name(dir: &str) -> Result<Option<String>, String> {
    let file = model_request_arg(dir, "model")?;
    if !Path::new(&file).exists() {
        return Ok(None);
    }
    caos(["get", &file])?;
    let name = fs::read_to_string(&file).map_err(|error| format!("reading {file}: {error}"))?;
    let name = name.trim();
    Ok((!name.is_empty()).then(|| name.to_string()))
}

/// The model name this step's own arguments give: its model request's, when
/// it was given one.
fn inherited_model_name() -> Result<Option<String>, String> {
    let request = arg("model-request");
    if Path::new(&request).exists() {
        return model_name(&request);
    }
    Ok(None)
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
        // The model is a request (see `dispatch_model_round`), and the caller
        // gives it. The step calls no API itself, so it reads no key: the model
        // request holds its own. What configures a model goes on that request
        // and nowhere else, so the two arguments the step once took for the
        // worker it bound itself are refused by name, not ignored. (`model` is
        // still what a harness's recorded event names its model with: see
        // `record`.)
        for (name, gone) in [("base-url", true), ("model", record.is_none())] {
            if gone && read_arg_opt(name)?.is_some() {
                return Err(format!(
                    "llm-step takes no --{name}: bind it on the --model-request, the model \
                     worker this step runs (std/model-api-anthropic-opus-4-8, or a curry \
                     of std/model-http with --model and --base-url)"
                ));
            }
        }
        let model_request = image_arg("model-request")?;
        if answers_model && model_request.is_none() {
            return Err(
                "llm-step has no model to run: pass --model-request, a model worker with \
                 the model's name bound on it as `model` (std/model-api-anthropic-opus-4-8, \
                 or a curry of std/model-http, std/model-anthropic or std/model-openai)"
                    .to_string(),
            );
        }
        Ok(Self {
            system: match answers_model {
                true => read_arg("system")?,
                false => String::new(),
            },
            grep_image: image_arg("grep-image")?,
            run_and_update_ref_image,
            tools_only,
            tool_call,
            max_result_chars,
            record,
            list_tools,
            merge_refs: read_arg_opt("merge-refs")?,
            model: match answers_model {
                false => String::new(),
                true => model_name(&arg("model-request"))?.ok_or(
                    "the --model-request binds no `model`: curry the model's name onto it \
                     (`--model=<name>`), which is where the step reads it",
                )?,
            },
            model_request,
            // A listing describes tools, which no session owns.
            session: match (read_arg_opt("session")?.or(read_arg_opt("conversation")?), list_tools) {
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
    // The server hands every job that names an `affinity` to the process that
    // owns it (`main`), and a caller chooses the value. So it is not a free
    // choice: it is the session, and a job that names another's is refused
    // before it reads or writes anything.
    if let Some(affinity) = read_arg_opt("affinity")? {
        if affinity != cfg.session {
            return Err(format!(
                "--affinity is {affinity:?}, not this job's session {:?}",
                cfg.session
            ));
        }
    }
    if cfg.list_tools {
        return list_tools(&cfg);
    }
    if let Some(request) = &cfg.record {
        return record::run(&cfg.session, request);
    }
    let mut state = progress::State::open(&cfg.session)?;
    timing::phase("state.open");
    // Which commit this run opened: with the phase times, what a slow node
    // cost for a session of that length.
    timing::phase(&format!("head {}", state.head()));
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
    if !state.on_spine(head)? {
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
    if tool == MODEL_ROUND {
        return model_callback(cfg, state, turn);
    }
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
        let view = state.session()?;
        let anchored = context_and_anchor_with_store(state.store(), &view)?;
        let source_tree_roots = materialize_source_tree_list(&anchored.base_trees)?;
        let previous = state.head().clone();
        // The model is another worker: the round is dispatched as a request,
        // and `model_callback` carries on from its reply. Appended or not --
        // the transcript may have moved under the model, a prompt or an
        // interruption arriving -- its next look decides.
        return llm_round(cfg, anchored, &source_tree_roots, &previous, turn);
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
    let stub =
        existing.unwrap_or_else(|| CallSite::new(request, declaration, call).stub(target));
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
fn working_declaration(
    cfg: &Config,
    view: &Session<'_>,
) -> Result<Option<Declaration>, String> {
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

/// The id of the message with which the step itself declares `call`
/// (`declare_requested_call`): made from the call's id, so whether a call is
/// declared, and where, is a question about a NAME in the transcript's listing
/// and not a search of its entries. Every such id starts with `DECLARED_CALL`.
const DECLARED_CALL: &str = "declared-call-";

fn declaration_id(call: &str) -> Result<String, String> {
    let plain = format!("{DECLARED_CALL}{}", paths::admit_external_id(call));
    if paths::validate_protocol_id_component(&plain).is_ok() {
        return Ok(plain);
    }
    // Too long to be a name as it is.
    let hashed = ids::protocol_id("declared-call", &json!({ "call": call }))?;
    Ok(format!("{DECLARED_CALL}{hashed}"))
}

/// The message that declares call `id`, if one does.
///
/// Looked up, not searched for, wherever that is possible: a call that has
/// started names its declaration in its record, and one the step declared is
/// under `declaration_id`. Only a call some other writer declared and that has
/// not started is searched for, newest first; it was declared a moment ago, so
/// it is near the end. Reading every entry to learn that a call is NOT
/// declared is what made a tool call cost more the longer its session was.
fn declaring_entry(view: &Session<'_>, id: &str) -> Result<Option<TranscriptEntry>, String> {
    let declares = |entry: &TranscriptEntry| {
        entry.role == Role::Assistant && entry.tool_uses().any(|(call, _, _)| call == id)
    };
    let mut named = Vec::new();
    if let Some(record) = view.tool(id)? {
        named.push(record.declaration_message);
    }
    named.push(declaration_id(id)?);
    for message_id in named {
        let Some(ordinal) = view.transcript_ordinal(&message_id)? else {
            continue;
        };
        if let Some((_, entry)) = view.transcript_entry(ordinal)? {
            if declares(&entry) {
                return Ok(Some(entry));
            }
        }
    }
    last_matching(view, |_, entry| declares(&entry).then_some(entry))
}

/// The declaration that carries call `id`, if a message declared it.
fn declaration_of(view: &Session<'_>, id: &str) -> Result<Option<Declaration>, String> {
    declaring_entry(view, id)?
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

struct AnchoredContext {
    messages: Vec<Value>,
    anchor_trees: BTreeMap<String, SourceTreeRecord>,
    base_trees: Vec<(String, SourceTreeRecord)>,
}

#[cfg(test)]
fn context_messages(view: &Session<'_>) -> Result<Vec<Value>, String> {
    Ok(context_and_anchor_impl(None, view, &mut |_, _| Ok(None))?.messages)
}

#[cfg(test)]
fn context_messages_with_store(
    store: &dyn ObjectStore,
    view: &Session<'_>,
) -> Result<Vec<Value>, String> {
    Ok(context_and_anchor_impl(Some(store), view, &mut |_, _| Ok(None))?.messages)
}

#[cfg(test)]
fn context_and_anchor_with(
    store: &dyn ObjectStore,
    view: &Session<'_>,
    load_agents_md: &mut impl FnMut(&str, &SourceTreeRecord) -> Result<Option<String>, String>,
) -> Result<AnchoredContext, String> {
    context_and_anchor_impl(Some(store), view, load_agents_md)
}

fn context_and_anchor_with_store(
    store: &dyn ObjectStore,
    view: &Session<'_>,
) -> Result<AnchoredContext, String> {
    context_and_anchor_impl(Some(store), view, &mut |name, record| {
        let (root, _) = materialize_source_tree(&record.commit)?;
        source_trees::read_agents_md(name, &root, |rules| {
            caos(["get", path(rules)]).map(|_| ())
        })
    })
}

fn append_turn_source_context(
    messages: &mut [Value],
    entries: &BTreeMap<String, SourceTreeRecord>,
    last_emitted: &mut BTreeMap<String, Oid>,
    seen_base_groups: &mut std::collections::BTreeSet<String>,
    load_agents_md: &mut impl FnMut(&str, &SourceTreeRecord) -> Result<Option<String>, String>,
) -> Result<(), String> {
    let Some(last) = messages.last_mut() else {
        return Ok(());
    };
    if last.get("role").and_then(Value::as_str) != Some("user") {
        return Ok(());
    };
    let mut additions = Vec::new();
    let snapshot: BTreeMap<String, Oid> = entries
        .iter()
        .map(|(path, rec)| (path.clone(), rec.commit.clone()))
        .collect();
    if snapshot != *last_emitted {
        additions.push(source_trees::format_commit_entries(entries)?);
        *last_emitted = snapshot;
    }
    for (name, record) in source_trees::base_entries(entries) {
        let group = source_trees::base_group_key(&name).to_string();
        if seen_base_groups.insert(group) {
            if let Some(instructions) = load_agents_md(&name, &record)? {
                additions.push(instructions);
            }
        }
    }
    if additions.is_empty() {
        return Ok(());
    }
    match last.get_mut("content") {
        Some(Value::String(text)) => {
            for addition in additions {
                if !text.is_empty() {
                    text.push_str("\n\n");
                }
                text.push_str(&addition);
            }
        }
        Some(Value::Array(blocks)) => {
            for addition in additions {
                blocks.push(json!({"type": "text", "text": addition}));
            }
        }
        _ => return Ok(()),
    }
    Ok(())
}

fn context_and_anchor_impl(
    store: Option<&dyn ObjectStore>,
    view: &Session<'_>,
    load_agents_md: &mut impl FnMut(&str, &SourceTreeRecord) -> Result<Option<String>, String>,
) -> Result<AnchoredContext, String> {
    let entries = view.transcript(0, view.transcript_len()?)?;
    let mut tree_cache = source_trees::SourceTreeCache::default();
    let (head_tree, boundary_trees) = match store {
        Some(store) => source_trees::assistant_boundary_trees(store, view, &entries)?,
        None => (None, BTreeMap::new()),
    };
    let anchor_trees = match store {
        Some(store) => source_trees::anchored_trees_with_cache(
            store,
            view,
            head_tree.as_ref(),
            &boundary_trees,
            &mut tree_cache,
        )?,
        None => view.source_trees()?,
    };
    let anchored_base = source_trees::base_entries(&anchor_trees);
    let mut seen_base_groups: std::collections::BTreeSet<String> = anchored_base
        .iter()
        .map(|(name, _)| source_trees::base_group_key(name).to_string())
        .collect();
    let mut last_emitted: BTreeMap<String, Oid> = anchor_trees
        .iter()
        .map(|(path, rec)| (path.clone(), rec.commit.clone()))
        .collect();
    let mut messages = Vec::new();
    for (ordinal, _, entry) in &entries {
        let ordinal = *ordinal;
        match entry.role {
            Role::User | Role::System => {
                let text = entry
                    .blocks
                    .iter()
                    .filter_map(|block| match block {
                        Block::Text { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect::<Vec<_>>()
                    .join("\n\n");
                messages.push(user_text(&text));
            }
            Role::Assistant => {
                if let (Some(store), Some(tree_oid)) = (store, boundary_trees.get(&ordinal)) {
                    let trees = tree_cache.read_root(store, tree_oid)?;
                    append_turn_source_context(
                        &mut messages,
                        &trees,
                        &mut last_emitted,
                        &mut seen_base_groups,
                        load_agents_md,
                    )?;
                }
                let response_path = format!(
                    "{}/response.json",
                    paths::transcript_payload_dir(ordinal, &entry.message_id)
                );
                let response: Value = serde_json::from_slice(&view.payload(&response_path)?)
                    .map_err(|error| format!("parsing {response_path}: {error}"))?;
                let blocks = response
                    .as_array()
                    .cloned()
                    .ok_or_else(|| format!("{response_path} is not a JSON array"))?;
                messages.push(message("assistant", Value::Array(blocks)));
                // Every `tool_use` is answered, in declaration order. A call that
                // never finished -- its turn was interrupted, or the process
                // driving it died -- is answered as such, so the model reads a
                // well-formed history.
                let mut results = Vec::new();
                for (id, _, _) in entry.tool_uses() {
                    let finished = view.tool(id)?.filter(CallRecord::is_terminal);
                    let Some(tool) = finished else {
                        results.push(error_block(id, "this call did not finish"));
                        continue;
                    };
                    let observation =
                        format!("{}/observation.json", paths::call_payload_dir(id));
                    let observation: Value =
                        serde_json::from_slice(&view.payload(&observation)?)
                            .map_err(|error| format!("parsing {observation}: {error}"))?;
                    results.push(render_tool_observation(view, &tool, observation)?);
                }
                if !results.is_empty() {
                    messages.push(message("user", Value::Array(results)));
                }
            }
        }
    }
    let head_trees = match (store, head_tree.as_ref()) {
        (Some(store), Some(tree_oid)) => tree_cache.read_root(store, tree_oid)?,
        _ => view.source_trees()?,
    };
    append_turn_source_context(
        &mut messages,
        &head_trees,
        &mut last_emitted,
        &mut seen_base_groups,
        load_agents_md,
    )?;
    Ok(AnchoredContext {
        messages,
        anchor_trees,
        base_trees: anchored_base,
    })
}

fn render_tool_observation(
    view: &Session<'_>,
    tool: &CallRecord,
    observation: Value,
) -> Result<Value, String> {
    if observation.get("type").and_then(Value::as_str) == Some("tool_result") {
        return Ok(observation);
    }
    if tool.name == subagents::SPAWN_TOOL {
        let child_id = observation["child"]
            .as_str()
            .ok_or("spawn observation has no child")?;
        let child = view
            .child(child_id)?
            .ok_or_else(|| format!("spawn tool {} has no child record {child_id}", tool.id))?;
        return Ok(subagents::spawn_result(
            &tool.id,
            &child.id,
            &child.request,
            &child.relay,
        ));
    }
    Ok(result_block(
        &tool.id,
        &observation.to_string(),
        tool.status == CallStatus::Conflict,
    ))
}

/// Ask the model for the next message, to be appended on top of `previous`.
/// The model is another worker, so this only starts the round: the step exits,
/// and [`model_callback`] appends the reply and carries on.
fn llm_round(
    cfg: &Config,
    anchored: AnchoredContext,
    source_trees: &[String],
    previous: &Oid,
    turn: &Turn,
) -> Result<(), String> {
    let AnchoredContext {
        messages,
        anchor_trees,
        base_trees,
    } = anchored;
    let body = json!({
        "model": cfg.model,
        "max_tokens": MAX_TOKENS,
        "thinking": {"type": "adaptive"},
        "cache_control": {"type": "ephemeral"},
        "system": format!(
            "{}{}{}",
            cfg.system,
            source_trees::context(&anchor_trees)?,
            source_trees::repository_context(&base_trees, source_trees)?,
        ),
        "tools": registry(cfg)?,
        "messages": messages,
    });
    let model = cfg
        .model_request
        .as_ref()
        .ok_or("a step that answers the model needs a model request")?;
    dispatch_model_round(model, &turn.request, &body, previous)
}

/// The id a model round's callback carries as `current-tool`. No tool can be
/// named this: a tool name has no space in it.
const MODEL_ROUND: &str = "model round";

/// Ask for the next message by RUNNING A REQUEST: the model's template with
/// the request body bound as `message`, and this step as its callback. The
/// step then exits, as it does for a tool call, and [`model_callback`] appends
/// the reply. This is the only way the step reaches a model: it holds no API
/// key and opens no connection to one.
///
/// The template is any caos request template that takes `{message, request-id}`
/// and returns the API's response JSON as a blob, the contract of an actor
/// (std/actor/README.md). std/model-http meets it by calling the API; a test can
/// put a scripted model with its state on a branch there, and nothing has to
/// stay alive to serve it. The model job owns a reply that hits the token cap:
/// this step does not continue one.
///
/// `request-id` is the head the message will be appended to. It makes the
/// request unique to this point in this session, so the answer to one round is
/// never the cached answer to another, and a retry of the same round names the
/// same request.
fn dispatch_model_round(
    model: &str,
    request: &Oid,
    body: &Value,
    previous: &Oid,
) -> Result<(), String> {
    let dir = scratch("llm-step-model-message")?;
    let file = dir.join("message");
    fs::write(&file, body.to_string())
        .map_err(|error| format!("staging the model message: {error}"))?;
    let message = fresh("model-message");
    caos(["put", path(&file), &message])?;
    let mut bindings = vec![
        ("message", Arg::Path(&message)),
        ("request-id", Arg::Lit(previous.as_str())),
    ];
    // THE STEP PROVIDES THE AFFINITY. A resident process is keyed by
    // `affinity`, and the step passes on its own, which is its session (`run`
    // refuses any other): one model process answers every round of a session,
    // as one step process answers every step of it. A step that has none gets
    // a model process per round, as it gets a step process per step. A model
    // request that binds its own keeps it: an actor's is the branch its state
    // lives on (std/model-scripted), which is not this step's to replace.
    let affinity = match read_arg_opt("affinity")? {
        Some(affinity)
            if !Path::new(&model_request_arg(&arg("model-request"), "affinity")?).exists() =>
        {
            Some(affinity)
        }
        _ => None,
    };
    if let Some(affinity) = &affinity {
        bindings.push(("affinity", Arg::Lit(affinity)));
    }
    let model = prepare_request(Arg::Hash(model), &bindings)?;
    let me = self_curry(
        None,
        request,
        MODEL_ROUND,
        &[
            ("current-tool", Arg::Lit(MODEL_ROUND)),
            ("model-previous", Arg::Lit(previous.as_str())),
        ],
    )?;
    let dispatched = run_request_then_catching(&model, Arg::Hash(&me));
    timing::phase("model dispatch");
    dispatched.map_err(|error| format!("launching the model request {model}: {error}"))
}

/// The second leg of [`dispatch_model_round`]: the model request's reply, or
/// its failure, which fails the turn as a failed API call does.
fn model_callback(cfg: &Config, state: &mut progress::State, turn: &Turn) -> Result<(), String> {
    timing::phase("model wait");
    if Path::new(&arg("error")).exists() {
        return Err(format!("the model request failed: {}", read_arg("error")?));
    }
    let previous = Oid::parse(&read_arg("model-previous")?, "model round head")?;
    let response: Value = serde_json::from_str(&read_arg("result")?)
        .map_err(|error| format!("the model request's reply is not JSON: {error}"))?;
    let stop = response["stop_reason"].as_str().unwrap_or("").to_string();
    let blocks = response["content"]
        .as_array()
        .cloned()
        .ok_or("the model request's reply has no content array")?;
    append_model_response(cfg, state, &blocks, &stop, &previous)?;
    resume(cfg, state, turn)
}

/// Append the model's message on top of `previous`. One that lands on a moved
/// head is not appended: the transcript changed under the model, and the caller
/// looks again.
fn append_model_response(
    cfg: &Config,
    state: &mut progress::State,
    blocks: &[Value],
    stop: &str,
    previous: &Oid,
) -> Result<(), String> {
    let tool_uses: Vec<Value> = blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .cloned()
        .collect();
    let durable = validated_tool_calls(stop, &tool_uses)?;
    if stop == "max_tokens" {
        return Err(format!(
            "LLM round still hit stop_reason \"max_tokens\" after the model request's continuations; the response would not converge and the turn fails here"
        ));
    }
    if !matches!(stop, "end_turn" | "tool_use") {
        return Err(format!(
            "LLM round ended with stop_reason {stop:?} (only end_turn and tool_use are handled; the turn fails here by design for now)"
        ));
    }
    let transition = model_transition(cfg, state, blocks, durable.as_deref().unwrap_or(&[]))?;
    let _ = state.try_append_at(previous, transition)?;
    Ok(())
}

fn model_transition(
    cfg: &Config,
    state: &progress::State,
    blocks: &[Value],
    calls: &[Value],
) -> Result<Transition, String> {
    model_transition_by(
        &cfg.session,
        &cfg.model,
        Some(&cfg.model),
        state,
        blocks,
        calls,
        None,
    )
}

/// The assistant message for a model's response: its text, and a `tool_use`
/// block per call with the call's arguments as a payload. With the author and
/// model named, for a caller whose model is not this step's: a harness that
/// answers the model itself.
fn model_transition_by(
    session: &str,
    actor: &str,
    model: Option<&str>,
    state: &progress::State,
    blocks: &[Value],
    calls: &[Value],
    message_id: Option<String>,
) -> Result<Transition, String> {
    // A caller that must find the message again by name gives its id.
    let message_id = match message_id {
        Some(message_id) => message_id,
        None => client_key()?,
    };
    let ordinal = state.session()?.transcript_len()?;
    let dir = paths::transcript_payload_dir(ordinal, &message_id);
    let mut payloads = vec![(
        "response.json".to_string(),
        canonical_payload_bytes(&Value::Array(blocks.to_vec()))?,
    )];
    let mut entry_blocks = Vec::new();
    let text = response_text(blocks);
    if !text.is_empty() {
        entry_blocks.push(Block::Text { text });
    }
    for call in calls {
        let raw_id = call["id"]
            .as_str()
            .ok_or("durable tool call has no string id")?;
        let name = call["name"]
            .as_str()
            .ok_or("durable tool call has no string name")?;
        let admitted = paths::admit_external_id(raw_id);
        let payload_name = format!("args-{admitted}.json");
        payloads.push((
            payload_name.clone(),
            canonical_payload_bytes(call.get("args").unwrap_or(&Value::Null))?,
        ));
        entry_blocks.push(Block::ToolUse {
            id: raw_id.to_string(),
            name: name.to_string(),
            arguments: format!("{dir}/{payload_name}"),
        });
    }
    Ok(Transition::MessageAppend {
        entry: TranscriptEntry {
            message_id,
            session: session.to_string(),
            role: Role::Assistant,
            actor: actor.to_string(),
            model: model.map(str::to_string),
            blocks: entry_blocks,
            proposal: None,
            source_tree_resolution: None,
        },
        payloads,
    })
}

/// Whether the step has declared `call`, or the call has started (which needs
/// a declaration). Two lookups: a record, and a name in the transcript's
/// listing. The usual answer is no, and it must not cost a read of every
/// entry to give it.
///
/// It does not look for a declaration under any other id. A call that a step
/// from before `declaration_id` declared and did not start, retried by this
/// one, is declared a second time; the newer declaration is the one worked on.
fn call_declared(view: &Session<'_>, call: &str) -> Result<bool, String> {
    Ok(view.tool(call)?.is_some() || view.transcript_ordinal(&declaration_id(call)?)?.is_some())
}

/// Declare `call` -- an assistant message carrying its `tool_use` -- unless a
/// message already has.
///
/// This is the half of a tool call a harness that drives the model itself
/// cannot record for itself: the model's `tool_use`, which the call's result
/// answers. It is authored by the newest prompt's actor, as the harness's own
/// declaration was, and names no model: the harness does not say which. Its
/// message id is `declaration_id`, so a retry finds it by name.
fn declare_requested_call(
    state: &mut progress::State,
    call: &str,
    name: &str,
    arguments: &Value,
) -> Result<(), String> {
    loop {
        let view = state.session()?;
        if call_declared(&view, call)? {
            return Ok(());
        }
        let actor = newest_user_actor(&view)?;
        drop(view);
        let blocks = [json!({"type": "tool_use", "id": call, "name": name, "input": arguments})];
        let calls = [json!({"id": call, "name": name, "args": arguments})];
        let transition = model_transition_by(
            &state_session_id(state)?,
            &actor,
            None,
            state,
            &blocks,
            &calls,
            Some(declaration_id(call)?),
        )?;
        let expected = state.head().clone();
        match state.try_append_at(&expected, transition)? {
            progress::TryAppend::Appended(_) => return Ok(()),
            progress::TryAppend::HeadChanged(_) => continue,
        }
    }
}

/// The result of a tools-only run: the call's own record, so a caller with only
/// the run's result needs no access to the session to read it.
///
/// - `observation`: what the tool said, in the bytes the session holds. For
///   a completed call that is the `tool_result` JSON the model would be shown;
///   for a failed one, its error; for a cancelled one, the reason.
/// - `status`: `complete`, `failed` or `cancelled` -- which of those the
///   observation is.
/// - `spilled`: present only when the call's text was longer than
///   `--max-result-chars` and was saved in the session: the path, then the
///   blob's hash, on two lines. `observation` is still the whole of it; deciding
///   what a reader is shown instead is the caller's.
/// - `session`: the session as it now stands.
fn forward_tool_result(cfg: &Config, state: &mut progress::State, call: &str) -> Result<(), String> {
    let view = state.session()?;
    let tool = view
        .tool(call)?
        .ok_or_else(|| format!("no call {call} is recorded"))?;
    let (status, observation) = match &tool.result {
        Some(ToolResult::Complete { observation, .. }) => ("complete", view.payload(observation)?),
        Some(ToolResult::Failed { error }) => ("failed", view.payload(error)?),
        Some(ToolResult::Cancelled { reason }) => ("cancelled", reason.clone().into_bytes()),
        None => return Err(format!("call {call} has no result to forward")),
    };
    drop(view);
    // Saved BEFORE the result is forwarded, so the `session` it carries is
    // the one that holds the file.
    let spilled = match status {
        "complete" => spill_oversized(cfg, state, call, &observation),
        _ => None,
    };
    let mut files: Vec<(&str, &[u8])> =
        vec![("status", status.as_bytes()), ("observation", observation.as_slice())];
    if let Some(spilled) = &spilled {
        files.push(("spilled", spilled.as_bytes()));
    }
    forward_files(state.head(), &files)
}

/// Where a tools-only run keeps a result too long to hand back: one file per
/// call at the session's root. Plain files there are inert to everything
/// that walks the tree -- only code references (`Mode::Commit`) are source
/// trees -- and `read` reaches them like any other path.
const RESULTS_DIR: &str = "tool-results";

/// Save a completed call's text in the session when it is longer than
/// `--max-result-chars`, and say where: `"<path>\n<blob hash>"`.
///
/// Claude Code refuses an MCP result past its token limit and writes the whole
/// of it to a file on ITS disk, which the model usually cannot open. A file in
/// the session is part of the commit this call leaves, so it travels with
/// the session (a push, a fork, a resume) and `read` can fetch it wherever
/// the session can be read -- by path, or by blob hash as a bare `root`.
///
/// `None` when there is nothing to save, or saving failed: a failure here never
/// costs the caller its result, which is then returned whole as before.
fn spill_oversized(
    cfg: &Config,
    state: &mut progress::State,
    call: &str,
    observation: &[u8],
) -> Option<String> {
    if cfg.max_result_chars == 0 {
        return None;
    }
    let text = observation_text(observation)?;
    if text.chars().count() <= cfg.max_result_chars {
        return None;
    }
    let path = format!("{RESULTS_DIR}/{}.txt", paths::admit_external_id(call));
    let files = vec![(path.clone(), Some((Mode::Blob, text.into_bytes())))];
    if let Err(error) = state.append(Transition::FilesApply { files }) {
        eprintln!("llm-step: could not save the result of {call} in the session: {error}");
        return None;
    }
    let blob = state
        .session()
        .and_then(|view| view.snapshot().entry(&path))
        .ok()
        .flatten()
        .map(|entry| entry.oid.to_string())
        .unwrap_or_default();
    Some(format!("{path}\n{blob}"))
}

/// The text of a completed call's observation, as a reader of it is shown it:
/// the `content` of the `tool_result` JSON, its text blocks joined, or the JSON
/// itself when it is neither. This mirrors `caos mcp`'s `tool_outcome`, which
/// this crate cannot call, so the two agree on what "the text" is.
fn observation_text(observation: &[u8]) -> Option<String> {
    let value: Value = serde_json::from_slice(observation).ok()?;
    let content = value.get("content").unwrap_or(&value);
    if let Some(blocks) = content.as_array() {
        let text: Vec<&str> = blocks
            .iter()
            .filter(|block| block.get("type").and_then(Value::as_str) == Some("text"))
            .filter_map(|block| block.get("text").and_then(Value::as_str))
            .collect();
        if !text.is_empty() {
            return Some(text.join("\n"));
        }
    }
    Some(match content.as_str() {
        Some(text) => text.to_string(),
        None => content.to_string(),
    })
}

/// The run's result: `files` and the session as it stands at `head`, under
/// `session`. By reference, so the session itself is not copied.
fn forward_files(head: &Oid, files: &[(&str, &[u8])]) -> Result<(), String> {
    let dir = scratch("llm-step-result")?;
    for (name, bytes) in files {
        fs::write(dir.join(name), bytes)
            .map_err(|error| format!("writing the result's {name}: {error}"))?;
    }
    let session_path = fresh("terminal-session");
    caos(["get-hash", head.as_str(), &session_path])?;
    link(&session_path, dir.join("session"))?;
    caos(["put", path(&dir), "/cas/out"])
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
    format!(
        "{}/op.json",
        paths::call_payload_dir(&site.call.id)
    )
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
    if let Some(existing) = state
        .session()?
        .tool(&call.id)?
    {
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

    let target = match resolve_target(&state.session()?, call) {
        Ok(target) => target,
        Err(error) => {
            let block = error_block(&call.id, &error);
            site.failed(state, &block, None)?;
            return Ok(true);
        }
    };

    if githist::is_builtin(&call.name) {
        let (source, head) = match target {
            Target::SourceTree { name, commit } => (Some(name), commit),
            Target::Files => (None, state.head().clone()),
        };
        // Git answers these, so a repository is made for them.
        let git = progress::State::scratch_store()?;
        let block = githist::execute(
            &git,
            cfg.merge_refs.as_deref(),
            &head,
            &call_without_source_tree(call),
            &call.name,
        );
        site.complete(state, block, source.map(|name| (name, head)), None, None)?;
        return Ok(true);
    }

    if tools::is_inline(&call.name) {
        execute_inline(state, &site, target)?;
        return Ok(true);
    }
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
    let session = state.session()?.tree().clone();
    match prepare_compute(
        &scoped,
        &scoped_call,
        &ws,
        &wc,
        session.as_str(),
        request,
    )? {
        Prepared::Result(block) => {
            site.complete(state, block, name.map(|name| (name, commit)), None, None)?;
            Ok(true)
        }
        Prepared::Evaluation => Ok(false),
        Prepared::Task(task) => {
            let record = CallRecord {
                id: call.id.clone(),
                name: call.name.clone(),
                declaration_message: declaration.message_id.clone(),
                source_tree_name: name,
                input_commit: Some(commit),
                status: CallStatus::Started,
                task: Some(task.clone()),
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
                    record: record.clone(),
                },
            )? {
                progress::TryAppend::HeadChanged(_) => Ok(true),
                progress::TryAppend::Appended(_) => {
                    dispatch_started(request, call, &record)?;
                    Ok(false)
                }
            }
        }
    }
}

fn resolve_target(view: &Session<'_>, call: &Call) -> Result<Target, String> {
    let requested = call
        .input
        .get("source_tree")
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    if requested.is_none() {
        if matches!(call.name.as_str(), "bash" | "grep") {
            return Ok(Target::Files);
        }
        if tools::is_inline(&call.name) {
            return Ok(Target::Files);
        }
        if path_is_scoped(&call.name) {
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

fn inline_files_path(call: &Call) -> Option<(&'static str, String)> {
    if !tools::is_inline(&call.name) {
        return None;
    }
    let key = if call.name == "ls" {
        "path"
    } else {
        "file-path"
    };
    let path = call
        .input
        .get(key)
        .and_then(Value::as_str)
        .or_else(|| (call.name == "ls").then_some("."))?
        .trim()
        .trim_start_matches('/');
    Some((key, path.to_string()))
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
    Task(Oid),
}

#[allow(clippy::too_many_arguments)]
fn prepare_compute(
    cfg: &Config,
    call: &Call,
    ws: &str,
    wc: &str,
    // The session tree oid: what a `{tree}`/`{commit}` ARGUMENT's path
    // resolves against, which is not the source tree the tool runs in.
    session: &str,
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
        "grep" if cfg.grep_image.is_some() => prepare_grep(cfg, &clean, ws),
        name => Ok(Prepared::Result(error_block(
            &call.id,
            &format!("unavailable tool {name:?}; use run_tool with its session-relative path"),
        ))),
    }
}

fn prepare_grep(cfg: &Config, call: &Value, ws: &str) -> Result<Prepared, String> {
    let (scope, _) = match tools::grep_precheck(call, ws) {
        Ok(scope) => scope,
        Err(block) => return Ok(Prepared::Result(block)),
    };
    let pattern = call["input"]["pattern"]
        .as_str()
        .ok_or("grep precheck admitted no string pattern")?;
    let image = cfg.grep_image.as_deref().ok_or("grep image is absent")?;
    // The SCOPE, not the whole tree -- which is why a scoped grep is cheap, and
    // the example every other reader now follows.
    let curried = caos_curry(Arg::Hash(image), &[("pattern", Arg::Lit(pattern))])?;
    prepared_request(&curried, &[], Some(&scope))
}

/// Form the runnable request. `input` is bound as `in` when there is one, and
/// there is one only when the tool asked for it — the tree is the biggest thing
/// that can enter an ArgTree, and the ArgTree is the cache key
/// (SPEC, "CaosTools" — Receiving args).
fn prepared_request(
    image: &str,
    args: &[(&str, Arg<'_>)],
    input: Option<&str>,
) -> Result<Prepared, String> {
    let curried = if args.is_empty() {
        image.to_string()
    } else {
        caos_curry(Arg::Hash(image), args)?
    };
    let bound: Vec<(&str, Arg<'_>)> = input
        .map(|input| vec![("in", Arg::Path(input))])
        .unwrap_or_default();
    let task = prepare_request(Arg::Hash(&curried), &bound)?;
    Ok(Prepared::Task(Oid::parse(&task, "tool task")?))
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
        progress::TryAppend::Appended(_) => {
            dispatch_started(&turn.request, &call, &started)
        }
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
    let clean = call_without_source_tree(call);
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
    let scope_storage;
    if call.name == "grep" {
        let (_, prefix) = tools::grep_precheck(&clean, &ws)
            .map_err(|_| "recorded grep task no longer passes its precheck".to_string())?;
        scope_storage = prefix;
        extras.push(("scope", Arg::Lit(&scope_storage)));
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

fn callback_result(
    state: &mut progress::State,
    record: &CallRecord,
) -> Result<(Value, Option<Oid>), String> {
    // A DECLARED writer -- every writer, now. What is left in the match below
    // are RENDERERS (`grep`'s sparse match tree) and the subagent join, not
    // class decisions: no tool's ability to change the tree depends on its
    // name any more.
    if read_arg_opt("op")?.as_deref() == Some("agent-wait") {
        return wait_callback_block(state, record);
    }
    if let Some(root) = read_arg_opt("tool-root")? {
        let writer = read_arg_opt("tool-writer")?;
        return root_callback(state, record, &root, writer.as_deref());
    }
    if let Some(tool) = read_arg_opt("tool-writer")? {
        return writer_callback(state, record, &tool);
    }
    match record.name.as_str() {
        subagents::WAIT_TOOL => wait_callback_block(state, record),
        "grep" => {
            let scope = read_arg_opt("scope")?.unwrap_or_default();
            Ok((
                tools::grep_result_block(&record.id, &arg("result"), &scope)?,
                None,
            ))
        }
        _ => Ok((
            tools::tree_tool_result_block(&record.id, &arg("result"))?,
            None,
        )),
    }
}

/// A declared writer's result: `{prop, out, message?, failed?}` becomes the
/// model's tool_result plus a PROPOSAL for `complete_compute` to reconcile at
/// whichever scope the call selected.
///
/// Every mistake a tool can make here is answered as an `is_error` tool_result
/// NAMING THE TOOL, never a worker failure — a repository tool is code the
/// model may have written moments ago, so a malformed result has to be
/// correctable inside the turn.
fn writer_callback(
    state: &mut progress::State,
    record: &CallRecord,
    tool: &str,
) -> Result<(Value, Option<Oid>), String> {
    let fail = |message: String| Ok((error_block(&record.id, &message), None));
    let result = match tools::writer_result(&arg("result")) {
        Ok(result) => result,
        Err(error) => return fail(format!("{tool}: {error}")),
    };
    let base = record
        .input_commit
        .as_ref()
        .ok_or("a writer's tool.start has no input commit")?;
    let proposal = match result.kind.as_str() {
        // The common case: the tool hands back a tree and never has to know
        // what a commit is. Parentage is ours, so it descends by construction.
        "tree" => {
            let tree = Oid::parse(&cas_hash(&result.prop)?, "writer result tree")?;
            let message = result.message.as_deref().unwrap_or(tool);
            mint_source_tree_commit(state, &tree, base, message.trim())?
        }
        // A commit the tool built itself, which only a second parent justifies.
        // `reconcile` ERRORS rather than conflicts when a proposal does not
        // descend from its base, so check it here, where the model can be told
        // which two commits disagree instead of losing the turn to it.
        _ => {
            let proposal = Oid::parse(&cas_hash(&result.prop)?, "writer result commit")?;
            state.fetch_object(&proposal)?;
            let descends =
                session_protocol::v3::CodeOps::is_ancestor(state.store(), base, &proposal)?;
            if !descends {
                return fail(format!(
                    "{tool}: the returned commit {proposal} does not descend from the commit \
                     it was given ({base}). A writer must build on its input; return a tree \
                     instead and the commit will be made for you."
                ));
            }
            proposal
        }
    };
    Ok((
        result_block(&record.id, result.out.trim_end(), result.failed),
        Some(proposal),
    ))
}

/// A `@root` tool's result (design/tool-contract.md, "The result"): the model
/// reads `stdout`; a writer's `root` or `deleted` is put at its root path in
/// the session as it was when the call started, everything above it rewritten
/// (a child commit at each gitlink on the way), and that session is the
/// proposal `complete_compute` reconciles with whatever happened since.
///
/// A tool's mistake is answered as an `is_error` tool_result naming it, as for
/// any writer.
fn root_callback(
    state: &mut progress::State,
    record: &CallRecord,
    root_path: &str,
    writer: Option<&str>,
) -> Result<(Value, Option<Oid>), String> {
    let fail = |message: String| Ok((error_block(&record.id, &message), None));
    let result = match tools::root_result(&arg("result"), writer.is_some()) {
        Ok(result) => result,
        Err(error) => return fail(format!("{}: {error}", writer.unwrap_or("the tool"))),
    };
    let text = tools::keep_tail(&result.stdout);
    let block = result_block(&record.id, &text, result.failed);
    let Some(tool) = writer else {
        return Ok((block, None));
    };
    if result.failed {
        return Ok((block, None));
    }
    let base = record
        .input_commit
        .clone()
        .ok_or("a root tool's start has no input commit")?;
    let components = root::components(root_path)?;
    let base_tree = state.store().tree_of(&base)?;
    let old = root::resolve(state.store(), &base_tree, &components)?;
    // Without a message of its own, the commit says which tool changed what.
    let message = result
        .commit_message
        .as_deref()
        .map(str::trim)
        .filter(|message| !message.is_empty())
        .map_or_else(|| format!("{tool} {root_path}"), str::to_string);
    let new = if result.deleted {
        None
    } else {
        // Read, not fetched: only which object the result's `root` names is
        // wanted, and that object is then named by hash, never opened.
        let result_tree = Oid::parse(&cas_hash(&arg("result"))?, "root tool result")?;
        let entry = state
            .store()
            .read_tree(&result_tree)
            .map_err(String::from)?
            .into_iter()
            .find(|entry| entry.name == "root")
            .ok_or("the result has no root entry")?;
        // A plain file keeps an executable bit it had: a tool that writes a
        // file's content rarely means to change its mode.
        let mode = match (entry.mode, &old) {
            (Mode::Blob, Some((Mode::Executable, _))) => Mode::Executable,
            (mode, _) => mode,
        };
        match (mode, &old) {
            // The code it was given, returned as it was: nothing to commit.
            // A writer that only read (a shell command that printed
            // something) answers this way, and an empty child commit here
            // would ride into every copy and publication of the source tree.
            (Mode::Tree, Some((Mode::Commit, parent)))
                if state.store().tree_of(parent)? == entry.oid =>
            {
                old.clone()
            }
            // A source tree's new code: the harness commits it, a child of the
            // commit it replaces.
            (Mode::Tree, Some((Mode::Commit, parent))) => {
                let parent = parent.clone();
                // The new tree is named BY HASH and never read; of the
                // parent, only its own headers are.
                let signature = inherited_signature(state.store(), &parent)?;
                let minted = state.store_mut().commit(
                    &entry.oid,
                    std::slice::from_ref(&parent),
                    &format!("{message}\n"),
                    &signature,
                )?;
                state.publish_code(&minted)?;
                Some((Mode::Commit, minted))
            }
            _ => Some((mode, entry.oid)),
        }
    };
    if new == old {
        return Ok((block, None));
    }
    // New content that is not a commit: named by hash so far, never read.
    let content = match &new {
        Some((mode, oid)) if *mode != Mode::Commit => Some(oid.clone()),
        _ => None,
    };
    let rebuilt = root::replace(state.store_mut(), &base_tree, &components, new, &message)?;
    // A gitlink's commit is not part of the closure of the tree that names it,
    // so each commit made on the way goes up on its own, deepest first, before
    // the proposal that names them.
    for commit in &rebuilt.commits {
        state.publish_code(commit)?;
    }
    // With no gitlink on the way the content sits in the session's own tree,
    // which git pushes: there, and only there, it has to be local.
    if rebuilt.commits.is_empty() {
        if let Some(content) = &content {
            state.fetch_object(content)?;
        }
    }
    let proposal = mint_source_tree_commit(state, &rebuilt.tree, &base, &message)?;
    state.push_code(&proposal)?;
    Ok((block, Some(proposal)))
}

fn mint_source_tree_commit(
    state: &mut progress::State,
    tree: &Oid,
    parent: &Oid,
    message: &str,
) -> Result<Oid, String> {
    state.fetch_object(tree)?;
    let signature = inherited_signature(state.store(), parent)?;
    let commit = state.store_mut().commit(
        tree,
        std::slice::from_ref(parent),
        &format!("{message}\n"),
        &signature,
    )?;
    Ok(commit)
}

fn complete_compute(
    state: &mut progress::State,
    started: &CallRecord,
    base_block: Value,
    proposal: Option<Oid>,
) -> Result<(), String> {
    let Some(proposal) = proposal else {
        let record = completed_record(
            started,
            ToolResult::Complete {
                observation: observation_path(started),
                proposal: None,
            },
            None,
        );
        state.append(tool_complete_transition(record, &base_block, Vec::new())?)?;
        return Ok(());
    };
    state.publish_commit(&proposal)?;
    let base = started
        .input_commit
        .as_ref()
        .ok_or("tool has no input commit")?;
    let changes = if let Some(name) = &started.source_tree_name {
        vec![session_protocol::v3::tree::Change {
            path: name.clone(),
            before: Some((Mode::Commit, base.clone())),
            after: Some((Mode::Commit, proposal.clone())),
        }]
    } else {
        let base_tree = state.store().tree_of(base)?;
        let proposed_tree = state.store().tree_of(&proposal)?;
        session_protocol::v3::tree::diff(state.store(), Some(&base_tree), &proposed_tree)?
    };
    if changes
        .iter()
        .any(|c| c.path == ".caos" || c.path.starts_with(".caos/"))
    {
        return complete_started_failed(
            state,
            started,
            &error_block(
                &started.id,
                ".caos is protocol metadata; the changes were not applied",
            ),
        );
    }
    for _ in 0..32 {
        state.reload()?;
        if state
            .session()?
            .tool(&started.id)?
            .is_some_and(|record| record.is_terminal())
        {
            return Ok(());
        }
        let current_tree = state.session()?.tree().clone();
        let FilePlan {
            mut files,
            conflicts,
            source_resolution,
        } = plan_file_changes(
            state.store_mut(),
            &changes,
            &current_tree,
            started.source_tree_name.as_deref(),
        )?;
        for (name, value) in &files {
            if let Some((Mode::Commit, bytes)) = value {
                let output = Oid::parse_line(bytes, "reconciled source tree")?;
                if !changes
                    .iter()
                    .any(|c| c.path == *name && c.after == Some((Mode::Commit, output.clone())))
                {
                    state.push_code(&output)?;
                }
            }
        }
        let mut record = completed_record(
            started,
            ToolResult::Complete {
                observation: observation_path(started),
                proposal: Some(proposal.clone()),
            },
            source_resolution,
        );
        if started.source_tree_name.is_some() {
            // Preserve the existing source-result record; its resolution applies the gitlink.
            files.clear();
        } else {
            if started.task.is_none() {
                record.input_commit = None;
            }
            record.files = files.iter().map(|(path, _)| path.clone()).collect();
            record.files_outcome = Some(FilesOutcome {
                applied: record.files.clone(),
                conflicted: conflicts.clone(),
            });
        }
        let observation = if conflicts.is_empty() {
            base_block.clone()
        } else {
            error_block(&started.id, &format!(
                "Concurrent changes conflict at {}. No changes were applied; proposal {proposal} was retained.",
                conflicts.join(", ")))
        };
        let expected = state.head().clone();
        match state.try_append_at(
            &expected,
            tool_complete_transition(record, &observation, files)?,
        )? {
            progress::TryAppend::Appended(_) => return Ok(()),
            progress::TryAppend::HeadChanged(_) => continue,
        }
    }
    Err("session kept changing while applying tool result".into())
}

type FileEdits = Vec<(String, Option<(Mode, Vec<u8>)>)>;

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
const UNFINISHED: &str = "this call did not finish: the step running it stopped before it completed. \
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
    format!(
        "{}/observation.json",
        paths::call_payload_dir(&record.id)
    )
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

/// Older file calls name a source tree separately. Translate that selector once;
/// every inline tool then reads or edits the same session filesystem.
fn normalize_inline_call(call: &Call, target: &Target) -> Call {
    let mut normalized = call.clone();
    if let Some(input) = normalized.input.as_object_mut() {
        input.remove("source_tree");
    }
    if let Some((key, mut path)) = inline_files_path(call) {
        let explicit_root = matches!(call.name.as_str(), "read" | "ls")
            && call.input["root"]
                .as_str()
                .is_some_and(|root| !root.trim().is_empty());
        // Leave missing/empty file paths to the tools' normal validation.
        let has_path =
            call.name == "ls" || path.split('/').any(|part| !part.is_empty() && part != ".");
        if !explicit_root && has_path {
            if let Target::SourceTree { name, .. } = target {
                path = format!("{name}/{path}");
            }
        }
        normalized.input[key] = json!(path);
    }
    normalized
}

fn execute_inline(
    state: &mut progress::State,
    site: &CallSite<'_>,
    target: Target,
) -> Result<(), String> {
    let call = normalize_inline_call(site.call, &target);
    if let Some((_, relative)) = inline_files_path(&call) {
        if matches!(call.name.as_str(), "write" | "edit" | "remove")
            && (relative == ".caos" || relative.starts_with(".caos/"))
        {
            return site.fail(
                state,
                ".caos is protocol metadata; use session commands to change it",
            );
        }
    }
    let root = materialize_files(state)?;
    let (block, new_root) = tools::execute(&call.value(), &root)?;
    let mut stub = site.stub(None);
    if let Some(root) = new_root {
        let base = state.head().clone();
        stub.input_commit = Some(base.clone());
        let tree = Oid::parse(&cas_hash(&root)?, "inline result tree")?;
        let proposal = mint_source_tree_commit(state, &tree, &base, &call.name)?;
        complete_compute(state, &stub, block, Some(proposal))?;
    } else {
        let record = completed_record(
            &stub,
            ToolResult::Complete {
                observation: observation_path(&stub),
                proposal: None,
            },
            None,
        );
        state.append(tool_complete_transition(record, &block, Vec::new())?)?;
    }
    Ok(())
}

fn materialize_files(state: &mut progress::State) -> Result<String, String> {
    let output = fresh("session-files");
    caos(["get-hash", state.session()?.tree().as_str(), &output])?;
    Ok(output)
}

fn call_without_source_tree(call: &Call) -> Value {
    let mut input = call.input.clone();
    if let Some(object) = input.as_object_mut() {
        object.remove("source_tree");
    }
    json!({"type":"tool_use", "id":call.id, "name":call.name, "input":input})
}

fn spawn_agent_call(
    cfg: &Config,
    state: &mut progress::State,
    site: &CallSite<'_>,
) -> Result<bool, String> {
    let call = site.call;
    let prompt = match subagents::required_string(&call.value(), "prompt", subagents::SPAWN_TOOL) {
        Ok(prompt) => prompt.to_string(),
        Err(error) => {
            site.fail(state, &error)?;
            return Ok(true);
        }
    };
    let selected_paths = match content_paths(call) {
        Ok(paths) => paths,
        Err(error) => {
            site.fail(state, &error)?;
            return Ok(true);
        }
    };
    // THE CHILD'S MODEL: the model request the call chose, else the parent's.
    // The request is the worker that answers a round, with the model's name
    // bound on it as `model` (`model_name`), and the call names it by hash:
    // what `eval_path` gives for a directory whose expression curries a model
    // worker with `--model=<name>`.
    let chosen = subagents::optional_string(&call.value(), "model-request", subagents::SPAWN_TOOL)
        .and_then(|oid| {
            oid.map(|oid| {
                let oid = Oid::parse(&oid, "model-request").map_err(|error| {
                    format!("{error}: `model-request` is the hash eval_path gives for a model worker with its `model` bound")
                })?;
                let dir = fresh("spawn-model-request");
                caos(["get-hash", oid.as_str(), &dir])
                    .map_err(|error| format!("agent-spawn: reading the model-request {oid}: {error}"))?;
                let name = model_name(&dir)?.ok_or_else(|| {
                    format!("agent-spawn: the model-request {oid} binds no `model`, so the child would not know which model to ask it for. Curry the name onto the worker (`curry --base:hash={oid} --model=<name>` as a directory's .caos-expr) and pass the hash eval_path gives for that directory.")
                })?;
                Ok((oid, name))
            })
            .transpose()
        });
    let chosen = match chosen {
        Ok(chosen) => chosen,
        Err(error) => {
            site.fail(state, &error)?;
            return Ok(true);
        }
    };
    // A tools-only step answers no model, so `Config::read` took neither its
    // system prompt nor its model's name. The child does answer one, and
    // inherits both from this step's arguments. A bare step has no model for a
    // child to inherit (`caos mcp`: the session's model is the harness's own),
    // so there the call has to give one. Saying so here beats a child that
    // fails on its first step where nobody is looking.
    let parent_system = match cfg.tools_only {
        None => cfg.system.clone(),
        Some(_) => read_arg_opt("system")?.unwrap_or_default(),
    };
    let (chosen, child_model) = match chosen {
        Some((oid, name)) => (Some(oid), name),
        None => (
            None,
            match cfg.tools_only {
                None => cfg.model.clone(),
                Some(_) => inherited_model_name()?.unwrap_or_default(),
            },
        ),
    };
    if child_model.trim().is_empty() {
        site.fail(
            state,
            "agent-spawn needs a model for the child: pass `model-request`, the hash eval_path gives for a model worker with its `model` bound. This session's step names none for a child to inherit, as when its model is an outside harness (Claude Code through `caos mcp`), which runs tools only.",
        )?;
        return Ok(true);
    }
    let run_and_update_ref_image = cfg
        .run_and_update_ref_image
        .as_deref()
        .ok_or("spawn_agent was called without a run-and-update-ref image")?;
    let parent_head = state.head().clone();
    let parent_view = state.session()?;
    let parent_id = parent_view.identity()?.id;
    let actor = newest_user_actor(&parent_view)?;

    let prompt_path = tool_arguments_path(&parent_view, &call.id)?;
    drop(parent_view);
    let child_id = ids::child_id(&parent_id, &call.id)?;
    let signature = inherited_signature(state.store(), &parent_head)?;
    let genesis = session_protocol::v3::oid::ensure_genesis(state.store_mut())?;
    let view = state.session()?;
    let mut seed = session_protocol::v3::tree::TreeBuilder::from(
        selected_paths.is_none().then(|| view.tree().clone()),
    );
    if let Some(paths) = &selected_paths {
        for path in paths {
            let entry = view
                .snapshot()
                .entry(path)
                .and_then(|entry| entry.ok_or_else(|| format!("no content at {path:?}")));
            match entry {
                Ok(entry) => seed.put_oid(path, entry.mode, entry.oid),
                Err(error) => {
                    drop(view);
                    site.fail(state, &error)?;
                    return Ok(true);
                }
            }
        }
    }
    seed.delete(".caos");
    let content = seed.build(state.store_mut())?;
    let root_transition = Transition::SessionRoot {
        identity: Identity {
            id: child_id.clone(),
            kind: IdentityKind::Root,
            owner: Some(Owner {
                parent: parent_id,
                parent_head: parent_head.clone(),
                tool: call.id.clone(),
            }),
        },
        title: subagents::agent_title(&prompt),
        content: Some(content.clone()),
    };
    let root_tree = apply(state.store_mut(), None, &root_transition)?;
    let root = mint(
        state.store_mut(),
        &genesis,
        &root_tree,
        root_transition.kind(),
        &signature,
    )?;
    let prompt_message = ids::protocol_id("subagent-prompt", &json!({"child": child_id.as_str()}))?;
    let prompt_transition = Transition::MessageAppend {
        entry: TranscriptEntry {
            message_id: prompt_message,
            session: child_id.clone(),
            role: Role::User,
            actor,
            model: None,
            blocks: vec![Block::Text {
                text: prompt.clone(),
            }],
            proposal: None,
            source_tree_resolution: None,
        },
        payloads: Vec::new(),
    };
    let prompt_head = mint_detached(state, &root, &prompt_transition, &signature)?;
    state.push_code(&prompt_head)?;
    let (configuration, child_request) =
        subagents::child_request(&child_id, &prompt_head, &parent_system, chosen.as_ref())?;

    // The child's first commit is its prompt: the request it runs answers it.
    let initial_head = prompt_head.clone();
    validate_spine(state.store(), &initial_head, &mut HashSet::new()).map_err(String::from)?;
    let relay = subagents::prepare_relay(
        &child_request,
        state.refname(),
        &child_id,
        run_and_update_ref_image,
    )?;
    let observation = subagents::spawn_observation(&child_id, &initial_head, &child_request);
    let mut stub = site.stub(None);
    stub.task = Some(relay.clone());
    let tool = completed_record(
        &stub,
        ToolResult::Complete {
            observation: observation_path(&stub),
            proposal: None,
        },
        None,
    );
    let child = ChildRecord {
        id: child_id.clone(),
        initial_head: initial_head.clone(),
        request: child_request.clone(),
        relay: relay.clone(),
        spawn_intent: SpawnIntent {
            tool: call.id.clone(),
            prompt: prompt_path,
            model: child_model,
            configuration: configuration.to_string(),
            content,
        },
        status: TaskStatus::Pending,
        terminal_head: None,
    };
    let transition = Transition::SubagentSpawn {
        tool,
        payloads: vec![(
            "observation.json".to_string(),
            canonical_payload_bytes(&observation)?,
        )],
        child: child.clone(),
    };
    match state.atomic_spawn(&parent_head, transition, &child)? {
        progress::TryAppend::HeadChanged(_) => Ok(true),
        progress::TryAppend::Appended(_) => {
            let dispatched = subagents::dispatch(&relay);
            timing::phase("tool dispatch spawn_agent");
            if let Err(error) = dispatched {
                eprintln!(
                    "llm-step: could not dispatch subagent {child_id} relay {relay}: {error}; recovery will retry"
                );
            }
            Ok(true)
        }
    }
}

fn mint_detached(
    state: &mut progress::State,
    parent: &Oid,
    transition: &Transition,
    signature: &session_protocol::v3::Signature,
) -> Result<Oid, String> {
    let tree = apply(state.store_mut(), Some(parent), transition)?;
    mint(
        state.store_mut(),
        parent,
        &tree,
        transition.kind(),
        signature,
    )
}

/// The actor of the newest prompt.
///
/// A harness that drives the model itself leaves one prompt and then a
/// declaration per call, so the newest prompt can be hundreds of entries back.
/// The step's own declarations are told by their names (`DECLARED_CALL`) and
/// are passed over unread.
fn newest_user_actor(view: &Session<'_>) -> Result<String, String> {
    for (ordinal, message_id) in view.transcript_ids()?.into_iter().rev() {
        if message_id.starts_with(DECLARED_CALL) {
            continue;
        }
        let (_, entry) = view
            .transcript_entry(ordinal)?
            .ok_or_else(|| format!("missing transcript ordinal {ordinal}"))?;
        if entry.role == Role::User {
            return Ok(entry.actor);
        }
    }
    Err("request has no user actor in the transcript".to_string())
}

fn tool_arguments_path(view: &Session<'_>, tool: &str) -> Result<String, String> {
    declaring_entry(view, tool)?
        .and_then(|entry| {
            entry
                .tool_uses()
                .find(|(id, _, _)| *id == tool)
                .map(|(_, _, arguments)| arguments.to_string())
        })
        .ok_or_else(|| format!("declared call {tool} has no argument payload"))
}

fn wait_agent_call(state: &mut progress::State, site: &CallSite<'_>) -> Result<bool, String> {
    let call = site.call;
    let child_id = match subagents::required_string(&call.value(), "child", subagents::WAIT_TOOL) {
        Ok(child) => child.to_string(),
        Err(error) => {
            site.fail(state, &error)?;
            return Ok(true);
        }
    };
    let Some(child) = state.session()?.child(&child_id)? else {
        site.fail(state, &format!("unknown subagent {child_id}"))?;
        return Ok(true);
    };
    validate_child_relay(state, &child)?;
    let started = CallRecord {
        id: call.id.clone(),
        name: call.name.clone(),
        declaration_message: site.declaration.to_string(),
        source_tree_name: None,
        input_commit: None,
        status: CallStatus::Started,
        task: Some(child.relay.clone()),
        result: None,
        source_tree_resolution: None,
        files: Vec::new(),
        files_outcome: None,
    };
    let expected = state.head().clone();
    match state.try_append_at(
        &expected,
        Transition::ToolStart {
            payloads: op_marker(call, "agent-wait")?,
            record: started.clone(),
        },
    )? {
        progress::TryAppend::HeadChanged(_) => Ok(true),
        progress::TryAppend::Appended(_) => {
            dispatch_wait_started(state, site.request, call, &started)?;
            Ok(false)
        }
    }
}

fn validate_child_relay(state: &progress::State, child: &ChildRecord) -> Result<(), String> {
    let (request, target_ref, relay_child) = subagents::relay_request(&child.relay)?;
    if request != child.request || target_ref != state.refname() || relay_child != child.id {
        return Err(format!(
            "subagent {} relay {} does not match its recorded request and parent ref",
            child.id, child.relay
        ));
    }
    Ok(())
}

fn wait_callback_block(
    state: &mut progress::State,
    record: &CallRecord,
) -> Result<(Value, Option<Oid>), String> {
    let relay = record
        .task
        .as_ref()
        .ok_or("wait_agent callback has no relay task")?;
    let (_, target_ref, child_id) = subagents::relay_request(relay)?;
    if target_ref != state.refname() {
        return Err(format!(
            "wait_agent relay {relay} targets {target_ref}, not {}",
            state.refname()
        ));
    }
    let child = state
        .session()?
        .child(&child_id)?
        .ok_or_else(|| format!("subagent {child_id} disappeared"))?;
    if child.status == TaskStatus::Pending {
        return Ok((
            error_block(
                &record.id,
                &format!("subagent {child_id} has not reported yet"),
            ),
            None,
        ));
    }
    let terminal_head = child
        .terminal_head
        .as_ref()
        .ok_or_else(|| format!("terminal subagent {child_id} has no terminal_head"))?;
    Ok((
        json!({
            "child": child_id,
            "status": child_status_text(child.status),
            "terminal_head": terminal_head.as_str(),
        }),
        None,
    ))
}

/// Select ordinary content paths, never protocol metadata.
fn content_paths(call: &Call) -> Result<Option<Vec<String>>, String> {
    let Some(value) = call.input.get("paths") else {
        return Ok(None);
    };
    let paths = value
        .as_array()
        .ok_or("paths must be an array")?
        .iter()
        .map(|value| {
            let path = value.as_str().ok_or("each path must be a string")?;
            paths::validate_tree_path(path)?;
            if path == ".caos" || path.starts_with(".caos/") {
                return Err(".caos is protocol metadata".into());
            }
            Ok(path.to_string())
        })
        .collect::<Result<Vec<_>, String>>()?;
    Ok(Some(paths))
}

fn harvest_agent_call(state: &mut progress::State, site: &CallSite<'_>) -> Result<(), String> {
    let value = site.call.value();
    let child_id = match subagents::required_string(&value, "child", subagents::HARVEST_TOOL) {
        Ok(id) => id,
        Err(error) => return site.fail(state, &error),
    };
    let selected = match content_paths(site.call) {
        Ok(paths) => paths,
        Err(error) => return site.fail(state, &error),
    };
    let Some(child) = state.session()?.child(child_id)? else {
        return site.fail(state, &format!("unknown subagent {child_id}"));
    };
    let Some(terminal) = child.terminal_head else {
        return site.fail(state, "subagent is still running");
    };
    state.fetch_object(&child.initial_head)?;
    state.fetch_object(&terminal)?;
    let base = state.store().tree_of(&child.initial_head)?;
    let result = state.store().tree_of(&terminal)?;
    if let Some(paths) = &selected {
        for path in paths {
            let before =
                session_protocol::v3::tree::Snapshot::new(state.store(), base.clone())
                    .entry(path);
            let after =
                session_protocol::v3::tree::Snapshot::new(state.store(), result.clone())
                    .entry(path);
            match (before, after) {
                (Ok(None), Ok(None)) => {
                    return site.fail(state, &format!("no child content at {path:?}"))
                }
                (Err(error), _) | (_, Err(error)) => return site.fail(state, &error),
                _ => {}
            }
        }
    }
    let changes = session_protocol::v3::tree::diff(state.store(), Some(&base), &result)?;
    let mut tree = session_protocol::v3::tree::TreeBuilder::from(Some(base));
    for change in changes {
        if change.path == ".caos" || change.path.starts_with(".caos/") {
            continue;
        }
        if selected.as_ref().is_some_and(|paths| {
            !paths
                .iter()
                .any(|path| change.path == *path || change.path.starts_with(&format!("{path}/")))
        }) {
            continue;
        }
        match change.after {
            Some((mode, oid)) => tree.put_oid(&change.path, mode, oid),
            None => tree.delete(&change.path),
        }
    }
    let tree = tree.build(state.store_mut())?;
    let proposal =
        mint_source_tree_commit(state, &tree, &child.initial_head, "apply subagent content")?;
    // This filtered tree was built locally; transfer its closure before recording it.
    state.push_code(&proposal)?;
    let mut stub = site.stub(None);
    stub.input_commit = Some(child.initial_head);
    complete_compute(
        state,
        &stub,
        result_block(
            &stub.id,
            &format!("Applied content from subagent {child_id}"),
            false,
        ),
        Some(proposal),
    )
}

/// Where the message `message_id` is, by name: no entry is read.
fn message_ordinal(view: &Session<'_>, message_id: &str) -> Result<Option<u64>, String> {
    view.transcript_ordinal(message_id)
}

fn run_async_call(
    cfg: &Config,
    state: &mut progress::State,
    site: &CallSite<'_>,
) -> Result<(), String> {
    let call = site.call;
    let value = call.value();
    let subrequest = match async_work::request(&value) {
        Ok(request) => request,
        Err(block) => return site.complete(state, block, None, None, None),
    };
    if let Some(error) = async_request_error(subrequest)? {
        return site.fail(state, &error);
    }
    let image = cfg
        .run_and_update_ref_image
        .as_deref()
        .ok_or("run_async was called without a run-and-update-ref image")?;
    let task = async_work::prepare_task(subrequest, state.refname(), image)?;
    let record = state.session()?.async_task(&task)?;
    if record.is_none() {
        state.append(Transition::AsyncStart {
            record: AsyncRecord {
                task: task.clone(),
                status: TaskStatus::Pending,
                target_ref: Some(state.refname().to_string()),
                result: None,
                reason: None,
            },
        })?;
    }
    let record = state
        .session()?
        .async_task(&task)?
        .ok_or_else(|| format!("async task {task} disappeared"))?;
    if record.target_ref.as_deref() != Some(state.refname()) {
        return Err(format!(
            "async task {task} targets {:?}, not {}",
            record.target_ref,
            state.refname()
        ));
    }
    if record.status == TaskStatus::Pending {
        let dispatched = async_work::dispatch(&task);
        timing::phase("tool dispatch run_async");
        if let Err(error) = dispatched {
            eprintln!(
                "llm-step: {error}; the durable task state will cause a later recovery to retry"
            );
        }
    }
    let (status, result) = async_status(&record);
    let block = async_work::result_block(&call.id, &task, status, result.as_deref());
    site.finish(state, &block, None, None, Some(task), |stub| {
        ToolResult::Complete {
            observation: observation_path(stub),
            proposal: None,
        }
    })
}

fn async_request_error(request: &str) -> Result<Option<String>, String> {
    let base =
        std::env::var("CAOS_SERVER_URL").map_err(|_| "CAOS_SERVER_URL not set".to_string())?;
    let url = format!("{}/object/{request}", base.trim_end_matches('/'));
    let response = minreq::head(&url)
        .with_timeout(30)
        .send()
        .map_err(|error| format!("HEAD {url}: {error}"))?;
    match response.status_code {
        200..=299 => {}
        404 => {
            return Ok(Some(format!(
                "async request {request} is not stored in CAOS"
            )))
        }
        status => return Err(format!("HEAD {url}: {status} {}", response.reason_phrase)),
    }
    let target = fresh("async-subrequest");
    caos(["get-hash", request, &target])?;
    if !Path::new(&target).is_dir() {
        return Ok(Some(format!(
            "async request {request} is not an ArgTree (its object is not a tree)"
        )));
    }
    Ok(None)
}

fn async_status(record: &AsyncRecord) -> (&'static str, Option<String>) {
    match record.status {
        TaskStatus::Pending => ("pending", None),
        TaskStatus::Complete => ("complete", record.result.as_ref().map(ToString::to_string)),
        TaskStatus::Failed => ("failed", record.result.as_ref().map(ToString::to_string)),
        TaskStatus::Cancelled => ("cancelled", None),
    }
}

fn reconcile_background_tasks(state: &mut progress::State) -> Result<(), String> {
    use session_protocol::v3::TaskRecord;
    for task in state
        .session()?
        .tasks()?
        .into_iter()
        .filter(|task| task.is_pending())
    {
        match &task {
            TaskRecord::Computation(task) => {
                if task.target_ref.as_deref() != Some(state.refname()) {
                    continue;
                }
                let (_, target) = async_work::task_request(&task.task)?;
                if target != state.refname() {
                    return Err(format!(
                        "task {} targets {target}, not {}",
                        task.task,
                        state.refname()
                    ));
                }
            }
            TaskRecord::Session(child) => validate_child_relay(state, child)?,
        }
        if let Err(error) = async_work::dispatch(task.computation()) {
            eprintln!(
                "llm-step: could not re-admit task {} (pending): {error}",
                task.computation()
            );
        }
        timing::phase("background task recovery");
    }
    Ok(())
}

fn announce_background_tasks(
    session_id: &str,
    state: &mut progress::State,
) -> Result<(), String> {
    loop {
        let view = state.session()?;
        let notice = pending_task_notices(session_id, &view)?
            .into_iter()
            .next();
        drop(view);
        let Some(entry) = notice else {
            return Ok(());
        };
        state.append(Transition::MessageAppend {
            entry,
            payloads: Vec::new(),
        })?;
    }
}

fn background_notice(session_id: &str, message_id: String, text: String) -> TranscriptEntry {
    TranscriptEntry {
        message_id,
        session: session_id.to_string(),
        role: Role::System,
        actor: "caos".to_string(),
        model: None,
        blocks: vec![Block::Text { text }],
        proposal: None,
        source_tree_resolution: None,
    }
}

fn pending_task_notices(
    session_id: &str,
    view: &Session<'_>,
) -> Result<Vec<TranscriptEntry>, String> {
    use session_protocol::v3::TaskRecord;
    let tasks = view
        .tasks()?
        .into_iter()
        .filter(|task| !task.is_pending())
        .collect::<Vec<_>>();
    if tasks.is_empty() {
        return Ok(Vec::new());
    }
    // Which notices are already there is a question about names, and a
    // notice's id is in its entry's name.
    let existing: HashSet<String> = view
        .transcript_ids()?
        .into_iter()
        .map(|(_, message_id)| message_id)
        .collect();
    let mut notices = Vec::new();
    for task in tasks {
        // Keep notice identities stable when reading historical records.
        let (message_id, text) = match task {
            TaskRecord::Computation(task) => {
                let id = ids::protocol_id("async-notice", &json!({"task":task.task.as_str()}))?;
                let (status, result) = async_status(&task);
                (
                    id,
                    format!(
                        "Independent task {} is {status}. Its result is {}.",
                        task.task,
                        result.unwrap_or_else(|| "null".into())
                    ),
                )
            }
            TaskRecord::Session(child) => {
                let terminal = child
                    .terminal_head
                    .as_ref()
                    .ok_or("terminal child has no head")?;
                let id = ids::protocol_id(
                    "subagent-notice",
                    &json!({"child":child.id.as_str(),"terminal_head":terminal.as_str()}),
                )?;
                (
                    id,
                    format!(
                        "Subagent {} is {}. Its result is {terminal}.",
                        child.id,
                        child_status_text(child.status)
                    ),
                )
            }
        };
        if !existing.contains(&message_id) {
            notices.push(background_notice(session_id, message_id, text));
        }
    }
    Ok(notices)
}

fn child_status_text(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "running",
        TaskStatus::Complete => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
    }
}

/// Someone interrupted the turn: stop. The calls the latest message declared
/// that have not finished are closed as cancelled, so the transcript the next
/// turn reads back answers every `tool_use`; then the step is done.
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

fn materialize_source_tree_list(
    base_trees: &[(String, SourceTreeRecord)],
) -> Result<Vec<String>, String> {
    let mut paths = Vec::with_capacity(base_trees.len());
    for (_, source_tree) in base_trees {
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
    if cfg.grep_image.is_some() {
        registry.push(tools::grep_declaration());
    }
    registry.extend(githist::declarations().into_iter().map(with_source_tree));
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

fn with_source_tree(mut declaration: Value) -> Value {
    if let Some(properties) = declaration
        .pointer_mut("/input_schema/properties")
        .and_then(Value::as_object_mut)
    {
        properties.insert(
            "source_tree".to_string(),
            json!({
                "type":"string",
                "description":"Session-relative gitlink path to operate on, e.g. feature/dirty. Required even when only one source tree exists. Paths within this Git operation are relative to that source tree."
            }),
        );
    }
    let required = declaration["input_schema"]
        .as_object_mut()
        .unwrap()
        .entry("required")
        .or_insert_with(|| json!([]))
        .as_array_mut()
        .unwrap();
    if !required.iter().any(|value| value == "source_tree") {
        required.push(json!("source_tree"));
    }
    declaration
}

fn lookup_theirs(refs: Option<&str>, theirs: Option<&str>) -> Result<String, String> {
    let theirs = theirs
        .ok_or_else(|| "merge needs a string `theirs` (a ref name or a commit hash)".to_string())?;
    let mut names = Vec::new();
    for line in refs.unwrap_or("").lines() {
        let line = line.trim();
        if line.is_empty() {
            continue;
        }
        if let Some((name, hash)) = line.split_once(char::is_whitespace) {
            let (name, hash) = (name.trim(), hash.trim());
            if name == theirs {
                return Ok(hash.to_string());
            }
            names.push(name.to_string());
        }
    }
    if (theirs.len() == 40 || theirs.len() == 64)
        && theirs
            .chars()
            .all(|character| character.is_ascii_hexdigit())
    {
        return Ok(theirs.to_string());
    }
    Err(format!(
        "unknown merge target {theirs:?}; available refs: {}",
        if names.is_empty() {
            "(none)".to_string()
        } else {
            names.join(", ")
        }
    ))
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
        "model-previous",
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
mod tests {
    use std::collections::BTreeMap;
    use std::path::{Path, PathBuf};
    use std::process::Command;

    use session_protocol::v3::apply::{apply as apply_transition, client_signature, mint};
    use session_protocol::v3::oid::ensure_genesis;
    use session_protocol::v3::{
        GitStore, Identity, IdentityKind, MemoryStore, RefUpdate, TreeBuilder,
    };

    use super::*;

    const SESSION: &str = "session";
    const USER_ID: &str = "11111111111111111111111111111111";
    const ASSISTANT_ID: &str = "22222222222222222222222222222222";

    /// `observation_text` must agree with `caos mcp`'s `tool_outcome`, which is
    /// what a reader of the result is shown: the length the step compares to
    /// `--max-result-chars` is the length of the text that reader gets.
    #[test]
    fn observation_text_is_what_a_reader_is_shown() {
        let text = |value: Value| observation_text(value.to_string().as_bytes());
        assert_eq!(
            text(json!({"content": "plain", "is_error": false})).as_deref(),
            Some("plain")
        );
        assert_eq!(
            text(json!({"content": [
                {"type": "text", "text": "one"},
                {"type": "image", "source": "ignored"},
                {"type": "text", "text": "two"},
            ]}))
            .as_deref(),
            Some("one\ntwo")
        );
        assert_eq!(text(json!("bare")).as_deref(), Some("bare"));
        assert_eq!(observation_text(b"not json"), None);
    }

    struct Golden {
        store: MemoryStore,
        head: Oid,
        request: Oid,
    }

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> Self {
            let path = std::env::temp_dir().join(fresh_name(label));
            fs::create_dir(&path).expect("create test directory");
            Self(path)
        }

        fn child(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test directory");
        }
    }

    fn init_git(path: &Path, bare: bool) {
        let mut command = Command::new("git");
        command.args(["init", "--quiet", "--object-format=sha1"]);
        if bare {
            command.arg("--bare");
        }
        assert!(command.arg(path).status().expect("run git init").success());
    }

    fn add_git_remote(repository: &Path, remote: &Path) {
        let remote = format!("file://{}", remote.display());
        assert!(Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(["remote", "add", "caos", &remote])
            .status()
            .expect("add git remote")
            .success());
    }

    fn append_memory(
        store: &mut MemoryStore,
        parent: &Oid,
        transition: Transition,
    ) -> Result<Oid, String> {
        let applied = apply_transition(store, Some(parent), &transition)?;
        let signature = inherited_signature(store, parent)?;
        mint(store, parent, &applied, transition.kind(), &signature)
    }

    fn root_with(
        store: &mut dyn ObjectStore,
        source_trees: BTreeMap<String, Oid>,
    ) -> Result<Oid, String> {
        let genesis = ensure_genesis(store)?;
        let mut content = TreeBuilder::from(None);
        for (name, commit) in source_trees {
            content.put_oid(&name, Mode::Commit, commit);
        }
        let transition = Transition::SessionRoot {
            identity: Identity {
                id: SESSION.to_string(),
                kind: IdentityKind::Root,
                owner: None,
            },
            title: "test session".to_string(),
            content: Some(content.build(store)?),
        };
        let applied = apply_transition(store, None, &transition)?;
        mint(
            store,
            &genesis,
            &applied,
            transition.kind(),
            &client_signature("test", "test@example.invalid", 1),
        )
    }

    #[test]
    fn reconciles_remote_only_proposal_tree_as_merged() {
        let directory = TestDirectory::new("llm-step-remote-tree");
        let remote = directory.child("remote.git");
        let writer = directory.child("writer");
        let client = directory.child("client");
        init_git(&remote, true);
        init_git(&writer, false);
        init_git(&client, false);
        add_git_remote(&writer, &remote);
        add_git_remote(&client, &remote);
        assert!(Command::new("git")
            .arg("-C")
            .arg(&remote)
            .args(["config", "uploadpack.allowAnySHA1InWant", "true"])
            .status()
            .expect("configure object fetch")
            .success());

        let mut writer_store = GitStore::open(&writer, Some("caos")).unwrap();
        let base_tree = writer_store.write_tree(&[]).unwrap();
        let signature = client_signature("test", "test@example.invalid", 1);
        let base = writer_store
            .commit(&base_tree, &[], "base\n", &signature)
            .unwrap();
        let mut current_builder = TreeBuilder::from(Some(base_tree.clone()));
        current_builder.put("current", Mode::Blob, b"current\n".to_vec());
        let current_tree = current_builder.build(&mut writer_store).unwrap();
        let current = writer_store
            .commit(
                &current_tree,
                std::slice::from_ref(&base),
                "current\n",
                &signature,
            )
            .unwrap();
        let mut proposal_builder = TreeBuilder::from(Some(base_tree));
        proposal_builder.put("proposal", Mode::Blob, b"proposal\n".to_vec());
        let proposal_tree = proposal_builder.build(&mut writer_store).unwrap();
        let root = root_with(&mut writer_store, BTreeMap::new()).unwrap();
        let session_ref = session_protocol::v3::refs::head_ref(SESSION).unwrap();
        writer_store
            .push(&[
                RefUpdate {
                    refname: session_ref.clone(),
                    expected: None,
                    new: Some(root.clone()),
                },
                RefUpdate {
                    refname: format!("refs/caos/req/{current}"),
                    expected: None,
                    new: Some(current.clone()),
                },
                RefUpdate {
                    refname: format!("refs/caos/req/{proposal_tree}"),
                    expected: None,
                    new: Some(proposal_tree.clone()),
                },
            ])
            .unwrap();

        let client_store = GitStore::open(&client, Some("caos")).unwrap();
        assert_eq!(
            client_store.fetch_ref(&session_ref).unwrap(),
            Some(root.clone())
        );
        client_store.fetch_object(&current).unwrap();
        assert!(!client_store.has_local(&proposal_tree).unwrap());
        let mut state = progress::State::from_store(client_store, session_ref, root).unwrap();
        // Minted without its tree being local, as a step does.
        let proposal = state
            .store_mut()
            .commit(
                &proposal_tree,
                std::slice::from_ref(&base),
                "bash\n",
                &signature,
            )
            .unwrap();
        let resolution = reconcile(
            state.store_mut(),
            &base,
            &proposal,
            Some(&current),
            &signature,
        )
        .unwrap();
        assert!(matches!(resolution, SourceTreeResolution::Merged { .. }));

        let refs = format!("base {base}");
        let show = githist::execute(
            state.store(),
            Some(&refs),
            &current,
            &json!({"id":"history","input":{"rev":"base"}}),
            "show",
        );
        assert_ne!(show["is_error"], true);
        let invalid = githist::execute(
            state.store(),
            Some(&refs),
            &current,
            &json!({"id":"history","input":{"rev":"absent"}}),
            "show",
        );
        assert_eq!(invalid["is_error"], true);

        let mut before = TreeBuilder::from(None);
        before.put_oid("code", Mode::Commit, base.clone());
        before.put("memory", Mode::Blob, b"before".to_vec());
        let before = before.build(state.store_mut()).unwrap();
        let mut proposed = TreeBuilder::from(Some(before.clone()));
        proposed.put_oid("code", Mode::Commit, proposal.clone());
        proposed.put("memory", Mode::Blob, b"after".to_vec());
        let proposed = proposed.build(state.store_mut()).unwrap();
        let mut current_files = TreeBuilder::from(Some(before.clone()));
        current_files.put_oid("code", Mode::Commit, current.clone());
        current_files.put("unrelated", Mode::Blob, b"keep".to_vec());
        let current_files = current_files.build(state.store_mut()).unwrap();
        let changes =
            session_protocol::v3::tree::diff(state.store(), Some(&before), &proposed).unwrap();
        let FilePlan {
            files, conflicts, ..
        } = plan_file_changes(state.store_mut(), &changes, &current_files, None).unwrap();
        assert!(conflicts.is_empty());
        assert_eq!(
            files
                .iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            ["code", "memory"]
        );
        let merged = Oid::parse_line(&files[0].1.as_ref().unwrap().1, "merged code").unwrap();
        assert!(state.store().is_ancestor(&current, &merged).unwrap());
        assert!(state.store().is_ancestor(&proposal, &merged).unwrap());
        let source_changes = &changes[..1];
        let FilePlan {
            files,
            conflicts,
            source_resolution,
        } = plan_file_changes(
            state.store_mut(),
            source_changes,
            &current_files,
            Some("code"),
        )
        .unwrap();
        assert!(conflicts.is_empty());
        let resolution = source_resolution.unwrap();
        assert!(matches!(resolution, SourceTreeResolution::Merged { .. }));
        assert_eq!(
            Oid::parse_line(&files[0].1.as_ref().unwrap().1, "source result").unwrap(),
            *resolution.new_pointer().unwrap()
        );
        let FilePlan {
            files,
            source_resolution,
            ..
        } = plan_file_changes(state.store_mut(), source_changes, &proposed, Some("code")).unwrap();
        assert!(files.is_empty());
        assert!(matches!(
            source_resolution,
            Some(SourceTreeResolution::AlreadyApplied { .. })
        ));
        let mut removed = TreeBuilder::from(Some(current_files.clone()));
        removed.put("code", Mode::Blob, b"replaced".to_vec());
        let removed = removed.build(state.store_mut()).unwrap();
        assert!(
            plan_file_changes(state.store_mut(), source_changes, &removed, Some("code")).is_err()
        );
        let mut collision = TreeBuilder::from(Some(current_files));
        collision.put("memory", Mode::Blob, b"concurrent".to_vec());
        let collision = collision.build(state.store_mut()).unwrap();
        let FilePlan {
            files, conflicts, ..
        } = plan_file_changes(state.store_mut(), &changes, &collision, None).unwrap();
        assert!(
            files.is_empty(),
            "a conflict must not apply half the shell result"
        );
        assert_eq!(conflicts, ["memory"]);
    }

    fn test_entry(message_id: &str, role: Role, blocks: Vec<Block>) -> TranscriptEntry {
        TranscriptEntry {
            message_id: message_id.to_string(),
            session: SESSION.to_string(),
            role,
            actor: "test".to_string(),
            model: None,
            blocks,
            proposal: None,
            source_tree_resolution: None,
        }
    }

    fn golden_two_calls() -> Result<Golden, String> {
        golden_with_first("read", json!({"file-path":"files/a"}))
    }

    fn golden_with_first(first_name: &str, first_input: Value) -> Result<Golden, String> {
        let mut store = MemoryStore::new();
        let root = root_with(&mut store, BTreeMap::new())?;
        let user = append_memory(
            &mut store,
            &root,
            Transition::MessageAppend {
                entry: test_entry(
                    USER_ID,
                    Role::User,
                    vec![Block::Text {
                        text: "  inspect this  ".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )?;
        let request = Oid::parse(&"a".repeat(40), "request")?;
        let first_args = format!(
            "{}/args-first.json",
            paths::transcript_payload_dir(1, ASSISTANT_ID)
        );
        let second_args = format!(
            "{}/args-second.json",
            paths::transcript_payload_dir(1, ASSISTANT_ID)
        );
        let response = vec![
            json!({"type":"text", "text":"I will inspect it."}),
            json!({"type":"tool_use", "id":"first", "name":first_name, "input":first_input}),
            json!({"type":"tool_use", "id":"second", "name":"ls", "input":{"path":"files"}}),
        ];
        let head = append_memory(
            &mut store,
            &user,
            Transition::MessageAppend {
                entry: TranscriptEntry {
                    message_id: ASSISTANT_ID.to_string(),
                    session: SESSION.to_string(),
                    role: Role::Assistant,
                    actor: "test-model".to_string(),
                    model: Some("test-model".to_string()),
                    blocks: vec![
                        Block::Text {
                            text: "I will inspect it.".to_string(),
                        },
                        Block::ToolUse {
                            id: "first".to_string(),
                            name: first_name.to_string(),
                            arguments: first_args,
                        },
                        Block::ToolUse {
                            id: "second".to_string(),
                            name: "ls".to_string(),
                            arguments: second_args,
                        },
                    ],
                    proposal: None,
                    source_tree_resolution: None,
                },
                payloads: vec![
                    (
                        "response.json".to_string(),
                        canonical_payload_bytes(&Value::Array(response))?,
                    ),
                    (
                        "args-first.json".to_string(),
                        canonical_bytes(&first_input)?,
                    ),
                    (
                        "args-second.json".to_string(),
                        canonical_bytes(&json!({"path":"files"}))?,
                    ),
                ],
            },
        )?;
        Ok(Golden {
            store,
            head,
            request,
        })
    }

    fn terminal_tool(
        request: &Oid,
        id: &str,
        name: &str,
        result: ToolResult,
        block: Value,
    ) -> Result<Transition, String> {
        let call = Call {
            id: id.to_string(),
            name: name.to_string(),
            input: Value::Null,
        };
        let stub = CallSite::at(request, &call, ASSISTANT_ID).stub(None);
        let record = completed_record(&stub, result, None);
        tool_complete_transition(record, &block, Vec::new())
    }

    #[test]
    fn durable_tool_calls_reject_unreplayable_ids() {
        let valid = json!({"type":"tool_use","id":"same","name":"read","input":{}});
        assert_eq!(
            durable_tool_calls(std::slice::from_ref(&valid)).unwrap()[0]["id"],
            "same"
        );
        let missing = json!({"type":"tool_use","name":"read","input":{}});
        assert!(durable_tool_calls(&[missing])
            .unwrap_err()
            .contains("no string id"));
        assert!(durable_tool_calls(&[valid.clone(), valid])
            .unwrap_err()
            .contains("repeats tool_use id"));
    }

    #[test]
    fn terminal_response_rejects_tool_calls_before_recording() {
        let call = json!({"type":"tool_use","id":"call","name":"read","input":{}});
        assert!(validated_tool_calls("end_turn", &[]).unwrap().is_none());
        assert!(
            validated_tool_calls("end_turn", std::slice::from_ref(&call))
                .unwrap_err()
                .contains("end_turn")
        );
        assert_eq!(
            validated_tool_calls("tool_use", &[call]).unwrap().unwrap()[0]["id"],
            "call"
        );
    }

    #[test]
    fn context_rebuilds_a_complete_tool_batch_in_declaration_order() {
        let mut golden = golden_two_calls().unwrap();
        let first_block = json!({
            "type":"tool_result", "tool_use_id":"first", "content":"one"
        });
        let first = terminal_tool(
            &golden.request,
            "first",
            "read",
            ToolResult::Complete {
                observation: format!(
                    "{}/observation.json",
                    paths::call_payload_dir("first")
                ),
                proposal: None,
            },
            first_block.clone(),
        )
        .unwrap();
        golden.head = append_memory(&mut golden.store, &golden.head, first).unwrap();
        let view = Session::open(&golden.store, &golden.head).unwrap();
        let pending = declaration_of(&view, "second").unwrap().unwrap().pending;
        assert_eq!(pending.len(), 1);
        assert_eq!(pending[0].id, "second");
        // The unfinished call is answered as unfinished, not cut from the context.
        let messages = context_messages(&view).unwrap();
        assert_eq!(messages.len(), 3);
        assert_eq!(
            messages[2],
            message(
                "user",
                json!([
                    first_block.clone(),
                    error_block("second", "this call did not finish")
                ])
            )
        );

        let second_block = json!({
            "type":"tool_result", "tool_use_id":"second", "content":"two"
        });
        let second = terminal_tool(
            &golden.request,
            "second",
            "ls",
            ToolResult::Complete {
                observation: format!(
                    "{}/observation.json",
                    paths::call_payload_dir("second")
                ),
                proposal: None,
            },
            second_block.clone(),
        )
        .unwrap();
        golden.head = append_memory(&mut golden.store, &golden.head, second).unwrap();
        golden.head = append_memory(
            &mut golden.store,
            &golden.head,
            Transition::MessageAppend {
                entry: test_entry(
                    "33333333333333333333333333333333",
                    Role::System,
                    vec![Block::Text {
                        text: "Independent task finished.".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();
        let view = Session::open(&golden.store, &golden.head).unwrap();
        assert!(declaration_of(&view, "first")
            .unwrap()
            .unwrap()
            .pending
            .is_empty());
        let messages = context_messages(&view).unwrap();
        assert_eq!(
            messages[0],
            json!({"role":"user", "content":"  inspect this"})
        );
        assert_eq!(
            messages[2],
            message("user", json!([first_block, second_block]))
        );
        assert_eq!(messages[3], user_text("Independent task finished."));
    }

    #[test]
    fn drain_closes_every_pending_call() {
        let mut golden = golden_two_calls().unwrap();
        loop {
            let view = Session::open(&golden.store, &golden.head).unwrap();
            let declaration = declaration_of(&view, "first").unwrap().unwrap();
            let Some(call) = declaration.pending.first() else {
                break;
            };
            let reason = "interrupted before this tool ran";
            let transition = terminal_tool(
                &golden.request,
                &call.id,
                &call.name,
                ToolResult::Cancelled {
                    reason: reason.to_string(),
                },
                error_block(&call.id, reason),
            )
            .unwrap();
            golden.head = append_memory(&mut golden.store, &golden.head, transition).unwrap();
        }
        let view = Session::open(&golden.store, &golden.head).unwrap();
        for id in ["first", "second"] {
            assert_eq!(
                view.tool(id).unwrap().unwrap().status,
                CallStatus::Cancelled
            );
        }
    }

    #[test]
    fn async_notice_is_idempotent() {
        let mut store = MemoryStore::new();
        let root = root_with(&mut store, BTreeMap::new()).unwrap();
        let task = Oid::parse(&"b".repeat(40), "task").unwrap();
        let result = Oid::parse(&"c".repeat(40), "result").unwrap();
        let pending = append_memory(
            &mut store,
            &root,
            Transition::AsyncStart {
                record: AsyncRecord {
                    task: task.clone(),
                    status: TaskStatus::Pending,
                    target_ref: Some("refs/caos/v4/sessions/session/head".to_string()),
                    result: None,
                    reason: None,
                },
            },
        )
        .unwrap();
        let terminal = append_memory(
            &mut store,
            &pending,
            Transition::AsyncTerminal {
                task: task.clone(),
                status: TaskStatus::Failed,
                result: Some(result),
                reason: None,
            },
        )
        .unwrap();
        let view = Session::open(&store, &terminal).unwrap();
        let notices = pending_task_notices(SESSION, &view).unwrap();
        assert_eq!(notices.len(), 1);
        let notice_id = ids::protocol_id("async-notice", &json!({"task":task.as_str()})).unwrap();
        assert_eq!(notices[0].message_id, notice_id);
        assert_eq!(
            notices[0].blocks,
            vec![Block::Text {
                text: format!(
                    "Independent task {task} is failed. Its result is {}.",
                    "c".repeat(40)
                )
            }]
        );
        let announced = append_memory(
            &mut store,
            &terminal,
            Transition::MessageAppend {
                entry: notices[0].clone(),
                payloads: Vec::new(),
            },
        )
        .unwrap();
        assert!(pending_task_notices(
            SESSION,
            &Session::open(&store, &announced).unwrap()
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn subagent_notice_is_idempotent_and_names_the_checkpoint() {
        let mut store = MemoryStore::new();
        let fork = session_protocol::v3::fixtures::golden(&mut store);
        let head = store.read_commit(&fork).unwrap().parents[0].clone();
        let view = Session::open(&store, &head).unwrap();
        let child = view.children().unwrap().into_iter().next().unwrap();
        let terminal = child.terminal_head.clone().unwrap();
        let notices = pending_task_notices("golden-conversation", &view).unwrap();
        assert_eq!(notices.len(), 2);
        let notice = notices
            .iter()
            .find(|entry| {
                entry.message_id
                    == ids::protocol_id(
                        "subagent-notice",
                        &json!({"child":child.id.as_str(),"terminal_head":terminal.as_str()}),
                    )
                    .unwrap()
            })
            .unwrap();
        assert_eq!(
            notice.blocks,
            vec![Block::Text {
                text: format!(
                    "Subagent {} is completed. Its result is {terminal}.",
                    child.id
                )
            }]
        );
        let mut announced = head.clone();
        for notice in notices {
            announced = append_memory(
                &mut store,
                &announced,
                Transition::MessageAppend {
                    entry: notice,
                    payloads: Vec::new(),
                },
            )
            .unwrap();
        }
        assert!(pending_task_notices(
            "golden-conversation",
            &Session::open(&store, &announced).unwrap()
        )
        .unwrap()
        .is_empty());
    }

    #[test]
    fn turn_state_is_read_from_the_transcript() {
        let mut golden = golden_two_calls().unwrap();
        let view = Session::open(&golden.store, &golden.head).unwrap();
        let turn = Turn {
            request: golden.request.clone(),
            prompt: Some(0),
        };
        // The prompt's answer declared calls, so it is not the answer yet.
        assert!(!answered(&view, 0).unwrap());
        assert!(!interrupted(&view, &turn).unwrap());
        // Neither call has a record: the model is shown each as unfinished.
        let messages = context_messages(&view).unwrap();
        assert_eq!(
            messages[2],
            message(
                "user",
                json!([
                    error_block("first", "this call did not finish"),
                    error_block("second", "this call did not finish")
                ])
            )
        );

        // A system notice does not answer a prompt.
        append_text(&mut golden, "33333333333333333333333333333333", Role::System, "notice");
        let view = Session::open(&golden.store, &golden.head).unwrap();
        assert!(!answered(&view, 0).unwrap());
        // A message with no call does, until a newer prompt arrives.
        append_answer(&mut golden, "44444444444444444444444444444444");
        let view = Session::open(&golden.store, &golden.head).unwrap();
        assert!(answered(&view, 0).unwrap());
        append_text(&mut golden, "55555555555555555555555555555555", Role::User, "and more");
        let view = Session::open(&golden.store, &golden.head).unwrap();
        assert!(!answered(&view, 0).unwrap());
        // An interruption after the prompt stops the turn; one before it does not.
        append_text(
            &mut golden,
            "66666666666666666666666666666666",
            Role::System,
            session_protocol::v3::INTERRUPT_TEXT,
        );
        let view = Session::open(&golden.store, &golden.head).unwrap();
        assert!(interrupted(&view, &turn).unwrap());
        append_text(&mut golden, "77777777777777777777777777777777", Role::User, "go on");
        let view = Session::open(&golden.store, &golden.head).unwrap();
        let later = Turn {
            request: golden.request.clone(),
            prompt: Some(6),
        };
        assert!(!interrupted(&view, &later).unwrap());
    }

    fn append_text(golden: &mut Golden, id: &str, role: Role, text: &str) {
        golden.head = append_memory(
            &mut golden.store,
            &golden.head,
            Transition::MessageAppend {
                entry: test_entry(
                    id,
                    role,
                    vec![Block::Text {
                        text: text.to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();
    }

    fn append_answer(golden: &mut Golden, id: &str) {
        let mut entry = test_entry(
            id,
            Role::Assistant,
            vec![Block::Text {
                text: "done".to_string(),
            }],
        );
        entry.model = Some("test-model".to_string());
        let response = json!([{"type":"text", "text":"done"}]);
        golden.head = append_memory(
            &mut golden.store,
            &golden.head,
            Transition::MessageAppend {
                entry,
                payloads: vec![(
                    "response.json".to_string(),
                    canonical_payload_bytes(&response).unwrap(),
                )],
            },
        )
        .unwrap();
    }

    #[test]
    fn explicit_source_tree_files_paths_normalize_to_session_paths() {
        let mut store = MemoryStore::default();
        let head = root_with(&mut store, BTreeMap::from([("main".into(), test_oid('a'))])).unwrap();
        let view = Session::open(&store, &head).unwrap();
        let browse = Call {
            id: "browse".into(),
            name: "ls".into(),
            input: json!({}),
        };
        assert!(matches!(
            resolve_target(&view, &browse).unwrap(),
            Target::Files
        ));
        let read = Call {
            id: "read".into(),
            name: "read".into(),
            input: json!({"file-path":"main/README.md"}),
        };
        assert!(matches!(
            resolve_target(&view, &read).unwrap(),
            Target::Files
        ));
        for (name, path_arg) in [
            ("read", "file-path"),
            ("write", "file-path"),
            ("edit", "file-path"),
            ("ls", "path"),
        ] {
            let mut call = Call {
                id: "call-1".into(),
                name: name.into(),
                input: json!({"source_tree":"main", path_arg:"files/config.json"}),
            };
            assert!(
                matches!(
                    resolve_target(&view, &call).unwrap(),
                    Target::SourceTree { .. }
                ),
                "{name}"
            );
            let target = resolve_target(&view, &call).unwrap();
            let normalized = normalize_inline_call(&call, &target);
            assert_eq!(normalized.input[path_arg], "main/files/config.json");
            assert!(normalized.input.get("source_tree").is_none());
            assert!(matches!(
                resolve_target(&view, &normalized).unwrap(),
                Target::Files
            ));
            if matches!(name, "read" | "ls") {
                call.input["root"] = json!(test_oid('b').as_str());
                assert_eq!(
                    normalize_inline_call(&call, &target).input[path_arg],
                    "files/config.json"
                );
                call.input.as_object_mut().unwrap().remove("root");
            }
            call.input[path_arg] = json!(".");
            assert_eq!(
                normalize_inline_call(&call, &target).input[path_arg],
                if name == "ls" { "main/." } else { "." }
            );
            call.input["source_tree"] = json!("missing");
            assert!(resolve_target(&view, &call)
                .unwrap_err()
                .contains("unknown source tree"));
            call.input.as_object_mut().unwrap().remove("source_tree");
            assert!(
                matches!(resolve_target(&view, &call).unwrap(), Target::Files),
                "{name}"
            );
        }
    }

    #[test]
    fn tool_paths_select_the_original_input_independently_of_definitions() {
        let mut store = MemoryStore::new();
        let source = test_oid('a');
        let head = root_with(
            &mut store,
            BTreeMap::from([("project/revision".into(), source.clone())]),
        )
        .unwrap();
        let view = Session::open(&store, &head).unwrap();
        for name in ["run_tool", "tool_help"] {
            // The definition need not exist until evaluation. Input selection
            // uses only stored source boundaries and has no code/dirty rule.
            let mut call = Call {
                id: "tool-path".into(),
                name: name.into(),
                input: json!({"path": "project/revision/generated/tool"}),
            };
            assert!(matches!(resolve_target(&view, &call).unwrap(),
                Target::SourceTree { name, commit } if name == "project/revision" && commit == source));
            call.input["path"] = json!("generated/tool");
            assert!(matches!(
                resolve_target(&view, &call).unwrap(),
                Target::Files
            ));
        }
    }

    #[test]
    fn filesystem_tools_use_the_root_with_zero_or_multiple_source_trees() {
        let mut store = MemoryStore::new();
        for trees in [
            BTreeMap::new(),
            BTreeMap::from([("api".into(), test_oid('a'))]),
            BTreeMap::from([("api".into(), test_oid('a')), ("web".into(), test_oid('b'))]),
        ] {
            let head = root_with(&mut store, trees).unwrap();
            let view = Session::open(&store, &head).unwrap();
            let git_call = Call {
                id: "git".into(),
                name: "merge".into(),
                input: json!({}),
            };
            assert!(resolve_target(&view, &git_call).is_err());
            for name in ["bash", "grep", "read", "write", "ls"] {
                let call = Call {
                    id: "call".into(),
                    name: name.into(),
                    input: json!({}),
                };
                assert!(matches!(
                    resolve_target(&view, &call).unwrap(),
                    Target::Files
                ));
            }
        }
    }

    #[test]
    fn eval_path_scopes_a_session_path_and_yields_to_an_explicit_root() {
        let mut store = MemoryStore::new();
        let source = test_oid('a');
        let head = root_with(
            &mut store,
            BTreeMap::from([("project/revision".into(), source.clone())]),
        )
        .unwrap();
        let view = Session::open(&store, &head).unwrap();
        let eval = |input| Call {
            id: "eval".into(),
            name: tools::EVAL_PATH.into(),
            input,
        };

        // A path under a source tree selects it, and what is evaluated within
        // it is the path MINUS the prefix -- the same rule `run_tool` follows,
        // so the walk starts at the repository's own root expression.
        let under = eval(json!({"path": "project/revision/tests/hello"}));
        let target = resolve_target(&view, &under).unwrap();
        assert!(matches!(&target,
            Target::SourceTree { name, commit } if name == "project/revision" && *commit == source));
        assert_eq!(
            tool_path_in_scope(&under, Some("project/revision")).unwrap(),
            "tests/hello"
        );

        // The BARE name is the source tree's own root: `eval_path` alone
        // accepts it, and nothing is left to evaluate within the tree.
        let bare = eval(json!({"path": "project/revision"}));
        assert!(matches!(resolve_target(&view, &bare).unwrap(),
            Target::SourceTree { name, .. } if name == "project/revision"));
        assert_eq!(
            tool_path_in_scope(&bare, Some("project/revision")).unwrap(),
            ""
        );
        let as_tool = Call {
            id: "run".into(),
            name: "run_tool".into(),
            input: json!({"path": "project/revision"}),
        };
        assert!(matches!(
            resolve_target(&view, &as_tool).unwrap(),
            Target::Files
        ));

        // No path at all is the session root, and is not an error the way
        // it is for a tool that has nothing to run without one.
        let root = eval(json!({}));
        assert!(matches!(
            resolve_target(&view, &root).unwrap(),
            Target::Files
        ));
        assert_eq!(tool_path_in_scope(&root, None).unwrap(), "");
        assert!(scoped_path(&as_tool).is_ok());
        assert!(scoped_path(&Call {
            id: "run".into(),
            name: "run_tool".into(),
            input: json!({}),
        })
        .is_err());

        // An explicit `root` IS the object to evaluate, so no source tree gets
        // to select it and the path stays relative to that root.
        let rooted = eval(
            json!({"path": "project/revision/tests/hello", "root": test_oid('b').to_string()}),
        );
        assert!(matches!(
            resolve_target(&view, &rooted).unwrap(),
            Target::Files
        ));
        assert_eq!(
            tool_path_in_scope(&rooted, None).unwrap(),
            "project/revision/tests/hello"
        );
        assert_eq!(eval_root(&rooted), Some(test_oid('b').to_string().as_str()));
        assert_eq!(eval_root(&eval(json!({"root": "  "}))), None);
    }

    fn test_oid(character: char) -> Oid {
        Oid::parse(&character.to_string().repeat(40), "test oid").unwrap()
    }

    #[test]
    fn theirs_lookup() {
        let a = "a".repeat(40);
        let b = "b".repeat(40);
        let refs = format!("main {a}\norigin/main {b}\n");
        assert_eq!(lookup_theirs(Some(&refs), Some("main")).unwrap(), a);
        assert_eq!(lookup_theirs(Some(&refs), Some("origin/main")).unwrap(), b);
        let error = lookup_theirs(Some(&refs), Some("missing")).unwrap_err();
        assert!(error.contains("main") && error.contains("origin/main"));
    }
    /// A call a previous step left started is answered as unfinished, never run
    /// again; and a step that finds another one finished it first leaves that
    /// answer alone.
    #[test]
    fn a_call_left_started_is_closed_as_unfinished() {
        for concurrent in [false, true] {
            let args = json!({"path":"caos-std/github","arguments":{}});
            let golden = golden_with_first("run_tool", args.clone()).unwrap();
            let call = Call {
                id: "first".into(),
                name: "run_tool".into(),
                input: args,
            };
            let site = CallSite::at(&golden.request, &call, ASSISTANT_ID);
            let mut started = site.stub(None);
            started.status = CallStatus::Started;
            let mut objects = golden.store;
            let head = append_memory(
                &mut objects,
                &golden.head,
                Transition::ToolStart {
                    record: started.clone(),
                    payloads: Vec::new(),
                },
            )
            .unwrap();
            // The other step's answer, landing between this step's look and its push.
            let race = concurrent.then(|| {
                let record = completed_record(
                    &started,
                    ToolResult::Complete {
                        observation: observation_path(&started),
                        proposal: None,
                    },
                    None,
                );
                tool_complete_transition(
                    record,
                    &result_block("first", "done", false),
                    Vec::new(),
                )
                .unwrap()
            });
            let store = ImportStore {
                objects,
                head: head.clone(),
                race,
                lost_ack: false,
            };
            let mut state = progress::State::from_store(
                store,
                "refs/conversations/session/head".into(),
                head,
            )
            .unwrap();
            close_unfinished(&mut state, &started).unwrap();
            state.reload().unwrap();
            let record = state.session().unwrap().tool("first").unwrap().unwrap();
            assert_eq!(
                record.status,
                if concurrent {
                    CallStatus::Complete
                } else {
                    CallStatus::Failed
                }
            );
            // Looking again changes nothing.
            let before = state.head().clone();
            close_unfinished(&mut state, &started).unwrap();
            assert_eq!(*state.head(), before);
        }
    }

    type TestFileUpdates = Vec<(String, Option<(Mode, Vec<u8>)>)>;

    #[test]
    fn base_entries_preserves_single_tree_and_root_gitlinks_without_00_base_name() {
        let single = BTreeMap::from([(
            "project/revision".to_string(),
            SourceTreeRecord {
                commit: test_oid('a'),
            },
        )]);
        assert_eq!(
            source_trees::base_entries(&single)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
            vec!["project/revision"]
        );

        let roots = BTreeMap::from([
            (
                "api".to_string(),
                SourceTreeRecord {
                    commit: test_oid('a'),
                },
            ),
            (
                "web".to_string(),
                SourceTreeRecord {
                    commit: test_oid('b'),
                },
            ),
        ]);
        assert_eq!(
            source_trees::base_entries(&roots)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
            vec!["api", "web"]
        );

        let stacked = BTreeMap::from([
            (
                "sources/other/00-base".to_string(),
                SourceTreeRecord {
                    commit: test_oid('d'),
                },
            ),
            (
                "sources/repo/00-base".to_string(),
                SourceTreeRecord {
                    commit: test_oid('a'),
                },
            ),
            (
                "sources/repo/01-parser".to_string(),
                SourceTreeRecord {
                    commit: test_oid('b'),
                },
            ),
            (
                "sources/repo/99-dirty".to_string(),
                SourceTreeRecord {
                    commit: test_oid('c'),
                },
            ),
        ]);
        assert_eq!(
            source_trees::base_entries(&stacked)
                .into_iter()
                .map(|(name, _)| name)
                .collect::<Vec<_>>(),
            vec!["sources/other/00-base", "sources/repo/00-base"]
        );
    }

    #[test]
    fn prompt_cache_prefix_is_invariant_across_edits_layers_and_updates() {
        let mut store = MemoryStore::new();
        let commit_a = test_oid('a');
        let commit_b = test_oid('b');
        let commit_c = test_oid('c');
        let commit_d = test_oid('d');

        // Prepare distinct local checkouts with AGENTS.md per commit OID.
        let dir = TestDirectory::new("llm-step-prefix-cache");
        let dir_a = dir.child("a");
        let dir_c = dir.child("c");
        fs::create_dir(&dir_a).unwrap();
        fs::create_dir(&dir_c).unwrap();
        fs::write(dir_a.join("AGENTS.md"), "base repo rules v1").unwrap();
        fs::write(dir_c.join("AGENTS.md"), "base repo rules v2 after stack-sync").unwrap();

        let render_system = |store: &MemoryStore, head: &Oid| -> String {
            let view = Session::open(store, head).unwrap();
            let anchored = context_and_anchor_with(store, &view, &mut |_, _| Ok(None)).unwrap();
            let roots: Vec<String> = anchored
                .base_trees
                .iter()
                .map(|(_, rec)| {
                    if rec.commit == commit_c {
                        dir_c.to_string_lossy().into_owned()
                    } else {
                        dir_a.to_string_lossy().into_owned()
                    }
                })
                .collect();
            let repo_ctx = source_trees::repository_context_with(
                &anchored.base_trees,
                &roots,
                |_| Ok(()),
            )
            .unwrap();
            format!(
                "sys{}{}",
                source_trees::context(&anchored.anchor_trees).unwrap(),
                repo_ctx
            )
        };

        let mut head = root_with(
            &mut store,
            BTreeMap::from([("sources/repo/00-base".into(), commit_a.clone())]),
        )
        .unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    USER_ID,
                    Role::User,
                    vec![Block::Text {
                        text: "fix bug".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();

        // Turn 1: initial prompt with 00-base; Initial commit entries live in system,
        // leaving Round-1 user messages untouched (required by tests/llm-step & tests/max-tokens).
        let sys_1 = render_system(&store, &head);
        let msg_1 = context_messages_with_store(&store, &Session::open(&store, &head).unwrap()).unwrap();
        assert!(!sys_1.contains("Current commit entries"));
        assert!(sys_1.contains(&format!(
            "Initial commit entries: [{{\"commit\":\"{commit_a}\",\"path\":\"sources/repo/00-base\"}}]"
        )));
        assert_eq!(sys_1.matches("base repo rules v1").count(), 1);
        assert_eq!(msg_1, vec![user_text("fix bug")]);

        // Helper to append an assistant tool_use message + completed tool call with optional files update.
        let append_tool_turn = |store: &mut MemoryStore,
                                head: &mut Oid,
                                msg_id: &str,
                                call_id: &str,
                                tool_name: &str,
                                obs_text: &str,
                                files: TestFileUpdates| {
            let ordinal = Session::open(store, head).unwrap().transcript_len().unwrap();
            let args_file = format!("args-{call_id}.json");
            let args_path = format!(
                "{}/{args_file}",
                paths::transcript_payload_dir(ordinal, msg_id)
            );
            let assistant_entry = test_entry(
                msg_id,
                Role::Assistant,
                vec![Block::ToolUse {
                    id: call_id.to_string(),
                    name: tool_name.to_string(),
                    arguments: args_path,
                }],
            );
            let response = json!([{
                "type": "tool_use",
                "id": call_id,
                "name": tool_name,
                "input": {}
            }]);
            *head = append_memory(
                store,
                head,
                Transition::MessageAppend {
                    entry: assistant_entry,
                    payloads: vec![
                        (
                            "response.json".to_string(),
                            canonical_payload_bytes(&response).unwrap(),
                        ),
                        (args_file, b"{}".to_vec()),
                    ],
                },
            )
            .unwrap();
            let block = json!({
                "type": "tool_result",
                "tool_use_id": call_id,
                "content": obs_text
            });
            let record = CallRecord {
                id: call_id.to_string(),
                name: tool_name.to_string(),
                declaration_message: msg_id.to_string(),
                status: CallStatus::Complete,
                source_tree_name: None,
                input_commit: None,
                source_tree_resolution: None,
                files: files.iter().map(|(p, _)| p.clone()).collect(),
                files_outcome: None,
                task: None,
                result: Some(ToolResult::Complete {
                    observation: format!(
                        "{}/observation.json",
                        paths::call_payload_dir(call_id)
                    ),
                    proposal: None,
                }),
            };
            *head = append_memory(
                store,
                head,
                tool_complete_transition(record, &block, files).unwrap(),
            )
            .unwrap();
        };

        let commit_bytes = |oid: &Oid| format!("{oid}\n").into_bytes();

        // Turn 2: copy 00-base -> 99-dirty.
        append_tool_turn(
            &mut store,
            &mut head,
            "22222222222222222222222222222221",
            "call-copy",
            "copy",
            "copied",
            vec![(
                "sources/repo/99-dirty".to_string(),
                Some((Mode::Commit, commit_bytes(&commit_a))),
            )],
        );
        let sys_2 = render_system(&store, &head);
        let msg_2 = context_messages_with_store(&store, &Session::open(&store, &head).unwrap()).unwrap();
        assert_eq!(sys_2, sys_1, "copying 00-base to 99-dirty must not mutate system");
        assert_eq!(&msg_2[..msg_1.len()], &msg_1[..], "turn 2 must preserve turn 1 prefix");
        let t2_blocks = msg_2[2]["content"].as_array().unwrap();
        assert_eq!(t2_blocks.len(), 2);
        assert_eq!(t2_blocks[0]["content"], "copied");
        assert!(t2_blocks[1]["text"]
            .as_str()
            .unwrap()
            .contains("sources/repo/99-dirty"));

        // Turn 3: edit 99-dirty -> commit_b, add 01-parser -> commit_b, and simulate stack-sync moving 00-base -> commit_c.
        append_tool_turn(
            &mut store,
            &mut head,
            "22222222222222222222222222222222",
            "call-write",
            "write",
            "wrote file",
            vec![
                (
                    "sources/repo/00-base".to_string(),
                    Some((Mode::Commit, commit_bytes(&commit_c))),
                ),
                (
                    "sources/repo/01-parser".to_string(),
                    Some((Mode::Commit, commit_bytes(&commit_b))),
                ),
                (
                    "sources/repo/99-dirty".to_string(),
                    Some((Mode::Commit, commit_bytes(&commit_b))),
                ),
            ],
        );
        let sys_3 = render_system(&store, &head);
        let msg_3 = context_messages_with_store(&store, &Session::open(&store, &head).unwrap()).unwrap();
        assert_eq!(sys_3, sys_1, "layer edits and stack-sync must not mutate system");
        assert_eq!(&msg_3[..msg_2.len()], &msg_2[..], "turn 3 must preserve turn 2 prefix");
        let t3_blocks = msg_3[4]["content"].as_array().unwrap();
        assert_eq!(t3_blocks.len(), 2);
        assert!(t3_blocks[1]["text"]
            .as_str()
            .unwrap()
            .contains(&commit_b.to_string()));

        // Turn 4: read-only tool call (no source-tree changes -> no redundant commit entries).
        append_tool_turn(
            &mut store,
            &mut head,
            "22222222222222222222222222222223",
            "call-read",
            "read",
            "file contents",
            Vec::new(),
        );
        let sys_4 = render_system(&store, &head);
        let msg_4 = context_messages_with_store(&store, &Session::open(&store, &head).unwrap()).unwrap();
        assert_eq!(sys_4, sys_1);
        assert_eq!(&msg_4[..msg_3.len()], &msg_3[..], "turn 4 must preserve turn 3 prefix");
        assert_eq!(
            msg_4[6]["content"].as_array().unwrap().len(),
            1,
            "read-only turn must not repeat unchanged commit entries"
        );

        // Turn 5: client /update-tree (FilesApply) + follow-up user message.
        head = append_memory(
            &mut store,
            &head,
            Transition::FilesApply {
                files: vec![(
                    "sources/repo/99-dirty".to_string(),
                    Some((Mode::Commit, commit_bytes(&commit_d))),
                )],
            },
        )
        .unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    "33333333333333333333333333333333",
                    Role::User,
                    vec![Block::Text {
                        text: "check again".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();
        let sys_5 = render_system(&store, &head);
        let msg_5 = context_messages_with_store(&store, &Session::open(&store, &head).unwrap()).unwrap();
        assert_eq!(sys_5, sys_1);
        assert_eq!(&msg_5[..msg_4.len()], &msg_4[..], "turn 5 must preserve turn 4 prefix");
        assert!(msg_5[7]["content"]
            .as_str()
            .unwrap()
            .contains(&commit_d.to_string()));
    }

    #[test]
    fn update_tree_message_append_resolution_preserves_prefix_and_emits_commit_entries() {
        let mut store = MemoryStore::default();
        let commit_a = test_oid('a');
        let commit_b = test_oid('b');
        let commit_d = test_oid('d');

        let dir = TestDirectory::new("llm-step-update-tree-resolution");
        let dir_a = dir.child("a");
        let dir_d = dir.child("d");
        fs::create_dir(&dir_a).unwrap();
        fs::create_dir(&dir_d).unwrap();
        fs::write(dir_a.join("AGENTS.md"), "AGENTS_V1").unwrap();
        fs::write(dir_d.join("AGENTS.md"), "AGENTS_V2_HOST_EDIT").unwrap();

        let render_turn = |store: &MemoryStore, head: &Oid| -> (String, Vec<Value>) {
            let view = Session::open(store, head).unwrap();
            let anchored = context_and_anchor_with(store, &view, &mut |name, rec| {
                let root = if rec.commit == commit_d {
                    dir_d.to_string_lossy().into_owned()
                } else {
                    dir_a.to_string_lossy().into_owned()
                };
                source_trees::read_agents_md(name, &root, |_| Ok(()))
            })
            .unwrap();
            let roots: Vec<String> = anchored
                .base_trees
                .iter()
                .map(|(_, rec)| {
                    if rec.commit == commit_d {
                        dir_d.to_string_lossy().into_owned()
                    } else {
                        dir_a.to_string_lossy().into_owned()
                    }
                })
                .collect();
            let repo_ctx = source_trees::repository_context_with(
                &anchored.base_trees,
                &roots,
                |_| Ok(()),
            )
            .unwrap();
            (
                format!(
                    "sys{}{}",
                    source_trees::context(&anchored.anchor_trees).unwrap(),
                    repo_ctx
                ),
                anchored.messages,
            )
        };

        // Turn 1: user prompt + toolless assistant reply.
        let mut head = root_with(
            &mut store,
            BTreeMap::from([("sources/repo/00-base".into(), commit_a.clone())]),
        )
        .unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    USER_ID,
                    Role::User,
                    vec![Block::Text {
                        text: "hello".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();
        let (sys_1, msg_1) = render_turn(&store, &head);
        assert!(sys_1.contains("AGENTS_V1"));
        assert!(!sys_1.contains("AGENTS_V2_HOST_EDIT"));

        let asst_1_id = "22222222222222222222222222222241";
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    asst_1_id,
                    Role::Assistant,
                    vec![Block::Text {
                        text: "ready".to_string(),
                    }],
                ),
                payloads: vec![(
                    "response.json".to_string(),
                    canonical_payload_bytes(&json!([{"type": "text", "text": "ready"}])).unwrap(),
                )],
            },
        )
        .unwrap();
        let (sys_1_after, msg_1_after) = render_turn(&store, &head);
        assert_eq!(sys_1_after, sys_1);
        assert_eq!(&msg_1_after[..msg_1.len()], &msg_1[..]);

        // Real /update-tree: single Transition::MessageAppend carrying Proposal + SourceTreeResolution::Direct.
        let mut update_entry = test_entry(
            "33333333333333333333333333333341",
            Role::User,
            vec![Block::Text {
                text: "review host edit".to_string(),
            }],
        );
        update_entry.proposal = Some(session_protocol::v3::Proposal {
            base: commit_a.clone(),
            commit: commit_d.clone(),
            source_tree_name: "sources/repo/00-base".to_string(),
        });
        update_entry.source_tree_resolution = Some(session_protocol::v3::SourceTreeResolution::Direct {
            current: commit_a.clone(),
            output: commit_d.clone(),
        });
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: update_entry,
                payloads: Vec::new(),
            },
        )
        .unwrap();

        let (sys_2, msg_2) = render_turn(&store, &head);
        assert_eq!(sys_2, sys_1, "real /update-tree MessageAppend must not mutate system (S=0)");
        assert_eq!(
            &msg_2[..msg_1_after.len()],
            &msg_1_after[..],
            "real /update-tree must preserve prior messages prefix"
        );
        let u2_text = msg_2[2]["content"].as_str().unwrap();
        assert!(u2_text.contains("review host edit"));
        assert!(
            u2_text.contains(&format!(
                "Current commit entries: [{{\"commit\":\"{commit_d}\",\"path\":\"sources/repo/00-base\"}}]"
            )),
            "real /update-tree user message must emit Current commit entries"
        );

        // Next assistant reply must replay byte-identically without re-emitting commit entries.
        let asst_2_id = "22222222222222222222222222222242";
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    asst_2_id,
                    Role::Assistant,
                    vec![Block::Text {
                        text: "reviewed".to_string(),
                    }],
                ),
                payloads: vec![(
                    "response.json".to_string(),
                    canonical_payload_bytes(&json!([{"type": "text", "text": "reviewed"}]))
                        .unwrap(),
                )],
            },
        )
        .unwrap();
        let (sys_3, msg_3) = render_turn(&store, &head);
        assert_eq!(sys_3, sys_1);
        assert_eq!(&msg_3[..msg_2.len()], &msg_2[..]);

        // Also verify /update-tree after a tool turn.
        let tool_ord = Session::open(&store, &head).unwrap().transcript_len().unwrap();
        let tool_msg_id = "22222222222222222222222222222243";
        let args_file = "args-c1.json".to_string();
        let tool_args = format!("{}/{args_file}", paths::transcript_payload_dir(tool_ord, tool_msg_id));
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    tool_msg_id,
                    Role::Assistant,
                    vec![Block::ToolUse {
                        id: "c1".to_string(),
                        name: "read".to_string(),
                        arguments: tool_args,
                    }],
                ),
                payloads: vec![
                    (
                        "response.json".to_string(),
                        canonical_payload_bytes(
                            &json!([{"type": "tool_use", "id": "c1", "name": "read", "input": {}}]),
                        )
                        .unwrap(),
                    ),
                    (args_file, b"{}".to_vec()),
                ],
            },
        )
        .unwrap();
        let tool_block = json!({
            "type": "tool_result",
            "tool_use_id": "c1",
            "content": "ok"
        });
        let tool_record = CallRecord {
            id: "c1".to_string(),
            name: "read".to_string(),
            declaration_message: tool_msg_id.to_string(),
            status: CallStatus::Complete,
            source_tree_name: None,
            input_commit: None,
            source_tree_resolution: None,
            files: Vec::new(),
            files_outcome: None,
            task: None,
            result: Some(ToolResult::Complete {
                observation: format!("{}/observation.json", paths::call_payload_dir("c1")),
                proposal: None,
            }),
        };
        head = append_memory(
            &mut store,
            &head,
            tool_complete_transition(tool_record, &tool_block, Vec::new()).unwrap(),
        )
        .unwrap();
        let (sys_4, msg_4) = render_turn(&store, &head);
        assert_eq!(sys_4, sys_1);

        let mut update_entry_2 = test_entry(
            "33333333333333333333333333333342",
            Role::User,
            vec![Block::Text {
                text: "second host edit".to_string(),
            }],
        );
        update_entry_2.proposal = Some(session_protocol::v3::Proposal {
            base: commit_d.clone(),
            commit: commit_b.clone(),
            source_tree_name: "sources/repo/00-base".to_string(),
        });
        update_entry_2.source_tree_resolution = Some(session_protocol::v3::SourceTreeResolution::Direct {
            current: commit_d.clone(),
            output: commit_b.clone(),
        });
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: update_entry_2,
                payloads: Vec::new(),
            },
        )
        .unwrap();
        let (sys_5, msg_5) = render_turn(&store, &head);
        assert_eq!(sys_5, sys_1);
        assert_eq!(&msg_5[..msg_4.len()], &msg_4[..]);
        let u5_text = msg_5.last().unwrap()["content"].as_str().unwrap();
        assert!(u5_text.contains(&format!(
            "Current commit entries: [{{\"commit\":\"{commit_b}\",\"path\":\"sources/repo/00-base\"}}]"
        )));
    }

    #[test]
    fn post_turn1_https_import_source_emits_agents_md_once_append_only() {
        let mut store = MemoryStore::default();
        let commit_a = test_oid('a');
        let commit_b = test_oid('b');

        let dir = TestDirectory::new("llm-step-https-import");
        let dir_a = dir.child("a");
        let dir_b = dir.child("b");
        fs::create_dir(&dir_a).unwrap();
        fs::create_dir(&dir_b).unwrap();
        fs::write(dir_a.join("AGENTS.md"), "CRITICAL_REPO1_TOOL_DOCS").unwrap();
        fs::write(dir_b.join("AGENTS.md"), "EDITED_REPO1_DOCS_IGNORED").unwrap();

        let render_turn = |store: &MemoryStore, head: &Oid| -> (String, Vec<Value>) {
            let view = Session::open(store, head).unwrap();
            let anchored = context_and_anchor_with(store, &view, &mut |name, rec| {
                let root = if rec.commit == commit_b {
                    dir_b.to_string_lossy().into_owned()
                } else {
                    dir_a.to_string_lossy().into_owned()
                };
                source_trees::read_agents_md(name, &root, |_| Ok(()))
            })
            .unwrap();
            let roots: Vec<String> = anchored
                .base_trees
                .iter()
                .map(|(_, rec)| {
                    if rec.commit == commit_b {
                        dir_b.to_string_lossy().into_owned()
                    } else {
                        dir_a.to_string_lossy().into_owned()
                    }
                })
                .collect();
            let repo_ctx = source_trees::repository_context_with(
                &anchored.base_trees,
                &roots,
                |_| Ok(()),
            )
            .unwrap();
            (
                format!(
                    "sys{}{}",
                    source_trees::context(&anchored.anchor_trees).unwrap(),
                    repo_ctx
                ),
                anchored.messages,
            )
        };

        // Turn 1: empty session (no repositories attached yet).
        let mut head = root_with(&mut store, BTreeMap::new()).unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    USER_ID,
                    Role::User,
                    vec![Block::Text {
                        text: "import https://github.com/org/repo1.git".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();

        let (sys_1, msg_1) = render_turn(&store, &head);
        assert!(!sys_1.contains("CRITICAL_REPO1_TOOL_DOCS"));
        assert_eq!(msg_1.len(), 1);

        let commit_bytes = |oid: &Oid| format!("{oid}\n").into_bytes();
        let append_tool_turn = |store: &mut MemoryStore,
                                head: &mut Oid,
                                msg_id: &str,
                                call_id: &str,
                                tool_name: &str,
                                obs_text: &str,
                                files: TestFileUpdates| {
            let ordinal = Session::open(store, head).unwrap().transcript_len().unwrap();
            let args_file = format!("args-{call_id}.json");
            let args_path = format!(
                "{}/{args_file}",
                paths::transcript_payload_dir(ordinal, msg_id)
            );
            let assistant_entry = test_entry(
                msg_id,
                Role::Assistant,
                vec![Block::ToolUse {
                    id: call_id.to_string(),
                    name: tool_name.to_string(),
                    arguments: args_path,
                }],
            );
            let response = json!([{
                "type": "tool_use",
                "id": call_id,
                "name": tool_name,
                "input": {}
            }]);
            *head = append_memory(
                store,
                head,
                Transition::MessageAppend {
                    entry: assistant_entry,
                    payloads: vec![
                        (
                            "response.json".to_string(),
                            canonical_payload_bytes(&response).unwrap(),
                        ),
                        (args_file, b"{}".to_vec()),
                    ],
                },
            )
            .unwrap();
            let block = json!({
                "type": "tool_result",
                "tool_use_id": call_id,
                "content": obs_text
            });
            let record = CallRecord {
                id: call_id.to_string(),
                name: tool_name.to_string(),
                declaration_message: msg_id.to_string(),
                status: CallStatus::Complete,
                source_tree_name: None,
                input_commit: None,
                source_tree_resolution: None,
                files: files.iter().map(|(p, _)| p.clone()).collect(),
                files_outcome: None,
                task: None,
                result: Some(ToolResult::Complete {
                    observation: format!(
                        "{}/observation.json",
                        paths::call_payload_dir(call_id)
                    ),
                    proposal: None,
                }),
            };
            *head = append_memory(
                store,
                head,
                tool_complete_transition(record, &block, files).unwrap(),
            )
            .unwrap();
        };

        // Turn 1 assistant runs caos-std/import-source attaching sources/repo1/00-base.
        append_tool_turn(
            &mut store,
            &mut head,
            "22222222222222222222222222222231",
            "call-import",
            "run_tool",
            "imported repo1",
            vec![(
                "sources/repo1/00-base".to_string(),
                Some((Mode::Commit, commit_bytes(&commit_a))),
            )],
        );

        let (sys_2, msg_2) = render_turn(&store, &head);
        assert_eq!(sys_2, sys_1, "import-source must not mutate system (S=0)");
        assert_eq!(&msg_2[..msg_1.len()], &msg_1[..], "turn 2 must preserve turn 1 prefix");
        let t2_json = serde_json::to_string(&msg_2[2]).unwrap();
        assert!(t2_json.contains("Current commit entries:"));
        assert_eq!(
            t2_json.matches("CRITICAL_REPO1_TOOL_DOCS").count(),
            1,
            "repo1 AGENTS.md must be emitted once in turn 2 tool_result"
        );

        // Turn 2 assistant copies 00-base -> 99-dirty and edits it.
        append_tool_turn(
            &mut store,
            &mut head,
            "22222222222222222222222222222232",
            "call-edit",
            "write",
            "edited",
            vec![(
                "sources/repo1/99-dirty".to_string(),
                Some((Mode::Commit, commit_bytes(&commit_b))),
            )],
        );

        let (sys_3, msg_3) = render_turn(&store, &head);
        assert_eq!(sys_3, sys_1, "99-dirty edit must not mutate system");
        assert_eq!(&msg_3[..msg_2.len()], &msg_2[..], "turn 3 must preserve turn 2 prefix");
        let all_msgs_3 = serde_json::to_string(&msg_3).unwrap();
        assert_eq!(all_msgs_3.matches("CRITICAL_REPO1_TOOL_DOCS").count(), 1);
        assert!(!all_msgs_3.contains("EDITED_REPO1_DOCS_IGNORED"));
    }

    #[test]
    fn mid_session_second_repo_import_emits_agents_md_once_without_rekeying_system() {
        let mut store = MemoryStore::default();
        let commit_1 = test_oid('a');
        let commit_2 = test_oid('b');
        let commit_2_edit = test_oid('c');

        let dir = TestDirectory::new("llm-step-multi-repo-import");
        let dir_1 = dir.child("r1");
        let dir_2 = dir.child("r2");
        fs::create_dir(&dir_1).unwrap();
        fs::create_dir(&dir_2).unwrap();
        fs::write(dir_1.join("AGENTS.md"), "REPO1_SYSTEM_RULES").unwrap();
        fs::write(dir_2.join("AGENTS.md"), "CRITICAL_REPO2_TOOL_DOCS").unwrap();

        let root_for = |oid: &Oid| -> String {
            if *oid == commit_1 {
                dir_1.to_string_lossy().into_owned()
            } else {
                dir_2.to_string_lossy().into_owned()
            }
        };
        let render_turn = |store: &MemoryStore, head: &Oid| -> (String, Vec<Value>) {
            let view = Session::open(store, head).unwrap();
            let anchored = context_and_anchor_with(store, &view, &mut |name, rec| {
                source_trees::read_agents_md(name, &root_for(&rec.commit), |_| Ok(()))
            })
            .unwrap();
            let roots: Vec<String> = anchored
                .base_trees
                .iter()
                .map(|(_, rec)| root_for(&rec.commit))
                .collect();
            let repo_ctx = source_trees::repository_context_with(
                &anchored.base_trees,
                &roots,
                |_| Ok(()),
            )
            .unwrap();
            (
                format!(
                    "sys{}{}",
                    source_trees::context(&anchored.anchor_trees).unwrap(),
                    repo_ctx
                ),
                anchored.messages,
            )
        };

        // Turn 1 starts with repo1 attached.
        let mut head = root_with(
            &mut store,
            BTreeMap::from([("sources/repo1/00-base".into(), commit_1.clone())]),
        )
        .unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    USER_ID,
                    Role::User,
                    vec![Block::Text {
                        text: "hello".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();
        let (sys_1, msg_1) = render_turn(&store, &head);
        assert_eq!(sys_1.matches("REPO1_SYSTEM_RULES").count(), 1);
        assert!(!serde_json::to_string(&msg_1).unwrap().contains("REPO1_SYSTEM_RULES"));

        // Turn 1 assistant answers with plain text.
        let resp_1 = json!([{"type": "text", "text": "ready"}]);
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    "22222222222222222222222222222241",
                    Role::Assistant,
                    vec![Block::Text {
                        text: "ready".to_string(),
                    }],
                ),
                payloads: vec![(
                    "response.json".to_string(),
                    canonical_payload_bytes(&resp_1).unwrap(),
                )],
            },
        )
        .unwrap();

        // User /imports repo2 mid-session (FilesApply) and sends Turn 2 prompt.
        let commit_bytes = |oid: &Oid| format!("{oid}\n").into_bytes();
        head = append_memory(
            &mut store,
            &head,
            Transition::FilesApply {
                files: vec![(
                    "sources/repo2/00-base".to_string(),
                    Some((Mode::Commit, commit_bytes(&commit_2))),
                )],
            },
        )
        .unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    "33333333333333333333333333333342",
                    Role::User,
                    vec![Block::Text {
                        text: "now inspect repo2".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();

        let (sys_2, msg_2) = render_turn(&store, &head);
        assert_eq!(sys_2, sys_1, "mid-session /import of repo2 must not re-key system");
        assert_eq!(&msg_2[..msg_1.len()], &msg_1[..], "turn 2 must preserve turn 1 prefix");
        let t2_text = msg_2[2]["content"].as_str().unwrap();
        assert_eq!(t2_text.matches("CRITICAL_REPO2_TOOL_DOCS").count(), 1);

        // Turn 2 assistant answers, then repo2/99-dirty is added on Turn 3.
        let resp_2 = json!([{"type": "text", "text": "ok"}]);
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    "22222222222222222222222222222243",
                    Role::Assistant,
                    vec![Block::Text {
                        text: "ok".to_string(),
                    }],
                ),
                payloads: vec![(
                    "response.json".to_string(),
                    canonical_payload_bytes(&resp_2).unwrap(),
                )],
            },
        )
        .unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::FilesApply {
                files: vec![(
                    "sources/repo2/99-dirty".to_string(),
                    Some((Mode::Commit, commit_bytes(&commit_2_edit))),
                )],
            },
        )
        .unwrap();
        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    "33333333333333333333333333333344",
                    Role::User,
                    vec![Block::Text {
                        text: "continue".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();

        let (sys_3, msg_3) = render_turn(&store, &head);
        assert_eq!(sys_3, sys_1);
        assert_eq!(&msg_3[..msg_2.len()], &msg_2[..]);
        let all_msgs_3 = serde_json::to_string(&msg_3).unwrap();
        assert_eq!(all_msgs_3.matches("CRITICAL_REPO2_TOOL_DOCS").count(), 1);
    }

    #[test]
    fn cold_store_tree_fetches_avoid_historical_transcript_trees() {
        struct CountingStore<'a> {
            inner: &'a MemoryStore,
            trees: Mutex<std::collections::HashSet<Oid>>,
        }
        impl<'a> ObjectStore for CountingStore<'a> {
            fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, session_protocol::v3::StoreError> {
                self.inner.read_blob(oid)
            }
            fn read_tree(
                &self,
                oid: &Oid,
            ) -> Result<Vec<session_protocol::v3::TreeEntry>, session_protocol::v3::StoreError>
            {
                self.trees.lock().unwrap().insert(oid.clone());
                self.inner.read_tree(oid)
            }
            fn read_commit(
                &self,
                oid: &Oid,
            ) -> Result<session_protocol::v3::CommitInfo, session_protocol::v3::StoreError> {
                self.inner.read_commit(oid)
            }
            fn write_blob(&mut self, _: &[u8]) -> Result<Oid, session_protocol::v3::StoreError> {
                unreachable!()
            }
            fn write_tree(
                &mut self,
                _: &[session_protocol::v3::TreeEntry],
            ) -> Result<Oid, session_protocol::v3::StoreError> {
                unreachable!()
            }
            fn write_commit(
                &mut self,
                _: &session_protocol::v3::CommitInfo,
            ) -> Result<Oid, session_protocol::v3::StoreError> {
                unreachable!()
            }
        }

        let mut store = MemoryStore::default();
        let commit_a = test_oid('a');
        let mut head = root_with(
            &mut store,
            BTreeMap::from([("sources/repo/00-base".into(), commit_a)]),
        )
        .unwrap();

        // Build a 26-turn conversation without file mutations.
        for turn in 0..26u32 {
            let uid = format!("3333333333333333333333333333{:04}", turn * 2);
            head = append_memory(
                &mut store,
                &head,
                Transition::MessageAppend {
                    entry: test_entry(
                        &uid,
                        Role::User,
                        vec![Block::Text {
                            text: format!("user turn {turn}"),
                        }],
                    ),
                    payloads: Vec::new(),
                },
            )
            .unwrap();
            if turn < 25 {
                let aid = format!("2222222222222222222222222222{:04}", turn * 2 + 1);
                let resp = json!([{"type": "text", "text": format!("reply {turn}")}]);
                head = append_memory(
                    &mut store,
                    &head,
                    Transition::MessageAppend {
                        entry: test_entry(
                            &aid,
                            Role::Assistant,
                            vec![Block::Text {
                                text: format!("reply {turn}"),
                            }],
                        ),
                        payloads: vec![(
                            "response.json".to_string(),
                            canonical_payload_bytes(&resp).unwrap(),
                        )],
                    },
                )
                .unwrap();
            }
        }

        // Measure HEAD-only baseline (HEAD context_messages + source_trees without spine walk).
        let baseline = CountingStore {
            inner: &store,
            trees: Mutex::new(std::collections::HashSet::new()),
        };
        let b_view = Session::open(&baseline, &head).unwrap();
        let _ = context_messages(&b_view).unwrap();
        let _ = b_view.source_trees().unwrap();
        let baseline_trees = baseline.trees.lock().unwrap().len();

        // Measure patched context_and_anchor_with on a cold store.
        let counting = CountingStore {
            inner: &store,
            trees: Mutex::new(std::collections::HashSet::new()),
        };
        let c_view = Session::open(&counting, &head).unwrap();
        let anchored =
            context_and_anchor_with(&counting, &c_view, &mut |_, _| Ok(None)).unwrap();
        assert_eq!(anchored.messages.len(), 51);
        assert_eq!(anchored.base_trees.len(), 1);
        let patched_trees = counting.trees.lock().unwrap().len();
        assert_eq!(
            patched_trees, baseline_trees,
            "26-turn read-only session must fetch zero historical trees beyond HEAD (got {patched_trees} vs baseline {baseline_trees})"
        );
    }

    #[test]
    fn v8_tool_records_skip_historical_caos_subtrees_on_cold_store() {
        struct RecordingStore<'a> {
            inner: &'a MemoryStore,
            trees: Mutex<std::collections::HashSet<Oid>>,
        }
        impl<'a> ObjectStore for RecordingStore<'a> {
            fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, session_protocol::v3::StoreError> {
                self.inner.read_blob(oid)
            }
            fn read_tree(
                &self,
                oid: &Oid,
            ) -> Result<Vec<session_protocol::v3::TreeEntry>, session_protocol::v3::StoreError>
            {
                self.trees.lock().unwrap().insert(oid.clone());
                self.inner.read_tree(oid)
            }
            fn read_commit(
                &self,
                oid: &Oid,
            ) -> Result<session_protocol::v3::CommitInfo, session_protocol::v3::StoreError> {
                self.inner.read_commit(oid)
            }
            fn write_blob(&mut self, _: &[u8]) -> Result<Oid, session_protocol::v3::StoreError> {
                unreachable!()
            }
            fn write_tree(
                &mut self,
                _: &[session_protocol::v3::TreeEntry],
            ) -> Result<Oid, session_protocol::v3::StoreError> {
                unreachable!()
            }
            fn write_commit(
                &mut self,
                _: &session_protocol::v3::CommitInfo,
            ) -> Result<Oid, session_protocol::v3::StoreError> {
                unreachable!()
            }
        }

        let caos_tree_oid = |store: &MemoryStore, commit: &Oid| -> Oid {
            let root = store.read_commit(commit).unwrap().tree;
            store
                .read_tree(&root)
                .unwrap()
                .into_iter()
                .find(|entry| entry.name == ".caos")
                .expect("session root carries .caos")
                .oid
        };

        let mut store = MemoryStore::default();
        let commit_a = test_oid('a');
        let commit_b = test_oid('b');
        let mut head = root_with(
            &mut store,
            BTreeMap::from([("sources/repo/00-base".into(), commit_a)]),
        )
        .unwrap();
        let mut historical_caos_trees = Vec::new();

        head = append_memory(
            &mut store,
            &head,
            Transition::MessageAppend {
                entry: test_entry(
                    USER_ID,
                    Role::User,
                    vec![Block::Text {
                        text: "run tools".to_string(),
                    }],
                ),
                payloads: Vec::new(),
            },
        )
        .unwrap();
        historical_caos_trees.push(caos_tree_oid(&store, &head));

        for step in 0..4u32 {
            let msg_id = format!("4444444444444444444444444444{:04}", step);
            let call_id = format!("toolu_v8_{step}");
            let ordinal = Session::open(&store, &head).unwrap().transcript_len().unwrap();
            let args_file = format!("args-{call_id}.json");
            let args_path = format!(
                "{}/{args_file}",
                paths::transcript_payload_dir(ordinal, &msg_id)
            );
            let response = json!([{
                "type": "tool_use",
                "id": call_id,
                "name": "run_tool",
                "input": {}
            }]);
            head = append_memory(
                &mut store,
                &head,
                Transition::MessageAppend {
                    entry: test_entry(
                        &msg_id,
                        Role::Assistant,
                        vec![Block::ToolUse {
                            id: call_id.clone(),
                            name: "run_tool".to_string(),
                            arguments: args_path,
                        }],
                    ),
                    payloads: vec![
                        (
                            "response.json".to_string(),
                            canonical_payload_bytes(&response).unwrap(),
                        ),
                        (args_file, b"{}".to_vec()),
                    ],
                },
            )
            .unwrap();
            historical_caos_trees.push(caos_tree_oid(&store, &head));

            let files: TestFileUpdates = if step == 1 {
                vec![(
                    "sources/repo/99-dirty".to_string(),
                    Some((Mode::Commit, format!("{commit_b}\n").into_bytes())),
                )]
            } else {
                Vec::new()
            };
            let block = json!({
                "type": "tool_result",
                "tool_use_id": call_id,
                "content": format!("ok {step}")
            });
            let record = CallRecord {
                id: call_id.clone(),
                name: "run_tool".to_string(),
                declaration_message: msg_id,
                status: CallStatus::Complete,
                source_tree_name: None,
                input_commit: None,
                source_tree_resolution: None,
                files: files.iter().map(|(p, _)| p.clone()).collect(),
                files_outcome: None,
                task: None,
                result: Some(ToolResult::Complete {
                    observation: format!("{}/observation.json", paths::call_payload_dir(&call_id)),
                    proposal: None,
                }),
            };
            head = append_memory(
                &mut store,
                &head,
                tool_complete_transition(record, &block, files).unwrap(),
            )
            .unwrap();
            if step < 3 {
                historical_caos_trees.push(caos_tree_oid(&store, &head));
            }
        }
        let head_caos = caos_tree_oid(&store, &head);

        let recording = RecordingStore {
            inner: &store,
            trees: Mutex::new(std::collections::HashSet::new()),
        };
        let view = Session::open(&recording, &head).unwrap();
        let anchored =
            context_and_anchor_with(&recording, &view, &mut |_, _| Ok(None)).unwrap();
        assert_eq!(
            anchored
                .anchor_trees
                .keys()
                .map(String::as_str)
                .collect::<Vec<_>>(),
            vec!["sources/repo/00-base"]
        );
        let read_trees = recording.trees.lock().unwrap();
        assert!(read_trees.contains(&head_caos));
        for old_caos in historical_caos_trees {
            assert_ne!(old_caos, head_caos);
            assert!(
                !read_trees.contains(&old_caos),
                "historical v8 .caos tree {old_caos} must never be fetched during boundary walk"
            );
        }
    }

    struct ImportStore {
        objects: MemoryStore,
        head: Oid,
        race: Option<Transition>,
        lost_ack: bool,
    }
    session_protocol::delegate_object_store!(ImportStore, objects);
    impl progress::RefStore for ImportStore {
        fn fetch_ref_value(&mut self, _: &str) -> Result<Option<Oid>, String> {
            Ok(Some(self.head.clone()))
        }
        fn push_ref_value(
            &mut self,
            _: &str,
            expected: Option<&Oid>,
            new: Option<&Oid>,
        ) -> Result<(), String> {
            if let Some(race) = self.race.take() {
                self.head = append_memory(&mut self.objects, &self.head, race)?;
                return Err("concurrent writer".into());
            }
            if expected != Some(&self.head) {
                return Err("stale head".into());
            }
            self.head = new.unwrap().clone();
            if self.lost_ack {
                self.lost_ack = false;
                return Err("lost acknowledgment".into());
            }
            Ok(())
        }
    }
}
