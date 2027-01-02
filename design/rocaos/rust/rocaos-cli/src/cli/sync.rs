//! `rocaos sync push|pull|status`: a working directory against a local store (`rocaos://`),
//! `rocaos serve` over `http://`, or its UDP port (`udp://`).

mod transport;

use std::{collections::BTreeSet, fs, path::Path};

use rocaos_cli::{
    object::{self, Algo, Kind},
    sync::{
        iblt,
        rpc::{self, Change, Request, Source},
        tree::{self, Entry, Manifest},
    },
    Error, Result, EXIT_CONFLICT,
};

use super::{line, path, Args};
use transport::Target;

/// Bytes of file content in one apply request.
const BATCH: usize = 64 << 20;

struct Sync {
    dir: std::path::PathBuf,
    source: Source,
    checkpoint: Option<String>,
    target: Target,
}

/// What the other side holds.
struct Remote {
    files: Manifest,
    /// The workspace's `LtHash1024` step id, or that of the files for a ref.
    step_id: [u8; 32],
    exists: bool,
}

fn step_id(files: &Manifest) -> [u8; 32] {
    iblt::step_id_of(files.iter().map(|(p, e)| (e.mode.as_str(), p.as_str(), e.oid.bytes())))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// The entries of a workspace, recovered from its sketch and the local files. `None` if the
/// difference is too large for one sketch.
fn reconcile(sketch: &[u8], local: &Manifest) -> Result<Option<Manifest>> {
    let entries = local
        .iter()
        .map(|(p, e)| rpc::encode_sync_entry(p, e))
        .collect::<Result<Vec<_>>>()?;
    let ours = iblt::encode(&entries, rpc::BUCKETS);
    let Some((theirs, ours)) = iblt::difference(sketch, &ours) else { return Ok(None) };
    let mut files = local.clone();
    for raw in ours {
        let Some((path, _)) = rpc::decode_sync_entry(&raw) else { return Ok(None) };
        files.remove(&path);
    }
    for raw in theirs {
        let Some((path, entry)) = rpc::decode_sync_entry(&raw) else { return Ok(None) };
        files.insert(path, entry);
    }
    // Mounts and damaged sketches show here.
    Ok((Some(step_id(&files)) == iblt::step_id(sketch)).then_some(files))
}

impl Sync {
    /// The working directory's files, ignored ones included if `keep` names them.
    fn local<'a>(&self, keep: impl IntoIterator<Item = &'a String>) -> Result<Manifest> {
        let mut files = tree::walk(&self.dir)?;
        for path in keep {
            if !files.contains_key(path) {
                if let Some((mode, body)) = tree::read(&self.dir, path)? {
                    files.insert(path.clone(), tree::entry(mode, &body));
                }
            }
        }
        Ok(files)
    }

    /// The target's files, asking for as little as the difference to `local` needs.
    fn remote(&mut self, local: &Manifest) -> Result<Remote> {
        if !self.source.is_ref {
            let request = Request::Sketch { handle: self.source.name.clone() };
            let sketch = self.target.call(&request)?;
            if sketch.is_empty() {
                return Ok(Remote { files: Manifest::new(), step_id: [0; 32], exists: false });
            }
            let id = iblt::step_id(&sketch).ok_or_else(|| Error::corruption("bad sketch"))?;
            if let Some(files) = reconcile(&sketch, local)? {
                return Ok(Remote { files, step_id: id, exists: true });
            }
            let files = self.manifest()?;
            return Ok(Remote { files, step_id: id, exists: true });
        }
        let files = self.manifest()?;
        Ok(Remote { step_id: step_id(&files), files, exists: true })
    }

    fn manifest(&mut self) -> Result<Manifest> {
        let request = Request::Manifest { source: self.source.clone() };
        rpc::decode_manifest(&self.target.call(&request)?)
    }

    /// Local files and the target's, ignored but shared files counted on both sides.
    fn compare(&mut self) -> Result<(Manifest, Remote)> {
        let tracked = tree::tracked(&self.dir)?;
        let mut local = self.local(&tracked)?;
        let remote = self.remote(&local)?;
        for (path, entry) in &remote.files {
            if entry.mode == "160000" {
                // A submodule is kept as it is; its checkout is not part of this tree.
                let inside = format!("{path}/");
                local.retain(|p, _| !p.starts_with(&inside));
                local.insert(path.clone(), entry.clone());
            } else if !local.contains_key(path) {
                if let Some((mode, body)) = tree::read(&self.dir, path)? {
                    local.insert(path.clone(), tree::entry(mode, &body));
                }
            }
        }
        Ok((local, remote))
    }

    fn push(&mut self) -> Result<()> {
        let (mut local, remote) = self.compare()?;
        let deleted: Vec<String> =
            remote.files.keys().filter(|p| !local.contains_key(*p)).cloned().collect();
        let changed: Vec<String> = local
            .iter()
            .filter(|(p, e)| remote.files.get(*p) != Some(e))
            .map(|(p, _)| p.clone())
            .collect();
        if !deleted.is_empty() || !changed.is_empty() || !remote.exists {
            let mut changes: Vec<Change> =
                deleted.iter().map(|p| Change { path: p.clone(), file: None }).collect();
            for p in &changed {
                let (mode, body) = tree::read(&self.dir, p)?.ok_or_else(|| {
                    Error::new(EXIT_CONFLICT, format!("{p} disappeared during the push"))
                })?;
                local.insert(p.clone(), tree::entry(mode.clone(), &body));
                changes.push(Change { path: p.clone(), file: Some((mode, body)) });
            }
            self.target.apply(&self.source.name, changes, BATCH)?;
        }
        let id = step_id(&local);
        let after = self.remote(&local)?;
        if !after.exists || after.files != local {
            return Err(Error::new(
                EXIT_CONFLICT,
                "the workspace differs from the directory after the push (concurrent writer, \
                 mount, or a used lease epoch)",
            ));
        }
        self.target.seal()?;
        let mut commit = None;
        if let Some(name) = &self.checkpoint {
            let request =
                Request::Checkpoint { handle: self.source.name.clone(), name: name.clone() };
            commit = Some(String::from_utf8_lossy(&self.target.call(&request)?).into_owned());
        }
        tree::set_tracked(&self.dir, local.keys())?;
        line(format!(
            "pushed {}: {} changed, {} deleted, {} files, LtHash1024 {}",
            self.source.name,
            changed.len(),
            deleted.len(),
            local.len(),
            hex(&id)
        ))?;
        if let (Some(name), Some(commit)) = (&self.checkpoint, commit) {
            line(format!("checkpoint {name} {commit}"))?;
        }
        Ok(())
    }

    fn pull(&mut self, delete: bool) -> Result<()> {
        fs::create_dir_all(&self.dir)?;
        let tracked = tree::tracked(&self.dir)?;
        let (local, remote) = self.compare()?;
        if !remote.exists {
            return Err(Error::not_found(format!("workspace {} not found", self.source.name)));
        }
        // Everything is fetched before the directory changes.
        let mut files = Vec::new();
        for (path, entry) in &remote.files {
            if entry.mode == "160000" || local.get(path) == Some(entry) {
                continue;
            }
            let body = self.target.call(&Request::Blob { oid: entry.oid })?;
            if object::hash(Algo::Sha1, Kind::Blob, &body) != entry.oid {
                return Err(Error::corruption(format!("{path}: content does not match its id")));
            }
            files.push((path, &entry.mode, body));
        }
        let gone: BTreeSet<&String> =
            tracked.iter().filter(|p| !remote.files.contains_key(*p)).collect();
        let mut deleted = 0;
        if delete {
            for path in &gone {
                tree::check_path(path)?;
                if local.contains_key(*path) {
                    tree::remove(&self.dir, path)?;
                    deleted += 1;
                }
            }
        }
        for (path, mode, body) in &files {
            tree::write(&self.dir, path, mode, body)?;
        }
        for (path, _) in remote.files.iter().filter(|(_, e)| e.mode == "160000") {
            tree::check_parents(&self.dir, path)?;
            fs::create_dir_all(self.dir.join(path))?;
        }
        // Without --delete, stale paths stay tracked for a later one.
        let mut now: BTreeSet<&String> = remote.files.keys().collect();
        if !delete {
            now.extend(gone);
        }
        tree::set_tracked(&self.dir, now)?;
        line(format!(
            "pulled {}: {} written, {deleted} deleted, {} files, LtHash1024 {}",
            self.source.name,
            files.len(),
            remote.files.len(),
            hex(&remote.step_id)
        ))
    }

    /// `A`dded, `M`odified and `D`eleted as the directory is seen from the target.
    fn status(&mut self) -> Result<()> {
        let (local, remote) = self.compare()?;
        let paths: BTreeSet<&String> = local.keys().chain(remote.files.keys()).collect();
        for path in paths {
            let mark = match (local.get(path), remote.files.get(path)) {
                (Some(_), None) => "A",
                (None, Some(_)) => "D",
                (Some(a), Some(b)) if a != b => "M",
                _ => continue,
            };
            let shown: &Entry = local.get(path).unwrap_or_else(|| &remote.files[path]);
            line(format!("{mark} {} {path}", shown.mode))?;
        }
        line(format!("local  LtHash1024 {}", hex(&step_id(&local))))?;
        match remote.exists {
            true => line(format!("target LtHash1024 {}", hex(&remote.step_id))),
            false => line("target does not exist"),
        }
    }
}

