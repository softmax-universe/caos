use crate::v3::Error;
use std::cell::{Cell, RefCell};
use std::collections::HashSet;
use std::fs::{self, OpenOptions};
use std::io::{BufRead, BufReader, Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Child, ChildStdin, ChildStdout, Command, Output, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};

use flate2::write::ZlibEncoder;
use flate2::Compression;

use super::oid::{object_id, ObjectKind, Oid};
use super::reconcile::{CodeOps, MergeOutcome};
use super::tree::{
    encode_commit_bytes, encode_tree_bytes, is_canonical_tree_order, parse_commit_bytes,
    parse_tree_bytes, CommitInfo, ObjectStore, Signature, StoreError, TreeEntry,
};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RefUpdate {
    pub refname: String,
    pub expected: Option<Oid>,
    pub new: Option<Oid>,
}

pub enum HistoryQuery {
    Log { count: usize },
    Show,
    Diff { from: Oid },
}

pub struct GitStore {
    dir: PathBuf,
    scratch_dir: Option<tempfile::TempDir>,
    git_dir: PathBuf,
    remote: Option<String>,
    remote_tip: RefCell<Option<Oid>>,
    /// Session refs this store read under their pre-rename name because the v4
    /// ref did not exist yet (`refs::legacy_ref`), with the value read. A push
    /// whose lease expects that value expects the v4 ref to be ABSENT instead:
    /// it is the write that creates it.
    legacy_reads: RefCell<std::collections::HashMap<String, Oid>>,
    batch: RefCell<Option<BatchReader>>,
    batch_dirty: Cell<bool>,
    /// How a missing object is read when set: ONE object, by hash. Without it
    /// a missing object is a `git fetch` of that hash, which brings its whole
    /// closure -- for a commit its history, for a tree every file under it --
    /// to answer a read of one object.
    object_fetcher: RefCell<Option<ObjectFetcher>>,
    /// Objects `object_fetcher` supplied: present, their closure not.
    /// `ensure_local` fetches the closure of one of these before git walks it.
    single_objects: RefCell<HashSet<Oid>>,
    /// Commits written through this store. Each is whole when its parents are,
    /// and the remote may not hold it yet, so it is never fetched.
    written_commits: RefCell<HashSet<Oid>>,
    #[cfg(test)]
    command_count: Cell<usize>,
}

/// Reads one object from wherever the store's remote keeps them: its kind
/// (`blob`, `tree` or `commit`) and its content, without the
/// `<kind> <size>\0` header.
pub type ObjectFetcher = Box<dyn Fn(&Oid) -> Result<(String, Vec<u8>), Error>>;

static NEXT_OBJECT_TEMP: AtomicU64 = AtomicU64::new(1);

fn quote_config_value(value: &str) -> Result<String, Error> {
    if value.contains('\0') {
        return Err("Git remote URL contains NUL".into());
    }
    let mut quoted = String::from("\"");
    for character in value.chars() {
        match character {
            '\\' => quoted.push_str("\\\\"),
            '\"' => quoted.push_str("\\\""),
            '\n' => quoted.push_str("\\n"),
            '\t' => quoted.push_str("\\t"),
            '\r' => quoted.push_str("\\r"),
            character => quoted.push(character),
        }
    }
    quoted.push('\"');
    Ok(quoted)
}

fn fetch_arguments(tip: Option<&Oid>) -> Vec<String> {
    let mut arguments = vec!["-c".to_string()];
    if let Some(tip) = tip {
        arguments.extend([
            "fetch.negotiationAlgorithm=default".to_string(),
            "fetch".to_string(),
            "--quiet".to_string(),
            "--no-tags".to_string(),
            "--no-write-fetch-head".to_string(),
            format!("--negotiation-tip={tip}"),
        ]);
    } else {
        arguments.extend([
            "fetch.negotiationAlgorithm=noop".to_string(),
            "fetch".to_string(),
            "--quiet".to_string(),
            "--no-tags".to_string(),
            "--no-write-fetch-head".to_string(),
        ]);
    }
    arguments
}

fn resolve_common_dir(git_dir: &Path) -> Result<PathBuf, Error> {
    let path = git_dir.join("commondir");
    let common = match fs::read_to_string(&path) {
        Ok(common) => common,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Ok(git_dir.to_path_buf())
        }
        Err(error) => return Err((format!("reading {}: {error}", path.display())).into()),
    };
    let common = Path::new(common.trim());
    let common = if common.is_absolute() {
        common.to_path_buf()
    } else {
        git_dir.join(common)
    };
    Ok(fs::canonicalize(&common).map_err(|error| {
        format!(
            "resolving Git common directory {}: {error}",
            common.display()
        )
    })?)
}

struct BatchReader {
    child: Child,
    stdin: ChildStdin,
    stdout: BufReader<ChildStdout>,
}

enum BatchResult {
    Object { kind: String, bytes: Vec<u8> },
    Missing,
    Dead(String),
}

impl GitStore {
    pub fn scratch(name: &str, remote_url: &str) -> Result<GitStore, Error> {
        let scratch = tempfile::Builder::new()
            .prefix(name)
            .tempdir()
            .map_err(|error| format!("creating scratch repository: {error}"))?;
        let dir = scratch.path();
        fs::create_dir_all(dir.join("objects"))
            .map_err(|error| format!("creating scratch object directory: {error}"))?;
        fs::create_dir_all(dir.join("refs"))
            .map_err(|error| format!("creating scratch refs directory: {error}"))?;
        fs::write(dir.join("HEAD"), b"ref: refs/heads/master\n")
            .map_err(|error| format!("writing scratch HEAD: {error}"))?;
        let config = format!(
            "[core]\n\trepositoryformatversion = 0\n\tbare = true\n\
             [remote \"origin\"]\n\turl = {}\n\
             [protocol]\n\tversion = 2\n\
             [gc]\n\tauto = 0\n\
             [receive]\n\tautogc = false\n\
             [maintenance \"geometric-repack\"]\n\tenabled = false\n",
            quote_config_value(remote_url)?
        );
        fs::write(dir.join("config"), config)
            .map_err(|error| format!("writing scratch config: {error}"))?;
        let mut store = GitStore::open(dir, Some("origin"))?;
        store.scratch_dir = Some(scratch);
        Ok(store)
    }

    pub fn open(dir: &Path, remote: Option<&str>) -> Result<GitStore, Error> {
        let dir = fs::canonicalize(dir)
            .map_err(|error| format!("resolving Git repository {}: {error}", dir.display()))?;
        let mut store = GitStore {
            git_dir: dir.clone(),
            scratch_dir: None,
            dir,
            remote: remote.map(str::to_string),
            remote_tip: RefCell::new(None),
            legacy_reads: RefCell::new(std::collections::HashMap::new()),
            batch: RefCell::new(None),
            batch_dirty: Cell::new(false),
            object_fetcher: RefCell::new(None),
            single_objects: RefCell::new(HashSet::new()),
            written_commits: RefCell::new(HashSet::new()),
            #[cfg(test)]
            command_count: Cell::new(0),
        };
        if store.dir.join("HEAD").is_file()
            && store.dir.join("objects").is_dir()
            && store.dir.join("refs").is_dir()
        {
            return Ok(store);
        }
        let output = store.output(&["rev-parse", "--absolute-git-dir"])?;
        if !output.status.success() {
            return Err((store.output_error("git rev-parse", &output)));
        }
        let git_dir = String::from_utf8(output.stdout)
            .map_err(|_| "git rev-parse returned a non-UTF-8 Git directory".to_string())?;
        let git_dir = fs::canonicalize(git_dir.trim()).map_err(|error| {
            format!(
                "resolving Git directory {}: {error}",
                Path::new(git_dir.trim()).display()
            )
        })?;
        store.git_dir = resolve_common_dir(&git_dir)?;
        Ok(store)
    }

    /// The ref's value, or for a session ref that does not exist yet, the value
    /// of its pre-rename name (`refs::legacy_ref`). Against a remote both names
    /// go in ONE `ls-remote`: a ref that does not exist yet (every new session,
    /// polled until its first write) must cost no more round trips than it did
    /// before the rename.
    pub fn read_ref(&self, refname: &str) -> Result<Option<Oid>, Error> {
        let legacy = super::refs::legacy_ref(refname);
        let Some(remote) = &self.remote else {
            if let Some(found) = self.read_local_ref(refname)? {
                return Ok(Some(found));
            }
            return match &legacy {
                Some(legacy) => self.note_legacy(refname, self.read_local_ref(legacy)?),
                None => Ok(None),
            };
        };
        let mut names = vec![refname];
        names.extend(legacy.as_deref());
        let mut found = self.ls_remote(remote, &names)?;
        if let Some(oid) = found.remove(refname) {
            return Ok(Some(oid));
        }
        match &legacy {
            Some(legacy) => self.note_legacy(refname, found.remove(legacy.as_str())),
            None => Ok(None),
        }
    }

    /// `fetch_ref`, with the same fallback as `read_ref`. A ref that exists costs
    /// one fetch. A miss costs what it did before the rename: the failed fetch,
    /// then one `ls-remote` that asks for both names.
    pub fn fetch_ref(&self, refname: &str) -> Result<Option<Oid>, Error> {
        let remote = self
            .remote
            .as_deref()
            .ok_or_else(|| "no remote".to_string())?;
        let output = self.fetch_into_local(remote, refname)?;
        if output.status.success() {
            return self.fetched(refname);
        }
        let legacy = super::refs::legacy_ref(refname);
        let mut names = vec![refname];
        names.extend(legacy.as_deref());
        let found = self.ls_remote(remote, &names)?;
        if found.contains_key(refname) {
            // The ref is there, so the fetch failed for some other reason.
            return Err((self.output_error("git fetch", &output)));
        }
        let Some(legacy) = legacy.filter(|legacy| found.contains_key(legacy.as_str())) else {
            return Ok(None);
        };
        let output = self.fetch_into_local(remote, &legacy)?;
        if !output.status.success() {
            return Err((self.output_error("git fetch", &output)));
        }
        let head = self.fetched(&legacy)?;
        self.note_legacy(refname, head)
    }

    /// Remember that `refname` was read under its legacy name, with `found`.
    fn note_legacy(&self, refname: &str, found: Option<Oid>) -> Result<Option<Oid>, Error> {
        if let Some(oid) = &found {
            self.legacy_reads
                .borrow_mut()
                .insert(refname.to_string(), oid.clone());
        }
        Ok(found)
    }

