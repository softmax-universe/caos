//! Durable session creation, message submission, and interruption.

use super::*;

/// Create a durable session before its first message, so attachments and
/// session-owned files do not require a seed source tree or an LLM request.
pub fn create_session(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    title: &str,
) -> Result<String, String> {
    let user = resolve_username(t, options.username.as_deref())?;
    let refname = refs::head_ref(id)?;
    let mut store = open_store(t)?;
    if store.read_ref(&refname)?.is_some() {
        return Err(format!("session {id:?} already exists"));
    }
    let head = mint_session_root(t, &mut store, options, id, title, &signature(&user)?)?;
    let updates = [
        RefUpdate {
            refname: refname.clone(),
            expected: None,
            new: Some(head.clone()),
        },
        RefUpdate {
            refname: refs::active_membership_ref(&user, id)?,
            expected: None,
            new: Some(head.clone()),
        },
        RefUpdate {
            refname: refs::archived_membership_ref(&user, id)?,
            expected: None,
            new: None,
        },
    ];
    if let Err(error) = store.push(&updates) {
        let Some(remote) = store.fetch_ref(&refname)? else {
            return Err(error);
        };
        if !spine_contains(&store, remote.clone(), &head)? {
            return Err(error);
        }
        repair_creation_membership(&store, &user, id, &remote)?;
    }
    update_local_cache(t, &refname, head.as_str())?;
    Ok(head.to_string())
}

pub(super) struct PreparedRequest {
    pub(super) request: String,
}

pub(super) fn prepare_queued_request_detail(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    queued_head: &str,
) -> Result<PreparedRequest, String> {
    let secrets = session_secrets(id)?;
    let configuration = resolve_llm(t, options, id, queued_head, &secrets)?;
    let (request, granted) = caos::prepare_client_request_granted(
        t,
        &configuration,
        &[format!("--head:commit={queued_head}")],
        &secrets,
    )?;
    if !granted.iter().any(|name| name == MODEL_API_SECRET) {
        let reader = options
            .llm_step
            .as_deref()
            .map(|image| image_arg_reader(image, id))
            .unwrap_or_else(|| "a reader for the selected --llm-step image".to_string());
        return Err(format!(
            "{MODEL_API_SECRET} is not granted to this session's {LLM_STEP_ARG}. \
             Add `{reader}` to {MODEL_API_SECRET} in your secret store, run \
             `{} secrets-push`, then resend your message.",
            invoked_as()
        ));
    }
    Ok(PreparedRequest { request })
}

pub(super) struct SubmittedMessage {
    pub(super) commit: String,
    pub(super) request: Option<String>,
}

pub(super) struct SubmitMessagePolicy<'a> {
    pub(super) require_absent: bool,
    pub(super) proposal: Option<&'a str>,
    pub(super) proposal_base: Option<&'a str>,
    pub(super) start_turn: bool,
}

pub(super) fn submit_line_message(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    message: &str,
    require_absent: bool,
) -> Result<Option<String>, String> {
    submit_message_inner_detailed_with_prepared(
        t,
        options,
        id,
        message,
        SubmitMessagePolicy {
            require_absent,
            proposal: None,
            proposal_base: None,
            start_turn: true,
        },
        prepare_queued_request_detail,
        || {},
    )
    .map(|submitted| submitted.request)
}

pub fn submit_interjection(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    message: &str,
    human_tree: Option<&str>,
    proposal_base: Option<&str>,
) -> Result<String, String> {
    submit_message_inner_detailed_with_prepared(
        t,
        options,
        id,
        message,
        SubmitMessagePolicy {
            require_absent: false,
            proposal: human_tree,
            proposal_base,
            start_turn: false,
        },
        prepare_queued_request_detail,
        || {},
    )
    .map(|submitted| submitted.commit)
}

pub(super) fn validate_proposal_inputs(
    t: &GitTransport,
    proposal: Option<&str>,
    proposal_base: Option<&str>,
) -> Result<(), String> {
    match (proposal, proposal_base) {
        (None, None) => Ok(()),
        (Some(proposal), Some(base)) => {
            oid(proposal, "submitted source tree commit")?;
            oid(base, "submitted source tree base")?;
            t.git_capture(&["cat-file", "-e", &format!("{proposal}^{{commit}}")], None)?;
            t.git_capture(&["cat-file", "-e", &format!("{base}^{{commit}}")], None)?;
            reject_reserved_caos(t, proposal, "submitted source tree")
        }
        (Some(_), None) => Err("a source tree proposal requires its checkout base".to_string()),
        (None, Some(_)) => Err("a source tree proposal base requires a proposal".to_string()),
    }
}

pub(super) fn submit_message_detailed(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    message: &str,
    proposal: Option<&str>,
    proposal_base: Option<&str>,
    on_preparing: impl FnMut(),
) -> Result<SubmittedMessage, String> {
    submit_message_inner_detailed_with_prepared(
        t,
        options,
        id,
        message,
        SubmitMessagePolicy {
            require_absent: false,
            proposal,
            proposal_base,
            start_turn: true,
        },
        prepare_queued_request_detail,
        on_preparing,
    )
}

