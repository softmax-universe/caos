//! A store directory as the CLI and the remote helper see it: an exclusive process lock, a ref
//! catalog (the C ABI cannot enumerate refs) and annotated tags (the engine has no tag type).
//!
//! The catalog is a blob pinned by the ref `refs/rocaos/catalog`, one per namespace:
//! `R <name>` for every ref, `T <tag oid> <blob oid>` for every tag object and `HEAD <name>`.
//! A name is added before its ref is created and removed after its ref is deleted, and names
//! without a ref are ignored, so a crash never hides a ref.

use std::{
    collections::{BTreeMap, BTreeSet, HashSet},
    fs::{self, File},
    path::{Path, PathBuf},
    sync::Arc,
};

use rocaos::{
    Expect, HeadStatus, ObjectRead, OpenOptions, Reader, RocaosError, Sha1Oid,
    Sha256Oid, Store,
};

use rocaos_packet::ReliableServerEndpoint;

use crate::{
    object::{self, Algo, Kind, Oid},
    Error, Result, EXIT_CLOSURE, EXIT_CONFLICT,
};

const CATALOG_REF: &str = "refs/rocaos/catalog";
/// Pins the blob listing the workspaces this crate made (the C ABI cannot enumerate them). It is
/// apart from the catalog, so that earlier builds still read the store.
const WORKSPACES_REF: &str = "refs/rocaos/workspaces";
const TAG_PIN: &str = "refs/rocaos/tag/";
const PEEL_PIN: &str = "refs/rocaos/peel/";
const LOCK_FILE: &str = "rocaos-cli.lock";
const CONFIG_FILE: &str = "rocaos-cli.conf";
/// Unsynced bytes after which a bulk import flushes.
const SYNC_BYTES: usize = 32 << 20;

/// Runs `$body` with `$id` bound to the typed id inside an [`Oid`].
macro_rules! typed {
    ($oid:expr, $id:ident => $body:expr) => {
        match $oid {
            Oid::Sha1($id) => $body,
            Oid::Sha256($id) => $body,
        }
    };
}

#[derive(Clone, Copy, Debug)]
pub struct Config {
    pub grace_epochs: u32,
    /// `0` is the engine default (256 MiB).
    pub segment_mb: u64,
}

impl Default for Config {
    fn default() -> Self {
        Self { grace_epochs: 2, segment_mb: 0 }
    }
}

impl Config {
    fn load(dir: &Path) -> Config {
        let mut config = Config::default();
        for line in fs::read_to_string(dir.join(CONFIG_FILE)).unwrap_or_default().lines() {
            match line.split_once('=') {
                Some(("grace_epochs", v)) => {
                    config.grace_epochs = v.parse().unwrap_or(config.grace_epochs)
                }
                Some(("segment_mb", v)) => config.segment_mb = v.parse().unwrap_or(0),
                _ => {}
            }
        }
        config
    }
}

/// Whether `dir` holds a RoCAOS store (opening any other directory would create one there).
pub fn is_store(dir: &Path) -> bool {
    let Ok(entries) = fs::read_dir(dir) else { return false };
    entries.flatten().any(|e| {
        let name = e.file_name();
        let name = name.to_string_lossy();
        name == "index.snap" || (name.starts_with("handles.") && name.ends_with(".wal"))
    })
}

#[derive(Clone, Debug, Default)]
struct Catalog {
    head: Option<String>,
    names: BTreeSet<String>,
    /// Tag object id to the blob holding its body.
    tags: BTreeMap<String, Oid>,
}

impl Catalog {
    fn parse(body: &[u8]) -> Result<Catalog> {
        let mut c = Catalog::default();
        for line in String::from_utf8_lossy(body).lines() {
            match line.split_once(' ') {
                Some(("R", name)) => {
                    c.names.insert(name.into());
                }
                Some(("HEAD", name)) => c.head = Some(name.into()),
                Some(("T", rest)) => {
                    let (tag, blob) = rest
                        .split_once(' ')
                        .ok_or_else(|| Error::corruption("bad ref catalog tag line"))?;
                    c.tags.insert(tag.into(), Oid::parse(blob)?);
                }
                _ => return Err(Error::corruption("bad ref catalog line")),
            }
        }
        Ok(c)
    }

