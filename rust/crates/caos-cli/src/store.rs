//! Git-store operations and protocol transition primitives.

use super::*;

pub(super) fn short_hash(hash: &str) -> &str {
    &hash[..hash.len().min(8)]
}

pub(super) fn oid(value: &str, what: &str) -> Result<Oid, String> {
    Oid::parse(value, what)
}

pub(super) fn now_unix() -> Result<i64, String> {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|duration| duration.as_secs() as i64)
        .map_err(|error| format!("reading the clock: {error}"))
}

pub(super) fn signature(username: &str) -> Result<Signature, String> {
    Ok(client_signature(
        username,
        &format!("{username}@caos"),
        now_unix()?,
    ))
}

pub(super) fn open_store(t: &GitTransport) -> Result<GitStore, String> {
    GitStore::open(t.work_dir(), Some(t.remote()))
}

/// The session's head as the server holds it, with its objects local.
///
/// NOT VALIDATED. A session's history is written only by caos, and each
/// writer checks its own transition through `apply` before pushing it. A
/// writer checks what it adds; what is already there is trusted. Re-checking
/// the spine on read costs a diff and a transition replay per commit back to
/// the root, in every fresh process -- and each hook is one.
pub(super) fn fetch_head(
    t: &GitTransport,
    store: &GitStore,
    id: &str,
) -> Result<Option<(String, Oid)>, String> {
    let refname = refs::head_ref(id)?;
    let Some(head) = store.read_ref(&refname)? else {
        return Ok(None);
    };
    store.ensure_local(&head)?;
    let _ = update_local_cache(t, &refname, head.as_str());
    Ok(Some((refname, head)))
}

pub(super) fn mint_transition(
    store: &mut GitStore,
    parent: &Oid,
    transition: &Transition,
    signature: &Signature,
) -> Result<Oid, String> {
    let applied = apply(store, Some(parent), transition)?;
    mint(store, parent, &applied, transition.kind(), signature)
}

pub(super) fn push_cas(
    store: &GitStore,
    refname: &str,
    expected: Option<&Oid>,
    candidate: &Oid,
) -> Result<bool, String> {
    let update = RefUpdate {
        refname: refname.to_string(),
        expected: expected.cloned(),
        new: Some(candidate.clone()),
    };
    match store.push(&[update]) {
        Ok(()) => Ok(true),
        Err(error) => {
            let observed = store.read_ref(refname)?;
            if observed.as_ref() == expected {
                Err(error)
            } else {
                Ok(false)
            }
        }
    }
}

#[allow(clippy::large_enum_variant)]
pub(super) enum Step {
    Done(String),
    Mint(Transition),
    MintMany(Vec<Transition>),
}

pub(super) fn append_transition(
    t: &GitTransport,
    id: &str,
    refname: &str,
    what: &str,
    mut step: impl FnMut(&mut GitStore, &Oid) -> Result<Step, String>,
) -> Result<String, String> {
    for _ in 0..MAX_APPEND_ATTEMPTS {
        let mut store = open_store(t)?;
        let Some((_, head)) = fetch_head(t, &store, id)? else {
            return Err(format!("no session {id:?}"));
        };
        let transitions = match step(&mut store, &head)? {
            Step::Done(result) => return Ok(result),
            Step::Mint(transition) => vec![transition],
            Step::MintMany(transitions) => transitions,
        };
        let mut candidate = head.clone();
        let signature = signature("CAOS")?;
        for transition in transitions {
            candidate = mint_transition(&mut store, &candidate, &transition, &signature)?;
        }
        if push_cas(&store, refname, Some(&head), &candidate)? {
            let _ = update_local_cache(t, refname, candidate.as_str());
            return Ok(candidate.to_string());
        }
    }
    Err(format!("session {id:?} kept changing while {what}"))
}

pub(super) fn spine_contains(
    store: &GitStore,
    mut head: Oid,
    needle: &Oid,
) -> Result<bool, String> {
    loop {
        if &head == needle {
            return Ok(true);
        }
        if head.as_str() == G3 {
            return Ok(false);
        }
        let commit = store.read_commit(&head).map_err(String::from)?;
        let Some(parent) = commit.parents.first() else {
            return Ok(false);
        };
        head = parent.clone();
    }
}

pub(super) fn system_entry(id: &str, message_id: String, text: String) -> TranscriptEntry {
    TranscriptEntry {
        message_id,
        session: id.to_string(),
        role: Role::System,
        actor: "caos".to_string(),
        model: None,
        blocks: vec![Block::Text { text }],
        proposal: None,
        source_tree_resolution: None,
    }
}

pub(super) fn user_entry(
    id: &str,
    username: &str,
    message_id: &str,
    message: &str,
    proposal: Option<Proposal>,
    source_tree_resolution: Option<SourceTreeResolution>,
) -> TranscriptEntry {
    TranscriptEntry {
        message_id: message_id.to_string(),
        session: id.to_string(),
        role: Role::User,
        actor: username.to_string(),
        model: None,
        blocks: vec![Block::Text {
            text: message.to_string(),
        }],
        proposal,
        source_tree_resolution,
    }
}

