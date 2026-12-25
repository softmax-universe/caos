use super::events::Event;
use std::cell::{Ref, RefCell};
use std::collections::BTreeMap;

use super::kinds::Kind;
use super::oid::Oid;
use super::paths;
use super::records::{
    parse_title, AsyncRecord, CallRecord, ChildRecord, Identity, PublicationRecord,
    SourceTreeRecord, TranscriptEntry,
};
use super::tree::{Mode, ObjectStore, Snapshot, TreeEntry};

/// Latest records, reconstructed newest-first once for this immutable commit.
/// The context flag distinguishes this session's execution from inherited
/// results that remain readable in a fork's transcript.
#[derive(Default)]
struct Execution {
    tools: BTreeMap<String, CallRecord>,
    children: BTreeMap<String, (bool, ChildRecord)>,
    tasks: BTreeMap<Oid, AsyncRecord>,
    publications: BTreeMap<String, PublicationRecord>,
    publication_order: Vec<String>,
    payloads: BTreeMap<String, Vec<u8>>,
    fork_source: Option<Oid>,
}

/// How much of the spine has been read into `seen`, newest commit first.
/// `next` is the commit to read next: `None` once the root has been read.
struct Walk {
    seen: Execution,
    next: Option<Oid>,
    in_context: bool,
}

impl Walk {
    fn from(head: Option<Oid>) -> Walk {
        Walk {
            seen: Execution::default(),
            next: head,
            in_context: true,
        }
    }
}

pub struct Session<'s> {
    store: &'s dyn ObjectStore,
    walk: RefCell<Walk>,
    commit: Option<Oid>,
    parent: Option<Oid>,
    kind: Option<Kind>,
    tree: Oid,
    snapshot: Snapshot<'s>,
}

