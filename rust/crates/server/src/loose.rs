//! The object store is git loose objects and nothing else
//! (design/loose-object-store.md).
//!
//! Every object is one file, `objects/xx/yyyy...`, holding a zlib stream of
//! `<type> <size>\0<content>` written at level 1 ([`LEVEL`]), git's own
//! default for loose objects. The store's filesystem (ext4) does not compress,
//! so this is the only compression the store gets; level 1 roughly halves it
//! for a few microseconds of inflate per object. Since an object id hashes the
//! UNCOMPRESSED bytes, the level never changes an id: objects written at other
//! levels (git's, or this server's earlier level 0) sit beside these.
//!
//! Nothing packs this store, so nothing ever rewrites an object under a
//! reader. What packs used to give for free is ATOMIC PUBLICATION: a pack
//! becomes visible when its index appears, all objects at once. Loose objects
//! appear one file at a time, so every path that brings in many objects at once
//! goes through [`Staging`]: the objects are written and verified somewhere
//! private on the same filesystem, made durable, then renamed into place
//! children first. A reader never sees an object whose references are missing,
//! and a crash part way leaves a closure-complete subset.
//!
//! How durability is paid for is [`SyncMode`], set by `CAOS_LOOSE_SYNC`.

use std::collections::{HashMap, HashSet};
use std::fs::{self, File, OpenOptions};
use std::io::{self, BufRead, BufReader, Read, Write};
use std::os::unix::fs::OpenOptionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::OnceLock;

pub(crate) type Kind = gix::object::Kind;
pub(crate) type Id = gix::ObjectId;

/// The hook this server runs as: git names it, and the server knows it was run
/// as the hook by its own invocation name (see [`is_hook_invocation`]).
const HOOK_NAME: &str = "pre-receive";

/// Make `dir` this server's own hooks directory and return it: a
/// `pre-receive` that is a symlink to this very binary. The server hands git
/// `core.hooksPath = dir` in the environment of the `http-backend` it spawns
/// (`main::git_settings`), so the hook runs for pushes through THIS server and
/// nothing is written into the repository, which other servers, of other
/// builds, share. `dir` must belong to this process (not the shared volume).
pub(crate) fn install_hooks(dir: &Path) -> io::Result<PathBuf> {
    fs::create_dir_all(dir)?;
    let exe = std::env::current_exe()?;
    let temp = dir.join(format!(".{HOOK_NAME}.{}", std::process::id()));
    let _ = fs::remove_file(&temp);
    std::os::unix::fs::symlink(&exe, &temp)?;
    fs::rename(&temp, dir.join(HOOK_NAME))?;
    Ok(dir.to_path_buf())
}

/// Whether this process was started by git as the `pre-receive` hook: git runs
/// the symlink [`install_hooks`] made, so the invocation name is the hook's.
pub(crate) fn is_hook_invocation() -> bool {
    std::env::args_os()
        .next()
        .is_some_and(|arg0| Path::new(&arg0).file_name() == Some(HOOK_NAME.as_ref()))
}

fn other(message: impl Into<String>) -> io::Error {
    io::Error::other(message.into())
}

/// `objects/xx/yyyy...` for `id`, and its fan-out directory.
fn object_path(objects: &Path, id: &Id) -> (PathBuf, PathBuf) {
    let hex = id.to_string();
    let dir = objects.join(&hex[..2]);
    let path = dir.join(&hex[2..]);
    (dir, path)
}

/// The zlib level of every object the server writes: git's own default for
/// loose objects (`core.looseCompression`, which the server also hands git).
pub(crate) const LEVEL: u32 = 1;

/// The id of `(kind, data)` and its loose-object file contents.
fn encode(kind: Kind, data: &[u8]) -> io::Result<(Id, Vec<u8>)> {
    let id = gix::objs::compute_hash(gix::hash::Kind::Sha1, kind, data)
        .map_err(|error| other(format!("hashing {kind}: {error}")))?;
    let mut zlib = flate2::write::ZlibEncoder::new(
        Vec::with_capacity(data.len() / 2 + 64),
        flate2::Compression::new(LEVEL),
    );
    zlib.write_all(format!("{kind} {}\0", data.len()).as_bytes())?;
    zlib.write_all(data)?;
    Ok((id, zlib.finish()?))
}

/// A fresh name for a temporary file in `dir`, unique across threads and
/// processes sharing the store. Not a valid object name, so no reader takes it
/// for one, and [`sweep_temporaries`] knows it by its prefix.
fn temp_path(dir: &Path) -> PathBuf {
    static NEXT: AtomicU64 = AtomicU64::new(0);
    dir.join(format!(
        "{TEMP_PREFIX}{}-{}",
        std::process::id(),
        NEXT.fetch_add(1, Ordering::Relaxed)
    ))
}

const TEMP_PREFIX: &str = "tmp_caos_";

/// Write `bytes` to a new temporary file in `dir`, mode 0444 like git's, and
/// return its path. `sync` fsyncs the data before returning.
fn write_temp(dir: &Path, bytes: &[u8], sync: bool) -> io::Result<PathBuf> {
    let path = temp_path(dir);
    let written = (|| {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o444)
            .open(&path)?;
        file.write_all(bytes)?;
        if sync {
            file.sync_all()?;
        }
        Ok(())
    })();
    match written {
        Ok(()) => Ok(path),
        Err(error) => {
            let _ = fs::remove_file(&path);
            Err(error)
        }
    }
}

