//! Session client options, events, snapshots, and shared constants.

use super::*;

pub(super) const MAX_APPEND_ATTEMPTS: usize = 32;
/// Who the step records its own failure messages as (`std/llm-step`).
pub(super) const STEP_ACTOR: &str = "llm-step";
pub(super) const MAX_FETCH_REFS: usize = 200;
pub const MODEL_API_SECRET: &str = "anthropic-api-key";
/// The durable turn, named on the command line as an image arg
/// (`--llm-step:@=caos-std/llm-step`). There is no default: the client has no
/// business deciding where a caller's tree keeps caos' entry points, and the
/// former `DEEP-DEPS/<name>` convention obliged every repo driving it to
/// expand a root `DEPS` under exactly these names.
/// See [`TurnOptions::take_image_arg`].
pub const LLM_STEP_ARG: &str = "llm-step";
/// The one-shot call that titles a session, named the same way.
pub const LLM_CALL_ARG: &str = "llm-call";
pub(super) const AUTO_NAME_PREFIX: &str = "talk-";

pub const DEFAULT_MODEL: &str = "claude-opus-4-8";
pub(super) const DEFAULT_SYSTEM: &str =
    "You are a coding agent operating on a session filesystem. Use the \
    available tools for file access, builds, tests, and edits. Keep responses concise.";

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct TurnOptions {
    pub base: Option<String>,
    pub system: Option<String>,
    pub system_file: Option<String>,
    pub model: Option<String>,
    pub base_url: Option<String>,
    pub username: Option<String>,
    pub source_tree: Option<String>,
    /// Explicit content imports. Absent or empty starts without code.
    pub initial_content: Option<String>,
    /// The `--llm-step:<type>=<value>` argument, verbatim — resolved lazily by
    /// [`eval_cli_image_arg`], so a broken locator is reported where it is
    /// used rather than at parse time.
    pub llm_step: Option<String>,
    /// The `--llm-call:<type>=<value>` argument, verbatim (title generation).
    pub llm_call: Option<String>,
}

impl TurnOptions {
    /// Consume `argument` if it is one of the image args this client takes,
    /// returning whether it was. Shared by every surface — `tui`, `chat`,
    /// `talk` — because an image arg is spelled `--name:<type>=value` in one
    /// token, which their `match argument.as_str()` loops cannot express.
    ///
    /// Matching is on the NAME alone, so `--llm-step=x` (a literal, no type)
    /// lands here too and fails later with the arg vocabulary's own error
    /// rather than "unknown option".
    pub fn take_image_arg(&mut self, argument: &str) -> bool {
        match image_arg_name(argument) {
            Some(LLM_STEP_ARG) => self.llm_step = Some(argument.to_string()),
            Some(LLM_CALL_ARG) => self.llm_call = Some(argument.to_string()),
            _ => return false,
        }
        true
    }
}

/// The `<name>` of a `--<name>[:<type>]=<value>` argument, or `None` when the
/// token is not of that shape at all (`--model`, a positional prompt).
pub(super) fn image_arg_name(argument: &str) -> Option<&str> {
    let (key, _) = argument.strip_prefix("--")?.split_once('=')?;
    Some(key.split_once(':').map_or(key, |(name, _)| name))
}

/// Resolve one of the required image args, or say what to pass.
pub(super) fn resolve_image_arg(
    t: &dyn Transport,
    argument: Option<&str>,
    name: &str,
    secrets: &Secrets,
    tree: Option<&str>,
) -> Result<String, String> {
    let argument = argument.ok_or_else(|| missing_image_arg(name))?;
    eval_cli_image_arg(t, argument, secrets, tree).map_err(|error| format!("--{name}: {error}"))
}

/// What to tell someone who did not pass `--<name>`. Both spellings, because
/// which one is right depends on how their repo reaches caos, and this client
/// has no way to tell.
pub fn missing_image_arg(name: &str) -> String {
    format!(
        "--{name}:@=<path> is required — it names the {name} image this session runs.\n  \
         --{name}:@=caos-std/{name}   a repo that mounted caos (design/flake-inputs.md)\n  \
         --{name}:@=std/{name}        caos itself\n  \
         --{name}:@@=git+https://github.com/org/caos?rev=<sha>&dir=std/{name}   by locator"
    )
}

#[derive(Clone, Debug, PartialEq)]
pub enum TurnEvent {
    PhaseStarted(TurnPhase),
    PhaseComplete {
        label: String,
        elapsed_secs: f64,
    },
    Status(String),
    ToolCall {
        tool_use_id: String,
        name: String,
        summary: String,
        step_commit: String,
    },
    ToolResult {
        tool_use_id: String,
        is_error: bool,
        content: String,
        step_commit: String,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TurnPhase {
    System,
    Model,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TurnOutcome {
    pub session: String,
    pub commit: String,
    pub short_commit: String,
    pub interrupted: bool,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SessionRole {
    Human,
    Agent,
    System,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SourceTreeDiff {
    pub base_name: Option<String>,
    pub name: String,
    pub base_commit: String,
    pub head: String,
    pub patch: String,
}

/// A session as its head stands. Whether a turn is running is not here:
/// a session records facts, not the state of whatever drives it, so a
/// process knows it is running a turn only because it is the one running it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSnapshot {
    pub id: String,
    pub head: String,
    pub title: String,
    /// The latest turn was interrupted: an interruption is the newest entry,
    /// background notices aside.
    pub interrupted: bool,
    /// The latest turn failed: the step's failure message is the newest entry,
    /// background notices aside.
    pub error: Option<String>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionTurn {
    pub commit: String,
    pub author: String,
    pub role: SessionRole,
    pub model: Option<String>,
    pub message: String,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionReplay {
    pub turns: Vec<SessionTurn>,
    pub activity: Vec<TurnEvent>,
    /// User messages sent to this session, excluding history inherited by a fork.
    pub has_own_user_messages: bool,
}

#[derive(Clone, Debug, PartialEq)]
pub struct SessionLoad {
    pub snapshot: SessionSnapshot,
    pub replay: SessionReplay,
    pub source_trees: Vec<SourceTreeDiff>,
    pub publications: Vec<PublicationSummary>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PublicationSummary {
    pub id: String,
    pub source_tree: String,
    pub planned_head: String,
    pub status: PublicationStatus,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserSessionSummary {
    pub id: String,
    pub title: String,
    pub head: String,
    pub updated_unix: i64,
    pub parent: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserSessionStatus {
    Active,
    Archived,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InviteOutcome {
    Created,
    AlreadyActive,
    Archived,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolDescription {
    pub name: String,
    pub docs: String,
    pub image: String,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ToolSetDescription {
    pub source: String,
    pub tools: Vec<ToolDescription>,
}
