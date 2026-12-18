//! An `ObjectStore` over the `caos` command: objects are read with
//! `caos cat-object` and written with `caos put-object`, both straight against
//! the server. There is no repository behind it, not even a temporary one, so
//! opening a session costs the objects the caller reads, not the session's
//! whole history.
//!
//! This is deliberately not a `CodeOps`: merging, merge bases and the like need
//! git, and a caller that needs them builds its own `GitStore`.
//!
//! A caller about to make several objects and then move a ref to the last can
//! have them held back ([`CasStore::defer_writes`]) and sent together
//! ([`CasStore::publish_deferred`]): a commit and its new tree in two commands
//! (`caos put --over` and `caos put-commit`), whatever the depth of the
//! change, in place of one `put-object` for every object on its path.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::process::{Command, Output};
use std::rc::Rc;
use std::sync::atomic::{AtomicU64, Ordering};

use super::oid::{object_id, ObjectKind, Oid};
use super::refs::{legacy_ref, RefUpdate};
use super::tree::{
    encode_commit_bytes, encode_tree_bytes, is_canonical_tree_order, parse_commit_bytes,
    parse_tree_bytes, CommitInfo, Mode, ObjectStore, StoreError, TreeEntry,
};

/// The empty tree, which `caos put --over` takes as a base without the
/// server holding it.
const EMPTY_TREE: &str = "4b825dc642cb6eb9a060e54bf8d69288fbee4904";

/// Objects written while writes are deferred: not on the server yet.
type Held = HashMap<Oid, (ObjectKind, Vec<u8>)>;

static SCRATCH_FILES: AtomicU64 = AtomicU64::new(0);

/// How many `caos` commands the stores of this process have run: an object
/// read that missed the cache, an object written, a ref read or moved. Each
/// is a process and a round trip to the server, so this is the cost of a step
/// that the length of its session must not make grow.
static COMMANDS: AtomicU64 = AtomicU64::new(0);

/// See [`COMMANDS`]. Perf data: for a report, never for a decision.
pub fn commands_run() -> u64 {
    COMMANDS.load(Ordering::Relaxed)
}

/// Runs `caos` with these arguments. The store's only contact with the outside.
type Runner = Box<dyn Fn(&[String]) -> std::io::Result<Output>>;

/// The most a [`Cache`] holds before it starts again from nothing.
const CACHE_BYTES: usize = 256 << 20;

/// Objects by name: kind and content. An object is named by the hash of its
/// content and is checked against that name before it is kept, so an entry can
/// never be stale or wrong for its name, whoever asked for it first.
#[derive(Default)]
struct Cache {
    objects: HashMap<Oid, (ObjectKind, Vec<u8>)>,
    bytes: usize,
}

impl Cache {
    fn insert(&mut self, oid: Oid, kind: ObjectKind, content: Vec<u8>) {
        if self.bytes + content.len() > CACHE_BYTES {
            self.objects.clear();
            self.bytes = 0;
        }
        self.bytes += content.len();
        if let Some((_, replaced)) = self.objects.insert(oid, (kind, content)) {
            self.bytes -= replaced.len();
        }
    }
}

/// One [`CasStore::publish_deferred`]: what was held back, and which of it the
/// server has been sent so far.
struct Publication<'a> {
    held: &'a Held,
    sent: HashSet<Oid>,
}

impl Publication<'_> {
    fn unsent(&self, oid: &Oid) -> bool {
        self.held.contains_key(oid) && !self.sent.contains(oid)
    }
}

thread_local! {
    /// The objects every [`CasStore::new`] of this thread shares. A worker that
    /// stays for its session's next step (a resident llm-step) opens a new
    /// store for each, and what the last step read of the session is most of
    /// what this one will ask for.
    static SHARED: Rc<RefCell<Cache>> = Rc::default();
}

pub struct CasStore {
    run: Runner,
    program: String,
    /// Objects already read or written: through this store, or, for a store
    /// made by [`CasStore::new`], through any of its thread.
    cache: Rc<RefCell<Cache>>,
    /// Session refs read under their pre-rename name because the v4 ref did
    /// not exist yet (`refs::legacy_ref`), with the value read. A move whose
    /// expectation is that value expects the v4 ref to be ABSENT instead: it
    /// is the write that creates it.
    legacy_reads: RefCell<HashMap<String, Oid>>,
    /// While writes are deferred, the objects written since: kept here, not in
    /// the cache, so that a cache that starts again cannot lose them, and so
    /// that what is never published leaves no trace.
    deferred: RefCell<Option<Held>>,
}

impl Default for CasStore {
    fn default() -> Self {
        CasStore::new()
    }
}

impl CasStore {
    /// A store over `caos`, sharing the objects this thread's other stores
    /// have read or written.
    pub fn new() -> CasStore {
        let mut store = CasStore::with_program("caos");
        store.cache = SHARED.with(Rc::clone);
        store
    }

    /// A store that runs `program` instead of `caos` from the PATH.
    pub fn with_program(program: &str) -> CasStore {
        let command = program.to_string();
        CasStore::with_runner(
            program,
            Box::new(move |args| Command::new(&command).args(args).output()),
        )
    }

    fn with_runner(program: &str, run: Runner) -> CasStore {
        CasStore {
            run,
            program: program.to_string(),
            cache: Rc::default(),
            legacy_reads: RefCell::new(HashMap::new()),
            deferred: RefCell::new(None),
        }
    }

    /// Every command goes through here, so that it is counted.
    fn caos(&self, args: &[String]) -> std::io::Result<Output> {
        COMMANDS.fetch_add(1, Ordering::Relaxed);
        let run = &self.run;
        run(args)
    }

    /// Whether the object is here without asking the server: read or written
    /// already, or held back.
    fn holds(&self, oid: &Oid) -> bool {
        self.cache.borrow().objects.contains_key(oid)
            || self
                .deferred
                .borrow()
                .as_ref()
                .is_some_and(|held| held.contains_key(oid))
    }