/// Whether `path` holds a stored object. A zero-length file is a crash's
/// leftover from a writer that did not fsync, not an object: it is replaced.
fn is_stored(path: &Path) -> bool {
    fs::metadata(path).is_ok_and(|meta| meta.len() > 0)
}

/// How the store makes what it writes survive a crash, from the environment
/// variable `CAOS_LOOSE_SYNC` (read once per process; the `pre-receive` hook
/// inherits it from the server through `http-backend`):
///
/// - `targeted` (the default): fsync exactly what was written. Each object's
///   data before its rename (`sync_data`), then, after the renames, every
///   fan-out directory a rename landed in and `objects/` itself (`sync_all`).
///   On ext4 `data=ordered` (design/loose-object-store.md, section 3) a
///   directory fsync commits the one metadata journal, which carries every
///   earlier rename with it, so the guarantee is the one `full` gives: no name
///   is durable without its data, renames persist in the order issued, and all
///   of a batch's names are durable before [`Staging::publish`] returns, so
///   before git updates a ref to them.
/// - `full`: the original scheme. A batch is flushed with `syncfs` (`sync` off
///   Linux) of the WHOLE filesystem, once before its renames and once after.
///   Correct, but every other writer's dirty pages are flushed too, and
///   concurrent pushes stall one another behind it.
/// - `none`: no fsync at all. For dev and test stacks whose store is
///   disposable; a crash can leave zero-length (poisoned) objects behind.
///
/// An unrecognised value falls back to `targeted`, with a warning.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum SyncMode {
    Targeted,
    Full,
    None,
}

/// The environment variable that sets [`SyncMode`].
pub(crate) const SYNC_ENV: &str = "CAOS_LOOSE_SYNC";

impl SyncMode {
    /// `value` of [`SYNC_ENV`] as a mode; unset or empty is the default.
    fn parse(value: Option<&str>) -> Result<Self, String> {
        match value.map(str::trim) {
            None | Some("") => Ok(Self::Targeted),
            Some(value) => match value.to_ascii_lowercase().as_str() {
                "targeted" => Ok(Self::Targeted),
                "full" => Ok(Self::Full),
                "none" => Ok(Self::None),
                _ => Err(format!(
                    "{SYNC_ENV}={value:?} is not one of full, targeted, none"
                )),
            },
        }
    }

    /// This process's mode, from the environment.
    pub(crate) fn current() -> Self {
        static MODE: OnceLock<SyncMode> = OnceLock::new();
        *MODE.get_or_init(|| {
            let value = std::env::var(SYNC_ENV).ok();
            SyncMode::parse(value.as_deref()).unwrap_or_else(|error| {
                eprintln!("caos: {error}; using targeted");
                SyncMode::Targeted
            })
        })
    }
}

/// `fsync` the directory `dir`, so the names in it survive a crash.
fn sync_dir(dir: &Path) -> io::Result<()> {
    File::open(dir)?.sync_all()
}

/// Make sure the fan-out directory `dir` exists, and say whether this call
/// created it (its parent, `objects/`, then needs an fsync for the new name).
fn ensure_dir(dir: &Path) -> io::Result<bool> {
    match fs::create_dir(dir) {
        Ok(()) => Ok(true),
        Err(error) if error.kind() == io::ErrorKind::AlreadyExists => Ok(false),
        Err(error) if error.kind() == io::ErrorKind::NotFound => {
            fs::create_dir_all(dir)?;
            Ok(true)
        }
        Err(error) => Err(error),
    }
}

/// Store one object durably and return its id: written to a temporary file,
/// fsynced, renamed into place, and the fan-out directory fsynced so the name
/// survives a crash too (and `objects/` when the fan-out directory is new).
/// The caller has already checked that everything the object references is
/// stored. Writing an object that is already there is a no-op, and two writers
/// racing on the same object both succeed: the rename replaces identical
/// content. Per object, `full` and `targeted` are the same; `none` skips the
/// fsyncs ([`SyncMode`]).
pub(crate) fn write_durable(objects: &Path, kind: Kind, data: &[u8]) -> io::Result<Id> {
    write_durable_with(objects, kind, data, SyncMode::current())
}

fn write_durable_with(objects: &Path, kind: Kind, data: &[u8], mode: SyncMode) -> io::Result<Id> {
    let (id, bytes) = encode(kind, data)?;
    let (dir, path) = object_path(objects, &id);
    if is_stored(&path) {
        return Ok(id);
    }
    let sync = mode != SyncMode::None;
    let created = ensure_dir(&dir)?;
    let temp = write_temp(objects, &bytes, sync)?;
    if let Err(error) = fs::rename(&temp, &path) {
        let _ = fs::remove_file(&temp);
        return Err(error);
    }
    if sync {
        sync_dir(&dir)?;
        if created {
            sync_dir(objects)?;
        }
    }
    Ok(id)
}

/// How old a temporary file must be before [`sweep_temporaries`] treats it as a
/// crash's leftover. Several servers share one store (every test stack shares
/// its host's), so a younger file may belong to a live writer between its
/// create and its rename; deleting that makes the writer's rename fail with
/// ENOENT ("writing tree: No such file or directory"). A write takes
/// milliseconds, so this is generous.
const TEMP_GRACE: std::time::Duration = std::time::Duration::from_secs(600);