    #[cfg(test)]
    fn read_ref_exact(&self, refname: &str) -> Result<Option<Oid>, Error> {
        let Some(remote) = &self.remote else {
            return self.read_local_ref(refname);
        };
        Ok(self.ls_remote(remote, &[refname])?.remove(refname))
    }

    /// The values `remote` has for exactly these ref names, from one `ls-remote`.
    /// A name the remote lacks is absent from the map.
    fn ls_remote(
        &self,
        remote: &str,
        names: &[&str],
    ) -> Result<std::collections::HashMap<String, Oid>, Error> {
        let mut arguments = vec!["ls-remote", "--refs", remote];
        arguments.extend_from_slice(names);
        let output = self.output(&arguments)?;
        if !output.status.success() {
            return Err((self.output_error("git ls-remote", &output)));
        }
        let stdout = String::from_utf8(output.stdout)
            .map_err(|_| "git ls-remote returned non-UTF-8 output".to_string())?;
        let mut found = std::collections::HashMap::new();
        for line in stdout.lines() {
            let mut fields = line.split_whitespace();
            let oid = fields
                .next()
                .ok_or_else(|| "git ls-remote returned a malformed line".to_string())?;
            let name = fields
                .next()
                .ok_or_else(|| "git ls-remote returned a malformed line".to_string())?;
            if fields.next().is_some() {
                return Err("git ls-remote returned a malformed line".into());
            }
            // A pattern also matches longer names that end with it; keep exact ones.
            if names.contains(&name) {
                found.insert(name.to_string(), Oid::parse(oid, "remote ref oid")?);
            }
        }
        Ok(found)
    }

    /// Run `git fetch` of `refname` into the same local ref.
    fn fetch_into_local(&self, remote: &str, refname: &str) -> Result<Output, Error> {
        let refspec = format!("{refname}:{refname}");
        let tip = self
            .read_local_ref(refname)?
            .or_else(|| self.remote_tip.borrow().clone());
        let mut arguments = fetch_arguments(tip.as_ref());
        arguments.extend([remote.to_string(), refspec]);
        let argument_refs: Vec<&str> = arguments.iter().map(String::as_str).collect();
        self.output(&argument_refs)
    }

    /// The local value of a ref just fetched, remembered as the remote tip.
    fn fetched(&self, refname: &str) -> Result<Option<Oid>, Error> {
        let head = self.read_local_ref(refname)?;
        if let Some(head) = &head {
            *self.remote_tip.borrow_mut() = Some(head.clone());
        }
        Ok(head)
    }

    pub fn fetch_object(&self, oid: &Oid) -> Result<(), Error> {
        self.fetch_object_with_tip(oid, None)
    }

    pub fn fetch_object_with_tip(&self, oid: &Oid, tip: Option<&Oid>) -> Result<(), Error> {
        let remote = self
            .remote
            .as_deref()
            .ok_or_else(|| "no remote".to_string())?;
        let mut arguments = fetch_arguments(tip);
        arguments.extend([remote.to_string(), oid.to_string()]);
        let argument_refs: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let output = self.output(&argument_refs)?;
        if output.status.success() {
            Ok(())
        } else {
            Err((self.output_error("git fetch", &output)))
        }
    }

    /// Fetch `commit` and its whole history from `url`, a repository other than
    /// this store's remote: where a session's content comes from. The git
    /// that runs is the locator fetch's (`git_locator::locator::fetch_command`):
    /// the grammar's schemes only, a cleared environment, and a token carried
    /// over https alone. The push that follows takes the history to the server,
    /// which keeps what it did not have.
    pub fn fetch_commit_from(
        &self,
        url: &str,
        commit: &Oid,
        token: Option<&str>,
    ) -> Result<(), Error> {
        let mut command = git_locator::locator::fetch_command(url, token)?;
        command.arg("-C").arg(&self.dir).args([
            "-c",
            "fetch.negotiationAlgorithm=noop",
            "fetch",
            "--quiet",
            "--no-tags",
            "--no-write-fetch-head",
            url,
            commit.as_str(),
        ]);
        let output = command
            .output()
            .map_err(|error| format!("failed to run git: {error}"))?;
        if !output.status.success() {
            return Err((format!(
                "git fetch of {commit} from {url} failed with {}",
                output.status
            ))
            .into());
        }
        if !self.has_local(commit)? {
            return Err((format!("{url} did not supply {commit}")).into());
        }
        Ok(())
    }

    pub fn has_local(&self, oid: &Oid) -> Result<bool, Error> {
        if self.batch_dirty.replace(false) {
            self.reset_batch();
        }
        for attempt in 0..2 {
            match self.read_batch_once(oid, false).map_err(Error::from)? {
                BatchResult::Object { .. } => return Ok(true),
                BatchResult::Missing => return Ok(false),
                BatchResult::Dead(_) if attempt == 0 => self.reset_batch(),
                BatchResult::Dead(error) => {
                    return Err((format!("git cat-file batch reader died: {error}")).into())
                }
            }
        }
        unreachable!("batch reader is retried once")
    }

    /// Make `oid` and everything git walks from it local: what a command that
    /// follows history needs, as opposed to a read of one object.
    ///
    /// An object that is present is whole, unless it came singly from the
    /// object fetcher (then its closure is fetched now) or is a commit written
    /// here (then it is whole when its parents are). A commit written here
    /// may name a tree that was never read: see `ensure_whole_tree`.
    pub fn ensure_local(&self, oid: &Oid) -> Result<(), Error> {
        let mut pending = vec![oid.clone()];
        let mut seen = HashSet::new();
        while let Some(oid) = pending.pop() {
            if !seen.insert(oid.clone()) {
                continue;
            }
            let single = self.single_objects.borrow().contains(&oid);
            if single || !self.has_local(&oid)? {
                self.fetch_object(&oid)?;
                self.single_objects.borrow_mut().remove(&oid);
            } else if self.written_commits.borrow().contains(&oid) {
                let commit = self.read_commit(&oid).map_err(Error::from)?;
                pending.extend(commit.parents);
            }
        }
        Ok(())
    }

    /// Read missing objects one at a time with `fetcher` instead of fetching
    /// each one's closure with git.
    pub fn set_object_fetcher(&self, fetcher: ObjectFetcher) {
        *self.object_fetcher.borrow_mut() = Some(fetcher);
    }

    /// Bring one missing object in for a read: singly when the store has an
    /// object fetcher, with its closure otherwise.
    fn fetch_missing(&self, oid: &Oid) -> Result<(), Error> {
        let fetched = match self.object_fetcher.borrow().as_ref() {
            Some(fetcher) => fetcher(oid)?,
            None => return self.fetch_object(oid),
        };
        let (kind, bytes) = fetched;
        let kind = match kind.as_str() {
            "blob" => ObjectKind::Blob,
            "tree" => ObjectKind::Tree,
            "commit" => ObjectKind::Commit,
            other => return Err((format!("{oid} was fetched as an unknown kind {other:?}")).into()),
        };
        let written = self.write_object(kind, &bytes).map_err(Error::from)?;
        if written != *oid {
            return Err((format!("the object fetched as {oid} hashes to {written}")).into());
        }
        self.single_objects.borrow_mut().insert(oid.clone());
        Ok(())
    }

    /// Make every object under `tree` local, for a command that reads files.
    /// With an object fetcher a tree can be present without what it names, so
    /// presence proves nothing and the closure is fetched.
    fn ensure_whole_tree(&self, tree: &Oid) -> Result<(), Error> {
        if self.object_fetcher.borrow().is_some() {
            self.fetch_object(tree)
        } else {
            self.ensure_local(tree)
        }
    }

    pub fn ensure_local_with_tip(&self, oid: &Oid, tip: &Oid) -> Result<(), Error> {
        if !self.has_local(oid)? {
            self.fetch_object_with_tip(oid, Some(tip))?;
        }
        Ok(())
    }

    pub fn push(&self, updates: &[RefUpdate]) -> Result<(), Error> {
        self.push_with(updates, false)
    }

    /// `push`, negotiating what the remote already has instead of trusting its
    /// advertised refs alone. For a push whose history reaches commits the
    /// remote holds under no advertised ref -- a session rooted on the
    /// commit its content came from -- this is what keeps the pack to the new
    /// commits; a remote that cannot negotiate gets the whole history, which is
    /// correct and merely larger.
    pub fn push_negotiating(&self, updates: &[RefUpdate]) -> Result<(), Error> {
        self.push_with(updates, true)
    }

    fn push_with(&self, updates: &[RefUpdate], negotiate: bool) -> Result<(), Error> {
        if updates.is_empty() {
            return Ok(());
        }
        let remote = self
            .remote
            .as_deref()
            .ok_or_else(|| "no remote".to_string())?;
        let mut arguments = Vec::new();
        if negotiate {
            arguments.extend(["-c".to_string(), "push.negotiate=true".to_string()]);
        }
        arguments.extend(["push".to_string(), "--quiet".to_string()]);
        if updates.len() > 1 {
            arguments.push("--atomic".to_string());
        }
        let legacy_reads = self.legacy_reads.borrow().clone();
        for update in updates {
            let expected = match (&update.expected, legacy_reads.get(&update.refname)) {
                // Read under the pre-rename name: this write creates the v4 ref.
                (Some(expected), Some(legacy)) if expected == legacy => "",
                (expected, _) => expected.as_ref().map(Oid::as_str).unwrap_or(""),
            };
            arguments.push(format!("--force-with-lease={}:{expected}", update.refname));
        }
        arguments.push(remote.to_string());
        for update in updates {
            let new = update.new.as_ref().map(Oid::as_str).unwrap_or("");
            arguments.push(format!("{new}:{}", update.refname));
        }
        let argument_refs: Vec<&str> = arguments.iter().map(String::as_str).collect();
        let output = self.output(&argument_refs)?;
        if output.status.success() {
            let mut legacy_reads = self.legacy_reads.borrow_mut();
            for update in updates {
                legacy_reads.remove(&update.refname);
            }
            drop(legacy_reads);
            if let Err(error) = self.update_local_refs(updates) {
                eprintln!(
                    "session-protocol: warning: push succeeded but local refs were not advanced: {error}"
                );
            }
            if let Some(tip) = self.pushed_remote_tip(updates) {
                *self.remote_tip.borrow_mut() = Some(tip);
            }
            Ok(())
        } else {
            Err((self.output_error("git push", &output)))
        }
    }