    fn encode(&self) -> Vec<u8> {
        let mut out = String::new();
        if let Some(head) = &self.head {
            out += &format!("HEAD {head}\n");
        }
        for name in &self.names {
            out += &format!("R {name}\n");
        }
        for (tag, blob) in &self.tags {
            out += &format!("T {tag} {blob}\n");
        }
        out.into_bytes()
    }

    fn tag_of_blob(&self, blob: &Oid) -> Option<Oid> {
        let tag = self.tags.iter().find(|(_, b)| *b == blob)?.0;
        Oid::parse(tag).ok()
    }
}

/// Read access to the objects of a store, tags included.
pub trait Objects {
    /// The verified kind and content of a live object.
    fn get(&self, oid: &Oid) -> Result<(Kind, Vec<u8>)>;
    /// Whether commit parents may be gone (the store has had a commit horizon).
    fn shallow(&self) -> bool;
}

fn read_stored<R>(source: &R, oid: &Oid) -> Result<(Kind, Vec<u8>)>
where
    R: ObjectRead<Sha1Oid> + ObjectRead<Sha256Oid>,
{
    let object = typed!(oid, id => source.get(id)).map_err(|e| match e {
        RocaosError::NotFound => Error::not_found(format!("object {oid} not found")),
        e => e.into(),
    })?;
    let kind = match object.kind {
        rocaos::ObjectKind::Blob => Kind::Blob,
        rocaos::ObjectKind::Tree => Kind::Tree,
        rocaos::ObjectKind::Commit => Kind::Commit,
    };
    Ok((kind, object.body().to_vec()))
}

fn read_object<R>(source: &R, catalog: &Catalog, oid: &Oid) -> Result<(Kind, Vec<u8>)>
where
    R: ObjectRead<Sha1Oid> + ObjectRead<Sha256Oid>,
{
    match catalog.tags.get(&oid.to_string()) {
        Some(blob) => Ok((Kind::Tag, read_stored(source, blob)?.1)),
        None => read_stored(source, oid),
    }
}

/// A lock-free point-in-time view: taken under the lock, read without it.
pub struct Snapshot {
    reader: Arc<Reader>,
    catalogs: [Catalog; 2],
    shallow: bool,
}

impl Snapshot {
    pub fn open(dir: &Path) -> Result<Snapshot> {
        Repo::open(dir)?.snapshot()
    }

    /// Live, tombstoned or missing, as of the snapshot.
    pub fn head(&self, oid: &Oid) -> Result<HeadStatus> {
        let stored = self.catalogs[oid.algo() as usize].tags.get(&oid.to_string()).unwrap_or(oid);
        Ok(typed!(stored, id => self.reader.head(id))?)
    }
}

impl Objects for Snapshot {
    fn get(&self, oid: &Oid) -> Result<(Kind, Vec<u8>)> {
        read_object(&*self.reader, &self.catalogs[oid.algo() as usize], oid)
    }

    fn shallow(&self) -> bool {
        self.shallow
    }
}