#[cfg(test)]
#[allow(clippy::too_many_arguments)]
pub(super) fn submit_message_inner_with<F>(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    message: &str,
    require_absent: bool,
    proposal: Option<&str>,
    proposal_base: Option<&str>,
    mut prepare: F,
) -> Result<Option<String>, String>
where
    F: FnMut(&GitTransport, &TurnOptions, &str, &str) -> Result<String, String>,
{
    submit_message_inner_detailed_with_prepared(
        t,
        options,
        id,
        message,
        SubmitMessagePolicy {
            require_absent,
            proposal,
            proposal_base,
            start_turn: true,
        },
        move |t, options, id, head| {
            let request = prepare(t, options, id, head)?;
            Ok(PreparedRequest { request })
        },
        || {},
    )
    .map(|submitted| submitted.request)
}

pub(super) fn submit_message_inner_detailed_with_prepared<F, P>(
    t: &GitTransport,
    options: &TurnOptions,
    id: &str,
    message: &str,
    policy: SubmitMessagePolicy<'_>,
    mut prepare: F,
    mut on_preparing: P,
) -> Result<SubmittedMessage, String>
where
    F: FnMut(&GitTransport, &TurnOptions, &str, &str) -> Result<PreparedRequest, String>,
    P: FnMut(),
{
    validate_proposal_inputs(t, policy.proposal, policy.proposal_base)?;
    refs::validate_session_id(id)?;
    if message.trim().is_empty() {
        return Err("empty message".to_string());
    }
    if options.system.is_some() && options.system_file.is_some() {
        return Err("--system and --system-file are mutually exclusive".to_string());
    }
    let username = resolve_username(t, options.username.as_deref())?;
    let message_id = caos::fresh_entropy()?;
    let signature = signature(&username)?;
    let refname = refs::head_ref(id)?;

    for _ in 0..MAX_APPEND_ATTEMPTS {
        let mut store = open_store(t)?;
        let observed = fetch_head(t, &store, id)?.map(|(_, head)| head);
        if policy.require_absent && observed.is_some() {
            return Err(format!(
                "--new: session {id:?} was created by another client; choose another name"
            ));
        }

        let parent = match &observed {
            None => mint_session_root(
                t,
                &mut store,
                options,
                id,
                &default_title(message),
                &signature,
            )?,

            Some(observed) => observed.clone(),
        };
        let outcome = build_message_candidate(
            t,
            &mut store,
            options,
            id,
            message,
            &message_id,
            &username,
            &signature,
            &parent,
            policy.proposal,
            policy.proposal_base,
            policy.start_turn,
            &mut prepare,
            &mut on_preparing,
        )?;

        match observed {
            None => {
                let active = refs::active_membership_ref(&username, id)?;
                let archived = refs::archived_membership_ref(&username, id)?;
                let updates = [
                    RefUpdate {
                        refname: refname.clone(),
                        expected: None,
                        new: Some(outcome.head.clone()),
                    },
                    RefUpdate {
                        refname: active.clone(),
                        expected: None,
                        new: Some(outcome.head.clone()),
                    },
                    RefUpdate {
                        refname: archived,
                        expected: None,
                        new: None,
                    },
                ];
                match store.push(&updates) {
                    Ok(()) => {
                        return finish_submission(t, &refname, Some(outcome.head.clone()), outcome)
                    }
                    Err(push_error) => {
                        let Some(remote_head) = store.read_ref(&refname)? else {
                            return Err(push_error);
                        };
                        store.fetch_ref(&refname)?;
                        if spine_contains(&store, remote_head.clone(), &outcome.head)? {
                            repair_creation_membership(&store, &username, id, &remote_head)?;
                            return finish_submission(t, &refname, Some(remote_head), outcome);
                        }
                        return Err(format!(
                            "session id {id:?} was claimed by unrelated history; choose another name"
                        ));
                    }
                }
            }
            Some(observed) => match push_cas(&store, &refname, Some(&observed), &outcome.head)? {
                true => return finish_submission(t, &refname, Some(outcome.head.clone()), outcome),
                false => {
                    if let Some(remote_head) = store.fetch_ref(&refname)? {
                        if spine_contains(&store, remote_head, &outcome.head)? {
                            return finish_submission(t, &refname, None, outcome);
                        }
                    }
                    continue;
                }
            },
        }
    }
    Err(format!(
        "session {id:?} kept changing after {MAX_APPEND_ATTEMPTS} submit attempts"
    ))
}

pub(super) fn finish_submission(
    t: &GitTransport,
    refname: &str,
    cached_head: Option<Oid>,
    outcome: MessageCandidate,
) -> Result<SubmittedMessage, String> {
    if let Some(head) = cached_head {
        let _ = update_local_cache(t, refname, head.as_str());
    }
    if let Some(error) = outcome.conflict {
        return Err(format!(
            "{error}\nconflicting proposal recorded at {}",
            outcome.message
        ));
    }
    Ok(SubmittedMessage {
        commit: outcome.message.to_string(),
        request: outcome.request.map(|request| request.to_string()),
    })
}

