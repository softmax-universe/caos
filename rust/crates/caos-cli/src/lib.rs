//! Host-side session coordination for the v3 session protocol.

mod mcp;
pub use mcp::cli_mcp;

pub mod filesystem;
pub mod host_git;
pub mod host_runtime;
pub mod secret_store;
pub mod source_trees;

use std::collections::{HashMap, HashSet};
use std::io::{IsTerminal, Read, Write};
#[cfg(test)]
use std::process::Command;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use serde_json::{json, Value};

use caos::{
    compute_client_request_with_secrets, curry_client_object, eval_cli_image_arg,
    run_client_request_with_secrets, GitTransport, Secrets, Transport,
};
use session_protocol::v3::apply::{apply, client_signature, mint, Transition};
use session_protocol::v3::legacy;
use session_protocol::v3::oid::{ensure_genesis, G3};
use session_protocol::v3::paths;
use session_protocol::v3::records::{
    Block, Identity, IdentityKind, Proposal, PublicationStatus, Role, SourceTreeResolution,
    ToolResult as ProtocolToolResult, TranscriptEntry, INTERRUPT_TEXT,
};
use session_protocol::v3::refs;
use session_protocol::v3::view::Session;
use session_protocol::v3::{reconcile, GitStore, ObjectStore, Oid, RefUpdate, Signature};

#[cfg(test)]
use session_protocol::v3::Kind;

// Re-export the stable host API; implementation modules stay private.
mod model;
pub use model::{
    missing_image_arg, InviteOutcome, PublicationSummary, SessionLoad, SessionReplay, SessionRole,
    SessionSnapshot, SessionTurn, SourceTreeDiff, ToolDescription, ToolSetDescription, TurnEvent,
    TurnOptions, TurnOutcome, TurnPhase, UserSessionStatus, UserSessionSummary, DEFAULT_MODEL,
    LLM_CALL_ARG, LLM_STEP_ARG, MODEL_API_SECRET,
};
use model::{
    resolve_image_arg, AUTO_NAME_PREFIX, DEFAULT_SYSTEM, MAX_APPEND_ATTEMPTS, MAX_FETCH_REFS,
    STEP_ACTOR,
};
mod store;
use store::{
    append_transition, ensure_code_commit, fetch_head, mint_session_root, mint_transition, oid,
    open_store, push_cas, reject_reserved_caos, select_source_tree, short_hash, signature,
    spine_contains, system_entry, user_entry, Step,
};
mod submission;
#[cfg(test)]
use submission::submit_message_inner_with;
pub use submission::{create_session, interrupt_session, submit_interjection};
use submission::{repair_creation_membership, submit_line_message, submit_message_detailed};
mod replay;
pub use replay::{session_head, session_load, session_load_at, session_ref, session_snapshot};
mod membership;
#[cfg(test)]
use membership::first_skip_warning;
use membership::pick_session;
pub use membership::{
    archive_user_session, first_available_session_name, invite_user_to_session, list_user_sessions,
    publish_user_session, unarchive_user_session,
};
mod sessions;
use sessions::{ambient_username, resolve_username, validate_session_title};
pub use sessions::{
    compare_and_set_session_title, fork_session, fork_session_in, normalized_username,
    origin_repository, set_session_title,
};
mod turns;
#[cfg(test)]
use turns::parse_generated_title;
pub use turns::{
    describe_tool_set, ensure_session_secret, generate_session_title, image_arg_reader,
    model_secret_manual_setup, model_secret_missing, run_chat_turn,
};
use turns::{
    invoked_as, resolve_llm, session_secrets, tool_call_summary, tool_result_text,
    update_local_cache,
};
mod line_client;
pub use line_client::{cli_chat, cli_talk, default_title};
pub use sessions::normalize_repository_identity;

#[cfg(test)]
mod tests;