/// Visits everything reachable from `roots`, each object once. `skip` prunes a subgraph.
/// A referenced object that cannot be read is an error, except a commit parent in a shallow
/// store: returns the commits at that boundary.
pub fn walk(
    objects: &impl Objects,
    roots: &[Oid],
    mut skip: impl FnMut(&Oid) -> Result<bool>,
    mut visit: impl FnMut(Oid, Kind, Vec<u8>) -> Result<()>,
) -> Result<HashSet<Oid>> {
    /// How an object was reached.
    enum Via {
        Root,
        Link,
        Parent(Oid),
    }
    let shallow = objects.shallow();
    let mut seen = HashSet::new();
    let mut pruned = HashSet::new();
    let mut boundary = HashSet::new();
    let mut stack: Vec<(Oid, Via)> = roots.iter().map(|&o| (o, Via::Root)).collect();
    while let Some((oid, via)) = stack.pop() {
        if pruned.contains(&oid) {
            // Through anything but a parent edge (a tag, say) it is read again and fails.
            if let Via::Parent(child) = via {
                boundary.insert(child);
                continue;
            }
        } else if !seen.insert(oid) || skip(&oid)? {
            continue;
        }
        let (kind, body) = match (objects.get(&oid), via) {
            (Ok(found), _) => found,
            (Err(e), Via::Parent(child)) if shallow && e.code == crate::EXIT_NOT_FOUND => {
                pruned.insert(oid);
                boundary.insert(child);
                continue;
            }
            (Err(e), Via::Root) => return Err(e),
            (Err(e), _) if e.code == crate::EXIT_NOT_FOUND => {
                return Err(Error::corruption(format!("referenced object {oid} is missing")))
            }
            (Err(e), _) => return Err(e),
        };
        if object::hash(oid.algo(), kind, &body) != oid {
            return Err(Error::corruption(format!("object {oid} does not match its id")));
        }
        let parents = if kind == Kind::Commit {
            object::parents(oid.algo(), &body)?
        } else {
            Vec::new()
        };
        stack.extend(object::references(oid.algo(), kind, &body)?.into_iter().map(|o| {
            (o, if parents.contains(&o) { Via::Parent(oid) } else { Via::Link })
        }));
        visit(oid, kind, body)?;
    }
    Ok(boundary)
}

pub fn check_ref_name(name: &str) -> Result<()> {
    let bad = !name.starts_with("refs/")
        || name.starts_with("refs/rocaos/")
        || name.len() > 1000
        || name.ends_with('/')
        || name.ends_with('.')
        || name.ends_with(".lock")
        || name.contains("..")
        || name.contains("//")
        || name.contains("@{")
        || name.split('/').any(|part| part.is_empty() || part.starts_with('.') || part.ends_with(".lock"))
        || name.bytes().any(|b| b <= b' ' || b == 0x7f || b"~^:?*[\\".contains(&b));
    if bad {
        return Err(Error::usage(format!("invalid ref name {name:?} (expected refs/...)")));
    }
    Ok(())
}

/// Whatever owns the engine handle of a [`Repo`]: the store itself, or (in `rocaos serve`) the
/// packet endpoint, which has to own it to apply datagrams.
pub trait Host {
    fn store(&self) -> &Store;
}

impl Host for Store {
    fn store(&self) -> &Store {
        self
    }
}

impl Host for ReliableServerEndpoint {
    fn store(&self) -> &Store {
        &self.server.store
    }
}

/// The writer of a store directory; other `rocaos` processes wait while one exists.
pub struct Repo<H: Host = Store> {
    dir: PathBuf,
    host: H,
    catalogs: [Catalog; 2],
    unsynced: usize,
    /// Set during a bulk import: tags are recorded by the following [`Repo::reserve_names`].
    bulk: bool,
    // Declared after `host`, so that the lock outlives the store.
    _lock: Option<File>,
}

impl Repo {
    /// Creates the store (or reopens it) and records `config` for later opens.
    pub fn init(dir: &Path, config: Config) -> Result<Repo> {
        fs::create_dir_all(dir)?;
        let text = format!(
            "grace_epochs={}\nsegment_mb={}\n",
            config.grace_epochs, config.segment_mb
        );
        fs::write(dir.join(CONFIG_FILE), text)?;
        Repo::open_or_create(dir)
    }

    /// Opens an existing store.
    pub fn open(dir: &Path) -> Result<Repo> {
        if !is_store(dir) {
            return Err(Error::not_found(format!("not a RoCAOS store: {}", dir.display())));
        }
        Repo::open_or_create(dir)
    }

    pub fn open_or_create(dir: &Path) -> Result<Repo> {
        let (lock, store) = lock_and_open(dir)?;
        Repo::load(dir, store, Some(lock))
    }

    /// Flushes and closes, optionally writing `index.snap` for a fast reopen.
    pub fn close(mut self, write_snapshot: bool) -> Result<()> {
        self.flush()?;
        self.host.close(write_snapshot)?;
        Ok(())
    }
}

