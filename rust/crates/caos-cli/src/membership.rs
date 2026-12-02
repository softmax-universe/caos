//! User membership, remote ref discovery, and session selection.

use super::*;

pub fn invite_user_to_session(
    t: &GitTransport,
    user: &str,
    id: &str,
) -> Result<InviteOutcome, String> {
    let mut store = open_store(t)?;
    let Some((_, head)) = fetch_head(t, &store, id)? else {
        return Err(format!(
            "cannot invite to session {id:?} before its first turn"
        ));
    };
    invite_at(&mut store, user, id, &head)
}

pub(super) fn invite_at(
    store: &mut GitStore,
    user: &str,
    id: &str,
    head: &Oid,
) -> Result<InviteOutcome, String> {
    let active = refs::active_membership_ref(user, id)?;
    let archived = refs::archived_membership_ref(user, id)?;
    for _ in 0..MAX_APPEND_ATTEMPTS {
        match (store.read_ref(&active)?, store.read_ref(&archived)?) {
            (Some(_), Some(_)) => {
                return Err(format!("session {id:?} is both active and archived"))
            }
            (Some(_), None) => return Ok(InviteOutcome::AlreadyActive),
            (None, Some(_)) => return Ok(InviteOutcome::Archived),
            (None, None) => {}
        }
        let updates = [
            RefUpdate {
                refname: active.clone(),
                expected: None,
                new: Some(head.clone()),
            },
            RefUpdate {
                refname: archived.clone(),
                expected: None,
                new: None,
            },
        ];
        match store.push(&updates) {
            Ok(()) => return Ok(InviteOutcome::Created),
            Err(error) => {
                if store.read_ref(&active)?.is_none() && store.read_ref(&archived)?.is_none() {
                    return Err(format!("inviting {user:?} to session {id:?}: {error}"));
                }
            }
        }
    }
    Err(format!("session {id:?} membership kept changing"))
}

pub fn publish_user_session(t: &GitTransport, user: &str, id: &str) -> Result<(), String> {
    match invite_user_to_session(t, user, id)? {
        InviteOutcome::Archived => unarchive_user_session(t, user, id),
        InviteOutcome::Created | InviteOutcome::AlreadyActive => Ok(()),
    }
}

pub(super) fn membership_ref(
    user: &str,
    status: UserSessionStatus,
    id: &str,
) -> Result<String, String> {
    match status {
        UserSessionStatus::Active => refs::active_membership_ref(user, id),
        UserSessionStatus::Archived => refs::archived_membership_ref(user, id),
    }
}

pub(super) fn move_user_session(
    t: &GitTransport,
    user: &str,
    id: &str,
    from: UserSessionStatus,
    to: UserSessionStatus,
) -> Result<(), String> {
    let store = open_store(t)?;
    let Some((_, observed_head)) = fetch_head(t, &store, id)? else {
        return Err(format!("no session {id:?}"));
    };
    let from_ref = membership_ref(user, from, id)?;
    let to_ref = membership_ref(user, to, id)?;
    for _ in 0..MAX_APPEND_ATTEMPTS {
        let from_value = store.read_ref(&from_ref)?;
        let to_value = store.read_ref(&to_ref)?;
        match (from_value, to_value) {
            (None, Some(_)) => return Ok(()),
            (None, None) => return Err(format!("session {id:?} has no source membership")),
            (Some(_), Some(_)) => {
                return Err(format!("session {id:?} is both active and archived"))
            }
            (Some(value), None) => {
                let updates = [
                    RefUpdate {
                        refname: from_ref.clone(),
                        expected: Some(value.clone()),
                        new: None,
                    },
                    RefUpdate {
                        refname: to_ref.clone(),
                        expected: None,
                        new: Some(observed_head.clone()),
                    },
                ];
                match store.push(&updates) {
                    Ok(()) => return Ok(()),
                    Err(error) => {
                        if store.read_ref(&from_ref)?.is_some()
                            && store.read_ref(&to_ref)?.is_none()
                        {
                            return Err(error);
                        }
                    }
                }
            }
        }
    }
    Err(format!("session {id:?} membership kept changing"))
}

