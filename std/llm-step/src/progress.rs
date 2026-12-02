//! V3 session storage and exact-head append/retry.

use std::fs;
use std::process::{Command, Stdio};

use session_protocol::v3::apply::{apply, inherited_signature, mint, Transition};
use session_protocol::v3::paths;
use session_protocol::v3::tree::encode_commit_bytes;
use session_protocol::v3::view::Session;
use session_protocol::v3::{
    Block, ChildRecord, GitStore, ObjectStore, Oid, RefUpdate, TranscriptEntry,
};
use worker_common::{path, scratch};

pub(crate) const MAX_APPEND_ATTEMPTS: usize = 32;
const MAX_RECOVERY_WALK: usize = 4096;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Appended {
    /// The commit produced by this logical transition. `head` can be newer
    /// when the push response was lost and another writer appended after it.
    pub commit: Oid,
    pub head: Oid,
    pub ordinal: Option<u64>,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum TryAppend {
    Appended(Appended),
    HeadChanged(Oid),
}

pub trait RefStore: ObjectStore {
    fn fetch_ref_value(&mut self, refname: &str) -> Result<Option<Oid>, String>;
    fn push_ref_value(
        &mut self,
        refname: &str,
        expected: Option<&Oid>,
        new: Option<&Oid>,
    ) -> Result<(), String>;
}

impl RefStore for GitStore {
    fn fetch_ref_value(&mut self, refname: &str) -> Result<Option<Oid>, String> {
        self.fetch_ref(refname)
    }

    fn push_ref_value(
        &mut self,
        refname: &str,
        expected: Option<&Oid>,
        new: Option<&Oid>,
    ) -> Result<(), String> {
        self.push(&[RefUpdate {
            refname: refname.to_string(),
            expected: expected.cloned(),
            new: new.cloned(),
        }])
    }
}

pub struct State<S: RefStore = GitStore> {
    store: S,
    refname: String,
    head: Oid,
    fresh_after_append: bool,
}

impl State<GitStore> {
    pub fn open(session: &str) -> Result<Self, String> {
        Self::open_if_present(session)?.ok_or_else(|| {
            let refname = session_protocol::v3::refs::head_ref(session)
                .unwrap_or_else(|_| session.to_string());
            format!("session ref {refname} does not exist")
        })
    }

    /// [`State::open`], or `None` when the session has no ref yet: the one
    /// case a caller may create it, which is a first prompt's.
    pub fn open_if_present(session: &str) -> Result<Option<Self>, String> {
        let refname = session_protocol::v3::refs::head_ref(session)?;
        let store = Self::scratch_store()?;
        match store.fetch_ref(&refname)? {
            Some(head) => Self::from_store(store, refname, head).map(Some),
            None => Ok(None),
        }
    }

    /// An empty local store whose remote is the caos server.
    pub fn scratch_store() -> Result<GitStore, String> {
        let server =
            std::env::var("CAOS_SERVER_URL").map_err(|_| "CAOS_SERVER_URL not set".to_string())?;
        let store = GitStore::scratch("llm-step-git", server.trim_end_matches('/'))?;
        // A read of one object is a read of one object: without this, a
        // missing commit is fetched with its whole history and a missing
        // tree with every file under it.
        store.set_object_fetcher(Box::new(fetch_single_object));
        Ok(store)
    }

    /// Publish a commit object after its referenced tree and parents are known
    /// to be present on the server. Unlike a content-addressed ref push, this
    /// uses the in-process object endpoint and creates no advertised ref.
    pub fn publish_commit(&mut self, commit: &Oid) -> Result<(), String> {
        let info = self.store.read_commit(commit).map_err(String::from)?;
        for object in std::iter::once(&info.tree).chain(&info.parents) {
            require_server_object(commit, object)?;
        }
        let directory = scratch(&crate::fresh_name("publish-commit"))?;
        let source = directory.join("commit");
        fs::write(&source, encode_commit_bytes(&info))
            .map_err(|error| format!("writing {}: {error}", source.display()))?;
        let target = crate::fresh("published-commit");
        let output = Command::new("caos")
            .args(["put-commit", path(&source), &target])
            .stderr(Stdio::inherit())
            .output()
            .map_err(|error| format!("running caos put-commit: {error}"))?;
        if !output.status.success() {
            return Err(format!("caos put-commit exited with {}", output.status));
        }
        let published = String::from_utf8(output.stdout)
            .map_err(|error| format!("caos put-commit stdout is not UTF-8: {error}"))?;
        let published = Oid::parse(published.trim(), "published commit oid")?;
        if published != *commit {
            return Err(format!(
                "caos put-commit published {published}, expected {commit}"
            ));
        }
        crate::timing::phase("publish commit");
        Ok(())
    }

    /// Publish a code commit before a session record names it. The ref is
    /// content-addressed, so an existing equal value is the same publication.
    ///
    /// RETRIED, for the create race between clients publishing one commit:
    /// both read an advertisement without the ref, both plan a create, and the
    /// loser dies on "cannot lock ref …: reference already exists". The next
    /// attempt sees the winner's ref in the advertisement and is a no-op. Not
    /// settled by reading the ref back: `refs/caos/req/` is hidden from
    /// upload-pack, so a fetch answers "absent" to every loser. More than once,
    /// with a widening pause, because the winner's update may not have landed
    /// yet (`push_closure` in crates/caos measured the same race).
    pub fn push_code(&mut self, commit: &Oid) -> Result<(), String> {
        self.store.ensure_local(commit)?;
        self.store.read_commit(commit).map_err(String::from)?;
        let refname = format!("refs/caos/req/{commit}");
        let mut last = String::new();
        for attempt in 0..4 {
            let pushed = self.store.push(&[RefUpdate {
                refname: refname.clone(),
                expected: None,
                new: Some(commit.clone()),
            }]);
            match pushed {
                Ok(()) => {
                    crate::timing::phase("push code");
                    return Ok(());
                }
                Err(error) => last = error,
            }
            std::thread::sleep(std::time::Duration::from_millis(50 * (attempt + 1)));
        }
        crate::timing::phase("push code");
        Err(format!("publishing code ref {refname}: {last}"))
    }

    /// Publish a commit made here, with the trees made for it, over the
    /// object API. Not a git push: a push packs from the local graph, and a
    /// commit made from single objects has neither its parent's history nor
    /// the trees it only names by hash.
    pub fn publish_code(&mut self, commit: &Oid) -> Result<(), String> {
        let tree = self.store.read_commit(commit).map_err(String::from)?.tree;
        self.publish_tree(&tree)?;
        self.publish_commit(commit)
    }

    /// Hand the server `tree` and whatever under it the server lacks. The walk
    /// stops at the first tree the server holds, so it costs the depth of the
    /// change, not the size of the tree.
    fn publish_tree(&mut self, tree: &Oid) -> Result<(), String> {
        if server_has_object(tree)? {
            return Ok(());
        }
        let entries = self.store.read_tree(tree).map_err(String::from)?;
        for entry in &entries {
            if entry.mode == session_protocol::v3::Mode::Tree {
                self.publish_tree(&entry.oid)?;
            }
        }
        let content = session_protocol::v3::tree::encode_tree_bytes(&entries);
        let mut body = format!("tree {}\0", content.len()).into_bytes();
        body.extend_from_slice(&content);
        let url = format!("{}/object/", server_url()?);
        let response = minreq::post(&url)
            .with_timeout(30)
            .with_body(body)
            .send()
            .map_err(|error| format!("POST {url}: {error}"))?;
        if !(200..=299).contains(&response.status_code) {
            return Err(format!(
                "POST {url}: {} {}",
                response.status_code, response.reason_phrase
            ));
        }
        let published = response
            .as_str()
            .map_err(|error| format!("POST {url}: {error}"))?;
        if published.trim() != tree.as_str() {
            return Err(format!(
                "the server stored tree {tree} as {}",
                published.trim()
            ));
        }
        Ok(())
    }

    pub fn fetch_object(&mut self, oid: &Oid) -> Result<(), String> {
        self.store.ensure_local(oid)
    }

    /// Atomically close a spawn call and create its child ref. A failed push
    /// is classified by rereading both refs: the immutable spawn intent and
    /// initial child spine distinguish a joined transaction from corruption.
    pub fn atomic_spawn(
        &mut self,
        expected: &Oid,
        transition: Transition,
        child: &ChildRecord,
    ) -> Result<TryAppend, String> {
        if &self.head != expected {
            return Ok(TryAppend::HeadChanged(self.head.clone()));
        }
        let kind = transition.kind();
        let applied = apply(&mut self.store, Some(expected), &transition)?;
        if applied.ordinal.is_some() {
            return Err("subagent.spawn unexpectedly appended a transcript entry".to_string());
        }
        let signature = inherited_signature(&self.store, expected)?;
        let candidate = mint(
            &mut self.store,
            expected,
            &applied,
            transition.kind(),
            &signature,
        )?;
        let child_ref = session_protocol::v3::refs::head_ref(&child.id)?;
        let updates = [
            RefUpdate {
                refname: self.refname.clone(),
                expected: Some(expected.clone()),
                new: Some(candidate.clone()),
            },
            RefUpdate {
                refname: child_ref.clone(),
                expected: None,
                new: Some(child.initial_head.clone()),
            },
        ];
        let pushed = self.store.push(&updates);
        crate::timing::phase(&format!("push {}", kind.as_str()));
        if pushed.is_ok() {
            self.head = candidate.clone();
            self.fresh_after_append = true;
            return Ok(TryAppend::Appended(Appended {
                commit: candidate.clone(),
                head: candidate,
                ordinal: None,
            }));
        }

        let push_error = pushed.unwrap_err();
        let observed_parent = self.store.fetch_ref(&self.refname).map_err(|read_error| {
            format!(
                "atomic spawn push failed ({push_error}); rereading {} also failed: {read_error}",
                self.refname
            )
        })?;
        let observed_child = self.store.fetch_ref(&child_ref).map_err(|read_error| {
            format!(
                "atomic spawn push failed ({push_error}); rereading {child_ref} also failed: {read_error}"
            )
        })?;
        let Some(observed_parent) = observed_parent else {
            return Err(format!(
                "atomic spawn push failed ({push_error}); parent ref {} disappeared",
                self.refname
            ));
        };
        self.head = observed_parent.clone();
        self.fresh_after_append = false;
        let observed_record = self.session()?.child(&child.id)?;
        match (observed_record, observed_child) {
            (Some(record), Some(child_head)) => {
                if !same_spawn(&record, child) {
                    return Err(format!(
                        "corrupt subagent spawn {}: parent record disagrees with the durable spawn intent",
                        child.id
                    ));
                }
                if !parent_chain_contains(&self.store, &observed_parent, &candidate)? {
                    return Err(format!(
                        "corrupt subagent spawn {}: parent record is not descended from the reconstructed spawn commit {candidate}",
                        child.id
                    ));
                }
                if !parent_chain_contains(&self.store, &child_head, &child.initial_head)? {
                    return Err(format!(
                        "corrupt subagent spawn {}: child ref {child_ref} at {child_head} does not contain initial head {}",
                        child.id, child.initial_head
                    ));
                }
                Ok(TryAppend::Appended(Appended {
                    commit: candidate,
                    head: observed_parent,
                    ordinal: None,
                }))
            }
            (Some(_), None) => Err(format!(
                "corrupt subagent spawn {}: parent record exists but child ref {child_ref} is absent",
                child.id
            )),
            (None, Some(child_head)) => Err(format!(
                "corrupt subagent spawn {}: child ref {child_ref} exists at {child_head} without its parent record",
                child.id
            )),
            (None, None) => Ok(TryAppend::HeadChanged(observed_parent)),
        }
    }
}

fn server_url() -> Result<String, String> {
    let base =
        std::env::var("CAOS_SERVER_URL").map_err(|_| "CAOS_SERVER_URL not set".to_string())?;
    Ok(base.trim_end_matches('/').to_string())
}

fn server_has_object(object: &Oid) -> Result<bool, String> {
    let url = format!("{}/object/{object}", server_url()?);
    let response = minreq::head(&url)
        .with_timeout(30)
        .send()
        .map_err(|error| format!("HEAD {url}: {error}"))?;
    match response.status_code {
        200..=299 => Ok(true),
        404 => Ok(false),
        status => Err(format!("HEAD {url}: {status} {}", response.reason_phrase)),
    }
}

/// One object from the server's object API: what the store reads a missing
/// object with, in place of a git fetch of that object's whole closure.
fn fetch_single_object(oid: &Oid) -> Result<(String, Vec<u8>), String> {
    let url = format!("{}/object/{oid}", server_url()?);
    let response = minreq::get(&url)
        .with_timeout(30)
        .send()
        .map_err(|error| format!("GET {url}: {error}"))?;
    if !(200..=299).contains(&response.status_code) {
        return Err(format!(
            "GET {url}: {} {}",
            response.status_code, response.reason_phrase
        ));
    }
    let bytes = response.as_bytes();
    let header_end = bytes
        .iter()
        .position(|byte| *byte == 0)
        .ok_or_else(|| format!("GET {url}: no object header"))?;
    let kind = bytes[..header_end]
        .split(|byte| *byte == b' ')
        .next()
        .unwrap_or_default();
    Ok((
        String::from_utf8_lossy(kind).into_owned(),
        bytes[header_end + 1..].to_vec(),
    ))
}

fn require_server_object(commit: &Oid, object: &Oid) -> Result<(), String> {
    let base =
        std::env::var("CAOS_SERVER_URL").map_err(|_| "CAOS_SERVER_URL not set".to_string())?;
    let url = format!("{}/object/{object}", base.trim_end_matches('/'));
    let response = minreq::head(&url)
        .with_timeout(30)
        .send()
        .map_err(|error| format!("HEAD {url}: {error}"))?;
    match response.status_code {
        200..=299 => Ok(()),
        404 => Err(format!(
            "cannot publish commit {commit}: server is missing object {object}"
        )),
        status => Err(format!("HEAD {url}: {status} {}", response.reason_phrase)),
    }
}

impl<S: RefStore> State<S> {
    pub fn from_store(store: S, refname: String, head: Oid) -> Result<Self, String> {
        Ok(State {
            store,
            refname,
            head,
            fresh_after_append: false,
        })
    }

    pub fn head(&self) -> &Oid {
        &self.head
    }

    pub fn refname(&self) -> &str {
        &self.refname
    }

    pub fn store(&self) -> &S {
        &self.store
    }

    pub fn store_mut(&mut self) -> &mut S {
        &mut self.store
    }

    pub fn into_store(self) -> S {
        self.store
    }

    pub fn session(&self) -> Result<Session<'_>, String> {
        Session::open(&self.store, &self.head)
    }

    pub fn session_at(&self, head: &Oid) -> Result<Session<'_>, String> {
        Session::open(&self.store, head)
    }

    pub fn reload(&mut self) -> Result<Oid, String> {
        let head = self
            .store
            .fetch_ref_value(&self.refname)?
            .ok_or_else(|| format!("session ref {} disappeared", self.refname))?;
        self.head = head.clone();
        self.fresh_after_append = false;
        Ok(head)
    }

    pub fn take_fresh_after_append(&mut self) -> bool {
        std::mem::take(&mut self.fresh_after_append)
    }

    pub fn append(&mut self, transition: Transition) -> Result<Appended, String> {
        for _ in 0..MAX_APPEND_ATTEMPTS {
            let expected = self.head.clone();
            match self.try_append_at(&expected, transition.clone())? {
                TryAppend::Appended(appended) => return Ok(appended),
                TryAppend::HeadChanged(_) => {
                    if let Some(appended) = self.joined(&transition)? {
                        return Ok(appended);
                    }
                }
            }
        }
        Err("session kept changing while appending a transition".to_string())
    }

    pub fn try_append_at(
        &mut self,
        expected: &Oid,
        transition: Transition,
    ) -> Result<TryAppend, String> {
        self.try_append_many_at(expected, vec![transition])
    }

    pub fn try_append_pair_at(
        &mut self,
        expected: &Oid,
        first: Transition,
        second: Transition,
    ) -> Result<TryAppend, String> {
        self.try_append_many_at(expected, vec![first, second])
    }

    pub fn try_append_many_at(
        &mut self,
        expected: &Oid,
        transitions: Vec<Transition>,
    ) -> Result<TryAppend, String> {
        if &self.head != expected {
            return Ok(TryAppend::HeadChanged(self.head.clone()));
        }
        if transitions.is_empty() {
            return Err("an append needs a transition".into());
        }
        let mut candidate = expected.clone();
        let mut ordinal = None;
        let mut kinds = Vec::new();
        for transition in transitions {
            let parent = self.store.read_commit(&candidate).map_err(String::from)?;
            let transition = retarget_transcript_transition(&self.store, &parent.tree, transition)?;
            let applied = apply(&mut self.store, Some(&candidate), &transition)?;
            let signature = inherited_signature(&self.store, &candidate)?;
            candidate = mint(
                &mut self.store,
                &candidate,
                &applied,
                transition.kind(),
                &signature,
            )?;
            ordinal = ordinal.or(applied.ordinal);
            kinds.push(transition.kind().as_str());
        }
        let pushed = self
            .store
            .push_ref_value(&self.refname, Some(expected), Some(&candidate));
        crate::timing::phase(&format!("push {}", kinds.join("+")));
        self.finish_append(expected, candidate, ordinal, pushed)
    }

    // A failed response is ambiguous: the push may have landed, and another
    // writer may already have advanced past it. Single and paired appends use
    // the same reread, validation, and ancestry check before retrying.
    fn finish_append(
        &mut self,
        expected: &Oid,
        candidate: Oid,
        ordinal: Option<u64>,
        pushed: Result<(), String>,
    ) -> Result<TryAppend, String> {
        if pushed.is_ok() {
            self.head = candidate.clone();
            self.fresh_after_append = true;
            return Ok(TryAppend::Appended(Appended {
                commit: candidate.clone(),
                head: candidate,
                ordinal,
            }));
        }

        let push_error = pushed.unwrap_err();
        let observed = self
            .store
            .fetch_ref_value(&self.refname)
            .map_err(|read_error| {
                format!(
                    "pushing {} failed ({push_error}); rereading it also failed: {read_error}",
                    self.refname
                )
            })?
            .ok_or_else(|| format!("session ref {} disappeared", self.refname))?;
        self.head = observed.clone();
        self.fresh_after_append = false;
        if observed == candidate || parent_chain_contains(&self.store, &observed, &candidate)? {
            return Ok(TryAppend::Appended(Appended {
                commit: candidate,
                head: observed,
                ordinal,
            }));
        }
        if &observed != expected {
            Ok(TryAppend::HeadChanged(observed))
        } else {
            Err(push_error)
        }
    }

    fn joined(&self, transition: &Transition) -> Result<Option<Appended>, String> {
        let view = self.session()?;
        let ordinal = match transition_entry(transition) {
            Some(entry) => crate::message_ordinal(&view, &entry.message_id)?,
            None => None,
        };
        if let Some(ordinal) = ordinal {
            return Ok(Some(Appended {
                commit: self.head.clone(),
                head: self.head.clone(),
                ordinal: Some(ordinal),
            }));
        }
        let joined = match transition {
            Transition::AsyncStart { record } => {
                view.async_task(&record.task)?.as_ref() == Some(record)
            }
            Transition::ToolStart { record, payloads } => {
                let directory = paths::call_payload_dir(&record.id);
                view.tool(&record.id)?.as_ref()
                    == Some(record)
                    && payloads.iter().all(|(name, bytes)| {
                        view.payload(&format!("{directory}/{name}")).as_ref() == Ok(bytes)
                    })
            }
            Transition::ToolComplete { record, .. } => {
                view.tool(&record.id)?.as_ref()
                    == Some(record)
            }
            _ => false,
        };
        Ok(joined.then(|| Appended {
            commit: self.head.clone(),
            head: self.head.clone(),
            ordinal: None,
        }))
    }
}