/// Takes the CLI lock and then the store.
fn lock_and_open(dir: &Path) -> Result<(File, Store)> {
    fs::create_dir_all(dir)?;
    let lock = File::options().create(true).truncate(false).write(true).open(dir.join(LOCK_FILE))?;
    lock.lock()?;
    let config = Config::load(dir);
    let store = OpenOptions {
        grace_epochs: config.grace_epochs,
        max_segment_bytes: config.segment_mb << 20,
        sync_every_commit: false,
        ..OpenOptions::default()
    }
    .open(dir)?;
    Ok((lock, store))
}

impl<H: Host> Repo<H> {
    /// Opens an existing store for a long-running owner. The CLI lock is released again, so
    /// that other commands fail with "store locked" instead of waiting for the daemon.
    pub fn open_hosted(dir: &Path, host: impl FnOnce(Store) -> H) -> Result<Repo<H>> {
        if !is_store(dir) {
            return Err(Error::not_found(format!("not a RoCAOS store: {}", dir.display())));
        }
        let (_lock, store) = lock_and_open(dir)?;
        Repo::load(dir, host(store), None)
    }

    fn load(dir: &Path, host: H, lock: Option<File>) -> Result<Repo<H>> {
        let mut repo = Repo {
            dir: dir.to_path_buf(),
            host,
            catalogs: Default::default(),
            unsynced: 0,
            bulk: false,
            _lock: lock,
        };
        for algo in Algo::ALL {
            if let Some(blob) = repo.raw_ref(algo, CATALOG_REF)? {
                let (_, body) = read_stored(repo.store(), &blob)?;
                repo.catalogs[algo as usize] = Catalog::parse(&body)?;
            }
        }
        Ok(repo)
    }

    pub fn host(&mut self) -> &mut H {
        &mut self.host
    }

    /// A lock-free view of the objects as they are now.
    pub fn snapshot(&self) -> Result<Snapshot> {
        Ok(Snapshot {
            reader: self.store().reader()?,
            catalogs: self.catalogs.clone(),
            shallow: self.store().commit_horizon()?.1,
        })
    }

    pub fn dir(&self) -> &Path {
        &self.dir
    }

    pub fn store(&self) -> &Store {
        self.host.store()
    }

    /// Makes everything written so far durable.
    pub fn flush(&mut self) -> Result<()> {
        self.store().sync()?;
        self.unsynced = 0;
        Ok(())
    }

    /// Whether `oid` is live. A live object has its whole closure.
    pub fn contains(&self, oid: &Oid) -> Result<bool> {
        let stored = self.catalogs[oid.algo() as usize].tags.get(&oid.to_string()).unwrap_or(oid);
        Ok(typed!(stored, id => self.store().peek(id))? == HeadStatus::Live)
    }

    fn post(&mut self, algo: Algo, raw: &[u8]) -> Result<Oid> {
        let oid = match algo {
            Algo::Sha1 => Oid::Sha1(self.store().post_raw(raw)?),
            Algo::Sha256 => Oid::Sha256(self.store().post_raw(raw)?),
        };
        self.unsynced += raw.len();
        if self.unsynced >= SYNC_BYTES {
            self.flush()?;
        }
        Ok(oid)
    }

    /// Stores one object, whose references have to be present already.
    pub fn put(&mut self, algo: Algo, kind: Kind, body: &[u8]) -> Result<Oid> {
        if kind == Kind::Tag {
            return self.put_tag(algo, body);
        }
        self.post(algo, &object::frame(kind, body))
    }

    /// Keeps a tag as a blob, pinning the blob and the tagged object.
    fn put_tag(&mut self, algo: Algo, body: &[u8]) -> Result<Oid> {
        let tag = object::hash(algo, Kind::Tag, body);
        let target = object::references(algo, Kind::Tag, body)?[0];
        if !self.contains(&target)? {
            return Err(Error::new(EXIT_CLOSURE, format!("tag {tag} names missing object {target}")));
        }
        let target = self.stored_id(&target);
        let blob = self.post(algo, &object::frame(Kind::Blob, body))?;
        self.pin(&format!("{TAG_PIN}{tag}"), &blob)?;
        self.pin(&format!("{PEEL_PIN}{tag}"), &target)?;
        self.catalogs[algo as usize].tags.insert(tag.to_string(), blob);
        if !self.bulk {
            self.save_catalog(algo)?;
        }
        Ok(tag)
    }