/// Remove the temporary files a crash left in `objects/`. Called at startup.
/// Files younger than [`TEMP_GRACE`] are left alone: another server sharing
/// this store may be writing them right now.
pub(crate) fn sweep_temporaries(objects: &Path) -> usize {
    sweep_temporaries_older_than(objects, TEMP_GRACE)
}

fn sweep_temporaries_older_than(objects: &Path, grace: std::time::Duration) -> usize {
    let Ok(entries) = fs::read_dir(objects) else {
        return 0;
    };
    let mut removed = 0;
    for entry in entries.filter_map(Result::ok) {
        let name = entry.file_name();
        if !name.to_string_lossy().starts_with(TEMP_PREFIX) {
            continue;
        }
        let stale = entry
            .metadata()
            .and_then(|meta| meta.modified())
            .ok()
            .and_then(|modified| modified.elapsed().ok())
            .is_some_and(|age| age >= grace);
        if stale && fs::remove_file(entry.path()).is_ok() {
            removed += 1;
        }
    }
    removed
}

/// Flush every pending write on the filesystem holding `path`: one flush for a
/// whole batch, instead of one per object. [`SyncMode::Full`] only: it flushes
/// every other writer's pages as well, which is what `targeted` avoids.
fn sync_filesystem(path: &Path) -> io::Result<()> {
    let file = File::open(path)?;
    #[cfg(target_os = "linux")]
    {
        use std::os::fd::AsRawFd;
        extern "C" {
            // libc, resolved against what std already links.
            fn syncfs(fd: std::ffi::c_int) -> std::ffi::c_int;
        }
        if unsafe { syncfs(file.as_raw_fd()) } != 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    }
    #[cfg(not(target_os = "linux"))]
    {
        extern "C" {
            fn sync();
        }
        drop(file);
        unsafe { sync() };
        Ok(())
    }
}

/// The objects `data` references that must be stored before it: a tree's
/// entries (gitlinks excepted: they name separate histories), a commit's tree
/// and parents, a tag's target.
fn references(kind: Kind, data: &[u8]) -> io::Result<Vec<Id>> {
    match kind {
        Kind::Blob => Ok(Vec::new()),
        Kind::Tree => {
            let tree = gix::objs::TreeRef::from_bytes(data, gix::hash::Kind::Sha1)
                .map_err(|error| other(format!("malformed tree: {error}")))?;
            Ok(tree
                .entries
                .iter()
                .filter(|entry| !entry.mode.is_commit())
                .map(|entry| entry.oid.to_owned())
                .collect())
        }
        Kind::Commit => header_ids(data, &[b"tree ", b"parent "]),
        Kind::Tag => header_ids(data, &[b"object "]),
    }
}

/// The ids named by the header lines starting with one of `keys`, up to the
/// blank line that ends a commit's or tag's header. Continuation lines start
/// with a space, so an embedded tag (`mergetag`) or signature never matches.
fn header_ids(data: &[u8], keys: &[&[u8]]) -> io::Result<Vec<Id>> {
    let mut ids = Vec::new();
    for line in data.split(|&byte| byte == b'\n') {
        if line.is_empty() {
            break;
        }
        for key in keys {
            if let Some(hex) = line.strip_prefix(*key) {
                ids.push(
                    Id::from_hex(hex)
                        .map_err(|error| other(format!("malformed object header: {error}")))?,
                );
            }
        }
    }
    Ok(ids)
}

/// The order to publish `children`'s keys in: every object after each of its
/// references that is also staged. A depth-first walk renaming in post-order;
/// content addressing rules out cycles.
fn publication_order(children: &HashMap<Id, Vec<Id>>) -> Vec<Id> {
    let mut order = Vec::with_capacity(children.len());
    let mut done = HashSet::with_capacity(children.len());
    let mut expanded = HashSet::with_capacity(children.len());
    for root in children.keys() {
        let mut stack = vec![(*root, false)];
        while let Some((id, ready)) = stack.pop() {
            if done.contains(&id) {
                continue;
            }
            if ready {
                done.insert(id);
                order.push(id);
                continue;
            }
            if !expanded.insert(id) {
                continue;
            }
            stack.push((id, true));
            for child in &children[&id] {
                if children.contains_key(child) && !done.contains(child) {
                    stack.push((*child, false));
                }
            }
        }
    }
    order
}

/// Loose objects waiting, in a private directory on the store's filesystem, to
/// be published children first.
pub(crate) struct Staging {
    dir: PathBuf,
    children: HashMap<Id, Vec<Id>>,
}

impl Staging {
    /// An empty staging area at `dir`, which its owner removes afterwards.
    pub(crate) fn new(dir: PathBuf) -> io::Result<Self> {
        fs::create_dir_all(&dir)?;
        Ok(Self {
            dir,
            children: HashMap::new(),
        })
    }

