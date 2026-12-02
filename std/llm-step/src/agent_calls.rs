//! agent calls responsibilities for the turn driver.
use super::*;

pub(super) fn spawn_agent_call(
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
        subagents::child_request(&child_id, &prompt_head, &cfg.system)?;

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
            model: cfg.model.clone(),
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

pub(super) fn mint_detached(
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

pub(super) fn newest_user_actor(view: &Session<'_>) -> Result<String, String> {
    last_matching(view, |_, entry| {
        (entry.role == Role::User).then_some(entry.actor)
    })?
    .ok_or_else(|| "request has no user actor in the transcript".to_string())
}

pub(super) fn tool_arguments_path(view: &Session<'_>, tool: &str) -> Result<String, String> {
    last_matching(view, |_, entry| {
        if entry.role != Role::Assistant {
            return None;
        }
        entry
            .tool_uses()
            .find(|(id, _, _)| *id == tool)
            .map(|(_, _, arguments)| arguments.to_string())
    })?
    .ok_or_else(|| format!("declared call {tool} has no argument payload"))
}

pub(super) fn wait_agent_call(
    state: &mut progress::State,
    site: &CallSite<'_>,
) -> Result<bool, String> {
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

pub(super) fn validate_child_relay(
    state: &progress::State,
    child: &ChildRecord,
) -> Result<(), String> {
    let (request, target_ref, relay_child) = subagents::relay_request(&child.relay)?;
    if request != child.request || target_ref != state.refname() || relay_child != child.id {
        return Err(format!(
            "subagent {} relay {} does not match its recorded request and parent ref",
            child.id, child.relay
        ));
    }
    Ok(())
}

pub(super) fn wait_callback_block(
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
pub(super) fn content_paths(call: &Call) -> Result<Option<Vec<String>>, String> {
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

pub(super) fn harvest_agent_call(
    state: &mut progress::State,
    site: &CallSite<'_>,
) -> Result<(), String> {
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
                session_protocol::v3::tree::Snapshot::new(state.store(), base.clone()).entry(path);
            let after = session_protocol::v3::tree::Snapshot::new(state.store(), result.clone())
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

pub(super) fn message_ordinal(view: &Session<'_>, message_id: &str) -> Result<Option<u64>, String> {
    for ordinal in 0..view.transcript_len()? {
        if view
            .transcript_entry(ordinal)?
            .is_some_and(|(_, entry)| entry.message_id == message_id)
        {
            return Ok(Some(ordinal));
        }
    }
    Ok(None)
}

pub(super) fn run_async_call(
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

pub(super) fn async_request_error(request: &str) -> Result<Option<String>, String> {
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

pub(super) fn async_status(record: &AsyncRecord) -> (&'static str, Option<String>) {
    match record.status {
        TaskStatus::Pending => ("pending", None),
        TaskStatus::Complete => ("complete", record.result.as_ref().map(ToString::to_string)),
        TaskStatus::Failed => ("failed", record.result.as_ref().map(ToString::to_string)),
        TaskStatus::Cancelled => ("cancelled", None),
    }
}

pub(super) fn reconcile_background_tasks(state: &mut progress::State) -> Result<(), String> {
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

pub(super) fn announce_background_tasks(
    session_id: &str,
    state: &mut progress::State,
) -> Result<(), String> {
    loop {
        let view = state.session()?;
        let notice = pending_task_notices(session_id, &view)?.into_iter().next();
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

pub(super) fn background_notice(
    session_id: &str,
    message_id: String,
    text: String,
) -> TranscriptEntry {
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

pub(super) fn pending_task_notices(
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
    let existing: HashSet<String> = view
        .transcript(0, view.transcript_len()?)?
        .into_iter()
        .map(|(_, _, entry)| entry.message_id)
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

pub(super) fn child_status_text(status: TaskStatus) -> &'static str {
    match status {
        TaskStatus::Pending => "running",
        TaskStatus::Complete => "completed",
        TaskStatus::Failed => "failed",
        TaskStatus::Cancelled => "cancelled",
    }
}