    /// Imports the closure of `roots`, reading objects the store lacks from `source` and storing
    /// dependencies first. Returns the number of objects stored.
    pub fn import(
        &mut self,
        roots: &[Oid],
        mut source: impl FnMut(&Oid) -> Result<(Kind, Vec<u8>)>,
    ) -> Result<usize> {
        enum Step {
            Visit(Oid),
            Store(Oid, Kind, Vec<u8>),
        }
        let mut stack: Vec<Step> = roots.iter().map(|&o| Step::Visit(o)).collect();
        let mut stored = 0;
        let mut visiting = HashSet::new();
        while let Some(step) = stack.pop() {
            match step {
                Step::Visit(oid) => {
                    if self.contains(&oid)? {
                        continue;
                    }
                    if !visiting.insert(oid) {
                        return Err(Error::corruption("cyclic object dependencies"));
                    }
                    let (kind, body) = source(&oid)?;
                    if object::hash(oid.algo(), kind, &body) != oid {
                        return Err(Error::corruption(format!("object {oid} does not match its id")));
                    }
                    let deps = object::references(oid.algo(), kind, &body)?;
                    stack.push(Step::Store(oid, kind, body));
                    stack.extend(deps.into_iter().map(Step::Visit));
                }
                Step::Store(oid, kind, body) => {
                    visiting.remove(&oid);
                    if self.contains(&oid)? {
                        continue;
                    }
                    let got = self.put(oid.algo(), kind, &body)?;
                    if got != oid {
                        return Err(Error::corruption(format!("stored {oid} as {got}")));
                    }
                    stored += 1;
                }
            }
        }
        self.flush()?;
        Ok(stored)
    }

    /// [`Repo::import`] for many refs at once: the ref catalog is not rewritten per tag. Call
    /// [`Repo::reserve_names`] for both namespaces before creating refs.
    pub fn import_bulk(
        &mut self,
        roots: &[Oid],
        source: impl FnMut(&Oid) -> Result<(Kind, Vec<u8>)>,
    ) -> Result<usize> {
        self.bulk = true;
        let stored = self.import(roots, source);
        self.bulk = false;
        stored
    }