    /// Resolve ancestry syntax against an explicit commit, never ambient refs.
    pub fn ancestor_revision(&self, base: &Oid, suffix: &str) -> Result<Oid, Error> {
        if !suffix
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'^' | b'~'))
        {
            return Err((format!("invalid ancestry suffix {suffix:?}")).into());
        }
        self.ensure_local(base)?;
        let output = self.output(&[
            "rev-parse",
            "--verify",
            &format!("{base}{suffix}^{{commit}}"),
        ])?;
        if !output.status.success() {
            return Err((self.output_error("git rev-parse", &output)));
        }
        Oid::parse_line(&output.stdout, "resolved revision")
    }

    /// Whether `ancestor` is `descendant` or reachable from it. Both are
    /// fetched first if the store lacks them, as `ancestor_revision` does.
    pub fn is_ancestor(&self, ancestor: &Oid, descendant: &Oid) -> Result<bool, Error> {
        self.ensure_local(descendant)?;
        self.ensure_local(ancestor)?;
        let output = self.output(&[
            "merge-base",
            "--is-ancestor",
            ancestor.as_str(),
            descendant.as_str(),
        ])?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err((self.output_error("git merge-base --is-ancestor", &output))),
        }
    }

    /// The best common ancestor of two commits, or None when they share none.
    pub fn merge_base(&self, a: &Oid, b: &Oid) -> Result<Option<Oid>, Error> {
        self.ensure_local(a)?;
        self.ensure_local(b)?;
        let output = self.output(&["merge-base", a.as_str(), b.as_str()])?;
        match output.status.code() {
            Some(0) => Oid::parse_line(&output.stdout, "merge base").map(Some),
            Some(1) => Ok(None),
            _ => Err((self.output_error("git merge-base", &output))),
        }
    }

    /// Read history using the same local object store as reconciliation.
    /// Paths are literal, and external diff/textconv programs are disabled.
    pub fn history(
        &self,
        head: &Oid,
        query: HistoryQuery,
        path: Option<&str>,
    ) -> Result<String, Error> {
        self.ensure_local(head)?;
        let count;
        let from;
        let mut arguments = vec!["--no-pager", "--literal-pathspecs", "-c", "color.ui=false"];
        match query {
            HistoryQuery::Log { count: limit } => {
                count = format!("--max-count={limit}");
                arguments.extend([
                    "log",
                    "--first-parent",
                    "--abbrev=12",
                    "--format=%h  %aI  %an  %s",
                    &count,
                ]);
            }
            HistoryQuery::Show => arguments.extend([
                "show",
                "--format=fuller",
                "--root",
                "--diff-merges=first-parent",
                "--no-ext-diff",
                "--no-textconv",
            ]),
            HistoryQuery::Diff { from: base } => {
                self.ensure_local(&base)?;
                from = base.to_string();
                arguments.extend(["diff", "--no-ext-diff", "--no-textconv", &from]);
            }
        }
        arguments.extend([head.as_str(), "--"]);
        if let Some(path) = path.filter(|p| !p.is_empty()) {
            arguments.push(path);
        }
        let output = self.output(&arguments)?;
        if !output.status.success() {
            return Err((self.output_error("reading Git history", &output)));
        }
        Ok(String::from_utf8_lossy(&output.stdout).into_owned())
    }

    pub fn git_version(&self) -> Result<String, Error> {
        let output = self.output(&["version"])?;
        if !output.status.success() {
            return Err((self.output_error("git version", &output)));
        }
        let stdout = String::from_utf8(output.stdout)
            .map_err(|_| "git version returned non-UTF-8 output".to_string())?;
        Ok(stdout
            .trim()
            .strip_prefix("git version ")
            .map(str::to_string)
            .ok_or_else(|| format!("unexpected git version output {stdout:?}"))?)
    }

    fn command(&self) -> Command {
        #[cfg(test)]
        self.command_count.set(self.command_count.get() + 1);
        let mut command = Command::new("git");
        command
            .arg("-C")
            .arg(&self.dir)
            .env("GIT_TERMINAL_PROMPT", "0");
        command
    }

    fn output(&self, arguments: &[&str]) -> Result<Output, Error> {
        Ok(self
            .command()
            .args(arguments)
            .output()
            .map_err(|error| format!("failed to run git: {error}"))?)
    }

    fn output_error(&self, action: &str, output: &Output) -> Error {
        Error::Git {
            action: action.to_string(),
            status: output.status.code(),
            stderr: String::from_utf8_lossy(&output.stderr).trim().to_string(),
        }
    }

    fn read_local_ref(&self, refname: &str) -> Result<Option<Oid>, Error> {
        if !self.git_dir.join("reftable").exists() {
            return self.read_files_ref(refname, 0);
        }
        self.read_local_ref_with_git(refname)
    }

    fn read_files_ref(&self, refname: &str, depth: usize) -> Result<Option<Oid>, Error> {
        if depth > 8 {
            return Err((format!("symbolic ref {refname:?} is too deep")).into());
        }
        let path = self.loose_ref_path(refname)?;
        match fs::read_to_string(&path) {
            Ok(value) => {
                let value = value.trim();
                if let Some(target) = value.strip_prefix("ref: ") {
                    return self.read_files_ref(target, depth + 1);
                }
                return Oid::parse(value, "local ref oid").map(Some);
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => return Err((format!("reading {}: {error}", path.display())).into()),
        }
        let packed_path = self.git_dir.join("packed-refs");
        let packed = match fs::read_to_string(&packed_path) {
            Ok(packed) => packed,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(error) => {
                return Err((format!("reading {}: {error}", packed_path.display())).into())
            }
        };
        for line in packed.lines() {
            if line.is_empty() || line.starts_with('#') || line.starts_with('^') {
                continue;
            }
            let Some((oid, name)) = line.split_once(' ') else {
                return Err((format!("malformed packed ref in {}", packed_path.display())).into());
            };
            if name == refname {
                return Oid::parse(oid, "packed local ref oid").map(Some);
            }
        }
        Ok(None)
    }

    fn read_local_ref_with_git(&self, refname: &str) -> Result<Option<Oid>, Error> {
        let output = self.output(&["rev-parse", "--verify", "--quiet", refname])?;
        match output.status.code() {
            Some(0) => {
                let stdout = String::from_utf8(output.stdout)
                    .map_err(|_| "git rev-parse returned non-UTF-8 output".to_string())?;
                Ok(Some(Oid::parse(stdout.trim(), "local ref oid")?))
            }
            Some(1) => Ok(None),
            _ => Err((self.output_error("git rev-parse", &output))),
        }
    }

    fn update_local_refs(&self, updates: &[RefUpdate]) -> Result<(), Error> {
        let updates = updates
            .iter()
            .filter(|update| update.refname.starts_with("refs/caos/"))
            .collect::<Vec<_>>();
        if updates.is_empty() {
            return Ok(());
        }
        let mut child = self
            .command()
            .args(["update-ref", "--stdin"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .map_err(|error| format!("running git update-ref: {error}"))?;
        let written = {
            let stdin = child
                .stdin
                .as_mut()
                .ok_or_else(|| "git update-ref has no standard input".to_string())?;
            updates.iter().try_for_each(|update| match &update.new {
                Some(new) => writeln!(stdin, "update {} {new}", update.refname),
                None => writeln!(stdin, "delete {}", update.refname),
            })
        };
        let output = child
            .wait_with_output()
            .map_err(|error| format!("waiting for git update-ref: {error}"))?;
        written.map_err(|error| format!("writing git update-ref input: {error}"))?;
        if output.status.success() {
            Ok(())
        } else {
            Err((self.output_error("git update-ref", &output)))
        }
    }

    fn pushed_remote_tip(&self, updates: &[RefUpdate]) -> Option<Oid> {
        updates
            .iter()
            .find(|update| {
                update.refname.starts_with(super::refs::SESSIONS_PREFIX) && update.new.is_some()
            })
            .and_then(|update| update.new.clone())
            .or_else(|| {
                updates
                    .iter()
                    .filter_map(|update| update.new.as_ref())
                    .find(|oid| self.read_commit(oid).is_ok())
                    .cloned()
            })
    }

    fn loose_ref_path(&self, refname: &str) -> Result<PathBuf, Error> {
        if !refname.starts_with("refs/")
            || refname
                .split('/')
                .any(|component| component.is_empty() || matches!(component, "." | ".."))
            || refname.contains(['\\', '\0'])
        {
            return Err((format!("unsafe Git ref name {refname:?}")).into());
        }
        Ok(self.git_dir.join(refname))
    }

    fn spawn_batch(&self) -> Result<BatchReader, StoreError> {
        let mut child = self
            .command()
            .env("GIT_NO_LAZY_FETCH", "1")
            .args(["cat-file", "--batch-command"])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|error| StoreError::Other(format!("failed to run git cat-file: {error}")))?;
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| StoreError::Other("git cat-file has no stdin".to_string()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| StoreError::Other("git cat-file has no stdout".to_string()))?;
        Ok(BatchReader {
            child,
            stdin,
            stdout: BufReader::new(stdout),
        })
    }

    fn reset_batch(&self) {
        if let Some(mut batch) = self.batch.borrow_mut().take() {
            let _ = batch.child.kill();
            let _ = batch.child.wait();
        }
    }

    fn read_batch_once(&self, oid: &Oid, contents: bool) -> Result<BatchResult, StoreError> {
        let mut batch_slot = self.batch.borrow_mut();
        if batch_slot.is_none() {
            *batch_slot = Some(self.spawn_batch()?);
        }
        let batch = batch_slot.as_mut().expect("batch reader was initialized");
        if let Err(error) = writeln!(
            batch.stdin,
            "{} {oid}",
            if contents { "contents" } else { "info" }
        )
        .and_then(|_| batch.stdin.flush())
        {
            return Ok(BatchResult::Dead(error.to_string()));
        }
        let mut header = String::new();
        match batch.stdout.read_line(&mut header) {
            Ok(0) => return Ok(BatchResult::Dead("unexpected end of output".to_string())),
            Ok(_) => {}
            Err(error) => return Ok(BatchResult::Dead(error.to_string())),
        }
        let header = header.trim_end_matches(&['\r', '\n'][..]);
        if header == format!("{oid} missing") {
            return Ok(BatchResult::Missing);
        }
        let fields: Vec<&str> = header.split_whitespace().collect();
        if fields.len() != 3 || fields[0] != oid.as_str() {
            return Err(StoreError::Other(format!(
                "invalid git cat-file response {header:?}"
            )));
        }
        let size = fields[2]
            .parse::<usize>()
            .map_err(|_| StoreError::Other(format!("invalid git cat-file response {header:?}")))?;
        if !contents {
            return Ok(BatchResult::Object {
                kind: fields[1].to_string(),
                bytes: Vec::new(),
            });
        }
        let mut bytes = vec![0; size];
        if let Err(error) = batch.stdout.read_exact(&mut bytes) {
            return Ok(BatchResult::Dead(error.to_string()));
        }
        let mut newline = [0];
        if let Err(error) = batch.stdout.read_exact(&mut newline) {
            return Ok(BatchResult::Dead(error.to_string()));
        }
        if newline[0] != b'\n' {
            return Err(StoreError::Other(
                "invalid git cat-file object terminator".to_string(),
            ));
        }
        Ok(BatchResult::Object {
            kind: fields[1].to_string(),
            bytes,
        })
    }

    fn read_object(&self, oid: &Oid, expected: &'static str) -> Result<Vec<u8>, StoreError> {
        if self.batch_dirty.replace(false) {
            self.reset_batch();
        }
        let mut restarted = false;
        let mut fetched = false;
        loop {
            match self.read_batch_once(oid, true)? {
                BatchResult::Object { kind, bytes } => {
                    if kind != expected {
                        return Err(StoreError::WrongType {
                            oid: oid.clone(),
                            expected,
                        });
                    }
                    return Ok(bytes);
                }
                BatchResult::Missing if self.remote.is_some() && !fetched => {
                    self.fetch_missing(oid).map_err(StoreError::from)?;
                    fetched = true;
                    self.reset_batch();
                }
                BatchResult::Missing => return Err(StoreError::Missing(oid.clone())),
                BatchResult::Dead(_) if !restarted => {
                    self.reset_batch();
                    if self.remote.is_some()
                        && !fetched
                        && !self.has_local(oid).map_err(StoreError::from)?
                    {
                        self.fetch_missing(oid).map_err(StoreError::from)?;
                        fetched = true;
                    } else {
                        restarted = true;
                    }
                }
                BatchResult::Dead(error) => {
                    return Err(StoreError::Other(format!(
                        "git cat-file batch reader died: {error}"
                    )))
                }
            }
        }
    }

    fn write_object(&self, kind: ObjectKind, bytes: &[u8]) -> Result<Oid, StoreError> {
        let oid = object_id(kind, bytes);
        let object_dir = self.git_dir.join("objects").join(&oid.as_str()[..2]);
        let object_path = object_dir.join(&oid.as_str()[2..]);
        if object_path.try_exists().map_err(|error| {
            StoreError::Other(format!("checking {}: {error}", object_path.display()))
        })? {
            self.batch_dirty.set(true);
            return Ok(oid);
        }

        fs::create_dir_all(&object_dir).map_err(|error| {
            StoreError::Other(format!("creating {}: {error}", object_dir.display()))
        })?;
        let temporary_path = loop {
            let sequence = NEXT_OBJECT_TEMP.fetch_add(1, Ordering::Relaxed);
            let path =
                object_dir.join(format!(".caos_tmp_obj_{}_{}", std::process::id(), sequence));
            match OpenOptions::new().write(true).create_new(true).open(&path) {
                Ok(file) => break (path, file),
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => {
                    return Err(StoreError::Other(format!(
                        "creating temporary Git object {}: {error}",
                        path.display()
                    )))
                }
            }
        };
        let (temporary_path, file) = temporary_path;
        let write_result = (|| -> Result<(), std::io::Error> {
            let mut encoder = ZlibEncoder::new(file, Compression::default());
            write!(encoder, "{} {}\0", kind.as_str(), bytes.len())?;
            encoder.write_all(bytes)?;
            drop(encoder.finish()?);
            fs::set_permissions(&temporary_path, fs::Permissions::from_mode(0o444))?;
            Ok(())
        })();
        if let Err(error) = write_result {
            let _ = fs::remove_file(&temporary_path);
            return Err(StoreError::Other(format!(
                "writing Git object {}: {error}",
                object_path.display()
            )));
        }

        if object_path.try_exists().map_err(|error| {
            StoreError::Other(format!("checking {}: {error}", object_path.display()))
        })? {
            fs::remove_file(&temporary_path).map_err(|error| {
                StoreError::Other(format!("removing {}: {error}", temporary_path.display()))
            })?;
        } else {
            fs::rename(&temporary_path, &object_path).map_err(|error| {
                let _ = fs::remove_file(&temporary_path);
                StoreError::Other(format!(
                    "installing Git object {}: {error}",
                    object_path.display()
                ))
            })?;
        }
        self.batch_dirty.set(true);
        Ok(oid)
    }
}

impl Drop for GitStore {
    fn drop(&mut self) {
        self.reset_batch();
    }
}

impl ObjectStore for GitStore {
    fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, StoreError> {
        self.read_object(oid, "blob")
    }

    fn read_tree(&self, oid: &Oid) -> Result<Vec<TreeEntry>, StoreError> {
        let bytes = self.read_object(oid, "tree")?;
        parse_tree_bytes(oid, &bytes)
    }

    fn read_commit(&self, oid: &Oid) -> Result<CommitInfo, StoreError> {
        let bytes = self.read_object(oid, "commit")?;
        parse_commit_bytes(oid, &bytes)
    }

    fn write_blob(&mut self, bytes: &[u8]) -> Result<Oid, StoreError> {
        self.write_object(ObjectKind::Blob, bytes)
    }

    fn write_tree(&mut self, entries: &[TreeEntry]) -> Result<Oid, StoreError> {
        if !is_canonical_tree_order(entries) {
            return Err(StoreError::Other(
                "tree entries are not in canonical order".to_string(),
            ));
        }
        self.write_object(ObjectKind::Tree, &encode_tree_bytes(entries))
    }

    fn write_commit(&mut self, commit: &CommitInfo) -> Result<Oid, StoreError> {
        let oid = self.write_object(ObjectKind::Commit, &encode_commit_bytes(commit))?;
        self.written_commits.borrow_mut().insert(oid.clone());
        Ok(oid)
    }
}

impl CodeOps for GitStore {
    fn is_ancestor(&self, ancestor: &Oid, descendant: &Oid) -> Result<bool, Error> {
        if ancestor == descendant {
            return Ok(true);
        }
        // Gitlinks do not bring their target commits into a session fetch.
        // Raw Git needs both histories locally, just as read_commit does.
        self.ensure_local(ancestor)?;
        self.ensure_local(descendant)?;
        let output = self.output(&[
            "merge-base",
            "--is-ancestor",
            ancestor.as_str(),
            descendant.as_str(),
        ])?;
        match output.status.code() {
            Some(0) => Ok(true),
            Some(1) => Ok(false),
            _ => Err((self.output_error("git merge-base", &output))),
        }
    }

    fn tree_of(&self, commit: &Oid) -> Result<Oid, Error> {
        self.read_commit(commit)
            .map(|commit| commit.tree)
            .map_err(Error::from)
    }

    fn merge(&mut self, base: &Oid, ours: &Oid, theirs: &Oid) -> Result<MergeOutcome, Error> {
        let base_commit = self.read_commit(base).map_err(Error::from)?;
        let ours_tree = self.tree_of(ours)?;
        let theirs_tree = self.tree_of(theirs)?;
        // git merges files, and a commit can be read, or minted, without its
        // tree ever being local.
        for tree in [&base_commit.tree, &ours_tree, &theirs_tree] {
            self.ensure_whole_tree(tree)?;
        }
        self.merge_over(base, &base_commit, ours_tree, theirs_tree)
    }

    fn commit(
        &mut self,
        tree: &Oid,
        parents: &[Oid],
        message: &str,
        signature: &Signature,
    ) -> Result<Oid, Error> {
        self.write_commit(&CommitInfo {
            tree: tree.clone(),
            parents: parents.to_vec(),
            author: signature.clone(),
            committer: signature.clone(),
            extra_headers: Vec::new(),
            message: message.as_bytes().to_vec(),
        })
        .map_err(Error::from)
    }

    fn implementation(&self) -> String {
        format!(
            "git-merge-tree/{}",
            self.git_version().unwrap_or_else(|_| "unknown".to_string())
        )
    }
}

impl GitStore {
    /// Merge `theirs` into `ours` as git would, from the base the two commits
    /// share. Both must be local (`ensure_local`), with their ancestry reachable
    /// from this store's remote: a session whose root parents its content
    /// commit shares that commit's history with the repository it came from, so
    /// git finds the base on its own, and with nothing to share it refuses.
    pub fn merge_commits(&self, ours: &Oid, theirs: &Oid) -> Result<MergeOutcome, Error> {
        self.merge_tree(ours, theirs)
    }

    /// Merge `theirs` into `ours` from `base_tree` rather than from a base
    /// their histories share: for two commits git finds no base for, such as a
    /// session rooted on G3 and a commit of the repository its content was
    /// seeded from. The base is a parentless synthetic commit of that tree.
    pub fn merge_commits_over(
        &mut self,
        base_tree: &Oid,
        ours: &Oid,
        theirs: &Oid,
    ) -> Result<MergeOutcome, Error> {
        let ours_commit = self.read_commit(ours).map_err(Error::from)?;
        let theirs_tree = self.tree_of(theirs)?;
        let base_commit = CommitInfo {
            tree: base_tree.clone(),
            parents: Vec::new(),
            author: ours_commit.author.clone(),
            committer: ours_commit.committer.clone(),
            extra_headers: Vec::new(),
            message: b"caos merge base\n".to_vec(),
        };
        let base = self.write_commit(&base_commit).map_err(Error::from)?;
        self.merge_over(&base, &base_commit, ours_commit.tree, theirs_tree)
    }

    /// Merge two trees as children of the commit `base`, whose content is
    /// `base_commit`: each becomes a synthetic head on it, so git merges them
    /// from exactly that base.
    fn merge_over(
        &mut self,
        base: &Oid,
        base_commit: &CommitInfo,
        ours_tree: Oid,
        theirs_tree: Oid,
    ) -> Result<MergeOutcome, Error> {
        let synthetic_head = |tree: Oid, message: &[u8]| CommitInfo {
            tree,
            parents: vec![base.clone()],
            author: base_commit.author.clone(),
            committer: base_commit.committer.clone(),
            extra_headers: Vec::new(),
            message: message.to_vec(),
        };
        let ours_head = self
            .write_commit(&synthetic_head(ours_tree, b"caos merge ours\n"))
            .map_err(Error::from)?;
        let theirs_head = self
            .write_commit(&synthetic_head(theirs_tree, b"caos merge theirs\n"))
            .map_err(Error::from)?;
        self.merge_tree(&ours_head, &theirs_head)
    }

    /// `git merge-tree --write-tree` of two commits: the merged tree, or the
    /// paths that conflict.
    fn merge_tree(&self, ours: &Oid, theirs: &Oid) -> Result<MergeOutcome, Error> {
        let output = self.output(&[
            "merge-tree",
            "--write-tree",
            "--name-only",
            "--no-messages",
            ours.as_str(),
            theirs.as_str(),
        ])?;
        if !matches!(output.status.code(), Some(0 | 1)) {
            return Err((self.output_error("git merge-tree", &output)));
        }
        let stdout = String::from_utf8(output.stdout)
            .map_err(|_| "git merge-tree returned non-UTF-8 output".to_string())?;
        let mut lines = stdout.lines();
        let tree = lines
            .next()
            .ok_or_else(|| "git merge-tree returned no tree".to_string())?;
        let tree = Oid::parse(tree, "merged tree")?;
        if output.status.success() {
            Ok(MergeOutcome::Merged { tree })
        } else {
            let mut paths: Vec<String> = lines
                .filter(|line| !line.is_empty())
                .map(str::to_string)
                .collect();
            paths.sort();
            paths.dedup();
            Ok(MergeOutcome::Conflict { paths })
        }
    }
}

#[cfg(all(test, feature = "git-cli"))]
mod tests {
    use std::collections::HashSet;
    use std::fs;
    use std::os::unix::fs::MetadataExt as _;
    use std::path::{Path, PathBuf};
    use std::process::{Command, Output, Stdio};
    use std::sync::atomic::{AtomicU64, Ordering};

    use super::*;
    use crate::v3::fixtures::golden;
    use crate::v3::oid::{ensure_genesis, g3};
    use crate::v3::reconcile::{reconcile, RECONCILE_MESSAGE};
    use crate::v3::records::SourceTreeResolution;
    use crate::v3::tree::{canonical_tree_order, Mode, Snapshot, TreeBuilder};
    use crate::v3::validate_spine;

    #[test]
    fn scratch_names_are_isolated_and_lifetime_owned() {
        let mut first = GitStore::scratch("same-name", "unused").unwrap();
        let second = GitStore::scratch("same-name", "unused").unwrap();
        let first_path = first.dir.clone();
        let second_path = second.dir.clone();
        assert_ne!(first_path, second_path);
        let oid = first.write_blob(b"retained").unwrap();
        assert_eq!(first.read_blob(&oid).unwrap(), b"retained");
        drop(second);
        assert!(!second_path.exists());
        assert!(first_path.exists());
        assert_eq!(first.read_blob(&oid).unwrap(), b"retained");
        drop(first);
        assert!(!first_path.exists());
    }

    #[test]
    fn local_presence_reuses_batch_and_recovers_after_writes_and_death() {
        let mut store = GitStore::scratch("presence", "unused").unwrap();
        let oid = store.write_blob(&vec![42; 1_000_000]).unwrap();
        let missing = Oid::parse(&"a".repeat(40), "test").unwrap();
        let before = store.command_count.get();
        assert!(store.has_local(&oid).unwrap());
        let pid = store.batch.borrow().as_ref().unwrap().child.id();
        for _ in 0..20 {
            assert!(!store.has_local(&missing).unwrap());
            assert!(store.has_local(&oid).unwrap());
        }
        assert_eq!(store.command_count.get(), before + 1);
        assert_eq!(store.batch.borrow().as_ref().unwrap().child.id(), pid);
        // Interleaved contents reads must not desynchronize the info stream.
        assert_eq!(store.read_blob(&oid).unwrap(), vec![42; 1_000_000]);
        let added = store.write_blob(b"new").unwrap();
        assert!(store.has_local(&added).unwrap());
        store
            .batch
            .borrow_mut()
            .as_mut()
            .unwrap()
            .child
            .kill()
            .unwrap();
        store
            .batch
            .borrow_mut()
            .as_mut()
            .unwrap()
            .child
            .wait()
            .unwrap();
        assert!(store.has_local(&oid).unwrap());
    }

    static NEXT_DIRECTORY: AtomicU64 = AtomicU64::new(1);

    struct TestDirectory(PathBuf);

    impl TestDirectory {
        fn new(label: &str) -> TestDirectory {
            let path = std::env::temp_dir().join(format!(
                "session-protocol-git-{label}-{}-{}",
                std::process::id(),
                NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
            ));
            fs::create_dir(&path).expect("create test directory");
            TestDirectory(path)
        }

        fn child(&self, name: &str) -> PathBuf {
            self.0.join(name)
        }
    }

    impl Drop for TestDirectory {
        fn drop(&mut self) {
            fs::remove_dir_all(&self.0).expect("remove test directory");
        }
    }

    fn init(path: &Path, bare: bool) {
        let mut command = Command::new("git");
        command.args(["init", "--quiet", "--object-format=sha1"]);
        if bare {
            command.arg("--bare");
        }
        let output = command.arg(path).output().expect("run git init");
        assert!(
            output.status.success(),
            "git init failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn add_remote(repository: &Path, remote: &Path) {
        let remote = format!("file://{}", remote.display());
        let output = Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(["remote", "add", "caos"])
            .arg(&remote)
            .output()
            .expect("add git remote");
        assert!(
            output.status.success(),
            "git remote add failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
    }

    fn git_output(repository: &Path, arguments: &[&str]) -> Output {
        Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .output()
            .expect("run git")
    }

    fn git_output_with_input(repository: &Path, arguments: &[&str], input: &[u8]) -> Output {
        let mut child = Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(arguments)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .spawn()
            .expect("spawn git");
        child
            .stdin
            .as_mut()
            .expect("git stdin")
            .write_all(input)
            .expect("write git stdin");
        drop(child.stdin.take());
        child.wait_with_output().expect("wait for git")
    }

    fn require_git(action: &str, output: Output) -> Output {
        assert!(
            output.status.success(),
            "{action} failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output
    }

    fn git_stdout(repository: &Path, arguments: &[&str]) -> Vec<u8> {
        require_git("git command", git_output(repository, arguments)).stdout
    }

    fn hash_object(repository: &Path, kind: &str, bytes: &[u8]) -> Oid {
        let output = require_git(
            "git hash-object",
            git_output_with_input(repository, &["hash-object", "-t", kind, "--stdin"], bytes),
        );
        Oid::parse(
            String::from_utf8(output.stdout)
                .expect("hash-object output is UTF-8")
                .trim(),
            "git hash-object oid",
        )
        .expect("parse hash-object oid")
    }

    fn loose_object_path(store: &GitStore, oid: &Oid) -> PathBuf {
        store
            .git_dir
            .join("objects")
            .join(&oid.as_str()[..2])
            .join(&oid.as_str()[2..])
    }

    fn object_inventory(repository: &Path) -> HashSet<String> {
        let output = git_stdout(
            repository,
            &[
                "cat-file",
                "--batch-all-objects",
                "--batch-check=%(objectname) %(objecttype)",
            ],
        );
        String::from_utf8(output)
            .expect("object inventory is UTF-8")
            .lines()
            .map(str::to_string)
            .collect()
    }

    fn configure_object_fetch(repository: &Path) {
        let output = Command::new("git")
            .arg("-C")
            .arg(repository)
            .args(["config", "uploadpack.allowAnySHA1InWant", "true"])
            .output()
            .expect("configure git remote");
        assert!(output.status.success());
    }

    fn signature() -> Signature {
        Signature {
            name: "Git Store".to_string(),
            email: "git-store@example.com".to_string(),
            time: 1_700_000_000,
            offset: "+0000".to_string(),
        }
    }

    fn oid(character: char) -> Oid {
        Oid::parse(&character.to_string().repeat(40), "test oid").unwrap()
    }

    fn write_commit(store: &mut GitStore, tree: &Oid, parents: &[Oid], message: &str) -> Oid {
        store
            .write_commit(&CommitInfo {
                tree: tree.clone(),
                parents: parents.to_vec(),
                author: signature(),
                committer: signature(),
                extra_headers: Vec::new(),
                message: message.as_bytes().to_vec(),
            })
            .expect("write commit")
    }

    fn update_tree(store: &mut GitStore, base: Option<&Oid>, path: &str, value: &[u8]) -> Oid {
        let mut builder = TreeBuilder::from(base.cloned());
        builder.put(path, Mode::Blob, value.to_vec());
        builder.build(store).expect("build tree")
    }

    fn remote_and_client(label: &str) -> (TestDirectory, PathBuf, PathBuf) {
        let directory = TestDirectory::new(label);
        let remote = directory.child("remote.git");
        let client = directory.child("client");
        init(&remote, true);
        init(&client, false);
        add_remote(&client, &remote);
        (directory, remote, client)
    }

    #[test]
    fn write_and_read_round_trip() {
        let directory = TestDirectory::new("round-trip");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");

        let first = store.write_blob(b"first\n").expect("write first blob");
        let second = store.write_blob(b"second\n").expect("write second blob");
        let mut entries = vec![
            TreeEntry {
                name: "second".to_string(),
                mode: Mode::Executable,
                oid: second.clone(),
            },
            TreeEntry {
                name: "first".to_string(),
                mode: Mode::Blob,
                oid: first.clone(),
            },
        ];
        canonical_tree_order(&mut entries);
        let tree = store.write_tree(&entries).expect("write tree");
        let commit_info = CommitInfo {
            tree: tree.clone(),
            parents: Vec::new(),
            author: signature(),
            committer: signature(),
            extra_headers: Vec::new(),
            message: b"round trip\n".to_vec(),
        };
        let commit = store.write_commit(&commit_info).expect("write commit");

        assert_eq!(store.read_blob(&first).unwrap(), b"first\n");
        assert_eq!(store.read_blob(&second).unwrap(), b"second\n");
        assert_eq!(store.read_tree(&tree).unwrap(), entries);
        assert_eq!(store.read_commit(&commit).unwrap(), commit_info);
        assert_eq!(ensure_genesis(&mut store), Ok(g3()));

        let mut noncanonical = store.read_tree(&tree).unwrap();
        noncanonical.reverse();
        assert_eq!(
            store.write_tree(&noncanonical),
            Err(StoreError::Other(
                "tree entries are not in canonical order".to_string()
            ))
        );
    }

    #[test]
    fn loose_objects_match_git_and_pass_strict_fsck() {
        let directory = TestDirectory::new("loose-objects");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");

        let blob_bytes = b"loose object contents\n";
        let blob = store.write_blob(blob_bytes).expect("write blob");
        assert_eq!(blob, hash_object(&repository, "blob", blob_bytes));

        let entries = vec![TreeEntry {
            name: "message.txt".to_string(),
            mode: Mode::Blob,
            oid: blob.clone(),
        }];
        let tree_bytes = encode_tree_bytes(&entries);
        let tree = store.write_tree(&entries).expect("write tree");
        assert_eq!(tree, hash_object(&repository, "tree", &tree_bytes));

        let commit_info = CommitInfo {
            tree: tree.clone(),
            parents: Vec::new(),
            author: signature(),
            committer: signature(),
            extra_headers: Vec::new(),
            message: b"loose commit\n".to_vec(),
        };
        let commit_bytes = encode_commit_bytes(&commit_info);
        let commit = store.write_commit(&commit_info).expect("write commit");
        assert_eq!(commit, hash_object(&repository, "commit", &commit_bytes));

        for (oid, kind) in [(&blob, "blob"), (&tree, "tree"), (&commit, "commit")] {
            assert_eq!(
                git_stdout(&repository, &["cat-file", "-t", oid.as_str()]),
                format!("{kind}\n").as_bytes()
            );
            assert_eq!(
                git_stdout(&repository, &["rev-parse", oid.as_str()]),
                format!("{oid}\n").as_bytes()
            );
            let mode = fs::metadata(loose_object_path(&store, oid))
                .expect("loose object metadata")
                .permissions()
                .mode()
                & 0o777;
            assert_eq!(mode, 0o444);
        }
        assert_eq!(
            git_stdout(&repository, &["cat-file", "-p", blob.as_str()]),
            blob_bytes
        );
        let pretty_tree = git_stdout(&repository, &["cat-file", "-p", tree.as_str()]);
        assert_eq!(
            pretty_tree,
            format!("100644 blob {blob}\tmessage.txt\n").as_bytes()
        );
        assert_eq!(
            git_stdout(&repository, &["cat-file", "-p", commit.as_str()]),
            commit_bytes
        );
        require_git(
            "git fsck --strict",
            git_output(&repository, &["fsck", "--strict"]),
        );
    }

    #[test]
    fn writing_an_existing_loose_object_is_idempotent() {
        let directory = TestDirectory::new("idempotent-object");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");

        let first = store.write_blob(b"same object\n").expect("write object");
        let path = loose_object_path(&store, &first);
        let first_inode = fs::metadata(&path).expect("first metadata").ino();
        let second = store.write_blob(b"same object\n").expect("rewrite object");
        let second_inode = fs::metadata(&path).expect("second metadata").ino();

        assert_eq!(first, second);
        assert_eq!(first_inode, second_inode);
    }

    #[test]
    fn write_then_batch_read_restarts_at_most_once() {
        let directory = TestDirectory::new("batch-after-write");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");

        let first = store.write_blob(b"first\n").expect("write first blob");
        assert_eq!(store.read_blob(&first).unwrap(), b"first\n");
        let commands_after_first_read = store.command_count.get();

        let second = store.write_blob(b"second\n").expect("write second blob");
        assert_eq!(store.command_count.get(), commands_after_first_read);
        // Git builds differ on whether an existing batch process sees a newly
        // installed loose object. Probe that process directly, then verify the
        // public read conservatively restarts it once in either case.
        match store.read_batch_once(&second, true).unwrap() {
            BatchResult::Object { kind, bytes } => {
                assert_eq!(kind, "blob");
                assert_eq!(bytes, b"second\n");
            }
            BatchResult::Missing => {}
            BatchResult::Dead(error) => panic!("batch reader died: {error}"),
        }
        assert_eq!(store.read_blob(&second).unwrap(), b"second\n");
        assert_eq!(store.command_count.get(), commands_after_first_read + 1);
        assert_eq!(store.read_blob(&first).unwrap(), b"first\n");
        assert_eq!(store.command_count.get(), commands_after_first_read + 1);
    }

    #[test]
    fn writing_blobs_spawns_no_git_processes() {
        let directory = TestDirectory::new("write-without-processes");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");
        let commands_before_writes = store.command_count.get();

        for index in 0..200 {
            store
                .write_blob(format!("blob {index}\n").as_bytes())
                .expect("write blob");
        }

        assert_eq!(store.command_count.get(), commands_before_writes);
    }

    #[test]
    fn loose_commit_pushes_to_a_strictly_valid_remote() {
        let (_directory, remote, client) = remote_and_client("loose-push");
        let mut store = GitStore::open(&client, Some("caos")).expect("open git store");
        let blob = store.write_blob(b"pushed contents\n").expect("write blob");
        let tree = store
            .write_tree(&[TreeEntry {
                name: "pushed.txt".to_string(),
                mode: Mode::Blob,
                oid: blob,
            }])
            .expect("write tree");
        let commit = write_commit(&mut store, &tree, &[], "pushed loose commit\n");
        let refname = "refs/caos/test/loose-push";

        store
            .push(&[RefUpdate {
                refname: refname.to_string(),
                expected: None,
                new: Some(commit.clone()),
            }])
            .expect("push loose commit");

        assert_eq!(
            git_stdout(&remote, &["rev-parse", refname]),
            format!("{commit}\n").as_bytes()
        );
        require_git(
            "remote git fsck",
            git_output(&remote, &["fsck", "--strict"]),
        );
    }

    #[test]
    fn pushed_remote_tip_ignores_trees_and_prefers_session_heads() {
        let (_directory, _remote, client) = remote_and_client("push-remote-tip");
        let mut store = GitStore::open(&client, Some("caos")).expect("open git store");
        let tree = store.write_tree(&[]).expect("write empty tree");
        let commit = write_commit(&mut store, &tree, &[], "session head\n");

        store
            .push(&[RefUpdate {
                refname: format!("refs/caos/req/{tree}"),
                expected: None,
                new: Some(tree.clone()),
            }])
            .expect("push request tree");
        assert_eq!(*store.remote_tip.borrow(), None);

        store
            .push(&[
                RefUpdate {
                    refname: "refs/caos/req/another-tree".to_string(),
                    expected: None,
                    new: Some(tree),
                },
                RefUpdate {
                    refname: "refs/caos/v4/sessions/test/head".to_string(),
                    expected: None,
                    new: Some(commit.clone()),
                },
            ])
            .expect("push session head after request tree");
        assert_eq!(*store.remote_tip.borrow(), Some(commit));
    }

    #[test]
    fn push_with_lease_and_read_ref() {
        let (_directory, _remote, client) = remote_and_client("push");
        let mut store = GitStore::open(&client, Some("caos")).expect("open git store");
        let tree = store.write_tree(&[]).expect("write empty tree");
        let first = write_commit(&mut store, &tree, &[], "first\n");
        let second = write_commit(&mut store, &tree, std::slice::from_ref(&first), "second\n");
        let main = "refs/caos/test/main";

        store
            .push(&[RefUpdate {
                refname: main.to_string(),
                expected: None,
                new: Some(first.clone()),
            }])
            .expect("push new ref");
        assert_eq!(store.read_ref(main).unwrap(), Some(first.clone()));
        assert!(store
            .push(&[RefUpdate {
                refname: main.to_string(),
                expected: Some(oid('f')),
                new: Some(second.clone()),
            }])
            .is_err());
        assert_eq!(store.read_ref(main).unwrap(), Some(first.clone()));

        store
            .push(&[RefUpdate {
                refname: main.to_string(),
                expected: Some(first.clone()),
                new: None,
            }])
            .expect("delete ref");
        assert_eq!(store.read_ref(main).unwrap(), None);

        let left = "refs/caos/test/left";
        let right = "refs/caos/test/right";
        store
            .push(&[
                RefUpdate {
                    refname: left.to_string(),
                    expected: None,
                    new: Some(first.clone()),
                },
                RefUpdate {
                    refname: right.to_string(),
                    expected: None,
                    new: Some(second.clone()),
                },
            ])
            .expect("atomic push");
        assert_eq!(store.read_ref(left).unwrap(), Some(first));
        assert_eq!(store.read_ref(right).unwrap(), Some(second));
    }

    /// A session recorded before the rename has only its v3 ref. Reading the v4
    /// name finds it there, and the first write creates the v4 ref, leaving the
    /// v3 ref where it was so a fork by the old name still finds the history.
    #[test]
    fn legacy_session_refs_are_read_and_the_first_write_creates_v4() {
        let (_directory, _remote, client) = remote_and_client("legacy");
        let mut store = GitStore::open(&client, Some("caos")).expect("open git store");
        let tree = store.write_tree(&[]).expect("write empty tree");
        let first = write_commit(&mut store, &tree, &[], "first\n");
        let second = write_commit(&mut store, &tree, std::slice::from_ref(&first), "second\n");
        let head = super::super::refs::head_ref("old-talk").unwrap();
        let legacy = super::super::refs::legacy_ref(&head).unwrap();
        store
            .push(&[RefUpdate {
                refname: legacy.clone(),
                expected: None,
                new: Some(first.clone()),
            }])
            .expect("push legacy ref");

        let reader = GitStore::open(&client, Some("caos")).expect("open git store");
        assert_eq!(reader.fetch_ref(&head).unwrap(), Some(first.clone()));
        reader
            .push(&[RefUpdate {
                refname: head.clone(),
                expected: Some(first.clone()),
                new: Some(second.clone()),
            }])
            .expect("the first write creates the v4 ref");
        assert_eq!(reader.read_ref_exact(&head).unwrap(), Some(second.clone()));
        assert_eq!(reader.read_ref_exact(&legacy).unwrap(), Some(first.clone()));
        // From now on the lease is on the v4 ref itself.
        let third = write_commit(&mut store, &tree, std::slice::from_ref(&second), "third\n");
        assert!(reader
            .push(&[RefUpdate {
                refname: head.clone(),
                expected: Some(first),
                new: Some(third.clone()),
            }])
            .is_err());
        assert_eq!(reader.read_ref(&head).unwrap(), Some(second.clone()));
        reader
            .push(&[RefUpdate {
                refname: head.clone(),
                expected: Some(second),
                new: Some(third.clone()),
            }])
            .expect("a lease on the v4 value");
        assert_eq!(reader.read_ref(&head).unwrap(), Some(third));
    }

    /// A session ref that does not exist yet (a new session, polled until its
    /// first write) costs what it did before the rename: the legacy name rides
    /// along in the same `ls-remote`, it is not another round trip.
    #[test]
    fn a_missing_session_ref_costs_no_extra_round_trip() {
        let (_directory, _remote, client) = remote_and_client("missing-session");
        let store = GitStore::open(&client, Some("caos")).expect("open git store");
        let head = super::super::refs::head_ref("new-talk").unwrap();

        let before = store.command_count.get();
        assert_eq!(store.read_ref(&head).unwrap(), None);
        assert_eq!(store.command_count.get(), before + 1, "read: one ls-remote");

        let before = store.command_count.get();
        assert_eq!(store.fetch_ref(&head).unwrap(), None);
        assert_eq!(
            store.command_count.get(),
            before + 2,
            "fetch: the failed fetch and one ls-remote"
        );
    }

    /// `read_ref` finds a legacy session through the combined `ls-remote`, and a
    /// lease on the value it read expects the v4 ref to be absent.
    #[test]
    fn read_ref_finds_a_legacy_session_in_one_ls_remote() {
        let (_directory, _remote, client) = remote_and_client("legacy-read");
        let mut store = GitStore::open(&client, Some("caos")).expect("open git store");
        let tree = store.write_tree(&[]).expect("write empty tree");
        let first = write_commit(&mut store, &tree, &[], "first\n");
        let second = write_commit(&mut store, &tree, std::slice::from_ref(&first), "second\n");
        let head = super::super::refs::head_ref("old-talk").unwrap();
        let legacy = super::super::refs::legacy_ref(&head).unwrap();
        store
            .push(&[RefUpdate {
                refname: legacy,
                expected: None,
                new: Some(first.clone()),
            }])
            .expect("push legacy ref");

        let reader = GitStore::open(&client, Some("caos")).expect("open git store");
        let before = reader.command_count.get();
        assert_eq!(reader.read_ref(&head).unwrap(), Some(first.clone()));
        assert_eq!(reader.command_count.get(), before + 1);
        reader
            .push(&[RefUpdate {
                refname: head.clone(),
                expected: Some(first),
                new: Some(second.clone()),
            }])
            .expect("the first write creates the v4 ref");
        assert_eq!(reader.read_ref_exact(&head).unwrap(), Some(second));
    }

    #[test]
    fn fetch_after_push_transfers_no_new_objects() {
        let (_directory, _remote, client) = remote_and_client("push-fetch");
        let mut store = GitStore::open(&client, Some("caos")).expect("open git store");
        let tree = update_tree(&mut store, None, "file.txt", b"contents\n");
        let commit = write_commit(&mut store, &tree, &[], "commit\n");
        let refname = "refs/caos/test/push-fetch";

        store
            .push(&[RefUpdate {
                refname: refname.to_string(),
                expected: None,
                new: Some(commit.clone()),
            }])
            .expect("push commit");
        let before = object_inventory(&client);
        let commands_before = store.command_count.get();

        assert_eq!(store.fetch_ref(refname).unwrap(), Some(commit));
        assert_eq!(store.command_count.get(), commands_before + 1);
        assert_eq!(object_inventory(&client), before);
    }

    #[test]
    fn negotiation_tip_fetch_matches_fresh_noop_fetch() {
        let (directory, _remote, writer) = remote_and_client("negotiated-fetch");
        let mut writer_store =
            GitStore::open(&writer, Some("caos")).expect("open writer git store");
        let base_tree = update_tree(&mut writer_store, None, "base.txt", b"base\n");
        let base = write_commit(&mut writer_store, &base_tree, &[], "base\n");
        let refname = "refs/caos/test/negotiated-fetch";
        writer_store
            .push(&[RefUpdate {
                refname: refname.to_string(),
                expected: None,
                new: Some(base.clone()),
            }])
            .expect("push base");

        let negotiated = directory.child("negotiated");
        init(&negotiated, false);
        add_remote(&negotiated, &directory.child("remote.git"));
        let negotiated_store =
            GitStore::open(&negotiated, Some("caos")).expect("open negotiated store");
        assert_eq!(
            negotiated_store.fetch_ref(refname).unwrap(),
            Some(base.clone())
        );

        let tip_tree = update_tree(&mut writer_store, Some(&base_tree), "tip.txt", b"tip\n");
        let tip = write_commit(
            &mut writer_store,
            &tip_tree,
            std::slice::from_ref(&base),
            "tip\n",
        );
        writer_store
            .push(&[RefUpdate {
                refname: refname.to_string(),
                expected: Some(base),
                new: Some(tip.clone()),
            }])
            .expect("advance remote");
        assert_eq!(
            negotiated_store.fetch_ref(refname).unwrap(),
            Some(tip.clone())
        );

        let noop = directory.child("noop");
        init(&noop, false);
        add_remote(&noop, &directory.child("remote.git"));
        let noop_store = GitStore::open(&noop, Some("caos")).expect("open noop store");
        assert_eq!(noop_store.fetch_ref(refname).unwrap(), Some(tip));
        assert_eq!(object_inventory(&negotiated), object_inventory(&noop));
        require_git(
            "negotiated git fsck",
            git_output(&negotiated, &["fsck", "--strict"]),
        );
        require_git("noop git fsck", git_output(&noop, &["fsck", "--strict"]));
    }

    #[test]
    fn handwritten_scratch_repo_is_accepted_by_git() {
        let directory = TestDirectory::new("scratch-layout");
        let remote = directory.child("remote.git");
        init(&remote, true);
        let scratch_name = format!(
            "session-protocol-scratch-{}-{}",
            std::process::id(),
            NEXT_DIRECTORY.fetch_add(1, Ordering::Relaxed)
        );
        let remote_url = format!("file://{}", remote.display());
        let scratch =
            GitStore::scratch(&scratch_name, &remote_url).expect("create handwritten scratch");
        let scratch_path = scratch.dir.clone();
        assert_eq!(scratch.command_count.get(), 0);
        assert_eq!(
            git_stdout(&scratch_path, &["rev-parse", "--git-dir"]),
            b".\n"
        );

        let source = directory.child("source");
        init(&source, false);
        let mut source_store = GitStore::open(&source, None).expect("open source");
        let tree = update_tree(&mut source_store, None, "file.txt", b"contents\n");
        let commit = write_commit(&mut source_store, &tree, &[], "scratch push\n");
        let destination = format!("file://{}", scratch_path.display());
        require_git(
            "push into handwritten scratch",
            git_output(
                &source,
                &[
                    "push",
                    &destination,
                    &format!("{commit}:refs/heads/accepted"),
                ],
            ),
        );
        require_git(
            "handwritten scratch git fsck",
            git_output(&scratch_path, &["fsck", "--strict"]),
        );

        drop(scratch);
        assert!(!scratch_path.exists());
    }

    #[test]
    fn fetch_ref_includes_blobs_and_missing_object_is_lazy_fetched() {
        let (directory, remote, first_client) = remote_and_client("lazy-fetch");
        configure_object_fetch(&remote);
        let mut first_store =
            GitStore::open(&first_client, Some("caos")).expect("open first git store");
        let fetched_blob = first_store
            .write_blob(b"fetched blob\n")
            .expect("write fetched blob");
        let fetched_tree = first_store
            .write_tree(&[TreeEntry {
                name: "fetched.txt".to_string(),
                mode: Mode::Blob,
                oid: fetched_blob.clone(),
            }])
            .expect("write fetched tree");
        let fetched_commit = write_commit(&mut first_store, &fetched_tree, &[], "fetched\n");
        let lazy_blob = first_store
            .write_blob(b"lazy blob\n")
            .expect("write lazy blob");
        let lazy_tree = first_store
            .write_tree(&[TreeEntry {
                name: "lazy.txt".to_string(),
                mode: Mode::Blob,
                oid: lazy_blob.clone(),
            }])
            .expect("write lazy tree");
        let lazy_commit = write_commit(
            &mut first_store,
            &lazy_tree,
            std::slice::from_ref(&fetched_commit),
            "lazy\n",
        );
        let fetched_ref = "refs/caos/test/fetched";
        let lazy_ref = "refs/caos/test/lazy";
        first_store
            .push(&[
                RefUpdate {
                    refname: fetched_ref.to_string(),
                    expected: None,
                    new: Some(fetched_commit.clone()),
                },
                RefUpdate {
                    refname: lazy_ref.to_string(),
                    expected: None,
                    new: Some(lazy_commit.clone()),
                },
            ])
            .expect("push refs");

        let second_client = directory.child("second-client");
        init(&second_client, false);
        add_remote(&second_client, &remote);
        let second_store =
            GitStore::open(&second_client, Some("caos")).expect("open second git store");
        assert_eq!(
            second_store.fetch_ref(fetched_ref).unwrap(),
            Some(fetched_commit.clone())
        );
        assert!(second_store.has_local(&fetched_commit).unwrap());
        assert!(second_store.has_local(&fetched_tree).unwrap());
        assert!(second_store.has_local(&fetched_blob).unwrap());
        assert!(!second_store.has_local(&lazy_blob).unwrap());
        assert!(!second_store.has_local(&lazy_commit).unwrap());
        assert!(second_store
            .is_ancestor(&fetched_commit, &lazy_commit)
            .unwrap());
        assert!(!second_store
            .is_ancestor(&lazy_commit, &fetched_commit)
            .unwrap());
        assert_eq!(second_store.read_blob(&lazy_blob).unwrap(), b"lazy blob\n");
        assert!(second_store.has_local(&lazy_blob).unwrap());
    }

    #[test]
    fn fetch_absent_ref_returns_none() {
        let (_directory, _remote, client) = remote_and_client("absent-ref");
        let store = GitStore::open(&client, Some("caos")).expect("open git store");

        assert_eq!(store.fetch_ref("refs/caos/test/absent"), Ok(None));
    }

    #[test]
    fn golden_spine_uses_real_git_objects() {
        let directory = TestDirectory::new("golden");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");
        let head = golden(&mut store);
        let validated = validate_spine(&store, &head, &mut HashSet::new()).expect("validate spine");
        assert!(!validated.is_empty());
    }

    #[test]
    fn merge_commits_over_an_explicit_base_merges_unrelated_histories() {
        let directory = TestDirectory::new("merge-over");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");
        // The tree both sides were seeded from, recorded in neither history: a
        // session rooted on G3 and the repository its content came from.
        let base_tree = update_tree(&mut store, None, "shared.txt", b"base\n");
        let base_tree = update_tree(&mut store, Some(&base_tree), "kept.txt", b"kept\n");
        let ours_tree = update_tree(&mut store, Some(&base_tree), "ours.txt", b"ours\n");
        let ours = write_commit(&mut store, &ours_tree, &[], "ours\n");
        let theirs_tree = update_tree(&mut store, Some(&base_tree), "shared.txt", b"theirs\n");
        let theirs = write_commit(&mut store, &theirs_tree, &[], "theirs\n");
        assert_eq!(store.merge_base(&ours, &theirs).unwrap(), None);
        assert!(store.merge_commits(&ours, &theirs).is_err());

        let merged = match store
            .merge_commits_over(&base_tree, &ours, &theirs)
            .unwrap()
        {
            MergeOutcome::Merged { tree } => tree,
            MergeOutcome::Conflict { paths } => panic!("unexpected conflict: {paths:?}"),
        };
        let snapshot = Snapshot::new(&store, merged);
        assert_eq!(snapshot.read("ours.txt").unwrap(), Some(b"ours\n".to_vec()));
        assert_eq!(
            snapshot.read("shared.txt").unwrap(),
            Some(b"theirs\n".to_vec())
        );
        assert_eq!(snapshot.read("kept.txt").unwrap(), Some(b"kept\n".to_vec()));

        let conflict_tree = update_tree(&mut store, Some(&base_tree), "shared.txt", b"ours\n");
        let conflict = write_commit(&mut store, &conflict_tree, &[], "conflict\n");
        assert_eq!(
            store
                .merge_commits_over(&base_tree, &conflict, &theirs)
                .unwrap(),
            MergeOutcome::Conflict {
                paths: vec!["shared.txt".to_string()]
            }
        );
    }

    #[test]
    fn code_ops_over_real_history() {
        let directory = TestDirectory::new("code-ops");
        let repository = directory.child("repository");
        init(&repository, false);
        let mut store = GitStore::open(&repository, None).expect("open git store");
        let base_tree = update_tree(&mut store, None, "shared.txt", b"base\n");
        // GitHub's signed commits are ordinary source tree inputs. Keep their
        // headers and object identity through reads, writes, and merges.
        let base_bytes = format!(
            "tree {base_tree}\nauthor Git Store <git-store@example.com> 1700000000 +0000\n\
             committer Git Store <git-store@example.com> 1700000000 +0000\n\
             encoding UTF-8\ngpgsig -----BEGIN PGP SIGNATURE-----\n \n signed data\n \
             -----END PGP SIGNATURE-----\n\nbase\n"
        )
        .into_bytes();
        let base = store.write_object(ObjectKind::Commit, &base_bytes).unwrap();
        let base_info = store.read_commit(&base).expect("read signed code commit");
        assert_eq!(encode_commit_bytes(&base_info), base_bytes);
        assert_eq!(store.write_commit(&base_info).unwrap(), base);
        assert_eq!(base, hash_object(&repository, "commit", &base_bytes));
        assert_eq!(store.tree_of(&base).unwrap(), base_tree);
        let ours_tree = update_tree(&mut store, Some(&base_tree), "ours.txt", b"ours\n");
        let ours = write_commit(
            &mut store,
            &ours_tree,
            std::slice::from_ref(&base),
            "ours\n",
        );
        let theirs_tree = update_tree(&mut store, Some(&base_tree), "theirs.txt", b"theirs\n");
        let theirs = write_commit(
            &mut store,
            &theirs_tree,
            std::slice::from_ref(&base),
            "theirs\n",
        );

        assert!(store.is_ancestor(&base, &base).unwrap());
        assert!(store.is_ancestor(&base, &ours).unwrap());
        assert!(!store.is_ancestor(&ours, &base).unwrap());
        assert!(!store.is_ancestor(&ours, &theirs).unwrap());
        let merge_tree = match store.merge(&base, &ours, &theirs).unwrap() {
            MergeOutcome::Merged { tree } => tree,
            MergeOutcome::Conflict { paths } => panic!("unexpected conflict: {paths:?}"),
        };
        let snapshot = Snapshot::new(&store, merge_tree.clone());
        assert_eq!(snapshot.read("ours.txt").unwrap(), Some(b"ours\n".to_vec()));
        assert_eq!(
            snapshot.read("theirs.txt").unwrap(),
            Some(b"theirs\n".to_vec())
        );

        let merge = write_commit(
            &mut store,
            &merge_tree,
            &[ours.clone(), theirs.clone()],
            "merge\n",
        );
        assert_eq!(store.ancestor_revision(&merge, "^2").unwrap(), theirs);
        assert_eq!(store.ancestor_revision(&merge, "~2").unwrap(), base);
        assert!(store.ancestor_revision(&base, "^").is_err());
        assert!(store.ancestor_revision(&base, ":shared.txt").is_err());
        for _ in 0..2 {
            let log = store
                .history(&merge, HistoryQuery::Log { count: 20 }, None)
                .unwrap();
            assert_eq!(log.lines().count(), 3);
            assert!(log.lines().next().unwrap().ends_with("merge"));
            let diff = store
                .history(&merge, HistoryQuery::Diff { from: ours.clone() }, None)
                .unwrap();
            assert!(diff.contains("+theirs"));
            assert!(!diff.contains("+ours"));
            let show = store
                .history(&merge, HistoryQuery::Show, Some("theirs.txt"))
                .unwrap();
            assert!(show.contains("+theirs"));
            assert!(store
                .history(&base, HistoryQuery::Show, None)
                .unwrap()
                .contains("+base"));
            assert!(
                store
                    .history(&merge, HistoryQuery::Log { count: 20 }, Some("*.txt"))
                    .unwrap()
                    .is_empty(),
                "pathspecs must be literal"
            );
        }

        let conflict_ours_tree = update_tree(&mut store, Some(&base_tree), "shared.txt", b"ours\n");
        let conflict_ours = write_commit(
            &mut store,
            &conflict_ours_tree,
            std::slice::from_ref(&base),
            "conflict ours\n",
        );
        let conflict_theirs_tree =
            update_tree(&mut store, Some(&base_tree), "shared.txt", b"theirs\n");
        let conflict_theirs = write_commit(
            &mut store,
            &conflict_theirs_tree,
            std::slice::from_ref(&base),
            "conflict theirs\n",
        );
        assert_eq!(
            store
                .merge(&base, &conflict_ours, &conflict_theirs)
                .unwrap(),
            MergeOutcome::Conflict {
                paths: vec!["shared.txt".to_string()]
            }
        );

        assert_eq!(
            reconcile(&mut store, &base, &theirs, Some(&base), &signature()).unwrap(),
            SourceTreeResolution::Direct {
                current: base.clone(),
                output: theirs.clone(),
            }
        );

        let merged = reconcile(&mut store, &base, &theirs, Some(&ours), &signature()).unwrap();
        let merged_output = match merged {
            SourceTreeResolution::Merged { merge, output, .. } => {
                assert_eq!(merge.output, Some(output.clone()));
                assert!(merge.implementation.starts_with("git-merge-tree/"));
                output
            }
            resolution => panic!("expected merged resolution, got {resolution:?}"),
        };
        let merged_commit = store.read_commit(&merged_output).unwrap();
        assert_eq!(merged_commit.parents, vec![ours.clone(), theirs.clone()]);
        assert_eq!(merged_commit.tree, merge_tree);
        assert_eq!(merged_commit.message, RECONCILE_MESSAGE.as_bytes());

        assert!(matches!(
            reconcile(
                &mut store,
                &base,
                &conflict_theirs,
                Some(&conflict_ours),
                &signature()
            )
            .unwrap(),
            SourceTreeResolution::Conflict { merge: Some(_), .. }
        ));

        let root_tree = store.write_tree(&[]).unwrap();
        let root = write_commit(&mut store, &root_tree, &[], "root\n");
        let rollback_base_tree = update_tree(&mut store, Some(&root_tree), "base.txt", b"base\n");
        let rollback_base = write_commit(
            &mut store,
            &rollback_base_tree,
            std::slice::from_ref(&root),
            "rollback base\n",
        );
        let rollback_proposal_tree = update_tree(
            &mut store,
            Some(&rollback_base_tree),
            "proposal.txt",
            b"proposal\n",
        );
        let rollback_proposal = write_commit(
            &mut store,
            &rollback_proposal_tree,
            std::slice::from_ref(&rollback_base),
            "rollback proposal\n",
        );
        assert!(matches!(
            reconcile(
                &mut store,
                &rollback_base,
                &rollback_proposal,
                Some(&root),
                &signature()
            )
            .unwrap(),
            SourceTreeResolution::Merged { .. }
        ));

        let equal_tree = update_tree(&mut store, Some(&base_tree), "equal.txt", b"equal\n");
        let equal_current = write_commit(
            &mut store,
            &equal_tree,
            std::slice::from_ref(&base),
            "equal current\n",
        );
        let equal_proposal = write_commit(
            &mut store,
            &equal_tree,
            std::slice::from_ref(&base),
            "equal proposal\n",
        );
        let output = match reconcile(
            &mut store,
            &base,
            &equal_proposal,
            Some(&equal_current),
            &signature(),
        )
        .unwrap()
        {
            SourceTreeResolution::Merged { output, .. } => output,
            other => panic!("equal trees must retain both histories: {other:?}"),
        };
        assert_eq!(store.tree_of(&output).unwrap(), equal_tree);
        assert!(store.is_ancestor(&equal_current, &output).unwrap());
        assert!(store.is_ancestor(&equal_proposal, &output).unwrap());

        // A merge can add ancestry without changing the source tree.
        let upstream = write_commit(
            &mut store,
            &base_tree,
            std::slice::from_ref(&base),
            "upstream metadata\n",
        );
        let proposal = write_commit(
            &mut store,
            &ours_tree,
            &[ours.clone(), upstream.clone()],
            "merge upstream\n",
        );
        let output =
            match reconcile(&mut store, &ours, &proposal, Some(&ours), &signature()).unwrap() {
                SourceTreeResolution::Direct { output, .. } => output,
                other => panic!("merge ancestry must advance the source tree: {other:?}"),
            };
        assert_eq!(output, proposal);
        assert_eq!(store.tree_of(&output).unwrap(), ours_tree);
        assert!(store.is_ancestor(&upstream, &output).unwrap());
    }
}