impl<'s> Session<'s> {
    pub fn open(store: &'s dyn ObjectStore, commit: &Oid) -> Result<Session<'s>, String> {
        let info = store.read_commit(commit).map_err(String::from)?;
        // The FIRST parent is the session's spine; a fork that merged a
        // content commit in carries that commit as a second parent.
        if info.parents.is_empty() {
            return Err(format!("session commit {commit} must have a parent"));
        }
        let mut session = Session {
            store,
            walk: RefCell::new(Walk::from(Some(commit.clone()))),
            commit: Some(commit.clone()),
            parent: info.parents.first().cloned(),
            kind: None,
            tree: info.tree.clone(),
            snapshot: Snapshot::new(store, info.tree),
        };
        // The format before the kind: a session of an older format names
        // kinds this build no longer has, and its format says why.
        session.require_format()?;
        session.kind = Some(Kind::parse_message(&info.message)?);
        Ok(session)
    }

    pub fn open_tree(store: &'s dyn ObjectStore, tree: &Oid) -> Result<Session<'s>, String> {
        let session = Session {
            store,
            walk: RefCell::new(Walk::from(None)),
            commit: None,
            parent: None,
            kind: None,
            tree: tree.clone(),
            snapshot: Snapshot::new(store, tree.clone()),
        };
        session.require_format()?;
        Ok(session)
    }

    pub(crate) fn current_events(&self) -> Result<Vec<Event>, String> {
        let head = self
            .commit
            .as_ref()
            .ok_or("execution history requires a commit")?;
        let info = self.store.read_commit(head).map_err(String::from)?;
        super::events::decode(&info.message).map(|(_, events)| events)
    }

    pub fn commit(&self) -> Option<&Oid> {
        self.commit.as_ref()
    }

    pub fn parent(&self) -> Option<&Oid> {
        self.parent.as_ref()
    }

    pub fn kind(&self) -> Option<Kind> {
        self.kind
    }

    pub fn tree(&self) -> &Oid {
        &self.tree
    }

    pub fn snapshot(&self) -> &Snapshot<'s> {
        &self.snapshot
    }

    pub fn identity(&self) -> Result<Identity, String> {
        if self.indexed()? {
            let mut value =
                super::canonical::parse_canonical(&self.required_blob(paths::IDENTITY)?)?;
            value["kind"] = serde_json::json!("root");
            if let Some(bytes) = self.optional_blob(paths::FORK_SOURCE)? {
                value["kind"] = serde_json::json!("fork");
                value["source"] = serde_json::json!(Oid::parse_line(&bytes, "fork source")?);
            }
            return Identity::from_value(&value);
        }
        let mut value = super::canonical::parse_canonical(&self.required_blob(paths::IDENTITY)?)?;
        value["kind"] = serde_json::json!("root");
        if let Some(source) = &self.execution()?.fork_source {
            value["kind"] = serde_json::json!("fork");
            value["source"] = serde_json::json!(source);
        }
        Identity::from_value(&value)
    }

    pub fn title(&self) -> Result<String, String> {
        parse_title(&self.required_blob(paths::TITLE)?)
    }

    pub fn source_tree_names(&self) -> Result<Vec<String>, String> {
        fn walk(view: &Session<'_>, dir: &str, names: &mut Vec<String>) -> Result<(), String> {
            for entry in view.snapshot.list(dir)? {
                if dir.is_empty() && entry.name == ".caos" {
                    continue;
                }
                let path = if dir.is_empty() {
                    entry.name
                } else {
                    format!("{dir}/{}", entry.name)
                };
                match entry.mode {
                    Mode::Commit => names.push(path),
                    Mode::Tree => walk(view, &path, names)?,
                    _ => {}
                }
            }
            Ok(())
        }
        let mut names = Vec::new();
        walk(self, "", &mut names)?;
        names.sort();
        Ok(names)
    }

    pub fn source_tree(&self, name: &str) -> Result<Option<SourceTreeRecord>, String> {
        paths::validate_source_tree_name(name)?;
        let Some(entry) = self.snapshot.entry(name)? else {
            return Ok(None);
        };
        if entry.mode != Mode::Commit {
            return Ok(None);
        }
        Ok(Some(SourceTreeRecord { commit: entry.oid }))
    }

    /// The first value at this path in the current session context.
    /// Read it from history only when a comparison or harvest needs a base.
    pub fn reference_start(&self, name: &str) -> Result<Oid, String> {
        paths::validate_source_tree_name(name)?;
        let mut initial = self
            .snapshot
            .entry(name)?
            .filter(|entry| entry.mode == Mode::Commit)
            .ok_or_else(|| format!("no code reference {name:?}"))?
            .oid;
        let mut current = self.commit.clone();
        while let Some(head) = current {
            let info = self.store.read_commit(&head).map_err(String::from)?;
            let entry = Snapshot::new(self.store, info.tree).entry(name)?;
            match entry {
                Some(entry) if entry.mode == Mode::Commit => initial = entry.oid,
                _ => break,
            }
            if matches!(
                Kind::parse_message(&info.message)?,
                Kind::SessionRoot | Kind::SessionFork
            ) {
                break;
            }
            current = info.parents.first().cloned();
        }
        Ok(initial)
    }

    pub fn previous_reference(&self, name: &str) -> Result<Option<(String, Oid)>, String> {
        let (dir, leaf) = name.rsplit_once('/').unwrap_or(("", name));
        let mut previous = None;
        for entry in self.snapshot.list(dir)? {
            if entry.mode != Mode::Commit {
                continue;
            }
            if entry.name == leaf {
                return Ok(previous);
            }
            {
                let path = if dir.is_empty() {
                    entry.name
                } else {
                    format!("{dir}/{}", entry.name)
                };
                previous = Some((path, entry.oid));
            }
        }
        Ok(None)
    }

    pub fn source_trees(&self) -> Result<BTreeMap<String, SourceTreeRecord>, String> {
        self.source_tree_names()?
            .into_iter()
            .map(|name| {
                self.source_tree(&name)?
                    .map(|record| (name.clone(), record))
                    .ok_or_else(|| format!("source tree {name:?} disappeared"))
            })
            .collect()
    }

    /// Read one more commit of the spine into what has been seen.
    fn step(&self) -> Result<(), String> {
        let mut walk = self.walk.borrow_mut();
        let Some(head) = walk.next.clone() else {
            return Ok(());
        };
        let info = self.store.read_commit(&head).map_err(String::from)?;
        let (kind, events) = super::events::decode(&info.message)?;
        let in_context = walk.in_context;
        let seen = &mut walk.seen;
        for event in events.into_iter().rev() {
            match event {
                Event::Tool(record) => {
                    seen.tools.entry(record.id.clone()).or_insert(record);
                }
                Event::Child(record) => {
                    seen.children
                        .entry(record.id.clone())
                        .or_insert((in_context, record));
                }
                Event::Async(record) if in_context => {
                    seen.tasks.entry(record.task.clone()).or_insert(record);
                }
                Event::Publication(record) if in_context => {
                    if kind == Kind::PublicationPending {
                        seen.publication_order.push(record.id.clone());
                    }
                    seen.publications.entry(record.id.clone()).or_insert(record);
                }
                Event::Payload { path, bytes } => {
                    seen.payloads.entry(path).or_insert(bytes);
                }
                _ => {}
            }
        }
        if kind == Kind::SessionFork && in_context {
            walk.seen.fork_source = Some(info.parents.first().ok_or("fork has no source")?.clone());
            walk.in_context = false;
        }
        walk.next = match kind {
            Kind::SessionRoot => None,
            _ => info.parents.first().cloned(),
        };
        Ok(())
    }

    /// Read the spine, newest commit first, until `enough` says that what has
    /// been seen answers the question, or there is no more of it. The newest
    /// record of anything is the first one met, so a question about one thing
    /// stops at it; only a question about everything reads to the root.
    fn walk_until(
        &self,
        enough: impl Fn(&Execution) -> bool,
    ) -> Result<Ref<'_, Execution>, String> {
        loop {
            {
                let walk = self.walk.borrow();
                if walk.next.is_none() || enough(&walk.seen) {
                    break;
                }
            }
            self.step()?;
        }
        Ok(Ref::map(self.walk.borrow(), |walk| &walk.seen))
    }