    /// Records ref names (and the tags of a bulk import) with one catalog write.
    pub fn reserve_names<'a>(
        &mut self,
        algo: Algo,
        names: impl IntoIterator<Item = &'a str>,
    ) -> Result<()> {
        for name in names {
            check_ref_name(name)?;
            self.catalogs[algo as usize].names.insert(name.into());
        }
        self.save_catalog(algo)
    }

    /// Workspace ids that may exist: recorded ones and those with a sealed branch.
    pub fn workspaces(&self) -> Result<BTreeSet<String>> {
        let mut names = self.recorded_workspaces()?;
        for (name, _) in self.refs(Algo::Sha1)? {
            if let Some(id) = name.strip_prefix("refs/heads/workspaces/") {
                names.insert(id.into());
            }
        }
        Ok(names)
    }

    fn recorded_workspaces(&self) -> Result<BTreeSet<String>> {
        let Some(blob) = self.raw_ref(Algo::Sha1, WORKSPACES_REF)? else {
            return Ok(BTreeSet::new());
        };
        let body = read_stored(self.store(), &blob)?.1;
        Ok(String::from_utf8_lossy(&body).split('\0').filter(|n| !n.is_empty()).map(Into::into).collect())
    }

    /// Records workspace ids, writing only if one is new.
    pub fn register_workspaces<'a>(&mut self, ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
        let mut names = self.recorded_workspaces()?;
        let mut new = false;
        for id in ids {
            new |= !id.contains('\0') && names.insert(id.into());
        }
        if !new {
            return Ok(());
        }
        let body: String = names.iter().map(|n| format!("{n}\0")).collect();
        let blob = self.post(Algo::Sha1, &object::frame(Kind::Blob, body.as_bytes()))?;
        self.flush()?;
        self.pin(WORKSPACES_REF, &blob)
    }

    fn raw_ref(&self, algo: Algo, name: &str) -> Result<Option<Oid>> {
        Ok(match algo {
            Algo::Sha1 => self.store().get_ref::<Sha1Oid>(name)?.map(Oid::Sha1),
            Algo::Sha256 => self.store().get_ref::<Sha256Oid>(name)?.map(Oid::Sha256),
        })
    }

    fn pin(&mut self, name: &str, target: &Oid) -> Result<()> {
        typed!(target, id => self.store().cas_ref(name, id, Expect::Any))?;
        self.flush()
    }

    fn unpin(&mut self, algo: Algo, name: &str) -> Result<()> {
        if self.raw_ref(algo, name)?.is_some() {
            match algo {
                Algo::Sha1 => self.store().delete_ref::<Sha1Oid>(name, None)?,
                Algo::Sha256 => self.store().delete_ref::<Sha256Oid>(name, None)?,
            }
        }
        self.flush()
    }

    fn save_catalog(&mut self, algo: Algo) -> Result<()> {
        let body = self.catalogs[algo as usize].encode();
        let blob = self.post(algo, &object::frame(Kind::Blob, &body))?;
        self.flush()?;
        self.pin(CATALOG_REF, &blob)
    }

    /// The id under which the engine keeps `oid` (a tag's blob).
    fn stored_id(&self, oid: &Oid) -> Oid {
        *self.catalogs[oid.algo() as usize].tags.get(&oid.to_string()).unwrap_or(oid)
    }

    pub fn get_ref(&self, algo: Algo, name: &str) -> Result<Option<Oid>> {
        let catalog = &self.catalogs[algo as usize];
        Ok(self.raw_ref(algo, name)?.map(|raw| catalog.tag_of_blob(&raw).unwrap_or(raw)))
    }

    /// Every ref of a namespace, sorted by name.
    pub fn refs(&self, algo: Algo) -> Result<Vec<(String, Oid)>> {
        let mut refs = Vec::new();
        for name in &self.catalogs[algo as usize].names {
            if let Some(oid) = self.get_ref(algo, name)? {
                refs.push((name.clone(), oid));
            }
        }
        Ok(refs)
    }

    /// The branch `HEAD` names: the recorded one, else `main`, `master` or the first branch.
    pub fn head_ref(&self, algo: Algo) -> Result<Option<String>> {
        let branches: Vec<String> = self
            .refs(algo)?
            .into_iter()
            .map(|(name, _)| name)
            .filter(|n| n.starts_with("refs/heads/"))
            .collect();
        let recorded = self.catalogs[algo as usize].head.clone();
        Ok(recorded
            .into_iter()
            .chain(["refs/heads/main".into(), "refs/heads/master".into()])
            .find(|n| branches.contains(n))
            .or_else(|| branches.first().cloned()))
    }

    /// The branch recorded by [`Repo::set_head`].
    pub fn recorded_head(&self, algo: Algo) -> Option<&str> {
        self.catalogs[algo as usize].head.as_deref()
    }

    pub fn set_head(&mut self, algo: Algo, name: &str) -> Result<()> {
        check_ref_name(name)?;
        self.catalogs[algo as usize].head = Some(name.into());
        self.save_catalog(algo)
    }

    /// Atomically points `name` at `new`. `expect`: `None` is unconditional, `Some(None)`
    /// requires that the ref does not exist, `Some(Some(id))` that it is at `id`.
    pub fn set_ref(&mut self, name: &str, new: Oid, expect: Option<Option<Oid>>) -> Result<()> {
        check_ref_name(name)?;
        let algo = new.algo();
        let old = self.get_ref(algo, name)?;
        if expect.is_some_and(|e| e != old) {
            return Err(Error::new(EXIT_CONFLICT, format!("compare-and-swap conflict on {name}")));
        }
        if !self.contains(&new)? {
            return Err(Error::new(EXIT_CLOSURE, format!("{name}: target {new} is not in the store")));
        }
        if self.catalogs[algo as usize].names.insert(name.into()) {
            self.save_catalog(algo)?;
        }
        let stored = self.stored_id(&new);
        self.pin(name, &stored)?;
        if let Some(old) = old.filter(|&old| old != new) {
            self.release_tag(old)?;
        }
        Ok(())
    }

    pub fn delete_ref(&mut self, algo: Algo, name: &str, expect: Option<Oid>) -> Result<()> {
        check_ref_name(name)?;
        let old = self
            .get_ref(algo, name)?
            .ok_or_else(|| Error::not_found(format!("ref not found: {name}")))?;
        if expect.is_some_and(|e| e != old) {
            return Err(Error::new(EXIT_CONFLICT, format!("compare-and-swap conflict on {name}")));
        }
        self.unpin(algo, name)?;
        self.catalogs[algo as usize].names.remove(name);
        self.save_catalog(algo)?;
        self.release_tag(old)
    }

    /// Drops the pins of a tag object that no ref or other tag uses any more.
    fn release_tag(&mut self, oid: Oid) -> Result<()> {
        let algo = oid.algo();
        let Some(&blob) = self.catalogs[algo as usize].tags.get(&oid.to_string()) else {
            return Ok(());
        };
        for name in &self.catalogs[algo as usize].names {
            if self.raw_ref(algo, name)? == Some(blob) {
                return Ok(());
            }
        }
        for (other, stored) in &self.catalogs[algo as usize].tags {
            let body = read_stored(self.store(), stored)?.1;
            if *other != oid.to_string() && object::references(algo, Kind::Tag, &body)?[0] == oid {
                return Ok(());
            }
        }
        let target = object::references(algo, Kind::Tag, &read_stored(self.store(), &blob)?.1)?[0];
        self.unpin(algo, &format!("{TAG_PIN}{oid}"))?;
        self.unpin(algo, &format!("{PEEL_PIN}{oid}"))?;
        self.catalogs[algo as usize].tags.remove(&oid.to_string());
        self.save_catalog(algo)?;
        self.release_tag(target)
    }
}