fn same_spawn(observed: &ChildRecord, expected: &ChildRecord) -> bool {
    observed.id == expected.id
        && observed.initial_head == expected.initial_head
        && observed.request == expected.request
        && observed.relay == expected.relay
        && observed.spawn_intent == expected.spawn_intent
}

fn transition_entry(transition: &Transition) -> Option<&TranscriptEntry> {
    match transition {
        Transition::MessageAppend { entry, .. } => Some(entry),
        _ => None,
    }
}

fn retarget_transcript_transition(
    store: &dyn ObjectStore,
    parent_tree: &Oid,
    mut transition: Transition,
) -> Result<Transition, String> {
    let ordinal = Session::open_tree(store, parent_tree)?.transcript_len()?;
    if let Transition::MessageAppend { entry, payloads } = &mut transition {
        retarget_entry(entry, payloads, ordinal);
    }
    Ok(transition)
}

fn retarget_entry(entry: &mut TranscriptEntry, payloads: &[(String, Vec<u8>)], ordinal: u64) {
    let dir = paths::transcript_payload_dir(ordinal, &entry.message_id);
    for block in &mut entry.blocks {
        let target = match block {
            Block::Payload { path } => Some(path),
            Block::ToolUse { arguments, .. } => Some(arguments),
            Block::Text { .. } => None,
        };
        if let Some(target) = target {
            if let Some(name) = payloads
                .iter()
                .map(|(name, _)| name)
                .find(|name| target.rsplit('/').next() == Some(name.as_str()))
            {
                *target = format!("{dir}/{name}");
            }
        }
    }
}