    /// The whole of it: every commit of the session, read once. What a v8
    /// session asks of its tree instead (`indexed`).
    fn execution(&self) -> Result<Ref<'_, Execution>, String> {
        self.walk_until(|_| false)
    }

    /// The record of the call with this id, in this session or inherited by
    /// a fork. A call id is unique within a session.
    pub fn tool(&self, id: &str) -> Result<Option<CallRecord>, String> {
        if self.indexed()? {
            return self.record(&paths::call_record_path(id), CallRecord::parse);
        }
        if let Some(record) = self
            .walk_until(|seen| seen.tools.contains_key(id))?
            .tools
            .get(id)
        {
            return Ok(Some(record.clone()));
        }
        Ok(self.execution()?.tools.get(id).cloned())
    }

    /// Every call record, by id.
    pub fn tools(&self) -> Result<Vec<CallRecord>, String> {
        if self.indexed()? {
            let mut records = Vec::new();
            for outer in self.list_optional(paths::CALL_RECORDS_DIR)? {
                let outer = format!("{}/{}", paths::CALL_RECORDS_DIR, outer.name);
                for inner in self.list_optional(&outer)? {
                    let inner = format!("{outer}/{}", inner.name);
                    records.extend(self.records(&inner, CallRecord::parse)?);
                }
            }
            records.sort_by(|left, right| left.id.cmp(&right.id));
            return Ok(records);
        }
        Ok(self.execution()?.tools.values().cloned().collect())
    }

    pub fn transcript_len(&self) -> Result<u64, String> {
        let index = self.transcript_index()?;
        Ok(index
            .last_key_value()
            .map(|(ordinal, _)| ordinal + 1)
            .unwrap_or(0))
    }

    pub fn transcript_entry(
        &self,
        ordinal: u64,
    ) -> Result<Option<(String, TranscriptEntry)>, String> {
        let index = self.transcript_index()?;
        index
            .get(&ordinal)
            .map(|(id, path)| self.read_transcript_entry(path, id))
            .transpose()
    }

    /// The transcript by name alone: each entry's ordinal and the id of its
    /// message, oldest first. An entry's file is named for both, so this is
    /// one listing and reads no entry. A caller that asks which message is
    /// where, or whether one exists, has no reason to read them all.
    pub fn transcript_ids(&self) -> Result<Vec<(u64, String)>, String> {
        let index = self.transcript_index()?;
        Ok(index
            .into_iter()
            .map(|(ordinal, (message_id, _))| (ordinal, message_id))
            .collect())
    }

    /// Where the message `message_id` is in the transcript, by name alone.
    pub fn transcript_ordinal(&self, message_id: &str) -> Result<Option<u64>, String> {
        Ok(self
            .transcript_ids()?
            .into_iter()
            .find(|(_, id)| id == message_id)
            .map(|(ordinal, _)| ordinal))
    }

    /// Where the payloads of the entry at `ordinal` are: beside it, in
    /// whichever layout it was written. `None` when there is no such entry.
    pub fn transcript_payload_dir(&self, ordinal: u64) -> Result<Option<String>, String> {
        self.transcript_index()?
            .get(&ordinal)
            .map(|(_, path)| paths::payload_dir_of(path))
            .transpose()
    }

    /// Where a message appended to this session as `message_id` will keep its
    /// payloads: what its entry's payload paths must name.
    pub fn next_payload_dir(&self, message_id: &str) -> Result<String, String> {
        Ok(paths::transcript_payload_dir(
            self.format()?,
            self.transcript_len()?,
            message_id,
        ))
    }

    /// Every transcript entry by ordinal: its message id and its path. Read
    /// from the names alone, in either layout (`paths::transcript_entry_path`):
    /// the entries directly in the transcript directory, and those in its
    /// buckets. A v9 fork of a v8 session has both. Other directories hold
    /// payloads.
    fn transcript_index(&self) -> Result<BTreeMap<u64, (String, String)>, String> {
        let mut index = BTreeMap::new();
        let mut add = |path: String| -> Result<(), String> {
            let (ordinal, message_id) = paths::parse_transcript_entry_path(&path)?;
            if index.insert(ordinal, (message_id, path)).is_some() {
                return Err(format!("multiple transcript entries for ordinal {ordinal}"));
            }
            Ok(())
        };
        for entry in self.list_optional(paths::TRANSCRIPT_DIR)? {
            let path = format!("{}/{}", paths::TRANSCRIPT_DIR, entry.name);
            if entry.mode != Mode::Tree {
                add(path)?;
            } else if paths::is_transcript_bucket(&entry.name) {
                for inner in self.list_optional(&path)? {
                    if inner.mode != Mode::Tree {
                        add(format!("{path}/{}", inner.name))?;
                    }
                }
            }
        }
        Ok(index)
    }

    fn read_transcript_entry(
        &self,
        path: &str,
        message_id: &str,
    ) -> Result<(String, TranscriptEntry), String> {
        let entry = TranscriptEntry::parse(&self.required_blob(path)?)?;
        if entry.message_id != message_id {
            return Err(format!(
                "transcript entry {path:?} has mismatched message_id"
            ));
        }
        Ok((message_id.to_string(), entry))
    }

    pub fn transcript(
        &self,
        from: u64,
        to: u64,
    ) -> Result<Vec<(u64, String, TranscriptEntry)>, String> {
        if from > to {
            return Err("invalid transcript range".into());
        }
        let index = self.transcript_index()?;
        (from..to)
            .map(|ordinal| {
                let (id, path) = index
                    .get(&ordinal)
                    .ok_or_else(|| format!("missing transcript ordinal {ordinal}"))?;
                let (id, entry) = self.read_transcript_entry(path, id)?;
                Ok((ordinal, id, entry))
            })
            .collect()
    }

    pub fn payload(&self, path: &str) -> Result<Vec<u8>, String> {
        paths::validate_tree_path(path)?;
        // The tree first, which is a lookup. A payload is in the tree or in an
        // event, never both (`apply` refuses a call payload at a path the tree
        // has), and one in an event is found by reading back to it: a call just
        // made is a commit or two behind the head.
        if let Some(bytes) = self.snapshot.read(path)? {
            return Ok(bytes);
        }
        if let Some(bytes) = self
            .walk_until(|seen| seen.payloads.contains_key(path))?
            .payloads
            .get(path)
        {
            return Ok(bytes.clone());
        }
        paths::validate_tree_path(path)?;
        if let Some(bytes) = self.execution()?.payloads.get(path) {
            return Ok(bytes.clone());
        }
        self.snapshot
            .read(path)?
            .ok_or_else(|| format!("required path {path} is absent"))
    }

    pub fn async_task(&self, task: &Oid) -> Result<Option<AsyncRecord>, String> {
        if self.indexed()? {
            return self.record(&paths::task_record_path(task), AsyncRecord::parse);
        }
        Ok(self.execution()?.tasks.get(task).cloned())
    }

    pub fn async_tasks(&self) -> Result<Vec<AsyncRecord>, String> {
        if self.indexed()? {
            return self.records(paths::TASK_RECORDS_DIR, AsyncRecord::parse);
        }
        Ok(self.execution()?.tasks.values().cloned().collect())
    }

    pub fn child(&self, id: &str) -> Result<Option<ChildRecord>, String> {
        if self.indexed()? {
            for dir in [paths::CHILD_RECORDS_DIR, paths::INHERITED_CHILD_RECORDS_DIR] {
                let path = paths::child_record_path(dir, id);
                if let Some(record) = self.record(&path, ChildRecord::parse)? {
                    return Ok(Some(record));
                }
            }
            return Ok(None);
        }
        Ok(self.execution()?.children.get(id).map(|(_, r)| r.clone()))
    }

    pub fn children(&self) -> Result<Vec<ChildRecord>, String> {
        if self.indexed()? {
            return self.records(paths::CHILD_RECORDS_DIR, ChildRecord::parse);
        }
        Ok(self
            .execution()?
            .children
            .values()
            .filter(|(context, _)| *context)
            .map(|(_, r)| r.clone())
            .collect())
    }

    pub fn tasks(&self) -> Result<Vec<super::TaskRecord>, String> {
        Ok(self
            .async_tasks()?
            .into_iter()
            .map(super::TaskRecord::Computation)
            .chain(self.children()?.into_iter().map(super::TaskRecord::Session))
            .collect())
    }

    pub fn task(&self, computation: &Oid) -> Result<Option<super::TaskRecord>, String> {
        if let Some(task) = self.async_task(computation)? {
            return Ok(Some(super::TaskRecord::Computation(task)));
        }
        Ok(self
            .children()?
            .into_iter()
            .find(|child| &child.relay == computation)
            .map(super::TaskRecord::Session))
    }

    pub fn publication(&self, id: &str) -> Result<Option<PublicationRecord>, String> {
        if self.indexed()? {
            return match self.publication_record_path(id)? {
                Some(path) => self.record(&path, PublicationRecord::parse),
                None => Ok(None),
            };
        }
        Ok(self.execution()?.publications.get(id).cloned())
    }

    pub fn publications(&self) -> Result<Vec<PublicationRecord>, String> {
        if self.indexed()? {
            let mut records =
                self.records(paths::PUBLICATION_RECORDS_DIR, PublicationRecord::parse)?;
            records.sort_by(|left, right| left.id.cmp(&right.id));
            return Ok(records);
        }
        Ok(self.execution()?.publications.values().cloned().collect())
    }

    /// Latest publication states, newest creation first within this context.
    pub fn publications_by_creation(&self) -> Result<Vec<PublicationRecord>, String> {
        if self.indexed()? {
            let mut records =
                self.records(paths::PUBLICATION_RECORDS_DIR, PublicationRecord::parse)?;
            records.reverse();
            return Ok(records);
        }
        let execution = self.execution()?;
        if execution.publication_order.len() != execution.publications.len() {
            return Err(
                "publication records do not have unique publication.pending commits".into(),
            );
        }
        Ok(execution
            .publication_order
            .iter()
            .map(|id| execution.publications[id].clone())
            .collect())
    }

    pub fn file(&self, relative: &str) -> Result<Option<Vec<u8>>, String> {
        paths::validate_tree_path(relative)?;
        self.snapshot.read(&paths::files_path(relative))
    }

    /// Whether this session keeps the latest record of every call, task,
    /// subagent and publication in its tree (`paths::RECORDS_DIR`), so that
    /// reading one does not read the session's history. A v8 or v9 session
    /// does.
    pub fn indexed(&self) -> Result<bool, String> {
        Ok(self.format()? >= paths::Format::V8)
    }

    fn record<T>(
        &self,
        path: &str,
        parse: fn(&[u8]) -> Result<T, String>,
    ) -> Result<Option<T>, String> {
        self.optional_blob(path)?
            .map(|bytes| parse(&bytes).map_err(|error| format!("record {path}: {error}")))
            .transpose()
    }

    /// The records in one directory, in the order of their names.
    fn records<T>(
        &self,
        dir: &str,
        parse: fn(&[u8]) -> Result<T, String>,
    ) -> Result<Vec<T>, String> {
        let mut records = Vec::new();
        for entry in self.list_optional(dir)? {
            records.extend(self.record(&format!("{dir}/{}", entry.name), parse)?);
        }
        Ok(records)
    }

    /// Where an indexed session keeps this publication's record, if it has one.
    pub(crate) fn publication_record_path(&self, id: &str) -> Result<Option<String>, String> {
        let suffix = format!("-{id}.json");
        Ok(self
            .list_optional(paths::PUBLICATION_RECORDS_DIR)?
            .into_iter()
            .find(|entry| entry.name.len() == 12 + suffix.len() && entry.name.ends_with(&suffix))
            .map(|entry| format!("{}/{}", paths::PUBLICATION_RECORDS_DIR, entry.name)))
    }

    pub(crate) fn publication_count(&self) -> Result<u64, String> {
        Ok(self.list_optional(paths::PUBLICATION_RECORDS_DIR)?.len() as u64)
    }

    /// Every subagent this session can name: its own, and those of the
    /// sessions it was forked from.
    pub(crate) fn all_children(&self) -> Result<Vec<ChildRecord>, String> {
        if self.indexed()? {
            let mut children = self.records(paths::CHILD_RECORDS_DIR, ChildRecord::parse)?;
            children.extend(self.records(paths::INHERITED_CHILD_RECORDS_DIR, ChildRecord::parse)?);
            return Ok(children);
        }
        Ok(self
            .execution()?
            .children
            .values()
            .map(|(_, record)| record.clone())
            .collect())
    }

    fn require_format(&self) -> Result<(), String> {
        self.format().map(|_| ())
    }

    /// v7, or v6 for a session recorded before the rename.
    pub fn format(&self) -> Result<paths::Format, String> {
        paths::parse_format(&self.required_blob(paths::FORMAT)?)
    }

    fn optional_blob(&self, path: &str) -> Result<Option<Vec<u8>>, String> {
        match self.snapshot.entry(path)? {
            None => Ok(None),
            Some(entry) if entry.mode == Mode::Blob => self
                .snapshot
                .blob(&entry.oid)
                .map(Some)
                .map_err(|error| format!("reading {path}: {error}")),
            Some(_) => Err(format!("path {path} is not a mode 100644 blob")),
        }
    }

    fn required_blob(&self, path: &str) -> Result<Vec<u8>, String> {
        self.optional_blob(path)?
            .ok_or_else(|| format!("required path {path} is absent"))
    }

    fn list_optional(&self, dir: &str) -> Result<Vec<TreeEntry>, String> {
        match self.snapshot.entry(dir)? {
            None => Ok(Vec::new()),
            Some(entry) if entry.mode == Mode::Tree => self.snapshot.list(dir),
            Some(_) => Err(format!("path {dir} is not a directory")),
        }
    }
}
