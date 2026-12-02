//! Session snapshots, transcript replay, and source-tree views.

use super::*;

pub fn session_ref(id: &str) -> Result<String, String> {
    refs::head_ref(id)
}

pub fn session_head(t: &GitTransport, id: &str) -> Result<Option<String>, String> {
    let store = open_store(t)?;
    let refname = refs::head_ref(id)?;
    Ok(store.read_ref(&refname)?.map(|head| head.to_string()))
}

pub fn session_snapshot(t: &GitTransport, id: &str) -> Result<Option<SessionSnapshot>, String> {
    let store = open_store(t)?;
    let Some((_, head)) = fetch_head(t, &store, id)? else {
        return Ok(None);
    };
    snapshot_at(&store, id, &head).map(Some)
}

pub(super) fn text_blocks(blocks: &[Block]) -> String {
    let mut text = Vec::new();
    for block in blocks {
        match block {
            Block::Text { text: value } => text.push(value.clone()),
            Block::Payload { .. } | Block::ToolUse { .. } => {}
        }
    }
    text.join("\n\n")
}

pub(super) fn snapshot_at(
    store: &GitStore,
    id: &str,
    head: &Oid,
) -> Result<SessionSnapshot, String> {
    snapshot_from(&Session::open(store, head)?, id, head)
}

pub(super) fn snapshot_from(
    session: &Session<'_>,
    id: &str,
    head: &Oid,
) -> Result<SessionSnapshot, String> {
    // How the latest turn ended, read off its newest entry: background notices
    // (system messages caos writes) come after a turn without ending it.
    let mut interrupted = false;
    let mut error = None;
    for ordinal in (0..session.transcript_len()?).rev() {
        let Some((_, entry)) = session.transcript_entry(ordinal)? else {
            return Err(format!("missing transcript ordinal {ordinal}"));
        };
        if entry.role != Role::System {
            break;
        }
        if entry.is_interrupt() {
            interrupted = true;
            break;
        }
        if entry.actor == STEP_ACTOR {
            error = Some(text_blocks(&entry.blocks));
            break;
        }
    }
    Ok(SessionSnapshot {
        id: id.to_string(),
        head: head.to_string(),
        title: session.title()?,
        interrupted,
        error,
    })
}

pub(super) fn replay_from(
    store: &GitStore,
    head: &Oid,
    session: &Session<'_>,
) -> Result<SessionReplay, String> {
    let transcript = session.transcript(0, session.transcript_len()?)?;
    let session_id = session.identity()?.id;
    let mut has_own_user_messages = false;
    let mut turns = Vec::new();
    let mut declarations = Vec::new();
    for (ordinal, _, entry) in transcript {
        has_own_user_messages |= entry.role == Role::User && entry.session == session_id;
        if entry.role == Role::Assistant && entry.tool_uses().next().is_some() {
            declarations.push((ordinal, entry.clone()));
        }
        let message = text_blocks(&entry.blocks);
        let (author, role) = match entry.role {
            Role::User => (entry.actor.clone(), SessionRole::Human),
            Role::Assistant => ("assistant".to_string(), SessionRole::Agent),
            Role::System => ("CAOS".to_string(), SessionRole::System),
        };
        turns.push(SessionTurn {
            commit: String::new(),
            author,
            role,
            model: entry.model,
            message,
        });
    }

    // Transcript entries are append-only. The suffix absent from a parent
    // belongs to that commit, even after later events advance the head.
    let mut cursor = head.clone();
    let mut remaining = turns.len();
    while remaining > 0 {
        let view = Session::open(store, &cursor)?;
        let parent = view
            .parent()
            .cloned()
            .ok_or_else(|| format!("session commit {cursor} has no parent"))?;
        let inherited = if parent.as_str() == G3 {
            0
        } else {
            usize::try_from(Session::open(store, &parent)?.transcript_len()?)
                .map_err(|_| "session transcript is too long".to_string())?
        };
        if inherited > remaining {
            return Err(format!("session transcript shrank at {cursor}"));
        }
        for turn in &mut turns[inherited..remaining] {
            turn.commit = cursor.to_string();
        }
        remaining = inherited;
        cursor = parent;
    }

    let mut activity = Vec::new();
    for (ordinal, assistant) in declarations {
        let step_commit = usize::try_from(ordinal)
            .ok()
            .and_then(|ordinal| turns.get(ordinal))
            .map(|turn| turn.commit.clone())
            .unwrap_or_default();
        for (call_id, call_name, arguments_path) in assistant.tool_uses() {
            let args = serde_json::from_slice::<Value>(&session.payload(arguments_path)?)
                .map_err(|error| format!("parsing tool arguments: {error}"))?;
            let tool = session.tool(call_id)?;
            activity.push(TurnEvent::ToolCall {
                tool_use_id: call_id.to_string(),
                name: call_name.to_string(),
                summary: {
                    let text = tool_call_summary(call_name, &args);
                    match tool
                        .as_ref()
                        .and_then(|tool| tool.source_tree_name.as_ref())
                    {
                        Some(name) if session.source_tree_names()?.len() > 1 => {
                            format!("[{name}] {text}")
                        }
                        _ => text,
                    }
                },
                step_commit: step_commit.clone(),
            });
            if let Some(tool) = tool.filter(|tool| tool.is_terminal()) {
                let (is_error, content) = protocol_tool_result(session, tool.result.as_ref())?;
                activity.push(TurnEvent::ToolResult {
                    tool_use_id: call_id.to_string(),
                    is_error,
                    content,
                    step_commit: step_commit.clone(),
                });
            }
        }
    }
    Ok(SessionReplay {
        turns,
        activity,
        has_own_user_messages,
    })
}