fn parent_chain_contains(store: &dyn ObjectStore, tip: &Oid, needle: &Oid) -> Result<bool, String> {
    let mut current = tip.clone();
    for _ in 0..MAX_RECOVERY_WALK {
        if &current == needle {
            return Ok(true);
        }
        let info = store.read_commit(&current).map_err(String::from)?;
        let Some(parent) = info.parents.first() else {
            return Ok(false);
        };
        current = parent.clone();
    }
    Err(format!(
        "session recovery walk from {tip} exceeded {MAX_RECOVERY_WALK} commits"
    ))
}

#[cfg(test)]
mod tests {

    use session_protocol::v3::apply::{client_signature, mint};
    use session_protocol::v3::oid::ensure_genesis;
    use session_protocol::v3::{Identity, IdentityKind, MemoryStore};

    use super::*;

    struct RacingStore {
        objects: MemoryStore,
        head: Oid,
        race_once: bool,
        lost_ack: bool,
        pushes: usize,
    }

    session_protocol::delegate_object_store!(RacingStore, objects);

    impl RefStore for RacingStore {
        fn fetch_ref_value(&mut self, _refname: &str) -> Result<Option<Oid>, String> {
            Ok(Some(self.head.clone()))
        }

        fn push_ref_value(
            &mut self,
            _refname: &str,
            expected: Option<&Oid>,
            new: Option<&Oid>,
        ) -> Result<(), String> {
            self.pushes += 1;
            if self.race_once {
                self.race_once = false;
                let transition = Transition::MessageAppend {
                    entry: entry("22222222222222222222222222222222", "concurrent"),
                    payloads: Vec::new(),
                };
                self.head = append_object(&mut self.objects, &self.head, transition)?;
                return Err("simulated lost compare-and-swap".to_string());
            }
            if expected != Some(&self.head) {
                return Err("stale expected head".to_string());
            }
            self.head = new.cloned().ok_or("test ref deletion is unsupported")?;
            if self.lost_ack {
                self.head = append_object(
                    &mut self.objects,
                    &self.head,
                    Transition::TitleSet {
                        title: "concurrent title".to_string(),
                    },
                )?;
                return Err("simulated lost push acknowledgment".to_string());
            }
            Ok(())
        }
    }