pub fn run(args: &Args) -> Result<()> {
    let sub = args.positional.get(1).map(String::as_str).unwrap_or_default();
    let mut allowed = vec!["--handle", "--checkpoint-ref", "--lease-file", "--bearer-token-file"];
    if sub == "pull" {
        allowed.push("--delete");
    }
    args.allow(&allowed)?;
    if !matches!(sub, "push" | "pull" | "status") {
        return Err(Error::usage("usage: rocaos sync <push|pull|status> <work_dir> <target>"));
    }
    let [dir, url] = args.exactly(2)?;
    let handle = args.value::<String>("--handle")?.unwrap_or_else(|| "default".into());
    let checkpoint = args.value::<String>("--checkpoint-ref")?;
    let dir = path(dir).to_path_buf();
    if sub != "pull" && !Path::new(&dir).is_dir() {
        return Err(Error::not_found(format!("not a directory: {}", dir.display())));
    }
    let source = match (&checkpoint, sub) {
        (Some(name), "pull" | "status") => Source { is_ref: true, name: name.clone() },
        _ => Source { is_ref: false, name: handle.clone() },
    };
    let target = Target::open(url, &handle, sub == "push", args)?;
    let mut sync = Sync { dir, source, checkpoint, target };
    match sub {
        "push" => sync.push(),
        "pull" => sync.pull(args.has("--delete")),
        _ => sync.status(),
    }
}