    /// Stage one object. Not synced: [`Staging::publish`] makes them all
    /// durable before any is renamed.
    pub(crate) fn add(&mut self, kind: Kind, data: &[u8]) -> io::Result<Id> {
        let (id, bytes) = encode(kind, data)?;
        if self.children.contains_key(&id) {
            return Ok(id);
        }
        let (dir, path) = object_path(&self.dir, &id);
        fs::create_dir_all(&dir)?;
        let temp = write_temp(&self.dir, &bytes, false)?;
        fs::rename(&temp, &path)?;
        self.children.insert(id, references(kind, data)?);
        Ok(id)
    }

    /// How many objects are staged.
    #[cfg(test)]
    fn len(&self) -> usize {
        self.children.len()
    }

    /// Move every staged object into `objects` (the live store, on the same
    /// filesystem), children first, and return how many. The staged bytes are
    /// made durable before any name appears in the store, and the names are
    /// made durable before returning ([`SyncMode`] says how). The caller has
    /// verified that every reference that is not staged is already stored.
    pub(crate) fn publish(self, objects: &Path) -> io::Result<usize> {
        self.publish_with(objects, SyncMode::current())
    }

    fn publish_with(self, objects: &Path, mode: SyncMode) -> io::Result<usize> {
        if self.children.is_empty() {
            return Ok(0);
        }
        let order = publication_order(&self.children);
        // 1. Every staged byte durable before any name appears in the store.
        match mode {
            SyncMode::Full => sync_filesystem(&self.dir)?,
            SyncMode::Targeted => {
                for id in &order {
                    let (_, staged) = object_path(&self.dir, id);
                    File::open(&staged)
                        .and_then(|file| file.sync_data())
                        .map_err(|error| other(format!("syncing staged {id}: {error}")))?;
                }
            }
            SyncMode::None => {}
        }
        // 2. The fan-out directories, each made once.
        let dirs = fan_out_dirs(objects, &order);
        for dir in &dirs {
            ensure_dir(dir)?;
        }
        // 3. Children first.
        for id in &order {
            let (_, staged) = object_path(&self.dir, id);
            let (_, path) = object_path(objects, id);
            // Replacing an object already stored replaces identical content,
            // and heals a zero-length leftover of a crash.
            fs::rename(&staged, &path)
                .map_err(|error| other(format!("publishing {id}: {error}")))?;
        }
        // 4. Every name durable before returning (and so before git updates a
        // ref to any of them). `objects/` is synced every time, not only when
        // this call made a fan-out directory: another publisher may have just
        // made one this batch renamed into and not yet synced it.
        match mode {
            SyncMode::Full => sync_filesystem(objects)?,
            SyncMode::Targeted => {
                for dir in &dirs {
                    sync_dir(dir)?;
                }
                sync_dir(objects)?;
            }
            SyncMode::None => {}
        }
        Ok(order.len())
    }
}

/// The fan-out directories under `objects` that `ids` live in, each once.
fn fan_out_dirs(objects: &Path, ids: &[Id]) -> Vec<PathBuf> {
    let mut seen = HashSet::new();
    let mut dirs = Vec::new();
    for id in ids {
        let (dir, _) = object_path(objects, id);
        if seen.insert(dir.clone()) {
            dirs.push(dir);
        }
    }
    dirs
}