    fn entry(message_id: &str, text: &str) -> TranscriptEntry {
        TranscriptEntry {
            message_id: message_id.to_string(),
            session: "session".to_string(),
            role: session_protocol::v3::Role::System,
            actor: "test".to_string(),
            model: None,
            blocks: vec![Block::Text {
                text: text.to_string(),
            }],
            proposal: None,
            source_tree_resolution: None,
        }
    }

    fn append_object(
        store: &mut dyn ObjectStore,
        parent: &Oid,
        transition: Transition,
    ) -> Result<Oid, String> {
        let applied = apply(store, Some(parent), &transition)?;
        let signature = inherited_signature(store, parent)?;
        mint(store, parent, &applied, transition.kind(), &signature)
    }

    fn root(store: &mut MemoryStore) -> Result<Oid, String> {
        let genesis = ensure_genesis(store)?;
        let transition = Transition::SessionRoot {
            identity: Identity {
                id: "session".to_string(),
                kind: IdentityKind::Root,
                owner: None,
            },
            title: "test".to_string(),
            content: None,
        };
        let applied = apply(store, None, &transition)?;
        mint(
            store,
            &genesis,
            &applied,
            transition.kind(),
            &client_signature("test", "test@example.invalid", 1),
        )
    }

    #[test]
    fn append_reapplies_after_a_lost_compare_and_swap() {
        let mut objects = MemoryStore::new();
        let root = root(&mut objects).unwrap();
        let store = RacingStore {
            objects,
            head: root.clone(),
            race_once: true,
            lost_ack: true,
            pushes: 0,
        };
        let mut state = State::from_store(
            store,
            "refs/caos/v4/sessions/session/head".to_string(),
            root,
        )
        .unwrap();

        state
            .append(Transition::MessageAppend {
                entry: entry("11111111111111111111111111111111", "requested"),
                payloads: Vec::new(),
            })
            .unwrap();

        let view = state.session().unwrap();
        assert_eq!(view.transcript_len().unwrap(), 2);
        assert_eq!(
            view.transcript_entry(0).unwrap().unwrap().1.blocks,
            entry("22222222222222222222222222222222", "concurrent").blocks
        );
        assert_eq!(
            view.transcript_entry(1).unwrap().unwrap().1.blocks,
            entry("11111111111111111111111111111111", "requested").blocks
        );
    }

