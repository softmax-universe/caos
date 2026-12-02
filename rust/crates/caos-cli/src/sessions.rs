//! Session forks, titles, and user identity.

use super::*;

pub fn fork_session(
    t: &GitTransport,
    user: &str,
    id: &str,
    title: &str,
    from: &str,
) -> Result<String, String> {
    let mut store = open_store(t)?;
    let head = fork_session_in(&mut store, user, id, title, from)?;
    let _ = update_local_cache(t, &refs::head_ref(id)?, &head);
    Ok(head)
}

/// [`fork_session`] over any store holding the source: a checkout's, or a
/// scratch one that only talks to the server.
pub fn fork_session_in(
    store: &mut GitStore,
    user: &str,
    id: &str,
    title: &str,
    from: &str,
) -> Result<String, String> {
    refs::validate_session_id(id)?;
    let title = validate_session_title(title)?.to_string();
    let from = oid(from, "fork source")?;
    store.ensure_local(&from)?;
    // A v5 session cannot be read as it stands, so it is carried over into
    // a new root instead of forked (`legacy`).
    let v5 = legacy::is_v5(&*store, &from)?;
    let source_id = if v5 {
        legacy::v5_id(&*store, &from)?
    } else {
        Session::open(&*store, &from)?.identity()?.id
    };
    if source_id == id {
        return Err("fork id must differ from its source session".to_string());
    }
    let candidate = if v5 {
        let parent = ensure_genesis(store)?;
        legacy::migrate_v5(store, &from, id, &title, None, &parent, &signature(user)?)?
    } else {
        let transition = Transition::SessionFork {
            identity: Identity {
                id: id.to_string(),
                kind: IdentityKind::Fork {
                    source: from.clone(),
                },
                owner: None,
            },
            title: title.clone(),
            content: None,
        };
        mint_transition(store, &from, &transition, &signature(user)?)?
    };
    let head_ref = refs::head_ref(id)?;
    let active = refs::active_membership_ref(user, id)?;
    let archived = refs::archived_membership_ref(user, id)?;
    let updates = [
        RefUpdate {
            refname: head_ref.clone(),
            expected: None,
            new: Some(candidate.clone()),
        },
        RefUpdate {
            refname: active,
            expected: None,
            new: Some(candidate.clone()),
        },
        RefUpdate {
            refname: archived,
            expected: None,
            new: None,
        },
    ];
    match store.push(&updates) {
        Ok(()) => Ok(candidate.to_string()),
        Err(error) => {
            let Some(observed) = store.fetch_ref(&head_ref)? else {
                return Err(error);
            };
            let session = Session::open(&*store, &observed)?;
            let identity = session.identity()?;
            let expected_kind = match v5 {
                true => IdentityKind::Root,
                false => IdentityKind::Fork {
                    source: from.clone(),
                },
            };
            if identity.id == id && identity.kind == expected_kind && session.title()? == title {
                repair_creation_membership(&*store, user, id, &observed)?;
                Ok(observed.to_string())
            } else {
                Err(format!(
                    "session id {id:?} was claimed by unrelated history"
                ))
            }
        }
    }
}

pub fn set_session_title(t: &GitTransport, id: &str, title: &str) -> Result<(), String> {
    let title = validate_session_title(title)?.to_string();
    let refname = refs::head_ref(id)?;
    append_transition(t, id, &refname, "setting its title", |store, head| {
        if Session::open(store, head)?.title()? == title {
            return Ok(Step::Done(head.to_string()));
        }
        Ok(Step::Mint(Transition::TitleSet {
            title: title.clone(),
        }))
    })
    .map(drop)
}

pub fn compare_and_set_session_title(
    t: &GitTransport,
    id: &str,
    expected: &str,
    title: &str,
) -> Result<bool, String> {
    let expected = validate_session_title(expected)?.to_string();
    let title = validate_session_title(title)?.to_string();
    let refname = refs::head_ref(id)?;
    let mut matched = true;
    append_transition(t, id, &refname, "setting its title", |store, head| {
        let current = Session::open(store, head)?.title()?;
        if current == title {
            return Ok(Step::Done(head.to_string()));
        }
        if current != expected {
            matched = false;
            return Ok(Step::Done(head.to_string()));
        }
        Ok(Step::Mint(Transition::TitleSet {
            title: title.clone(),
        }))
    })?;
    Ok(matched)
}

pub use session_protocol::v3::source_trees::normalize_repository_identity;

pub fn origin_repository(t: &GitTransport) -> Result<String, String> {
    let url = t
        .git_capture(&["remote", "get-url", "origin"], None)
        .map_err(|error| format!("repository has no origin remote: {error}"))?;
    normalize_repository_identity(&url)
}

pub(super) fn validate_session_title(title: &str) -> Result<&str, String> {
    let title = title.trim();
    session_protocol::v3::records::encode_title(title)?;
    Ok(title)
}

pub(super) fn resolve_username(t: &GitTransport, explicit: Option<&str>) -> Result<String, String> {
    if let Some(explicit) = explicit {
        return normalized_username(explicit).ok_or_else(|| {
            "--username must be 1-126 UTF-8 bytes and contain no control or invisible formatting characters"
                .into()
        });
    }
    if let Some(user) = ambient_username(std::env::var("USER"))? {
        return Ok(user);
    }
    if let Ok(configured) = t.git_capture(&["config", "--get", "user.name"], None) {
        if let Some(configured) = normalized_username(&configured) {
            return Ok(configured);
        }
    }
    Ok("user".to_string())
}

pub(crate) fn ambient_username(
    value: Result<String, std::env::VarError>,
) -> Result<Option<String>, String> {
    match value {
        Ok(user) => normalized_username(&user).map(Some).ok_or_else(|| {
            "$USER is not a usable identity; pass --username explicitly".to_string()
        }),
        Err(std::env::VarError::NotPresent) => Ok(None),
        Err(std::env::VarError::NotUnicode(_)) => {
            Err("$USER is not valid UTF-8; pass --username explicitly".to_string())
        }
    }
}

pub(super) const MAX_USERNAME_BYTES: usize = 126;

pub fn normalized_username(username: &str) -> Option<String> {
    let username = username.trim();
    (!username.is_empty()
        && username.len() <= MAX_USERNAME_BYTES
        && !username.chars().any(unsafe_username_character))
    .then(|| username.to_string())
}

pub(super) fn unsafe_username_character(character: char) -> bool {
    character.is_control()
        || matches!(
            character,
            '\u{00ad}' | '\u{034f}' | '\u{0600}'..='\u{0605}' | '\u{061c}'
                | '\u{06dd}' | '\u{070f}' | '\u{0890}'..='\u{0891}' | '\u{08e2}'
                | '\u{17b4}'..='\u{17b5}' | '\u{180b}'..='\u{180f}'
                | '\u{200b}'..='\u{200f}' | '\u{202a}'..='\u{202e}'
                | '\u{2060}'..='\u{206f}' | '\u{fe00}'..='\u{fe0f}' | '\u{feff}'
                | '\u{fff9}'..='\u{fffb}' | '\u{110bd}' | '\u{110cd}'
                | '\u{13430}'..='\u{13455}' | '\u{1bca0}'..='\u{1bca3}'
                | '\u{1d173}'..='\u{1d17a}' | '\u{e0001}'
                | '\u{e0020}'..='\u{e007f}' | '\u{e0100}'..='\u{e01ef}'
        )
}