pub fn archive_user_session(t: &GitTransport, user: &str, id: &str) -> Result<(), String> {
    move_user_session(
        t,
        user,
        id,
        UserSessionStatus::Active,
        UserSessionStatus::Archived,
    )
}

pub fn unarchive_user_session(t: &GitTransport, user: &str, id: &str) -> Result<(), String> {
    move_user_session(
        t,
        user,
        id,
        UserSessionStatus::Archived,
        UserSessionStatus::Active,
    )
}

pub(super) fn remote_refs(
    t: &GitTransport,
    patterns: impl IntoIterator<Item = String>,
) -> Result<HashMap<String, String>, String> {
    let mut args = vec![
        "ls-remote".to_string(),
        "--refs".to_string(),
        t.remote().to_string(),
    ];
    args.extend(patterns);
    let refs = args.iter().map(String::as_str).collect::<Vec<_>>();
    let output = t.git_capture(&refs, None)?;
    Ok(output
        .lines()
        .filter_map(|line| {
            let (hash, refname) = line.split_once('\t')?;
            Some((refname.to_string(), hash.to_string()))
        })
        .collect())
}

pub fn list_user_sessions(
    t: &GitTransport,
    user: &str,
    status: UserSessionStatus,
) -> Result<Vec<UserSessionSummary>, String> {
    refs::validate_user_id(user)?;
    let sample = membership_ref(user, status, "sample")?;
    let prefix = sample
        .strip_suffix(&refs::key_of("sample"))
        .expect("membership ref ends in its session key");
    let memberships = remote_refs(t, [format!("{prefix}*")])?;
    let wanted = match status {
        UserSessionStatus::Active => session_protocol::v3::Membership::Active,
        UserSessionStatus::Archived => session_protocol::v3::Membership::Archived,
    };
    let mut ids = Vec::new();
    for refname in memberships.keys() {
        let parsed = refs::parse_membership_ref(refname);
        let Ok((found_user, found_status, id)) = parsed else {
            warn_skipped_session(refname, &parsed.expect_err("checked error"));
            continue;
        };
        if found_user == user && found_status == wanted {
            ids.push(id);
        }
    }
    ids.sort();
    ids.dedup();
    if ids.is_empty() {
        return Ok(Vec::new());
    }

    let local_heads = local_session_heads(t)?;
    let mut heads = advertised_heads_for_ids(t, &ids)?;
    fetch_changed_heads(t, &heads, &local_heads);
    let store = open_store(t)?;
    let mut summaries = Vec::new();
    for id in ids {
        match summary_for_advertised_id(&store, &heads, &id) {
            Ok(summary) => summaries.push(summary),
            Err(error) => warn_skipped_session(&id, &error),
        }
    }

    let mut child_ids = Vec::new();
    let mut roots = Vec::new();
    for summary in summaries {
        let head = oid(&summary.head, "session head")?;
        let children = Session::open(&store, &head)?.children()?;
        child_ids.extend(
            children
                .iter()
                .map(|child| child.id.clone())
                .filter(|id| !heads.contains_key(id)),
        );
        roots.push((summary, children));
    }
    child_ids.sort();
    child_ids.dedup();
    let child_heads = advertised_heads_for_ids(t, &child_ids)?;
    fetch_changed_heads(t, &child_heads, &local_heads);
    heads.extend(child_heads);
    group_child_sessions(&store, &heads, roots)
}

pub(super) fn advertised_heads_for_ids(
    t: &GitTransport,
    ids: &[String],
) -> Result<HashMap<String, (String, Oid)>, String> {
    if ids.is_empty() {
        return Ok(HashMap::new());
    }
    let patterns = ids
        .iter()
        .map(|id| refs::head_ref(id))
        .collect::<Result<Vec<_>, _>>()?;
    remote_refs(t, patterns).map(|advertised| advertised_session_heads(&advertised))
}