    #[test]
    fn model_reply_racing_a_notification_is_discarded_then_committed_once() {
        let mut objects = MemoryStore::new();
        let root = root(&mut objects).unwrap();
        let store = RacingStore {
            objects,
            head: root.clone(),
            race_once: true,
            lost_ack: false,
            pushes: 0,
        };
        let mut state = State::from_store(
            store,
            "refs/caos/v4/sessions/session/head".to_string(),
            root.clone(),
        )
        .unwrap();
        let reply = |id| {
            let mut reply = entry(id, "parent done");
            reply.role = session_protocol::v3::Role::Assistant;
            Transition::MessageAppend {
                entry: reply,
                payloads: Vec::new(),
            }
        };
        // This is llm_round's single-attempt append, NOT append's automatic
        // rebase: a model must see the notification before answering again.
        assert!(matches!(
            state
                .try_append_at(&root, reply("11111111111111111111111111111111"))
                .unwrap(),
            TryAppend::HeadChanged(_)
        ));
        assert_eq!(state.session().unwrap().transcript_len().unwrap(), 1);
        let refreshed = state.head().clone();
        assert!(matches!(
            state
                .try_append_at(&refreshed, reply("33333333333333333333333333333333"))
                .unwrap(),
            TryAppend::Appended(_)
        ));
        let view = state.session().unwrap();
        assert_eq!(view.transcript_len().unwrap(), 2);
        let accepted = view.transcript_entry(1).unwrap().unwrap().1;
        assert_eq!(accepted.role, session_protocol::v3::Role::Assistant);
        assert_eq!(accepted.message_id, "33333333333333333333333333333333");
        assert_eq!(accepted.blocks, entry("unused", "parent done").blocks);
        assert_eq!(state.store().pushes, 2);
    }