pub(super) fn protocol_tool_result(
    session: &Session<'_>,
    result: Option<&ProtocolToolResult>,
) -> Result<(bool, String), String> {
    match result {
        Some(ProtocolToolResult::Complete { observation, .. }) => {
            tool_outcome("complete", &session.payload(observation)?)
        }
        Some(ProtocolToolResult::Failed { error }) => {
            tool_outcome("failed", &session.payload(error)?)
        }
        Some(ProtocolToolResult::Cancelled { reason }) => Ok((true, reason.clone())),
        None => Ok((true, String::new())),
    }
}

/// `(is_error, text)` for a call's recorded output, given which of `complete`,
/// `failed` and `cancelled` it is. The bytes are the observation payload the
/// session holds, which is also what a tools-only run returns as its
/// `observation`, so a caller that reads a run's result and one that reads the
/// session agree.
pub(crate) fn tool_outcome(status: &str, observation: &[u8]) -> Result<(bool, String), String> {
    match status {
        "complete" => {
            let value: Value = serde_json::from_slice(observation)
                .map_err(|error| format!("parsing tool observation: {error}"))?;
            let is_error = value
                .get("is_error")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            let content = value
                .get("content")
                .map(tool_result_text)
                .unwrap_or_else(|| tool_result_text(&value));
            Ok((is_error, content))
        }
        "failed" => {
            let value: Value = serde_json::from_slice(observation).unwrap_or_else(|_| {
                Value::String(String::from_utf8_lossy(observation).into_owned())
            });
            Ok((true, tool_result_text(&value)))
        }
        "cancelled" => Ok((true, String::from_utf8_lossy(observation).into_owned())),
        other => Err(format!("a tool result has no status {other:?}")),
    }
}

pub(super) fn source_tree_diff(
    t: &GitTransport,
    store: &GitStore,
    name: &str,
    initial: &Oid,
    commit: &Oid,
) -> Result<SourceTreeDiff, String> {
    store.ensure_local(initial)?;
    store.ensure_local(commit)?;
    let patch = t.git_capture(
        &[
            "diff",
            "--no-ext-diff",
            "--no-color",
            initial.as_str(),
            commit.as_str(),
            "--",
            ".",
            ":(exclude).caos",
        ],
        None,
    )?;
    Ok(SourceTreeDiff {
        base_name: None,
        name: name.to_string(),
        base_commit: initial.to_string(),
        head: commit.to_string(),
        patch,
    })
}

pub(super) fn publication_summaries(
    session: &Session<'_>,
) -> Result<Vec<PublicationSummary>, String> {
    Ok(session
        .publications_by_creation()?
        .into_iter()
        .map(|record| PublicationSummary {
            id: record.id,
            source_tree: record.source_tree_name,
            planned_head: record.planned_head.to_string(),
            status: record.status,
        })
        .collect())
}

pub fn session_load(t: &GitTransport, id: &str) -> Result<Option<SessionLoad>, String> {
    let store = open_store(t)?;
    let Some((_, head)) = fetch_head(t, &store, id)? else {
        return Ok(None);
    };
    load_at(t, &store, id, &head).map(Some)
}

pub fn session_load_at(t: &GitTransport, id: &str, head: &str) -> Result<SessionLoad, String> {
    let store = open_store(t)?;
    let head = oid(head, "session head")?;
    store.ensure_local(&head)?;
    let identity = Session::open(&store, &head)?.identity()?;
    if identity.id != id {
        return Err(format!(
            "session {head} has identity {:?}, not {id:?}",
            identity.id
        ));
    }
    load_at(t, &store, id, &head)
}

pub(super) fn load_at(
    t: &GitTransport,
    store: &GitStore,
    id: &str,
    head: &Oid,
) -> Result<SessionLoad, String> {
    let session = Session::open(store, head)?;
    let mut source_trees = Vec::new();
    for (name, source_tree) in session.source_trees()? {
        let base = match session.previous_reference(&name)? {
            Some((_, commit)) => commit,
            None => session.reference_start(&name)?,
        };
        let mut diff = source_tree_diff(t, store, &name, &base, &source_tree.commit)?;
        diff.base_name = session.previous_reference(&name)?.map(|(path, _)| path);
        source_trees.push(diff);
    }
    Ok(SessionLoad {
        snapshot: snapshot_from(&session, id, head)?,
        replay: replay_from(store, head, &session)?,
        source_trees: {
            source_trees.reverse();
            source_trees
        },
        publications: publication_summaries(&session)?,
    })
}
