//! model responsibilities for the turn driver.
use super::*;

pub(super) fn context_messages(view: &Session<'_>) -> Result<Vec<Value>, String> {
    let mut messages = Vec::new();
    for ordinal in 0..view.transcript_len()? {
        let (_, entry) = view
            .transcript_entry(ordinal)?
            .ok_or_else(|| format!("missing transcript ordinal {ordinal}"))?;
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
                    let observation = format!("{}/observation.json", paths::call_payload_dir(id));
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
    Ok(messages)
}

pub(super) fn render_tool_observation(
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

/// Ask the model for the next message and append it on top of `previous`. A
/// message that lands on a moved head is not appended: the transcript changed
/// under the model, and the caller looks again.
pub(super) fn llm_round(
    cfg: &Config,
    state: &mut progress::State,
    messages: Vec<Value>,
    source_trees: &[String],
    previous: &Oid,
) -> Result<(), String> {
    let body = json!({
        "model": cfg.model,
        "max_tokens": MAX_TOKENS,
        "thinking": {"type": "adaptive"},
        "cache_control": {"type": "ephemeral"},
        "system": format!("{}{}", cfg.system, format!("{}{}", source_trees::context(&state.session()?)?, source_trees::repository_context(&state.session()?, source_trees)?)),
        "tools": registry(cfg)?,
        "messages": messages,
    });
    let status = |text: &str| eprintln!("llm-step: {text}");
    let mut messages = messages;
    let mut blocks = Vec::new();
    let mut continuation = 0u32;
    let stop = loop {
        if continuation == 0 {
            status(&format!("calling {}…", cfg.model));
        } else {
            status(&format!(
                "{} hit the {MAX_TOKENS}-token cap; continuing ({continuation}/{MAX_CONTINUATIONS})…",
                cfg.model
            ));
        }
        let mut request_body = body.clone();
        request_body["messages"] = Value::Array(messages.clone());
        let started = std::time::Instant::now();
        let response = post_messages(&cfg.base_url, &cfg.api_key, &request_body, &status);
        timing::phase(&format!("model call {}", cfg.model));
        let response = response?;
        status(&format!(
            "{} answered in {:.1}s",
            cfg.model,
            started.elapsed().as_secs_f64()
        ));
        let stop = response["stop_reason"].as_str().unwrap_or("").to_string();
        let round_blocks = response["content"]
            .as_array()
            .cloned()
            .ok_or("API response has no content array")?;
        blocks.extend(round_blocks.iter().cloned());
        if stop == "max_tokens" && continuation < MAX_CONTINUATIONS {
            append_max_tokens_prefill(&mut messages, round_blocks);
            continuation += 1;
        } else {
            break stop;
        }
    };
    let tool_uses: Vec<Value> = blocks
        .iter()
        .filter(|block| block["type"] == "tool_use")
        .cloned()
        .collect();
    let durable = validated_tool_calls(&stop, &tool_uses)?;
    if stop == "max_tokens" {
        return Err(format!(
            "LLM round still hit stop_reason \"max_tokens\" after {MAX_CONTINUATIONS} continuation(s); the response would not converge and the turn fails here"
        ));
    }
    if !matches!(stop.as_str(), "end_turn" | "tool_use") {
        return Err(format!(
            "LLM round ended with stop_reason {stop:?} (only end_turn and tool_use are handled; the turn fails here by design for now)"
        ));
    }
    let transition = model_transition(cfg, state, &blocks, durable.as_deref().unwrap_or(&[]))?;
    let _ = state.try_append_at(previous, transition)?;
    Ok(())
}

pub(super) fn append_max_tokens_prefill(messages: &mut Vec<Value>, blocks: Vec<Value>) {
    messages.push(message("assistant", Value::Array(blocks)));
}

pub(super) fn model_transition(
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
    )
}

/// The assistant message for a model's response: its text, and a `tool_use`
/// block per call with the call's arguments as a payload. With the author and
/// model named, for a caller whose model is not this step's: a harness that
/// answers the model itself.
pub(super) fn model_transition_by(
    session: &str,
    actor: &str,
    model: Option<&str>,
    state: &progress::State,
    blocks: &[Value],
    calls: &[Value],
) -> Result<Transition, String> {
    let message_id = client_key()?;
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

/// Declare `call` -- an assistant message carrying its `tool_use` -- unless a
/// message already has.
///
/// This is the half of a tool call a harness that drives the model itself
/// cannot record for itself: the model's `tool_use`, which the call's result
/// answers. It is authored by the newest prompt's actor, as the harness's own
/// declaration was, and names no model: the harness does not say which.
pub(super) fn declare_requested_call(
    state: &mut progress::State,
    call: &str,
    name: &str,
    arguments: &Value,
) -> Result<(), String> {
    loop {
        let view = state.session()?;
        if declaration_of(&view, call)?.is_some() {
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
pub(super) fn forward_tool_result(
    cfg: &Config,
    state: &mut progress::State,
    call: &str,
) -> Result<(), String> {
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
    let mut files: Vec<(&str, &[u8])> = vec![
        ("status", status.as_bytes()),
        ("observation", observation.as_slice()),
    ];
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
pub(super) fn spill_oversized(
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
pub(super) fn observation_text(observation: &[u8]) -> Option<String> {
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
pub(super) fn forward_files(head: &Oid, files: &[(&str, &[u8])]) -> Result<(), String> {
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
