//! tool results responsibilities for the turn driver.
use super::*;

pub(super) fn callback_result(
    state: &mut progress::State,
    record: &CallRecord,
) -> Result<(Value, Option<Oid>), String> {
    // All ordinary tools share one result ABI; only runtime joins are special.
    if read_arg_opt("op")?.as_deref() == Some("agent-wait") {
        return wait_callback_block(state, record);
    }
    if let Some(root) = read_arg_opt("tool-root")? {
        let writer = read_arg_opt("tool-writer")?;
        return root_callback(state, record, &root, writer.as_deref());
    }
    match record.name.as_str() {
        subagents::WAIT_TOOL => wait_callback_block(state, record),
        _ => Ok((
            tools::tree_tool_result_block(&record.id, &arg("result"))?,
            None,
        )),
    }
}

/// A `@root` tool's result (design/tool-contract.md, "The result"): the model
/// reads `stdout`; a writer's `root` or `deleted` is put at its root path in
/// the session as it was when the call started, everything above it rewritten
/// (a child commit at each gitlink on the way), and that session is the
/// proposal `complete_compute` reconciles with whatever happened since.
///
/// A tool's mistake is answered as an `is_error` tool_result naming it, as for
/// any writer.
pub(super) fn root_callback(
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

pub(super) fn mint_source_tree_commit(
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

pub(super) fn complete_compute(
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

pub(super) type FileEdits = Vec<(String, Option<(Mode, Vec<u8>)>)>;