pub(super) struct MessageCandidate {
    pub(super) message: Oid,
    pub(super) head: Oid,
    pub(super) request: Option<Oid>,
    pub(super) conflict: Option<String>,
}

#[allow(clippy::too_many_arguments)]
pub(super) fn build_message_candidate<F, P>(
    t: &GitTransport,
    store: &mut GitStore,
    options: &TurnOptions,
    id: &str,
    message: &str,
    message_id: &str,
    username: &str,
    signature: &Signature,
    parent: &Oid,
    proposal: Option<&str>,
    proposal_base: Option<&str>,
    start_turn: bool,
    prepare: &mut F,
    on_preparing: &mut P,
) -> Result<MessageCandidate, String>
where
    F: FnMut(&GitTransport, &TurnOptions, &str, &str) -> Result<PreparedRequest, String>,
    P: FnMut(),
{
    let parent_view = Session::open(store, parent)?;
    let mut proposal_record = None;
    let mut resolution = None;
    let mut conflict = None;
    let proposal_target = if proposal.is_some() {
        let name = select_source_tree(&parent_view, options.source_tree.as_deref())?;
        let current = parent_view
            .source_tree(&name)?
            .map(|source_tree| source_tree.commit);
        Some((name, current))
    } else {
        None
    };
    drop(parent_view);
    if let (Some(proposal), Some(base)) = (proposal, proposal_base) {
        let (name, current) = proposal_target.expect("proposal target was selected");
        let base = oid(base, "submitted source tree base")?;
        let proposal = oid(proposal, "submitted source tree commit")?;
        ensure_code_commit(t, store, &base)?;
        ensure_code_commit(t, store, &proposal)?;
        let reconciled = reconcile(store, &base, &proposal, current.as_ref(), signature)?;
        if let Some(output) = reconciled.new_pointer() {
            t.ensure_pushed(output.as_str())?;
        }
        if let SourceTreeResolution::Conflict { merge, .. } = &reconciled {
            let paths = merge
                .as_ref()
                .and_then(|merge| merge.conflict_paths.as_ref())
                .cloned()
                .unwrap_or_default();
            conflict = Some(if paths.is_empty() {
                "submitted source tree conflicts with the session".to_string()
            } else {
                format!(
                    "submitted source tree conflicts with the session at {}",
                    paths.join(", ")
                )
            });
        }
        proposal_record = Some(Proposal {
            base,
            commit: proposal,
            source_tree_name: name,
        });
        resolution = Some(reconciled);
    }
    let entry = user_entry(
        id,
        username,
        message_id,
        message,
        proposal_record,
        resolution,
    );
    let transition = Transition::MessageAppend {
        entry,
        payloads: Vec::new(),
    };
    let message_commit = mint_transition(store, parent, &transition, signature)?;
    if conflict.is_some() || !start_turn {
        return Ok(MessageCandidate {
            message: message_commit.clone(),
            head: message_commit,
            request: None,
            conflict,
        });
    }

    // The request that answers this message is prepared, not recorded: the
    // caller runs it, and is the only one that knows it is running.
    on_preparing();
    let prepared = prepare(t, options, id, message_commit.as_str())?;
    Ok(MessageCandidate {
        message: message_commit.clone(),
        head: message_commit,
        request: Some(oid(&prepared.request, "prepared request")?),
        conflict: None,
    })
}

pub(super) fn repair_creation_membership(
    store: &GitStore,
    user: &str,
    id: &str,
    head: &Oid,
) -> Result<(), String> {
    let active = refs::active_membership_ref(user, id)?;
    let archived = refs::archived_membership_ref(user, id)?;
    match (store.read_ref(&active)?, store.read_ref(&archived)?) {
        (Some(_), None) => Ok(()),
        (None, None) => store.push(&[
            RefUpdate {
                refname: active,
                expected: None,
                new: Some(head.clone()),
            },
            RefUpdate {
                refname: archived,
                expected: None,
                new: None,
            },
        ]),
        (_, Some(_)) => Err(format!(
            "session {id:?} was created but its creator membership is archived"
        )),
    }
}

/// Interrupt whatever is driving the session: append the interruption. A
/// driver that sees it after the prompt it answers stops, leaving the calls it
/// had not finished closed as cancelled. Nothing is recorded twice: an
/// interruption that is already the newest entry is left as it is.
pub fn interrupt_session(t: &GitTransport, id: &str) -> Result<String, String> {
    let refname = refs::head_ref(id)?;
    let username = resolve_username(t, None)?;
    append_transition(t, id, &refname, "interrupting", |store, head| {
        let view = Session::open(store, head)?;
        if let Some(last) = view.transcript_len()?.checked_sub(1) {
            if view
                .transcript_entry(last)?
                .is_some_and(|(_, entry)| entry.is_interrupt())
            {
                return Ok(Step::Done(head.to_string()));
            }
        }
        let mut entry = system_entry(id, caos::fresh_entropy()?, INTERRUPT_TEXT.to_string());
        entry.actor = username.clone();
        Ok(Step::Mint(Transition::MessageAppend {
            entry,
            payloads: Vec::new(),
        }))
    })
}