    #[test]
    fn append_pair_mints_two_commits_with_one_push() {
        for lost_ack in [false, true] {
            let mut objects = MemoryStore::new();
            let root = root(&mut objects).unwrap();
            let store = RacingStore {
                objects,
                head: root.clone(),
                race_once: false,
                lost_ack,
                pushes: 0,
            };
            let mut state = State::from_store(
                store,
                "refs/caos/v4/sessions/session/head".to_string(),
                root.clone(),
            )
            .unwrap();

            let appended = state
                .try_append_pair_at(
                    &root,
                    Transition::MessageAppend {
                        entry: entry("11111111111111111111111111111111", "first"),
                        payloads: Vec::new(),
                    },
                    Transition::MessageAppend {
                        entry: entry("22222222222222222222222222222222", "second"),
                        payloads: Vec::new(),
                    },
                )
                .unwrap();
            let TryAppend::Appended(appended) = appended else {
                panic!("pair append lost an uncontended race");
            };

            assert_eq!(state.store().pushes, 1);
            assert_eq!(appended.head, *state.head());
            assert_eq!(appended.commit == *state.head(), !lost_ack);
            assert_eq!(appended.ordinal, Some(0));
            let info = state.store().read_commit(&appended.commit).unwrap();
            let first = info.parents.first().expect("terminal parent");
            assert_eq!(
                state.store().read_commit(first).unwrap().parents,
                vec![root]
            );
            assert_eq!(state.session().unwrap().transcript_len().unwrap(), 2);
            assert_eq!(state.take_fresh_after_append(), !lost_ack);
            assert!(!state.take_fresh_after_append());
        }
    }
}