    fn fetch(&self, oid: &Oid) -> Result<(ObjectKind, Vec<u8>), StoreError> {
        if let Some(held) = self.deferred.borrow().as_ref() {
            if let Some((kind, bytes)) = held.get(oid) {
                return Ok((*kind, bytes.clone()));
            }
        }
        if let Some((kind, bytes)) = self.cache.borrow().objects.get(oid) {
            return Ok((*kind, bytes.clone()));
        }
        let output = self
            .caos(&["cat-object".to_string(), oid.to_string()])
            .map_err(|e| StoreError::Other(format!("running {}: {e}", self.program)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(if looks_missing(&stderr) {
                StoreError::Missing(oid.clone())
            } else {
                StoreError::Other(format!("caos cat-object {oid}: {}", stderr.trim()))
            });
        }
        let (kind, content) = parse_cat_object(oid, &output.stdout)?;
        self.cache
            .borrow_mut()
            .insert(oid.clone(), kind, content.clone());
        Ok((kind, content))
    }

    fn read_as(&self, oid: &Oid, want: ObjectKind) -> Result<Vec<u8>, StoreError> {
        let (kind, content) = self.fetch(oid)?;
        if kind != want {
            return Err(StoreError::WrongType {
                oid: oid.clone(),
                expected: want.as_str(),
            });
        }
        Ok(content)
    }

    fn store(&mut self, kind: ObjectKind, bytes: &[u8]) -> Result<Oid, StoreError> {
        let oid = object_id(kind, bytes);
        if self.holds(&oid) {
            return Ok(oid);
        }
        if let Some(held) = self.deferred.borrow_mut().as_mut() {
            held.insert(oid.clone(), (kind, bytes.to_vec()));
            return Ok(oid);
        }
        self.post(kind, bytes, &oid).map_err(StoreError::Other)?;
        self.cache
            .borrow_mut()
            .insert(oid.clone(), kind, bytes.to_vec());
        Ok(oid)
    }

    /// `caos put-object`: one object, whose parts the server must have.
    fn post(&self, kind: ObjectKind, bytes: &[u8], oid: &Oid) -> Result<(), String> {
        let file = scratch_file(bytes, false)?;
        let args = [
            "put-object".to_string(),
            kind.as_str().to_string(),
            file.display().to_string(),
        ];
        let stored = self.run_for_hash(&args, oid);
        let _ = std::fs::remove_file(&file);
        stored
    }

    /// Run a command that stores `oid` and prints its hash, and check that it
    /// did.
    fn run_for_hash(&self, args: &[String], oid: &Oid) -> Result<(), String> {
        let output = self
            .caos(args)
            .map_err(|e| format!("running {}: {e}", self.program))?;
        let what = format!("caos {}", args[0]);
        if !output.status.success() {
            return Err(format!(
                "{what}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let printed = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if printed != oid.as_str() {
            return Err(format!("{what} stored {printed}, expected {oid}"));
        }
        Ok(())
    }

    /// Hold back the objects written from here on, until
    /// [`CasStore::publish_deferred`]: they are read back from here, and
    /// nothing outside this store can see them. For the few objects between a
    /// ref's read and its move, which only that move publishes.
    pub fn defer_writes(&self) {
        let mut deferred = self.deferred.borrow_mut();
        if deferred.is_none() {
            *deferred = Some(Held::new());
        }
    }

    /// Send the server what `heads` (commits) need of the objects held back,
    /// and stop holding writes back. What none of them needs is dropped, as
    /// if never written: with no heads, everything held back is. Each new
    /// commit costs two commands, its tree laid over its first parent's
    /// (`caos put --over`) and the commit itself (`caos put-commit`).
    pub fn publish_deferred(&self, heads: &[Oid]) -> Result<(), String> {
        let Some(held) = self.deferred.borrow_mut().take() else {
            return Ok(());
        };
        let mut publication = Publication {
            held: &held,
            sent: HashSet::new(),
        };
        let result = heads
            .iter()
            .try_for_each(|head| self.send_commit(&mut publication, head));
        let mut cache = self.cache.borrow_mut();
        for oid in publication.sent {
            if let Some((kind, bytes)) = held.get(&oid) {
                cache.insert(oid.clone(), *kind, bytes.clone());
            }
        }
        result
    }

    /// A held-back object, or one the server has.
    fn object_in(
        &self,
        publication: &Publication,
        oid: &Oid,
        want: ObjectKind,
    ) -> Result<Vec<u8>, String> {
        let (kind, bytes) = match publication.held.get(oid) {
            Some(held) => held.clone(),
            None => self.fetch(oid).map_err(String::from)?,
        };
        if kind != want {
            return Err(format!(
                "{oid} is a {}, not a {}",
                kind.as_str(),
                want.as_str()
            ));
        }
        Ok(bytes)
    }

    fn tree_in(&self, publication: &Publication, oid: &Oid) -> Result<Vec<TreeEntry>, String> {
        let bytes = self.object_in(publication, oid, ObjectKind::Tree)?;
        parse_tree_bytes(oid, &bytes).map_err(String::from)
    }

    fn commit_in(&self, publication: &Publication, oid: &Oid) -> Result<CommitInfo, String> {
        let bytes = self.object_in(publication, oid, ObjectKind::Commit)?;
        parse_commit_bytes(oid, &bytes).map_err(String::from)
    }

    /// A held-back commit, after its parents: its tree over its first
    /// parent's, then the commit, byte for byte as it was written.
    fn send_commit(&self, publication: &mut Publication, oid: &Oid) -> Result<(), String> {
        if !publication.unsent(oid) {
            return Ok(());
        }
        let commit = self.commit_in(publication, oid)?;
        for parent in &commit.parents {
            self.send_commit(publication, parent)?;
        }
        let base = match commit.parents.first() {
            Some(parent) => Some(self.commit_in(publication, parent)?.tree),
            None => None,
        };
        self.send_tree(publication, base.as_ref(), &commit.tree)?;
        let bytes = self.object_in(publication, oid, ObjectKind::Commit)?;
        let file = scratch_file(&bytes, false)?;
        let args = [
            "put-commit".to_string(),
            file.display().to_string(),
            scratch_cas_path("commit"),
        ];
        let sent = self.run_for_hash(&args, oid);
        let _ = std::fs::remove_file(&file);
        sent?;
        publication.sent.insert(oid.clone());
        Ok(())
    }

    /// A held-back tree, as the changes that make it from `base` (a tree the
    /// server has; none for the empty tree), in one `caos put --over`.
    fn send_tree(
        &self,
        publication: &mut Publication,
        base: Option<&Oid>,
        tree: &Oid,
    ) -> Result<(), String> {
        if !publication.unsent(tree) {
            return Ok(());
        }
        let over = base.map_or(EMPTY_TREE.to_string(), Oid::to_string);
        let mut args = vec![
            "put".to_string(),
            format!("--over={over}"),
            scratch_cas_path("tree"),
        ];
        let mut files = Vec::new();
        let mut covered = Vec::new();
        let changed = self.tree_changes(
            publication,
            base,
            tree,
            "",
            &mut args,
            &mut files,
            &mut covered,
        );
        let sent = changed.and_then(|()| {
            if args.len() == 3 {
                // No change from the base: the empty tree, which is no change
                // from nothing. Nothing to lay over, so as it is.
                let bytes = self.object_in(publication, tree, ObjectKind::Tree)?;
                self.post(ObjectKind::Tree, &bytes, tree)
            } else {
                self.run_for_hash(&args, tree)
            }
        });
        for file in files {
            let _ = std::fs::remove_file(file);
        }
        sent?;
        publication.sent.extend(covered);
        Ok(())
    }

    /// The `<path> <source>` pairs of `caos put --over` that make `new` from
    /// `old` under `prefix`, onto `args`. Held-back trees on the way are
    /// walked into and held-back blobs written to `files`; both go on
    /// `covered`, sent once the command is. Anything else is named by hash.
    #[allow(clippy::too_many_arguments)]
    fn tree_changes(
        &self,
        publication: &mut Publication,
        old: Option<&Oid>,
        new: &Oid,
        prefix: &str,
        args: &mut Vec<String>,
        files: &mut Vec<PathBuf>,
        covered: &mut Vec<Oid>,
    ) -> Result<(), String> {
        covered.push(new.clone());
        // The empty tree is read as what it is: the server need not hold it.
        let old = old.filter(|old| old.as_str() != EMPTY_TREE);
        let before: HashMap<String, TreeEntry> = match old {
            Some(old) => self
                .tree_in(publication, old)?
                .into_iter()
                .map(|entry| (entry.name.clone(), entry))
                .collect(),
            None => HashMap::new(),
        };
        let after = self.tree_in(publication, new)?;
        for entry in &after {
            let path = format!("{prefix}{}", entry.name);
            let was = before.get(&entry.name);
            if was.is_some_and(|was| was.oid == entry.oid && was.mode == entry.mode) {
                continue;
            }
            let by_hash = |kind: &str| format!("--object={kind}:{}", entry.oid);
            let source = if !publication.unsent(&entry.oid) {
                by_hash(entry_kind(entry.mode))
            } else {
                match entry.mode {
                    Mode::Tree => match was {
                        Some(was) if was.mode == Mode::Tree => {
                            let under = format!("{path}/");
                            self.tree_changes(
                                publication,
                                Some(&was.oid),
                                &entry.oid,
                                &under,
                                args,
                                files,
                                covered,
                            )?;
                            continue;
                        }
                        None if entry.oid.as_str() != EMPTY_TREE => {
                            let under = format!("{path}/");
                            self.tree_changes(
                                publication,
                                None,
                                &entry.oid,
                                &under,
                                args,
                                files,
                                covered,
                            )?;
                            continue;
                        }
                        // In place of a file, nothing can go under it in the
                        // same command, and an empty tree has nothing to lay:
                        // the tree on its own, then by its hash.
                        _ => {
                            self.send_tree(publication, None, &entry.oid)?;
                            by_hash("tree")
                        }
                    },
                    Mode::Commit => {
                        self.send_commit(publication, &entry.oid)?;
                        by_hash("commit")
                    }
                    Mode::Link => {
                        let target = self.object_in(publication, &entry.oid, ObjectKind::Blob)?;
                        self.post(ObjectKind::Blob, &target, &entry.oid)?;
                        publication.sent.insert(entry.oid.clone());
                        by_hash("link")
                    }
                    Mode::Blob | Mode::Executable => {
                        let bytes = self.object_in(publication, &entry.oid, ObjectKind::Blob)?;
                        let file = scratch_file(&bytes, entry.mode == Mode::Executable)?;
                        let source = file.display().to_string();
                        files.push(file);
                        covered.push(entry.oid.clone());
                        source
                    }
                }
            };
            args.push(path);
            args.push(source);
        }
        for name in before.keys() {
            if !after.iter().any(|entry| &entry.name == name) {
                args.push(format!("{prefix}{name}"));
                args.push("--rm".to_string());
            }
        }
        Ok(())
    }

    /// Whether `ancestor` is `descendant` or on its spine, the chain of FIRST
    /// parents: the session's own history, without the content commit a fork
    /// carries as a second parent. `None` when the budget ran out before the
    /// walk settled it, which the caller answers some other way (a
    /// `GitStore`). Needs no git.
    ///
    /// The budget is commits FETCHED, not commits walked: `limit` and one
    /// more. A commit already in the cache costs nothing, so a store that has
    /// walked this spine before (a worker that stays for its session's next
    /// step) pays only for what was added since, however far back the answer
    /// is.
    pub fn on_spine_within(
        &self,
        ancestor: &Oid,
        descendant: &Oid,
        limit: usize,
    ) -> Result<Option<bool>, StoreError> {
        let mut current = descendant.clone();
        let mut fetched = 0;
        loop {
            if &current == ancestor {
                return Ok(Some(true));
            }
            if !self.holds(&current) {
                if fetched > limit {
                    return Ok(None);
                }
                fetched += 1;
            }
            match self.read_commit(&current)?.parents.first() {
                Some(parent) => current = parent.clone(),
                None => return Ok(Some(false)),
            }
        }
    }

    /// What the ref holds, or `None` if it does not exist. A session ref that
    /// is absent under its v4 name is read under its pre-rename name, as
    /// `GitStore::fetch_ref` does; that read is remembered so the first move
    /// creates the v4 ref. Through `caos ref-get`, then `caos hash` on what it
    /// recorded.
    pub fn ref_get(&self, refname: &str) -> Result<Option<Oid>, String> {
        if let Some(oid) = self.read_ref(refname)? {
            return Ok(Some(oid));
        }
        let Some(legacy) = legacy_ref(refname) else {
            return Ok(None);
        };
        let found = self.read_ref(&legacy)?;
        if let Some(oid) = &found {
            self.legacy_reads
                .borrow_mut()
                .insert(refname.to_string(), oid.clone());
        }
        Ok(found)
    }

    fn read_ref(&self, refname: &str) -> Result<Option<Oid>, String> {
        let at = scratch_cas_path("ref");
        let output = self
            .caos(&["ref-get".to_string(), refname.to_string(), at.clone()])
            .map_err(|e| format!("running {}: {e}", self.program))?;
        match output.status.code() {
            Some(0) => {}
            // `ref-get`'s "no such ref": nothing was written.
            Some(2) => return Ok(None),
            _ => {
                return Err(format!(
                    "caos ref-get {refname}: {}",
                    String::from_utf8_lossy(&output.stderr).trim()
                ))
            }
        }
        let output = self
            .caos(&["hash".to_string(), at])
            .map_err(|e| format!("running {}: {e}", self.program))?;
        if !output.status.success() {
            return Err(format!(
                "caos hash for {refname}: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        Oid::parse(String::from_utf8_lossy(&output.stdout).trim(), "ref value").map(Some)
    }

    /// Move refs: every expectation holds and every ref moves, or none does
    /// (`caos ref-set` with several refs is one transaction on the server). A
    /// stale expectation fails with the server's answer, which names the ref and
    /// the value it holds.
    pub fn ref_set(&self, updates: &[RefUpdate]) -> Result<(), String> {
        let legacy = self.legacy_reads.borrow().clone();
        let mut args = vec!["ref-set".to_string()];
        for update in updates {
            args.push(update.refname.clone());
            match &update.new {
                Some(new) => args.push(format!("--new={new}")),
                None => args.push("--delete".to_string()),
            }
            let expected = match (&update.expected, legacy.get(&update.refname)) {
                // Read under the pre-rename name: this move creates the v4 ref.
                (Some(expected), Some(read)) if expected == read => "absent".to_string(),
                (Some(expected), _) => expected.to_string(),
                (None, _) => "absent".to_string(),
            };
            args.push(format!("--expected={expected}"));
        }
        let output = self
            .caos(&args)
            .map_err(|e| format!("running {}: {e}", self.program))?;
        if !output.status.success() {
            return Err(format!(
                "caos ref-set: {}",
                String::from_utf8_lossy(&output.stderr).trim()
            ));
        }
        let mut legacy_reads = self.legacy_reads.borrow_mut();
        for update in updates {
            legacy_reads.remove(&update.refname);
        }
        Ok(())
    }
}

/// A file of this process's own, holding `bytes`: executable or not, since a
/// file `caos put` stores is a blob of that mode.
fn scratch_file(bytes: &[u8], executable: bool) -> Result<PathBuf, String> {
    use std::os::unix::fs::PermissionsExt;
    let file = std::env::temp_dir().join(format!(
        "cas-store-{}-{}",
        std::process::id(),
        SCRATCH_FILES.fetch_add(1, Ordering::Relaxed)
    ));
    std::fs::write(&file, bytes).map_err(|e| format!("writing {}: {e}", file.display()))?;
    let mode = if executable { 0o755 } else { 0o644 };
    std::fs::set_permissions(&file, std::fs::Permissions::from_mode(mode))
        .map_err(|e| format!("setting the mode of {}: {e}", file.display()))?;
    Ok(file)
}

/// A CAS path no other command of this process has used, for a command that
/// must record what it made somewhere.
fn scratch_cas_path(what: &str) -> String {
    format!(
        "/cas/{what}-{}-{}",
        std::process::id(),
        SCRATCH_FILES.fetch_add(1, Ordering::Relaxed)
    )
}

/// A tree entry's kind as `caos put --over=... --object=<kind>:<hash>` spells it.
fn entry_kind(mode: Mode) -> &'static str {
    match mode {
        Mode::Blob => "blob",
        Mode::Executable => "exec",
        Mode::Link => "link",
        Mode::Tree => "tree",
        Mode::Commit => "commit",
    }
}

fn looks_missing(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("404") || lower.contains("not found") || lower.contains("no such object")
}

/// Splits `caos cat-object`'s output -- `<kind> <length>` LF, then the content --
/// and checks that the content is the object `oid` names.
pub(crate) fn parse_cat_object(
    oid: &Oid,
    output: &[u8],
) -> Result<(ObjectKind, Vec<u8>), StoreError> {
    let other = |message: String| StoreError::Other(format!("object {oid}: {message}"));
    let newline = output
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(|| other("no header line".to_string()))?;
    let header =
        std::str::from_utf8(&output[..newline]).map_err(|_| other("header is not UTF-8".into()))?;
    let (kind, length) = header
        .split_once(' ')
        .ok_or_else(|| other(format!("malformed header {header:?}")))?;
    let kind = match kind {
        "blob" => ObjectKind::Blob,
        "tree" => ObjectKind::Tree,
        "commit" => ObjectKind::Commit,
        other_kind => return Err(other(format!("unsupported object kind {other_kind:?}"))),
    };
    let length: usize = length
        .parse()
        .map_err(|_| other(format!("malformed length in {header:?}")))?;
    let content = &output[newline + 1..];
    if content.len() != length {
        return Err(other(format!(
            "header says {length} bytes, got {}",
            content.len()
        )));
    }
    if &object_id(kind, content) != oid {
        return Err(other("content does not hash to its name".to_string()));
    }
    Ok((kind, content.to_vec()))
}

impl ObjectStore for CasStore {
    fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, StoreError> {
        self.read_as(oid, ObjectKind::Blob)
    }

    fn read_tree(&self, oid: &Oid) -> Result<Vec<TreeEntry>, StoreError> {
        let bytes = self.read_as(oid, ObjectKind::Tree)?;
        parse_tree_bytes(oid, &bytes)
    }

    fn read_commit(&self, oid: &Oid) -> Result<CommitInfo, StoreError> {
        let bytes = self.read_as(oid, ObjectKind::Commit)?;
        parse_commit_bytes(oid, &bytes)
    }

    fn write_blob(&mut self, bytes: &[u8]) -> Result<Oid, StoreError> {
        self.store(ObjectKind::Blob, bytes)
    }

    fn write_tree(&mut self, entries: &[TreeEntry]) -> Result<Oid, StoreError> {
        if !is_canonical_tree_order(entries) {
            return Err(StoreError::Other(
                "tree entries are not in canonical order".to_string(),
            ));
        }
        self.store(ObjectKind::Tree, &encode_tree_bytes(entries))
    }

    fn write_commit(&mut self, commit: &CommitInfo) -> Result<Oid, StoreError> {
        self.store(ObjectKind::Commit, &encode_commit_bytes(commit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn blob_output(content: &[u8]) -> (Oid, Vec<u8>) {
        let mut out = format!("blob {}\n", content.len()).into_bytes();
        out.extend_from_slice(content);
        (object_id(ObjectKind::Blob, content), out)
    }

    #[test]
    fn parses_what_cat_object_prints() {
        let (oid, out) = blob_output(b"hello\nworld");
        let (kind, content) = parse_cat_object(&oid, &out).unwrap();
        assert_eq!(kind, ObjectKind::Blob);
        assert_eq!(content, b"hello\nworld");
    }

    #[test]
    fn refuses_content_that_is_not_the_named_object() {
        let (oid, _) = blob_output(b"one");
        let (_, other) = blob_output(b"two");
        assert!(parse_cat_object(&oid, &other).is_err());
    }

    #[test]
    fn refuses_a_truncated_object() {
        let (oid, mut out) = blob_output(b"hello");
        out.pop();
        assert!(parse_cat_object(&oid, &out).is_err());
    }

    #[test]
    fn refuses_a_malformed_header() {
        let (oid, _) = blob_output(b"x");
        assert!(parse_cat_object(&oid, b"blob\nx").is_err());
        assert!(parse_cat_object(&oid, b"tag 1\nx").is_err());
        assert!(parse_cat_object(&oid, b"no newline").is_err());
    }

    #[test]
    fn an_absent_program_is_an_error_not_a_missing_object() {
        let store = CasStore::with_program("/nonexistent/caos");
        let (oid, _) = blob_output(b"x");
        assert!(matches!(store.read_blob(&oid), Err(StoreError::Other(_))));
    }

    /// What the stand-in server holds: objects as `cat-object` prints them,
    /// refs, and the values `ref-get` recorded at CAS paths.
    #[derive(Default)]
    struct FakeServer {
        objects: HashMap<String, Vec<u8>>,
        refs: HashMap<String, String>,
        paths: HashMap<String, String>,
        /// Commands run, by name.
        commands: HashMap<String, usize>,
    }

    type Server = Rc<RefCell<FakeServer>>;

    /// `ref-set`'s arguments as `(ref, new, expected)` per ref, `None` for
    /// `--delete` and for `--expected=absent`.
    fn ref_set_groups(args: &[String]) -> Vec<(String, Option<String>, Option<String>)> {
        let mut groups: Vec<(String, Option<String>, Option<String>)> = Vec::new();
        for arg in &args[1..] {
            if !arg.starts_with("--") {
                groups.push((arg.clone(), None, None));
            } else if let Some(new) = arg.strip_prefix("--new=") {
                groups.last_mut().unwrap().1 = Some(new.to_string());
            } else if let Some(old) = arg.strip_prefix("--expected=") {
                groups.last_mut().unwrap().2 = (old != "absent").then(|| old.to_string());
            } else {
                assert_eq!(arg, "--delete", "unexpected ref-set flag");
            }
        }
        groups
    }

    /// Store an object on the stand-in server, as `cat-object` will print it.
    fn keep(server: &mut FakeServer, kind: ObjectKind, bytes: &[u8]) -> Oid {
        let oid = object_id(kind, bytes);
        let mut stored = format!("{} {}\n", kind.as_str(), bytes.len()).into_bytes();
        stored.extend_from_slice(bytes);
        server.objects.insert(oid.to_string(), stored);
        oid
    }

    fn fake_tree(server: &FakeServer, hash: &str) -> Vec<TreeEntry> {
        if hash == EMPTY_TREE {
            return Vec::new();
        }
        let oid = Oid::parse(hash, "tree").unwrap();
        let stored = server
            .objects
            .get(hash)
            .unwrap_or_else(|| panic!("the server lacks tree {hash}"));
        let (kind, content) = parse_cat_object(&oid, stored).unwrap();
        assert_eq!(kind, ObjectKind::Tree);
        parse_tree_bytes(&oid, &content).unwrap()
    }

    type FakeChange = (Vec<String>, Option<(Mode, Oid)>);

    /// `put --over=<base> <cas-path> (<path> <source>)...`, as `caos` lays it
    /// out; an `--object` must name an object the server holds, as a tree
    /// naming it would be refused otherwise (a gitlink's commit excepted).
    fn fake_put_over(server: &mut FakeServer, args: &[String]) -> (i32, Vec<u8>, Vec<u8>) {
        use std::os::unix::fs::PermissionsExt;
        let base = args[1].strip_prefix("--over=").expect("--over=<hash>");
        let mut changes: Vec<FakeChange> = Vec::new();
        for pair in args[3..].chunks(2) {
            let path = pair[0].split('/').map(str::to_string).collect();
            let change = if pair[1] == "--rm" {
                None
            } else if let Some(spec) = pair[1].strip_prefix("--object=") {
                let (kind, hash) = spec.split_once(':').unwrap();
                let mode = match kind {
                    "blob" => Mode::Blob,
                    "exec" => Mode::Executable,
                    "link" => Mode::Link,
                    "tree" => Mode::Tree,
                    "commit" => Mode::Commit,
                    other => panic!("--object of kind {other}"),
                };
                assert!(
                    mode == Mode::Commit || hash == EMPTY_TREE || server.objects.contains_key(hash),
                    "--object={spec} names what the server lacks"
                );
                Some((mode, Oid::parse(hash, "object").unwrap()))
            } else {
                let bytes = std::fs::read(&pair[1]).unwrap();
                let bits = std::fs::metadata(&pair[1]).unwrap().permissions().mode();
                let mode = if bits & 0o111 != 0 {
                    Mode::Executable
                } else {
                    Mode::Blob
                };
                Some((mode, keep(server, ObjectKind::Blob, &bytes)))
            };
            changes.push((path, change));
        }
        let entries = fake_tree(server, base);
        let root = fake_lay(server, entries, changes)
            .unwrap_or_else(|| keep(server, ObjectKind::Tree, &[]));
        (0, format!("{root}\n").into_bytes(), Vec::new())
    }

    fn fake_lay(
        server: &mut FakeServer,
        mut entries: Vec<TreeEntry>,
        changes: Vec<FakeChange>,
    ) -> Option<Oid> {
        let mut below: std::collections::BTreeMap<String, Vec<FakeChange>> = Default::default();
        for (mut path, change) in changes {
            let name = path.remove(0);
            if !path.is_empty() {
                below.entry(name).or_default().push((path, change));
                continue;
            }
            let before = entries.len();
            entries.retain(|entry| entry.name != name);
            match change {
                Some((mode, oid)) => entries.push(TreeEntry { name, mode, oid }),
                None => assert!(entries.len() < before, "--rm {name}: no such path"),
            }
        }
        for (name, changes) in below {
            let inner = match entries.iter().find(|entry| entry.name == name) {
                Some(entry) => {
                    assert_eq!(entry.mode, Mode::Tree, "{name} is not a directory");
                    fake_tree(server, entry.oid.as_str())
                }
                None => Vec::new(),
            };
            entries.retain(|entry| entry.name != name);
            if let Some(oid) = fake_lay(server, inner, changes) {
                entries.push(TreeEntry {
                    name,
                    mode: Mode::Tree,
                    oid,
                });
            }
        }
        if entries.is_empty() {
            return None;
        }
        // Git's order: a tree sorts as if its name ended in `/`.
        let key = |entry: &TreeEntry| {
            let mut key = entry.name.clone().into_bytes();
            if entry.mode == Mode::Tree {
                key.push(b'/');
            }
            key
        };
        entries.sort_by_key(key);
        Some(keep(server, ObjectKind::Tree, &encode_tree_bytes(&entries)))
    }

    /// Every object `head` reaches, gitlinked commits aside: all must be on
    /// the server for a reader to open what it names.
    fn assert_complete(server: &FakeServer, head: &Oid) {
        let mut commits = vec![head.clone()];
        let mut trees = Vec::new();
        let mut seen = HashSet::new();
        while let Some(oid) = commits.pop() {
            if !seen.insert(oid.clone()) {
                continue;
            }
            let stored = server.objects.get(oid.as_str());
            let stored = stored.unwrap_or_else(|| panic!("commit {oid} is not on the server"));
            let (_, content) = parse_cat_object(&oid, stored).unwrap();
            let commit = parse_commit_bytes(&oid, &content).unwrap();
            trees.push(commit.tree);
            commits.extend(commit.parents);
        }
        while let Some(oid) = trees.pop() {
            if !seen.insert(oid.clone()) {
                continue;
            }
            for entry in fake_tree(server, oid.as_str()) {
                match entry.mode {
                    Mode::Tree => trees.push(entry.oid),
                    Mode::Commit => {}
                    _ => assert!(
                        server.objects.contains_key(entry.oid.as_str()),
                        "blob {} at {} is not on the server",
                        entry.oid,
                        entry.name
                    ),
                }
            }
        }
    }

    /// A stand-in for `caos`, speaking the real commands' formats, so the real
    /// `CasStore` -- parsing, hash check, cache, ref moves -- runs without a
    /// server.
    fn fake_caos(server: &Server) -> Runner {
        use std::os::unix::process::ExitStatusExt;
        let server = Rc::clone(server);
        Box::new(move |args| {
            let mut server = server.borrow_mut();
            *server.commands.entry(args[0].clone()).or_default() += 1;
            let (code, stdout, stderr) = match args[0].as_str() {
                "put-object" => {
                    let bytes = std::fs::read(&args[2])?;
                    let kind = match args[1].as_str() {
                        "blob" => ObjectKind::Blob,
                        "tree" => ObjectKind::Tree,
                        _ => ObjectKind::Commit,
                    };
                    let oid = object_id(kind, &bytes);
                    let mut stored = format!("{} {}\n", args[1], bytes.len()).into_bytes();
                    stored.extend_from_slice(&bytes);
                    server.objects.insert(oid.to_string(), stored);
                    (0, format!("{oid}\n").into_bytes(), Vec::new())
                }
                "put" => fake_put_over(&mut server, args),
                "put-commit" => {
                    let bytes = std::fs::read(&args[1])?;
                    let oid = object_id(ObjectKind::Commit, &bytes);
                    let commit = parse_commit_bytes(&oid, &bytes).unwrap();
                    // As the server does: a commit only once what it names is
                    // there.
                    for part in std::iter::once(&commit.tree).chain(&commit.parents) {
                        assert!(
                            server.objects.contains_key(part.as_str())
                                || part.as_str() == EMPTY_TREE,
                            "commit {oid} names {part}, which the server lacks"
                        );
                    }
                    keep(&mut server, ObjectKind::Commit, &bytes);
                    (0, format!("{oid}\n").into_bytes(), Vec::new())
                }
                "cat-object" => match server.objects.get(&args[1]) {
                    Some(stored) => (0, stored.clone(), Vec::new()),
                    None => (1, Vec::new(), b"404 not found".to_vec()),
                },
                "ref-get" => match server.refs.get(&args[1]).cloned() {
                    Some(value) => {
                        server.paths.insert(args[2].clone(), value);
                        (0, Vec::new(), Vec::new())
                    }
                    None => (2, Vec::new(), Vec::new()),
                },
                "hash" => match server.paths.get(&args[1]) {
                    Some(value) => (0, format!("{value}\n").into_bytes(), Vec::new()),
                    None => (1, Vec::new(), b"no such path".to_vec()),
                },
                "ref-set" => {
                    let groups = ref_set_groups(args);
                    let stale = groups
                        .iter()
                        .find(|(name, _, expected)| server.refs.get(name) != expected.as_ref());
                    match stale {
                        Some((name, _, expected)) => {
                            let message = format!("409 ref {name} is not {expected:?}");
                            (1, Vec::new(), message.into_bytes())
                        }
                        None => {
                            for (name, new, _) in groups {
                                match new {
                                    Some(new) => server.refs.insert(name, new),
                                    None => server.refs.remove(&name),
                                };
                            }
                            (0, Vec::new(), Vec::new())
                        }
                    }
                }
                other => panic!("unexpected caos subcommand {other}"),
            };
            Ok(Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout,
                stderr,
            })
        })
    }

    #[test]
    fn a_session_written_through_the_store_opens_through_another() {
        use super::super::fixtures::golden;
        use super::super::tree::MemoryStore;
        use super::super::view::Session;

        let server: Server = Rc::default();
        let mut writer = CasStore::with_runner("caos", fake_caos(&server));
        let head = golden(&mut writer);
        // The same session built in memory has the same head: the store wrote
        // exactly the objects git would have.
        let mut memory = MemoryStore::new();
        let expected = golden(&mut memory);
        assert_eq!(head, expected);
        assert!(server.borrow().objects.len() > 1);

        // A store with an empty cache reads it all back through `cat-object`.
        let reader = CasStore::with_runner("caos", fake_caos(&server));
        let session = Session::open(&reader, &head).unwrap();
        let reference = Session::open(&memory, &expected).unwrap();
        assert_eq!(session.tree(), reference.tree());
        assert_eq!(session.kind(), reference.kind());
        assert_eq!(session.parent(), reference.parent());

        // The parent walk needs no git: the parent is an ancestor, the head is
        // not an ancestor of its parent.
        let parent = session.parent().unwrap().clone();
        assert_eq!(reader.on_spine_within(&parent, &head, 100), Ok(Some(true)));
        assert_eq!(reader.on_spine_within(&head, &parent, 100), Ok(Some(false)));
        // The budget is commits fetched. What this store has already read
        // costs nothing, however small the budget; a store that has read
        // nothing gives up after one more than the budget.
        assert_eq!(reader.on_spine_within(&parent, &head, 0), Ok(Some(true)));
        let cold = CasStore::with_runner("caos", fake_caos(&server));
        let absent = Oid::parse(&"0".repeat(40), "oid").unwrap();
        assert_eq!(cold.on_spine_within(&absent, &head, 0), Ok(None));
        assert_eq!(cold.on_spine_within(&absent, &head, 100), Ok(Some(false)));

        // An object nobody stored is Missing, not an error of the program.
        let nothing = Oid::parse(&"0".repeat(40), "oid").unwrap();
        assert_eq!(
            reader.read_blob(&nothing),
            Err(StoreError::Missing(nothing))
        );
    }

    #[test]
    fn a_session_written_with_writes_held_back_is_the_same_session_for_fewer_commands() {
        use super::super::fixtures::golden;
        use super::super::tree::MemoryStore;
        use super::super::view::Session;

        let direct: Server = Rc::default();
        let expected = golden(&mut CasStore::with_runner("caos", fake_caos(&direct)));

        let server: Server = Rc::default();
        let mut writer = CasStore::with_runner("caos", fake_caos(&server));
        writer.defer_writes();
        let head = golden(&mut writer);
        assert_eq!(head, expected);
        // Nothing has reached the server, yet the writer reads what it wrote.
        assert!(server.borrow().objects.is_empty());
        Session::open(&writer, &head).unwrap();

        writer
            .publish_deferred(std::slice::from_ref(&head))
            .unwrap();
        assert_complete(&server.borrow(), &head);
        let sent: usize = server.borrow().commands.values().sum();
        let sent_directly: usize = direct.borrow().commands.values().sum();
        assert!(
            sent * 2 < sent_directly,
            "{:?} against {:?}",
            server.borrow().commands,
            direct.borrow().commands
        );

        // A reader with nothing cached opens it as the one built in memory.
        let reader = CasStore::with_runner("caos", fake_caos(&server));
        let session = Session::open(&reader, &head).unwrap();
        let mut memory = MemoryStore::new();
        let reference_head = golden(&mut memory);
        let reference = Session::open(&memory, &reference_head).unwrap();
        assert_eq!(session.tree(), reference.tree());

        // Writes are no longer held back: the next goes straight out.
        writer.write_blob(b"after").unwrap();
        let after = object_id(ObjectKind::Blob, b"after");
        assert!(server.borrow().objects.contains_key(after.as_str()));
    }

    #[test]
    fn what_no_published_head_needs_is_dropped() {
        let server: Server = Rc::default();
        let mut store = CasStore::with_runner("caos", fake_caos(&server));
        store.defer_writes();
        let blob = store.write_blob(b"never sent").unwrap();
        assert_eq!(store.read_blob(&blob).unwrap(), b"never sent");
        store.publish_deferred(&[]).unwrap();
        assert!(server.borrow().objects.is_empty());
        // Not cached either, so not taken for stored: a read misses, and a
        // write sends it.
        assert_eq!(
            store.read_blob(&blob),
            Err(StoreError::Missing(blob.clone()))
        );
        store.write_blob(b"never sent").unwrap();
        assert!(server.borrow().objects.contains_key(blob.as_str()));
    }

    #[test]
    fn every_kind_of_change_is_laid_over_the_parent_tree() {
        use super::super::tree::{Signature, TreeBuilder};

        let server: Server = Rc::default();
        let mut store = CasStore::with_runner("caos", fake_caos(&server));
        let signature = Signature {
            name: "T".to_string(),
            email: "t@example.com".to_string(),
            time: 1_700_000_000,
            offset: "+0000".to_string(),
        };
        let commit = |store: &mut CasStore, tree: Oid, parents: Vec<Oid>| {
            store
                .write_commit(&CommitInfo {
                    tree,
                    parents,
                    author: signature.clone(),
                    committer: signature.clone(),
                    extra_headers: Vec::new(),
                    message: b"m\n".to_vec(),
                })
                .unwrap()
        };

        let mut old = TreeBuilder::from(None);
        old.put("a", Mode::Blob, b"a".to_vec());
        old.put("d/x", Mode::Blob, b"x".to_vec());
        old.put("f", Mode::Blob, b"f".to_vec());
        old.put("gone", Mode::Blob, b"gone".to_vec());
        old.put("keep/deep/k", Mode::Blob, b"k".to_vec());
        old.put("keep/deep/old", Mode::Blob, b"old".to_vec());
        let old = old.build(&mut store).unwrap();
        let base = commit(&mut store, old, Vec::new());

        store.defer_writes();
        let mut new = TreeBuilder::from(None);
        // The same blob made executable; a directory become a file and a file
        // a directory; a link; a file gone; a change deep in a tree, beside
        // what stays.
        new.put("a", Mode::Executable, b"a".to_vec());
        new.put("d", Mode::Blob, b"was a directory".to_vec());
        new.put("f/y", Mode::Blob, b"was a file".to_vec());
        new.put("l", Mode::Link, b"a".to_vec());
        new.put("keep/deep/k", Mode::Blob, b"k".to_vec());
        new.put("keep/deep/new", Mode::Blob, b"new".to_vec());
        new.put("fresh/z", Mode::Executable, b"z".to_vec());
        let new = new.build(&mut store).unwrap();
        let first = commit(&mut store, new.clone(), vec![base.clone()]);
        // And a second commit on the first, both held back.
        let mut next = TreeBuilder::from(Some(new));
        next.put("keep/deep/k", Mode::Blob, b"k2".to_vec());
        let next = next.build(&mut store).unwrap();
        let second = commit(&mut store, next, vec![first.clone()]);

        store
            .publish_deferred(std::slice::from_ref(&second))
            .unwrap();
        assert_complete(&server.borrow(), &second);
        let commands = server.borrow().commands.clone();
        // One for each commit, and one for the directory where a file was,
        // which is made on its own and then named by its hash.
        assert_eq!(commands.get("put"), Some(&3), "{commands:?}");
        assert_eq!(commands.get("put-commit"), Some(&2), "{commands:?}");

        let reader = CasStore::with_runner("caos", fake_caos(&server));
        let tree = reader
            .read_tree(&reader.read_commit(&first).unwrap().tree)
            .unwrap();
        let modes: Vec<(&str, Mode)> = tree
            .iter()
            .map(|entry| (entry.name.as_str(), entry.mode))
            .collect();
        assert_eq!(
            modes,
            [
                ("a", Mode::Executable),
                ("d", Mode::Blob),
                ("f", Mode::Tree),
                ("fresh", Mode::Tree),
                ("keep", Mode::Tree),
                ("l", Mode::Link),
            ]
        );
    }

    #[test]
    fn refs_are_read_and_moved_together_through_the_ref_commands() {
        let server: Server = Rc::default();
        let store = CasStore::with_runner("caos", fake_caos(&server));
        let oid = |c: char| Oid::parse(&c.to_string().repeat(40), "oid").unwrap();
        let (a, b) = (oid('a'), oid('b'));
        let head = "refs/caos/v4/sessions/6162/head";
        let child = "refs/caos/v4/sessions/6364/head";
        let update = |refname: &str, expected: Option<&Oid>, new: Option<&Oid>| RefUpdate {
            refname: refname.to_string(),
            expected: expected.cloned(),
            new: new.cloned(),
        };

        // Absent is not an error.
        assert_eq!(store.ref_get(head), Ok(None));
        // Two refs created in one call.
        store
            .ref_set(&[update(head, None, Some(&a)), update(child, None, Some(&b))])
            .unwrap();
        assert_eq!(store.ref_get(head), Ok(Some(a.clone())));
        assert_eq!(store.ref_get(child), Ok(Some(b.clone())));

        // One stale expectation refuses both, and nothing moves.
        let lost = store
            .ref_set(&[
                update(head, Some(&a), Some(&b)),
                update(child, Some(&a), Some(&a)),
            ])
            .unwrap_err();
        assert!(lost.contains("409"), "{lost}");
        assert_eq!(store.ref_get(head), Ok(Some(a.clone())));

        // A delete.
        store.ref_set(&[update(child, Some(&b), None)]).unwrap();
        assert_eq!(store.ref_get(child), Ok(None));
    }

    #[test]
    fn a_session_read_under_its_legacy_name_is_created_under_v4_by_the_first_move() {
        let server: Server = Rc::default();
        let store = CasStore::with_runner("caos", fake_caos(&server));
        let a = Oid::parse(&"a".repeat(40), "oid").unwrap();
        let b = Oid::parse(&"b".repeat(40), "oid").unwrap();
        let head = super::super::refs::head_ref("s").unwrap();
        let legacy = legacy_ref(&head).unwrap();
        server
            .borrow_mut()
            .refs
            .insert(legacy.clone(), a.to_string());

        // Read through the legacy name; the move that follows expects the v4
        // ref to be absent and creates it, leaving the legacy ref alone.
        assert_eq!(store.ref_get(&head), Ok(Some(a.clone())));
        store
            .ref_set(&[RefUpdate {
                refname: head.clone(),
                expected: Some(a.clone()),
                new: Some(b.clone()),
            }])
            .unwrap();
        assert_eq!(server.borrow().refs.get(&head), Some(&b.to_string()));
        assert_eq!(server.borrow().refs.get(&legacy), Some(&a.to_string()));
        assert_eq!(store.ref_get(&head), Ok(Some(b)));
    }
}