impl<H: Host> Objects for Repo<H> {
    fn get(&self, oid: &Oid) -> Result<(Kind, Vec<u8>)> {
        read_object(self.store(), &self.catalogs[oid.algo() as usize], oid)
    }

    fn shallow(&self) -> bool {
        // An unreadable flag must not turn a missing parent into a boundary.
        self.store().commit_horizon().is_ok_and(|(_, shallow)| shallow)
    }
}

/// Reads and re-hashes the closure of every ref (of one namespace with `only`). Returns the
/// numbers of refs, objects and shallow boundary commits.
pub fn fsck<H: Host>(repo: &Repo<H>, only: Option<Algo>) -> Result<(usize, u64, usize)> {
    let (mut refs, mut objects, mut shallow) = (0, 0u64, 0);
    for algo in Algo::ALL {
        if only.is_some_and(|a| a != algo) {
            continue;
        }
        let named = repo.refs(algo)?;
        refs += named.len();
        let roots: Vec<Oid> = named.into_iter().map(|(_, oid)| oid).collect();
        shallow += walk(repo, &roots, |_| Ok(false), |_, _, _| {
            objects += 1;
            Ok(())
        })
        // A ref whose closure cannot be read is damage, whatever the cause.
        .map_err(|e| Error::new(crate::EXIT_CORRUPTION, format!("fsck failed: {e}")))?
        .len();
    }
    Ok((refs, objects, shallow))
}

/// Disk usage of a directory tree (or file), symlinks not followed.
#[derive(Clone, Copy, Debug, Default)]
pub struct Usage {
    pub segments: u64,
    /// `st_blocks * 512`.
    pub physical: u64,
    pub apparent: u64,
    pub inodes: u64,
}

impl Usage {
    pub fn of(path: &Path) -> Result<Usage> {
        let mut usage = Usage::default();
        usage.add(path)?;
        Ok(usage)
    }

    fn add(&mut self, path: &Path) -> Result<()> {
        use std::os::unix::fs::MetadataExt;
        let meta = fs::symlink_metadata(path)?;
        self.inodes += 1;
        self.physical += meta.blocks() * 512;
        if meta.is_dir() {
            for entry in fs::read_dir(path)? {
                self.add(&entry?.path())?;
            }
            return Ok(());
        }
        self.apparent += meta.len();
        let name = path.file_name().unwrap_or_default().to_string_lossy();
        if name.starts_with("pack_delta.") && name.ends_with(".slab") {
            self.segments += 1;
        }
        Ok(())
    }
}