pub(super) fn advertised_session_heads(
    advertised: &HashMap<String, String>,
) -> HashMap<String, (String, Oid)> {
    let mut heads = HashMap::new();
    for (refname, value) in advertised {
        let Ok(id) = refs::parse_head_ref(refname) else {
            continue;
        };
        match oid(value, "advertised session head") {
            Ok(head) => {
                heads.insert(id, (refname.clone(), head));
            }
            Err(error) => warn_skipped_session(&id, &error),
        }
    }
    heads
}

pub(super) fn local_session_heads(t: &GitTransport) -> Result<HashMap<String, Oid>, String> {
    let listing = t.git_capture(
        &[
            "for-each-ref",
            "--format=%(objectname) %(refname)",
            refs::SESSIONS_PREFIX,
        ],
        None,
    )?;
    let mut local = HashMap::new();
    for line in listing.lines() {
        let (value, refname) = line
            .split_once(' ')
            .ok_or_else(|| format!("git for-each-ref returned a malformed line {line:?}"))?;
        local.insert(refname.to_string(), oid(value, "local session ref")?);
    }
    Ok(local)
}

pub(super) fn fetch_changed_heads(
    t: &GitTransport,
    heads: &HashMap<String, (String, Oid)>,
    local: &HashMap<String, Oid>,
) {
    let mut refspecs = Vec::new();
    for (id, (refname, head)) in heads {
        if local.get(refname) != Some(head) {
            refspecs.push((id.clone(), format!("+{refname}:{refname}")));
        }
    }
    for chunk in refspecs.chunks(MAX_FETCH_REFS) {
        fetch_head_batch(t, chunk);
    }
}

pub(super) fn fetch_head_batch(t: &GitTransport, refspecs: &[(String, String)]) {
    if refspecs.is_empty() {
        return;
    }
    let mut args = vec![
        "fetch".to_string(),
        "--quiet".to_string(),
        "--no-tags".to_string(),
        "--no-write-fetch-head".to_string(),
        "--filter=blob:none".to_string(),
        t.remote().to_string(),
    ];
    args.extend(refspecs.iter().map(|(_, refspec)| refspec.clone()));
    let args = args.iter().map(String::as_str).collect::<Vec<_>>();
    if let Err(error) = t.git_capture(&args, None) {
        if refspecs.len() == 1 {
            warn_skipped_session(&refspecs[0].0, &error);
        } else {
            let middle = refspecs.len() / 2;
            fetch_head_batch(t, &refspecs[..middle]);
            fetch_head_batch(t, &refspecs[middle..]);
        }
    }
}

pub(super) fn summary_for_advertised_id(
    store: &GitStore,
    heads: &HashMap<String, (String, Oid)>,
    id: &str,
) -> Result<UserSessionSummary, String> {
    let head = heads
        .get(id)
        .map(|(_, head)| head)
        .ok_or_else(|| "canonical head is absent".to_string())?;
    // Sidebar summaries read metadata only. Validate the full history when the
    // session is opened or changed, not for every unopened sidebar entry.
    summary_at_head(store, id, head)
}

pub(super) fn summary_at_head(
    store: &GitStore,
    id: &str,
    head: &Oid,
) -> Result<UserSessionSummary, String> {
    let session = Session::open(store, head)?;
    let info = store.read_commit(head).map_err(String::from)?;
    let identity = session.identity()?;
    if identity.id != id {
        return Err(format!(
            "session head {head} identity does not match ref for {id:?}"
        ));
    }
    let parent = identity.owner.map(|owner| owner.parent);
    Ok(UserSessionSummary {
        id: id.to_string(),
        title: session.title()?,
        head: head.to_string(),
        updated_unix: info.committer.time,
        parent,
    })
}