/// The type of each of `ids`, in order, read through `command` (which names
/// the repository and `cat-file --batch-check`): one process, metadata only,
/// so a blob of hundreds of megabytes is never inflated. An id the command
/// cannot find is an error.
fn read_kinds(mut command: Command, ids: &[Id]) -> io::Result<Vec<(Id, Kind)>> {
    command
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let mut stdin = child.stdin.take().expect("piped stdin");
    let list: String = ids.iter().map(|id| format!("{id}\n")).collect();
    // Fed from a thread: git answers as it reads, and a full stdout pipe would
    // otherwise deadlock a long list against an unread reply.
    let writer = std::thread::spawn(move || stdin.write_all(list.as_bytes()));
    let stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut kinds = Vec::with_capacity(ids.len());
    let mut result = Ok(());
    for line in stdout.lines() {
        let line = match line {
            Ok(line) => line,
            Err(error) => {
                result = Err(error);
                break;
            }
        };
        match parse_batch_check(&line) {
            Ok(entry) => kinds.push(entry),
            Err(error) => {
                result = Err(error);
                break;
            }
        }
    }
    if result.is_err() {
        let _ = child.kill();
    }
    let written = writer.join();
    // Always reaped, so no zombie is left whatever went wrong.
    let output = child.wait_with_output()?;
    result?;
    if !output.status.success() {
        return Err(other(format!(
            "git cat-file --batch-check failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    match written {
        Ok(Ok(())) => {}
        Ok(Err(error)) => return Err(error),
        Err(_) => return Err(other("writing to git cat-file panicked")),
    }
    if kinds.len() != ids.len() {
        return Err(other(format!(
            "git cat-file --batch-check answered {} of {} objects",
            kinds.len(),
            ids.len()
        )));
    }
    Ok(kinds)
}

/// One line of `git cat-file --batch-check`: `<id> <type> <size>`, or
/// `<id> missing`, which is an error.
fn parse_batch_check(line: &str) -> io::Result<(Id, Kind)> {
    let mut fields = line.split(' ');
    let (Some(id), Some(kind)) = (fields.next(), fields.next()) else {
        return Err(other(format!("git cat-file printed {line:?}")));
    };
    if kind == "missing" {
        return Err(other(format!("pushed object {id} is missing")));
    }
    let id =
        Id::from_hex(id.as_bytes()).map_err(|_| other(format!("git cat-file printed {line:?}")))?;
    let kind = Kind::from_bytes(kind.as_bytes())
        .map_err(|_| other(format!("git cat-file printed {line:?}")))?;
    Ok((id, kind))
}

/// Every object `git cat-file --batch` prints, run as `command` (which names
/// the repository and the `cat-file --batch` arguments): `ids` on its stdin, or
/// nothing when the command enumerates objects itself (`--batch-all-objects`).
/// `each` is called once per object, in output order.
pub(crate) fn read_objects(
    mut command: Command,
    ids: Option<&[Id]>,
    mut each: impl FnMut(Id, Kind, Vec<u8>) -> io::Result<()>,
) -> io::Result<()> {
    command
        .stdin(if ids.is_some() {
            Stdio::piped()
        } else {
            Stdio::null()
        })
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    let mut child = command.spawn()?;
    let writer = match (ids, child.stdin.take()) {
        (Some(ids), Some(mut stdin)) => {
            let list: String = ids.iter().map(|id| format!("{id}\n")).collect();
            Some(std::thread::spawn(move || {
                let _ = stdin.write_all(list.as_bytes());
            }))
        }
        _ => None,
    };
    let mut stdout = BufReader::new(child.stdout.take().expect("piped stdout"));
    let mut result = Ok(());
    let mut line = String::new();
    loop {
        line.clear();
        match stdout.read_line(&mut line) {
            Ok(0) => break,
            Ok(_) => {}
            Err(error) => {
                result = Err(error);
                break;
            }
        }
        let header = line.trim_end();
        let parsed = (|| {
            let mut fields = header.split(' ');
            let id = Id::from_hex(fields.next()?.as_bytes()).ok()?;
            let kind = Kind::from_bytes(fields.next()?.as_bytes()).ok()?;
            let size: usize = fields.next()?.parse().ok()?;
            Some((id, kind, size))
        })();
        let Some((id, kind, size)) = parsed else {
            result = Err(other(format!("git cat-file printed {header:?}")));
            break;
        };
        let mut data = vec![0; size];
        let mut newline = [0u8; 1];
        if let Err(error) = stdout
            .read_exact(&mut data)
            .and_then(|()| stdout.read_exact(&mut newline))
        {
            result = Err(error);
            break;
        }
        if let Err(error) = each(id, kind, data) {
            result = Err(error);
            break;
        }
    }
    if result.is_err() {
        let _ = child.kill();
    }
    drop(stdout);
    if let Some(writer) = writer {
        let _ = writer.join();
    }
    let output = child.wait_with_output()?;
    if result.is_ok() && !output.status.success() {
        result = Err(other(format!(
            "git cat-file failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )));
    }
    result
}

/// The ids of the loose objects under `objects`.
fn list_loose(objects: &Path) -> io::Result<Vec<Id>> {
    let mut ids = Vec::new();
    for entry in fs::read_dir(objects)? {
        let entry = entry?;
        let prefix = entry.file_name().to_string_lossy().into_owned();
        if prefix.len() != 2
            || !prefix.bytes().all(|byte| byte.is_ascii_hexdigit())
            || !entry.file_type()?.is_dir()
        {
            continue;
        }
        for file in fs::read_dir(entry.path())? {
            let rest = file?.file_name().to_string_lossy().into_owned();
            if rest.len() == 38 && rest.bytes().all(|byte| byte.is_ascii_hexdigit()) {
                if let Ok(id) = Id::from_hex(format!("{prefix}{rest}").as_bytes()) {
                    ids.push(id);
                }
            }
        }
    }
    Ok(ids)
}

/// The `pre-receive` hook: publish a push's objects from git's quarantine into
/// the store, children first, before git updates any ref.
///
/// receive-pack has already unpacked the push into the quarantine as loose
/// objects (`receive.unpackLimit` is effectively infinite) and checked them
/// (`receive.fsckObjects`, and connectivity against the store). Left to
/// itself, git would then move them into the store in directory order, which
/// can expose a tree before its subtrees, and a crash part way would leave the
/// store with a missing child. Moved here first, git finds nothing left to
/// migrate. A push whose ref update then fails leaves closure-complete objects
/// behind, which is harmless.
///
/// Returns the process exit code: non-zero declines the push.
pub(crate) fn publish_quarantine() -> i32 {
    // git writes the ref updates to our stdin; read them so it never sees a
    // closed pipe.
    let _ = io::copy(&mut io::stdin(), &mut io::sink());
    // No quarantine: the push carried no objects (a ref-only update).
    let Some(quarantine) = std::env::var_os("GIT_QUARANTINE_PATH") else {
        return 0;
    };
    let git_dir = std::env::var_os("GIT_DIR").map_or_else(|| PathBuf::from("."), PathBuf::from);
    // The hook's environment points git at the quarantine, with the store as
    // its alternate, so this reads exactly the pushed objects.
    let git = || {
        let mut command = Command::new("git");
        command.envs(crate::git_env());
        command
    };
    match publish_quarantined(Path::new(&quarantine), &git_dir.join("objects"), git) {
        Ok(_) => 0,
        Err(error) => {
            eprintln!("caos: cannot publish the pushed objects: {error}");
            1
        }
    }
}

/// Publish the loose objects in `quarantine` into `objects`, reading them
/// through `git()` (a git that sees the quarantine, to which this adds the
/// `cat-file` arguments). Only what [`references`] needs is read: every type
/// through one `cat-file --batch-check`, then the contents of the trees,
/// commits and tags alone. Blobs reference nothing, and a push of large ones
/// is never inflated into memory just to be thrown away.
fn publish_quarantined(
    quarantine: &Path,
    objects: &Path,
    git: impl Fn() -> Command,
) -> io::Result<usize> {
    let packs = quarantine.join("pack");
    if let Ok(entries) = fs::read_dir(&packs) {
        for entry in entries.filter_map(Result::ok) {
            if entry.path().extension().is_some_and(|ext| ext == "pack") {
                return Err(other(
                    "the push arrived as a pack; the server sets receive.unpackLimit so \
                     that pushes land as loose objects, and something has overridden it",
                ));
            }
        }
    }
    let ids = list_loose(quarantine)?;
    let mut staging = Staging {
        dir: quarantine.to_path_buf(),
        children: HashMap::with_capacity(ids.len()),
    };
    if ids.is_empty() {
        return Ok(0);
    }
    let mut check = git();
    check.args(["cat-file", "--batch-check"]);
    let mut containers = Vec::new();
    for (id, kind) in read_kinds(check, &ids)? {
        if kind == Kind::Blob {
            staging.children.insert(id, Vec::new());
        } else {
            containers.push(id);
        }
    }
    if !containers.is_empty() {
        let mut read = git();
        read.args(["cat-file", "--batch"]);
        read_objects(read, Some(&containers), |id, kind, data| {
            staging.children.insert(id, references(kind, &data)?);
            Ok(())
        })?;
    }
    if staging.children.len() != ids.len() {
        return Err(other(format!(
            "read {} of the {} pushed objects",
            staging.children.len(),
            ids.len()
        )));
    }
    staging.publish(objects)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("caos-loose-{name}-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let status = Command::new("git")
            .args(["init", "-q", "--bare"])
            .arg(&dir)
            .status()
            .unwrap();
        assert!(status.success());
        dir
    }

    fn git(dir: &Path, args: &[&str]) -> std::process::Output {
        Command::new("git")
            .arg("--git-dir")
            .arg(dir)
            .args(args)
            .output()
            .unwrap()
    }

    #[test]
    fn written_objects_read_back_through_git() {
        let dir = scratch("write");
        let objects = dir.join("objects");
        // Empty, small, and large (well past deflate's 32 KiB window).
        let large: Vec<u8> = (0..200_000u32).map(|n| (n % 251) as u8).collect();
        for content in [&b""[..], b"hello\n", &large] {
            let id = write_durable(&objects, Kind::Blob, content).unwrap();
            let shown = git(&dir, &["cat-file", "blob", &id.to_string()]);
            assert!(
                shown.status.success(),
                "{}",
                String::from_utf8_lossy(&shown.stderr)
            );
            assert_eq!(shown.stdout, content);
        }
        // Written compressed: the repetitive large blob shrinks to a fraction.
        let id = write_durable(&objects, Kind::Blob, &large).unwrap();
        let (_, path) = object_path(&objects, &id);
        let size = fs::metadata(&path).unwrap().len() as usize;
        assert!(size < large.len() / 10, "{size} bytes on disk");
        // Writing again is a no-op.
        write_durable(&objects, Kind::Blob, b"hello\n").unwrap();
        let fsck = git(&dir, &["fsck", "--strict"]);
        assert!(
            fsck.status.success(),
            "{}",
            String::from_utf8_lossy(&fsck.stderr)
        );
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn sweep_spares_a_live_writers_temporary() {
        let dir = scratch("sweep");
        let objects = dir.join("objects");
        let live = write_temp(&objects, b"x", false).unwrap();
        // Fresh: another server may be about to rename it.
        assert_eq!(sweep_temporaries(&objects), 0);
        assert!(live.exists());
        // Past the grace period it is a crash's leftover.
        assert_eq!(
            sweep_temporaries_older_than(&objects, std::time::Duration::ZERO),
            1
        );
        assert!(!live.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn ids_match_git() {
        let dir = scratch("ids");
        let id = write_durable(&dir.join("objects"), Kind::Blob, b"hello\n").unwrap();
        assert_eq!(id.to_string(), "ce013625030ba8dba906f756967f9e9ca394464a");
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn order_puts_references_first() {
        let id = |n: u8| Id::from_hex(format!("{n:02x}").repeat(20).as_bytes()).unwrap();
        // commit 1 -> tree 2 -> tree 3 -> blob 4; tree 2 -> blob 4; commit 1 -> parent 5 (not staged)
        let mut children = HashMap::new();
        children.insert(id(1), vec![id(2), id(5)]);
        children.insert(id(2), vec![id(3), id(4)]);
        children.insert(id(3), vec![id(4)]);
        children.insert(id(4), vec![]);
        let order = publication_order(&children);
        assert_eq!(order.len(), 4);
        let at = |n: u8| order.iter().position(|x| *x == id(n)).unwrap();
        assert!(at(4) < at(3) && at(3) < at(2) && at(2) < at(1));
    }

    #[test]
    fn staging_publishes_a_complete_closure() {
        let dir = scratch("staging");
        let objects = dir.join("objects");
        let mut staging = Staging::new(dir.join("staging")).unwrap();
        let blob = staging.add(Kind::Blob, b"content\n").unwrap();
        let mut tree = Vec::new();
        tree.extend_from_slice(b"100644 file\0");
        tree.extend_from_slice(blob.as_bytes());
        let tree = staging.add(Kind::Tree, &tree).unwrap();
        let commit =
            format!("tree {tree}\nauthor a <a@a> 0 +0000\ncommitter a <a@a> 0 +0000\n\nm\n");
        let commit = staging.add(Kind::Commit, commit.as_bytes()).unwrap();
        assert_eq!(staging.len(), 3);
        assert_eq!(staging.publish(&objects).unwrap(), 3);
        let walk = git(
            &dir,
            &[
                "rev-list",
                "--objects",
                "--missing=error",
                &commit.to_string(),
            ],
        );
        assert!(
            walk.status.success(),
            "{}",
            String::from_utf8_lossy(&walk.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&walk.stdout).lines().count(), 3);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_quarantine_is_published_children_first_and_emptied() {
        let dir = scratch("quarantine");
        let objects = dir.join("objects");
        let quarantine = objects.join("incoming-test");
        // Stand in for receive-pack: loose objects in the quarantine.
        let mut pushed = Staging::new(quarantine.clone()).unwrap();
        let blob = pushed.add(Kind::Blob, b"pushed\n").unwrap();
        let mut tree = Vec::new();
        tree.extend_from_slice(b"100644 file\0");
        tree.extend_from_slice(blob.as_bytes());
        let tree = pushed.add(Kind::Tree, &tree).unwrap();
        let read = quarantine_git(&dir, &quarantine, &objects);
        assert_eq!(publish_quarantined(&quarantine, &objects, read).unwrap(), 2);
        assert!(list_loose(&quarantine).unwrap().is_empty());
        let walk = git(
            &dir,
            &[
                "rev-list",
                "--objects",
                "--missing=error",
                &tree.to_string(),
            ],
        );
        assert!(
            walk.status.success(),
            "{}",
            String::from_utf8_lossy(&walk.stderr)
        );

        // A push that arrived as a pack is refused rather than left to git.
        fs::create_dir_all(quarantine.join("pack")).unwrap();
        fs::write(quarantine.join("pack/pack-x.pack"), b"").unwrap();
        let error = publish_quarantined(&quarantine, &objects, || Command::new("git")).unwrap_err();
        assert!(error.to_string().contains("arrived as a pack"), "{error}");
        fs::remove_dir_all(dir).unwrap();
    }

    /// A git that sees `quarantine`, with the store `objects` as its
    /// alternate, as the hook's environment arranges.
    fn quarantine_git<'a>(
        dir: &'a Path,
        quarantine: &'a Path,
        objects: &'a Path,
    ) -> impl Fn() -> Command + 'a {
        move || {
            let mut command = Command::new("git");
            command
                .arg("--git-dir")
                .arg(dir)
                .env("GIT_OBJECT_DIRECTORY", quarantine)
                .env("GIT_ALTERNATE_OBJECT_DIRECTORIES", objects);
            command
        }
    }

    #[test]
    fn sync_mode_parses() {
        assert_eq!(SyncMode::parse(None), Ok(SyncMode::Targeted));
        assert_eq!(SyncMode::parse(Some("")), Ok(SyncMode::Targeted));
        assert_eq!(SyncMode::parse(Some("targeted")), Ok(SyncMode::Targeted));
        assert_eq!(SyncMode::parse(Some("full")), Ok(SyncMode::Full));
        assert_eq!(SyncMode::parse(Some(" None ")), Ok(SyncMode::None));
        assert_eq!(SyncMode::parse(Some("FULL")), Ok(SyncMode::Full));
        let error = SyncMode::parse(Some("nnone")).unwrap_err();
        assert!(
            error.contains(SYNC_ENV) && error.contains("nnone"),
            "{error}"
        );
    }

    #[test]
    fn fan_out_dirs_are_deduplicated_in_order() {
        let objects = Path::new("/store/objects");
        let id = |hex: &str| Id::from_hex(hex.repeat(40 / hex.len()).as_bytes()).unwrap();
        let ids = [id("ab"), id("cd"), id("abcd"), id("ab"), id("cd01")];
        assert_eq!(
            fan_out_dirs(objects, &ids),
            vec![objects.join("ab"), objects.join("cd")]
        );
        assert!(fan_out_dirs(objects, &[]).is_empty());
    }

    #[test]
    fn every_sync_mode_publishes_and_writes() {
        for (name, mode) in [
            ("targeted", SyncMode::Targeted),
            ("full", SyncMode::Full),
            ("none", SyncMode::None),
        ] {
            let dir = scratch(&format!("mode-{name}"));
            let objects = dir.join("objects");
            let mut staging = Staging::new(dir.join("staging")).unwrap();
            let blob = staging.add(Kind::Blob, name.as_bytes()).unwrap();
            let mut tree = Vec::new();
            tree.extend_from_slice(b"100644 file\0");
            tree.extend_from_slice(blob.as_bytes());
            let tree = staging.add(Kind::Tree, &tree).unwrap();
            assert_eq!(staging.publish_with(&objects, mode).unwrap(), 2);
            let single = write_durable_with(&objects, Kind::Blob, b"single", mode).unwrap();
            for id in [blob, tree, single] {
                let shown = git(&dir, &["cat-file", "-e", &id.to_string()]);
                assert!(shown.status.success(), "{name}: {id} not stored");
            }
            fs::remove_dir_all(dir).unwrap();
        }
    }

    #[test]
    fn batch_check_reads_kinds_and_refuses_missing_objects() {
        let dir = scratch("batch-check");
        let objects = dir.join("objects");
        let blob = write_durable(&objects, Kind::Blob, b"present\n").unwrap();
        let mut tree = Vec::new();
        tree.extend_from_slice(b"100644 file\0");
        tree.extend_from_slice(blob.as_bytes());
        let tree = write_durable(&objects, Kind::Tree, &tree).unwrap();
        let check = || {
            let mut command = Command::new("git");
            command
                .arg("--git-dir")
                .arg(&dir)
                .args(["cat-file", "--batch-check"]);
            command
        };
        assert_eq!(
            read_kinds(check(), &[tree, blob]).unwrap(),
            vec![(tree, Kind::Tree), (blob, Kind::Blob)]
        );
        let absent = Id::from_hex(b"0123456789012345678901234567890123456789").unwrap();
        let error = read_kinds(check(), &[blob, absent]).unwrap_err();
        assert!(
            error.to_string().contains(&format!("{absent} is missing")),
            "{error}"
        );
        assert!(parse_batch_check("garbage").is_err());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_quarantine_with_a_large_blob_and_a_corrupt_object() {
        let dir = scratch("quarantine-large");
        let objects = dir.join("objects");
        let quarantine = objects.join("incoming-large");
        let mut pushed = Staging::new(quarantine.clone()).unwrap();
        // 8 MiB of incompressible-ish bytes, well past any buffer.
        let mut state = 0x2545_f491_u32;
        let large: Vec<u8> = (0..8 << 20)
            .map(|_| {
                state ^= state << 13;
                state ^= state >> 17;
                state ^= state << 5;
                state as u8
            })
            .collect();
        let blob = pushed.add(Kind::Blob, &large).unwrap();
        let small = pushed.add(Kind::Blob, b"small\n").unwrap();
        let mut tree = Vec::new();
        tree.extend_from_slice(b"100644 big\0");
        tree.extend_from_slice(blob.as_bytes());
        tree.extend_from_slice(b"100644 small\0");
        tree.extend_from_slice(small.as_bytes());
        let tree = pushed.add(Kind::Tree, &tree).unwrap();
        let commit =
            format!("tree {tree}\nauthor a <a@a> 0 +0000\ncommitter a <a@a> 0 +0000\n\nm\n");
        let commit = pushed.add(Kind::Commit, commit.as_bytes()).unwrap();
        let git_for = quarantine_git(&dir, &quarantine, &objects);
        assert_eq!(
            publish_quarantined(&quarantine, &objects, git_for).unwrap(),
            4
        );
        assert!(list_loose(&quarantine).unwrap().is_empty());
        let walk = git(
            &dir,
            &[
                "rev-list",
                "--objects",
                "--missing=error",
                &commit.to_string(),
            ],
        );
        assert!(
            walk.status.success(),
            "{}",
            String::from_utf8_lossy(&walk.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&walk.stdout).lines().count(), 4);
        let shown = git(&dir, &["cat-file", "blob", &blob.to_string()]);
        assert!(
            shown.stdout == large,
            "large blob differs after publication"
        );

        // A quarantine naming an object git cannot read is refused, and
        // nothing is renamed: a tree whose file is missing is not published.
        let mut broken = Staging::new(quarantine.clone()).unwrap();
        let orphan = broken.add(Kind::Blob, b"orphan\n").unwrap();
        let (_, orphan_path) = object_path(&quarantine, &orphan);
        // Corrupt it so git cannot parse it: an unreadable loose object.
        fs::remove_file(&orphan_path).unwrap();
        fs::write(&orphan_path, b"not zlib").unwrap();
        let git_for = quarantine_git(&dir, &quarantine, &objects);
        assert!(publish_quarantined(&quarantine, &objects, git_for).is_err());
        let (_, published) = object_path(&objects, &orphan);
        assert!(!published.exists());
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn references_follow_commits_and_tags_not_gitlinks() {
        let a = "1111111111111111111111111111111111111111";
        let b = "2222222222222222222222222222222222222222";
        let commit = format!(
            "tree {a}\nparent {b}\nauthor a <a@a> 0 +0000\nmergetag object {a}\n type commit\n\nparent {a}\n"
        );
        let ids = references(Kind::Commit, commit.as_bytes()).unwrap();
        assert_eq!(ids.len(), 2);
        let tag = format!("object {b}\ntype commit\ntag t\n\nmsg\n");
        assert_eq!(references(Kind::Tag, tag.as_bytes()).unwrap().len(), 1);
        let mut tree = Vec::new();
        tree.extend_from_slice(b"160000 sub\0");
        tree.extend_from_slice(&[0x11; 20]);
        assert!(references(Kind::Tree, &tree).unwrap().is_empty());
    }
}