pub(super) fn select_source_tree(
    session: &Session<'_>,
    requested: Option<&str>,
) -> Result<String, String> {
    let names = session.source_tree_names()?;
    if let Some(name) = requested {
        if names.iter().any(|existing| existing == name) {
            return Ok(name.to_string());
        }
        return Err(format!(
            "source tree {name:?} does not exist; available source trees: {}",
            available_names(&names)
        ));
    }
    match names.as_slice() {
        [name] => Ok(name.clone()),
        _ => Err(format!(
            "choose a source tree; available source trees: {}",
            available_names(&names)
        )),
    }
}

pub(super) fn available_names(names: &[String]) -> String {
    if names.is_empty() {
        "(none)".to_string()
    } else {
        names.join(", ")
    }
}

pub(super) fn reject_reserved_caos(
    t: &GitTransport,
    commit: &str,
    what: &str,
) -> Result<(), String> {
    let listing = t.git_capture(
        &["ls-tree", "-r", "--name-only", commit, "--", ".caos"],
        None,
    )?;
    let invalid: Vec<&str> = listing
        .lines()
        .filter(|path| *path != paths::CONFLICTS_LEDGER)
        .collect();
    if invalid.is_empty() {
        Ok(())
    } else {
        Err(format!(
            "the {what} contains reserved top-level .caos state: {}",
            invalid.join(", ")
        ))
    }
}

pub(super) fn ensure_code_commit(
    t: &GitTransport,
    store: &mut GitStore,
    commit: &Oid,
) -> Result<(), String> {
    let mark = Instant::now();
    store.ensure_local(commit)?;
    let ensure_local = mark.elapsed();

    store.read_commit(commit).map_err(String::from)?;
    let genesis = ensure_genesis(store)?;
    let mark = Instant::now();
    let is_session = session_protocol::v3::CodeOps::is_ancestor(store, &genesis, commit)?;
    let is_ancestor = mark.elapsed();
    if is_session {
        return Err(format!(
            "session commit {commit} cannot be used as a source tree"
        ));
    }

    let mark = Instant::now();
    let pushed = t.ensure_pushed(commit.as_str());
    let ensure_pushed = mark.elapsed();
    let breakdown = format!(
        "ensure-local {:.1}s, is-ancestor {:.1}s, ensure-pushed {:.1}s",
        ensure_local.as_secs_f64(),
        is_ancestor.as_secs_f64(),
        ensure_pushed.as_secs_f64(),
    );
    // The journal is the only channel for this, and it has to be: the process
    // that pays this is usually `mcp hook`, which exits without printing a
    // summary, so the most expensive measurement caos takes was once computed
    // per prompt and discarded every time.
    let (held, sent) = caos::push_counts();
    caos::timing::record(
        "code-commit",
        &format!("{breakdown} [objects: {held} already on the server, {sent} pushed]"),
    );
    pushed
}

/// The session's starting content: the base commit's TREE, spliced in at
/// the root.
///
/// A session starts from a caos CLIENT repo (SPEC, "Agent/harness
/// integration") -- a pin, a root `.caos-expr`, the `AGENTS.md` the agent is
/// given, and `.caos-secrets` declarations. That is the session's own
/// content, not code under review, so it belongs where the agent's file tools
/// land: at the root.
///
/// It used to be a GITLINK at `code/dirty`, which is the shape a launching
/// checkout deserves when it IS the code you are working on. For a client repo
/// it reads as the opposite of what it is: `ls /` shows an opaque `code/`
/// beside imported repositories, `dirty` suggests unsaved work, the
/// `AGENTS.md` meant to govern the session sits two levels down inside a
/// source tree, and `.caos-secrets` becomes editable code.
///
/// `reject_reserved_caos` on the base is what makes this safe, and it is now
/// load-bearing in a way it was not: these entries land BESIDE the protocol's
/// own `.caos/`, so a base carrying `.caos` would collide with session
/// state rather than merely sitting inside a source tree. A client repo's
/// `.caos-expr` and `.caos-secrets/` are different path components and do not
/// trip it -- `ls-tree -- .caos` is a pathspec, matching whole components.
///
/// The upstream revision is NOT recorded: `SessionRoot` carries only
/// `{identity, title, content}`, and the gitlink was the one place it was
/// written down. Recovering it means a protocol field, not a file at the root
/// of every session.
pub(super) fn seed_content(
    t: &GitTransport,
    store: &mut GitStore,
    commit: &Oid,
) -> Result<Oid, String> {
    ensure_code_commit(t, store, commit)?;
    reject_reserved_caos(t, commit.as_str(), "base code")?;
    Ok(store.read_commit(commit).map_err(String::from)?.tree)
}

pub(super) fn mint_session_root(
    t: &GitTransport,
    store: &mut GitStore,
    options: &TurnOptions,
    id: &str,
    title: &str,
    signature: &Signature,
) -> Result<Oid, String> {
    let content = if let Some(content) = &options.initial_content {
        let content = oid(content, "initial content")?;
        store.ensure_local(&content)?;
        Some(content)
    } else if let Some(base) = &options.base {
        let commit = oid(base, "initial code")?;
        Some(seed_content(t, store, &commit)?)
    } else {
        None
    };
    let genesis = ensure_genesis(store)?;
    let transition = Transition::SessionRoot {
        identity: Identity {
            id: id.into(),
            kind: IdentityKind::Root,
            owner: None,
        },
        title: title.into(),
        content,
    };
    let tree = apply(store, None, &transition)?;
    mint(store, &genesis, &tree, transition.kind(), signature)
}