pub(super) fn group_child_sessions(
    store: &GitStore,
    heads: &HashMap<String, (String, Oid)>,
    mut roots: Vec<(
        UserSessionSummary,
        Vec<session_protocol::v3::records::ChildRecord>,
    )>,
) -> Result<Vec<UserSessionSummary>, String> {
    roots.sort_by(|a, b| {
        b.0.updated_unix
            .cmp(&a.0.updated_unix)
            .then_with(|| b.0.id.cmp(&a.0.id))
    });
    let mut grouped = Vec::new();
    for (root, children) in roots {
        let root_id = root.id.clone();
        grouped.push(root);
        let mut child_summaries = Vec::new();
        for child in children {
            match summary_for_advertised_id(store, heads, &child.id) {
                Ok(summary) if summary.parent.as_deref() == Some(root_id.as_str()) => {
                    child_summaries.push(summary)
                }
                Ok(_) => warn_skipped_session(
                    &child.id,
                    "child identity does not name the parent that recorded it",
                ),
                Err(error) => warn_skipped_session(&child.id, &error),
            }
        }
        child_summaries.sort_by(|a, b| {
            b.updated_unix
                .cmp(&a.updated_unix)
                .then_with(|| b.id.cmp(&a.id))
        });
        grouped.extend(child_summaries);
    }
    Ok(grouped)
}

pub(super) fn warn_skipped_session(id: &str, error: &str) {
    if first_skip_warning(&format!("{id}: {error}")) {
        if error.starts_with("unsupported session format") {
            eprintln!("note: session {id:?} is preserved but unavailable: {error}");
        } else {
            eprintln!("warning: skipping malformed session {id:?}: {error}");
        }
    }
}

/// True the first time `message` is seen in this process. The TUI's remote
/// poll re-lists sessions every 500ms, so an unchanged malformed ref
/// would otherwise repeat its warning twice a second for the whole session.
pub(super) fn first_skip_warning(message: &str) -> bool {
    static SEEN: std::sync::OnceLock<std::sync::Mutex<HashSet<String>>> =
        std::sync::OnceLock::new();
    SEEN.get_or_init(Default::default)
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .insert(message.to_string())
}

pub fn first_available_session_name<'a>(names: impl IntoIterator<Item = &'a str>) -> String {
    let names = names.into_iter().collect::<HashSet<_>>();
    for number in 1_u64.. {
        let candidate = format!("{AUTO_NAME_PREFIX}{number}");
        if !names.contains(candidate.as_str()) {
            return candidate;
        }
    }
    unreachable!("the integer session-name space is not finite")
}

pub(super) fn pick_session(
    t: &GitTransport,
    requested: Option<&str>,
    new: bool,
) -> Result<(String, bool), String> {
    if let Some(id) = requested {
        let exists = session_head(t, id)?.is_some();
        if new && exists {
            return Err(format!(
                "--new: session {id:?} already exists (omit --new to continue it)"
            ));
        }
        return Ok((id.to_string(), !exists));
    }
    let refs = remote_refs(
        t,
        [format!("{}*{}", refs::SESSIONS_PREFIX, refs::HEAD_SUFFIX)],
    )?;
    let heads = advertised_session_heads(&refs);
    let local_heads = local_session_heads(t)?;
    fetch_changed_heads(t, &heads, &local_heads);
    let store = open_store(t)?;
    let mut sessions = Vec::new();
    for id in heads.keys() {
        if let Ok(summary) = summary_for_advertised_id(&store, &heads, id) {
            sessions.push(summary);
        }
    }
    sessions.sort_by_key(|session| std::cmp::Reverse(session.updated_unix));
    if !new {
        if let Some(session) = sessions.first() {
            return Ok((session.id.clone(), false));
        }
    }
    let id = first_available_session_name(sessions.iter().map(|item| item.id.as_str()));
    Ok((id, true))
}
