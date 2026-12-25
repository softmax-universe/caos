//! Storage: the git object database behind `/object`.
//!
//! Objects cross the wire in git's native serialized form,
//! `<type> <size>\0<content>` (uncompressed). The same in-process `gix` repo also
//! backs the compute half, which reads trees/blobs directly via [`fetch_tree`] /
//! [`fetch_blob`] (no HTTP round-trip).

use crate::{Config, HttpError};

/// A git tree entry, owned so it outlives the fetched object bytes.
pub(crate) struct TreeEntry {
    pub(crate) name: String,
    pub(crate) mode: gix::objs::tree::EntryMode,
    pub(crate) oid: gix::ObjectId,
}

/// `GET /object/<hash>` — return the serialized object: git's native
/// `<type> <size>\0<content>` form (uncompressed).
pub(crate) fn get_object(config: &Config, hash: &str) -> Result<Vec<u8>, HttpError> {
    let repo = config.repo.to_thread_local();
    let id = gix::ObjectId::from_hex(hash.as_bytes())
        .map_err(|err| HttpError::new(400, format!("invalid hash: {err}")))?;
    let object = repo
        .find_object(id)
        .map_err(|err| HttpError::new(404, format!("object not found: {err}")))?;
    let mut out = format!("{} {}\0", object.kind, object.data.len()).into_bytes();
    out.extend_from_slice(&object.data);
    Ok(out)
}

/// `HEAD /object/<hash>` — 200 if the object is stored, 404 if not, and no body
/// either way. The cheap existence question a client asks before uploading:
/// `caos put` uses it to prune whole subtrees it would otherwise re-send (a
/// stored tree's descendants are stored too — this repo never GCs).
pub(crate) fn head_object(config: &Config, hash: &str) -> Result<Vec<u8>, HttpError> {
    let repo = config.repo.to_thread_local();
    let id = gix::ObjectId::from_hex(hash.as_bytes())
        .map_err(|err| HttpError::new(400, format!("invalid hash: {err}")))?;
    repo.find_header(id)
        .map_err(|err| HttpError::new(404, format!("object not found: {err}")))?;
    Ok(Vec::new())
}

/// `POST /object/` — store a serialized object (`<type> <size>\0<content>`) and
/// return its hash (hex + `\n`). The type and size come from the body's header.
pub(crate) fn post_object(config: &Config, body: &[u8]) -> Result<Vec<u8>, HttpError> {
    let (kind, content) = parse_posted_object(body)?;
    let id = match kind {
        gix::object::Kind::Commit => store_commits(config, &[content])?.remove(0),
        kind => store_part(config, kind, content)?,
    };
    Ok(format!("{id}\n").into_bytes())
}

/// `POST /objects` — store several serialized objects, one after another in
/// the body, and return their hashes, one line each, in the order given. One
/// request for everything a client made at once (an append to a session: its
/// blobs, the trees on its path, its commits), not one or two for each.
///
/// Each object's dependencies must be in the store or earlier in the body,
/// as for one object at a time. The whole request is ONE PUBLICATION
/// ([`crate::loose::Staging`]): every object is checked and staged privately,
/// the commits are checked by git together against the store and the staged
/// objects, and only then does anything appear in the store, children first,
/// made durable by two filesystem flushes for the lot. One at a time, each
/// object costs two fsyncs of its own (its file, then its directory), which
/// on a busy disk is most of what a session's append costs. A refused object
/// refuses the request, and nothing of it is stored.
pub(crate) fn post_objects(config: &Config, body: &[u8]) -> Result<Vec<u8>, HttpError> {
    use gix::object::Kind;
    let mut objects = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let (kind, content, tail) = split_posted_object(rest)?;
        objects.push((kind, content));
        rest = tail;
    }
    if objects.is_empty() {
        return Ok(Vec::new());
    }
    let repo = config.repo.to_thread_local();
    let batch = PrivateDir::new(config, "caos-batches")?;
    let staged_objects = batch.0.join("objects");
    let mut staging = crate::loose::Staging::new(staged_objects.clone())?;
    let mut staged: std::collections::HashMap<gix::ObjectId, Kind> = Default::default();
    let mut ids = Vec::with_capacity(objects.len());
    let mut commits: Vec<&[u8]> = Vec::new();
    for (kind, content) in &objects {
        let (kind, bytes) = match kind {
            Kind::Blob => (Kind::Blob, content.to_vec()),
            Kind::Tree => {
                let tree = gix::objs::TreeRef::from_bytes(content, repo.object_hash())
                    .map_err(|err| HttpError::new(400, format!("invalid tree: {err}")))?;
                validate_tree_in_batch(&repo, &tree, &staged)?;
                use gix::objs::WriteTo;
                let mut encoded = Vec::with_capacity(content.len());
                tree.write_to(&mut encoded)
                    .map_err(|err| HttpError::new(500, format!("failed to encode tree: {err}")))?;
                (Kind::Tree, encoded)
            }
            Kind::Commit => {
                // Stored as sent, byte for byte, so its hash is exactly what
                // the client computed; git checks its links below.
                gix::objs::CommitRef::from_bytes(content, repo.object_hash())
                    .map_err(|err| HttpError::new(400, format!("invalid commit: {err}")))?;
                commits.push(content);
                (Kind::Commit, content.to_vec())
            }
            other => {
                return Err(HttpError::new(
                    400,
                    format!("unsupported object type: {other} (expected blob, tree, or commit)"),
                ))
            }
        };
        let id = staging
            .add(kind, &bytes)
            .map_err(|err| HttpError::new(500, format!("staging a {kind}: {err}")))?;
        staged.insert(id, kind);
        ids.push(id);
    }
    validate_commits_with_git(config, &commits, Some(&staged_objects))?;
    staging
        .publish(&std::path::Path::new(&config.git_dir).join("objects"))
        .map_err(|err| HttpError::new(500, format!("publishing objects: {err}")))?;
    let mut out = String::new();
    for id in ids {
        out.push_str(&format!("{id}\n"));
    }
    Ok(out.into_bytes())
}

/// A directory of this process's own under the repository (so on the store's
/// filesystem), removed when dropped.
struct PrivateDir(std::path::PathBuf);

impl PrivateDir {
    fn new(config: &Config, parent: &str) -> Result<Self, HttpError> {
        use std::sync::atomic::{AtomicU64, Ordering};
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = std::path::Path::new(&config.git_dir).join(parent);
        std::fs::create_dir_all(&root)?;
        loop {
            let path = root.join(format!(
                "{}-{}",
                std::process::id(),
                NEXT.fetch_add(1, Ordering::Relaxed)
            ));
            match std::fs::create_dir(&path) {
                Ok(()) => return Ok(Self(path)),
                // Another process, or a directory left by an earlier crashed one.
                Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
                Err(error) => return Err(error.into()),
            }
        }
    }
}

impl Drop for PrivateDir {
    fn drop(&mut self) {
        if let Err(error) = std::fs::remove_dir_all(&self.0) {
            eprintln!("cannot remove {}: {error}", self.0.display());
        }
    }
}

/// [`validate_tree_dependencies`] for a tree in a batch: an entry may also be
/// an object staged before it in the same request.
fn validate_tree_in_batch(
    repo: &gix::Repository,
    tree: &gix::objs::TreeRef<'_>,
    staged: &std::collections::HashMap<gix::ObjectId, gix::object::Kind>,
) -> Result<(), HttpError> {
    for entry in &tree.entries {
        if entry.mode.is_commit() {
            continue;
        }
        let expected = if entry.mode.is_tree() {
            gix::object::Kind::Tree
        } else {
            gix::object::Kind::Blob
        };
        let id = entry.oid.to_owned();
        match staged.get(&id) {
            Some(kind) if *kind == expected => {}
            // Git holds the empty tree whether it was stored or not.
            None if id == gix::ObjectId::empty_tree(id.kind()) => {}
            Some(kind) => {
                return Err(HttpError::new(
                    400,
                    format!("dependency {id} is {kind}, expected {expected}"),
                ))
            }
            None => require_object(repo, id, expected)?,
        }
    }
    Ok(())
}

/// Check and store commits whose trees and parents are stored, or are among
/// them: one git check for all of them, then each written as sent, byte for
/// byte, so its hash is exactly what the client computed.
fn store_commits(config: &Config, contents: &[&[u8]]) -> Result<Vec<gix::ObjectId>, HttpError> {
    if contents.is_empty() {
        return Ok(Vec::new());
    }
    let repo = config.repo.to_thread_local();
    for content in contents {
        gix::objs::CommitRef::from_bytes(content, repo.object_hash())
            .map_err(|err| HttpError::new(400, format!("invalid commit: {err}")))?;
    }
    validate_commits_with_git(config, contents, None)?;
    contents
        .iter()
        .map(|content| {
            write(config, gix::object::Kind::Commit, content)
                .map_err(|err| HttpError::new(500, format!("failed to write commit: {err}")))
        })
        .collect()
}

/// Check and store a blob or a tree whose dependencies are stored.
fn store_part(
    config: &Config,
    kind: gix::object::Kind,
    content: &[u8],
) -> Result<gix::ObjectId, HttpError> {
    let repo = config.repo.to_thread_local();
    let id = match kind {
        gix::object::Kind::Blob => write(config, kind, content)
            .map_err(|err| HttpError::new(500, format!("failed to write blob: {err}")))?,
        gix::object::Kind::Tree => {
            // Validate the canonical tree encoding before writing it as a real
            // tree object (so its hash is a genuine git tree hash).
            let tree = gix::objs::TreeRef::from_bytes(content, repo.object_hash())
                .map_err(|err| HttpError::new(400, format!("invalid tree: {err}")))?;
            validate_tree_dependencies(&repo, &tree)?;
            use gix::objs::WriteTo;
            let mut encoded = Vec::with_capacity(content.len());
            tree.write_to(&mut encoded)
                .map_err(|err| HttpError::new(500, format!("failed to encode tree: {err}")))?;
            write(config, kind, &encoded)
                .map_err(|err| HttpError::new(500, format!("failed to write tree: {err}")))?
        }
        other => {
            return Err(HttpError::new(
                400,
                format!("unsupported object type: {other} (expected blob, tree, or commit)"),
            ))
        }
    };
    Ok(id)
}

/// Store one object, durably, as a loose object (see [`crate::loose`]).
/// Its references are the caller's to have checked.
fn write(config: &Config, kind: gix::object::Kind, data: &[u8]) -> std::io::Result<gix::ObjectId> {
    crate::loose::write_durable(
        &std::path::Path::new(&config.git_dir).join("objects"),
        kind,
        data,
    )
}

/// Validate only posted commit objects with Git, before publishing their bytes.
/// Only the candidates go into the pack, all of them in one: Git checks their
/// links by type against the live store and each other (a commit may be the
/// parent of the next) without traversing existing history. Startup and
/// checked ingestion certify that stored objects already have their full
/// closure. `pending` is a directory of loose objects about to be published
/// with them (`POST /objects`), which their links may name too.
fn validate_commits_with_git(
    config: &Config,
    contents: &[&[u8]],
    pending: Option<&std::path::Path>,
) -> Result<(), HttpError> {
    if contents.is_empty() {
        return Ok(());
    }
    let staged = PrivateDir::new(config, "caos-commit-checks")?;
    let repo = gix::init_bare(&staged.0).map_err(|error| {
        HttpError::new(
            500,
            format!("creating commit validation repository: {error}"),
        )
    })?;
    // Stage the candidates before attaching the live store. Only Git needs
    // the alternate for validation; this small gix handle must not try to
    // load all of the server's packs into its startup-sized slot table.
    let mut ids = String::new();
    for content in contents {
        let id = gix::objs::Write::write_buf(&repo.objects, gix::object::Kind::Commit, content)
            .map_err(|error| HttpError::new(500, format!("staging commit: {error}")))?;
        ids.push_str(&format!("{id}\n"));
    }
    let objects = std::fs::canonicalize(std::path::Path::new(&config.git_dir).join("objects"))?;
    std::fs::create_dir_all(staged.0.join("objects/info"))?;
    let mut alternates = format!("{}\n", objects.display());
    if let Some(pending) = pending {
        alternates.push_str(&format!("{}\n", std::fs::canonicalize(pending)?.display()));
    }
    std::fs::write(staged.0.join("objects/info/alternates"), alternates)?;
    let git = || {
        let mut command = std::process::Command::new("git");
        command.env_clear();
        if let Some(path) = std::env::var_os("PATH") {
            command.env("PATH", path);
        }
        command
            .env("GIT_CONFIG_NOSYSTEM", "1")
            .env("GIT_CONFIG_GLOBAL", "/dev/null")
            .env("GIT_NO_REPLACE_OBJECTS", "1")
            .env("GIT_NO_LAZY_FETCH", "1")
            .env("GIT_GRAFT_FILE", "/dev/null")
            .args(["-c", "core.commitGraph=false", "--git-dir"])
            .arg(&staged.0);
        command
    };
    // Without --revs, pack-objects packs exactly the supplied OIDs, not their
    // ancestry. Keep both the pack and its index private until validation ends.
    let roots = staged.0.join("roots");
    std::fs::write(&roots, ids)?;
    let pack = staged.0.join("commit.pack");
    let packed = git()
        .args(["pack-objects", "--stdout", "--threads=1"])
        .stdin(std::fs::File::open(&roots)?)
        .stdout(std::fs::File::create(&pack)?)
        .output()?;
    if !packed.status.success() {
        return Err(HttpError::new(500, "could not pack staged commit"));
    }
    let checked = git()
        .args(["index-pack", "--strict", "--threads=1"])
        .arg(&pack)
        .output()?;
    if !checked.status.success() {
        return Err(HttpError::new(
            400,
            "invalid or incomplete commit history; upload its tree and parents first",
        ));
    }
    Ok(())
}

/// Dependencies must precede their owner. Startup checks the existing store,
/// and Git transfers validate packs before publishing them, so checking direct
/// edges here preserves complete history without walking it on every write.
fn require_object(
    repo: &gix::Repository,
    id: gix::ObjectId,
    expected: gix::object::Kind,
) -> Result<(), HttpError> {
    let object = repo.find_header(id).map_err(|_| {
        HttpError::new(
            400,
            format!("missing {expected} dependency {id}; upload dependencies first"),
        )
    })?;
    if object.kind() != expected {
        return Err(HttpError::new(
            400,
            format!("dependency {id} is {}, expected {expected}", object.kind()),
        ));
    }
    Ok(())
}

fn validate_tree_dependencies(
    repo: &gix::Repository,
    tree: &gix::objs::TreeRef<'_>,
) -> Result<(), HttpError> {
    for entry in &tree.entries {
        // A gitlink names a commit in a separate history; Git does not include
        // that history in the containing tree's closure.
        if entry.mode.is_commit() {
            continue;
        }
        let kind = if entry.mode.is_tree() {
            gix::object::Kind::Tree
        } else {
            gix::object::Kind::Blob
        };
        require_object(repo, entry.oid.to_owned(), kind)?;
    }
    Ok(())
}

/// Split a posted serialized object into its type and content, validating the
/// header (`<type> <size>\0`).
fn parse_posted_object(body: &[u8]) -> Result<(gix::object::Kind, &[u8]), HttpError> {
    let (kind, content, rest) = split_posted_object(body)?;
    if !rest.is_empty() {
        return Err(HttpError::new(
            400,
            format!(
                "object size {} != content length {}",
                content.len(),
                content.len() + rest.len()
            ),
        ));
    }
    Ok((kind, content))
}

/// The first serialized object of `body` (`<type> <size>\0<content>`): its
/// type, its content, and what follows it.
fn split_posted_object(body: &[u8]) -> Result<(gix::object::Kind, &[u8], &[u8]), HttpError> {
    let nul = body
        .iter()
        .position(|&b| b == 0)
        .ok_or_else(|| HttpError::new(400, "malformed object: missing NUL after header"))?;
    let header = std::str::from_utf8(&body[..nul])
        .map_err(|_| HttpError::new(400, "malformed object header"))?;
    let after = &body[nul + 1..];
    let (kind, size) = header
        .split_once(' ')
        .ok_or_else(|| HttpError::new(400, "malformed object header: expected '<type> <size>'"))?;
    let size: usize = size
        .parse()
        .map_err(|_| HttpError::new(400, format!("malformed object size: {size:?}")))?;
    if size > after.len() {
        return Err(HttpError::new(
            400,
            format!("object size {size} != content length {}", after.len()),
        ));
    }
    let kind = gix::object::Kind::from_bytes(kind.as_bytes())
        .map_err(|_| HttpError::new(400, format!("unknown object type: {kind:?}")))?;
    let (content, rest) = after.split_at(size);
    Ok((kind, content, rest))
}

/// Store a blob in the object database, returning its id. Compute uses this to
/// build the args/request objects for promise sub-runs (see `compute`); the
/// shape matches what a client would POST, so the hashes — and therefore the
/// cache keys — are identical no matter who builds the request.
pub(crate) fn store_git_blob(config: &Config, content: &[u8]) -> Result<gix::ObjectId, String> {
    write(config, gix::object::Kind::Blob, content).map_err(|e| format!("writing blob: {e}"))
}

/// Encode `entries` as a git tree (sorted into git's required order) and store
/// it, returning its id. The server-side counterpart of the client's `post_tree`.
pub(crate) fn store_git_tree(
    config: &Config,
    mut entries: Vec<gix::objs::tree::Entry>,
) -> Result<gix::ObjectId, String> {
    entries.sort();
    let repo = config.repo.to_thread_local();
    for entry in &entries {
        if !entry.mode.is_commit() {
            let kind = if entry.mode.is_tree() {
                gix::object::Kind::Tree
            } else {
                gix::object::Kind::Blob
            };
            require_object(&repo, entry.oid, kind).map_err(|error| error.message)?;
        }
    }
    let tree = gix::objs::Tree { entries };
    use gix::objs::WriteTo;
    let mut data = Vec::new();
    tree.write_to(&mut data)
        .map_err(|e| format!("encoding tree: {e}"))?;
    // Concurrent requests writing the SAME tree both succeed: the loose writer
    // renames identical content over itself (see `loose::write_durable`).
    write(config, gix::object::Kind::Tree, &data).map_err(|e| format!("writing tree: {e}"))
}

/// Fetch and parse a git tree from the in-process object database.
pub(crate) fn fetch_tree(config: &Config, hash: &str) -> Result<Vec<TreeEntry>, String> {
    let (kind, content) = fetch_object(config, hash)?;
    if kind != "tree" {
        return Err(format!("expected tree, got {kind} for {hash}"));
    }
    let tree = gix::objs::TreeRef::from_bytes(&content, gix::hash::Kind::Sha1)
        .map_err(|e| format!("malformed tree {hash}: {e}"))?;
    Ok(tree
        .entries
        .iter()
        .map(|e| TreeEntry {
            name: String::from_utf8_lossy(e.filename).into_owned(),
            mode: e.mode,
            oid: e.oid.to_owned(),
        })
        .collect())
}

/// Fetch a git blob's bytes from the in-process object database.
pub(crate) fn fetch_blob(config: &Config, hash: &str) -> Result<Vec<u8>, String> {
    let (kind, content) = fetch_object(config, hash)?;
    if kind != "blob" {
        return Err(format!("expected blob, got {kind} for {hash}"));
    }
    Ok(content)
}

/// Read a git object from the in-process object database, returning its
/// `(type, content)`.
pub(crate) fn fetch_object(config: &Config, hash: &str) -> Result<(String, Vec<u8>), String> {
    let repo = config.repo.to_thread_local();
    let id = gix::ObjectId::from_hex(hash.as_bytes())
        .map_err(|e| format!("invalid hash {hash}: {e}"))?;
    let object = repo
        .find_object(id)
        .map_err(|e| format!("object {hash} not found: {e}"))?;
    Ok((object.kind.to_string(), object.data.clone()))
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Store {
        dir: std::path::PathBuf,
        config: Config,
    }

    impl Drop for Store {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.dir);
        }
    }

    fn store(name: &str) -> Store {
        let dir = std::env::temp_dir().join(format!("caos-objects-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        assert!(std::process::Command::new("git")
            .args(["init", "--bare", "-q"])
            .arg(&dir)
            .status()
            .unwrap()
            .success());
        let repo = gix::open(&dir).unwrap();
        let config = Config {
            registry_push_url: String::new(),
            registry_pull_host: String::new(),
            redis_addr: String::new(),
            cache_namespace: String::new(),
            trace_root: String::new(),
            git_dir: dir.to_str().unwrap().into(),
            secrets_git: dir.to_str().unwrap().into(),
            repo: repo.into_sync(),
        };
        Store { dir, config }
    }

    fn serialized(kind: &str, content: &[u8]) -> Vec<u8> {
        let mut out = format!("{kind} {}\0", content.len()).into_bytes();
        out.extend_from_slice(content);
        out
    }

    fn tree(entries: &[(&str, &str, gix::ObjectId)]) -> Vec<u8> {
        let mut out = Vec::new();
        for (mode, name, oid) in entries {
            out.extend_from_slice(format!("{mode} {name}\0").as_bytes());
            out.extend_from_slice(oid.as_bytes());
        }
        out
    }

    fn id(kind: gix::object::Kind, content: &[u8]) -> gix::ObjectId {
        gix::objs::compute_hash(gix::hash::Kind::Sha1, kind, content).unwrap()
    }

    fn stored(store: &Store, oid: &gix::ObjectId) -> bool {
        head_object(&store.config, &oid.to_string()).is_ok()
    }

    /// Two commits, the second on the first, with a nested tree: everything
    /// names only what came before it in the request.
    fn history() -> (Vec<u8>, Vec<gix::ObjectId>) {
        use gix::object::Kind;
        let blob = b"hello\n".to_vec();
        let blob_id = id(Kind::Blob, &blob);
        let inner = tree(&[("100644", "f", blob_id)]);
        let inner_id = id(Kind::Tree, &inner);
        let root = tree(&[("40000", "d", inner_id)]);
        let root_id = id(Kind::Tree, &root);
        let sig = "T <t@example.com> 1700000000 +0000";
        let first =
            format!("tree {root_id}\nauthor {sig}\ncommitter {sig}\n\nfirst\n").into_bytes();
        let first_id = id(Kind::Commit, &first);
        let second =
            format!("tree {root_id}\nparent {first_id}\nauthor {sig}\ncommitter {sig}\n\nsecond\n")
                .into_bytes();
        let second_id = id(Kind::Commit, &second);
        let mut body = Vec::new();
        for (kind, content) in [
            ("blob", &blob),
            ("tree", &inner),
            ("tree", &root),
            ("commit", &first),
            ("commit", &second),
        ] {
            body.extend(serialized(kind, content));
        }
        (body, vec![blob_id, inner_id, root_id, first_id, second_id])
    }

    #[test]
    fn objects_naming_each_other_are_stored_in_one_request() {
        let store = store("batch");
        let (body, ids) = history();
        let answer = post_objects(&store.config, &body).unwrap();
        let expected: String = ids.iter().map(|id| format!("{id}\n")).collect();
        assert_eq!(String::from_utf8(answer).unwrap(), expected);
        for id in &ids {
            assert!(stored(&store, id), "{id} is not stored");
        }
        // Nothing is left behind but the store.
        let batches = store.dir.join("caos-batches");
        assert_eq!(std::fs::read_dir(batches).unwrap().count(), 0);
        // Again: what is stored already is stored again, harmlessly.
        post_objects(&store.config, &body).unwrap();
        let fsck = std::process::Command::new("git")
            .args(["--git-dir"])
            .arg(&store.dir)
            .args(["fsck", "--strict", "--no-dangling"])
            .output()
            .unwrap();
        assert!(
            fsck.status.success(),
            "{}",
            String::from_utf8_lossy(&fsck.stderr)
        );
    }

    #[test]
    fn a_request_with_a_missing_dependency_stores_nothing() {
        let store = store("missing");
        let (body, ids) = history();
        // Without the blob, the tree that names it is refused, and so is the
        // whole request.
        let without_blob = &body[serialized("blob", b"hello\n").len()..];
        assert!(post_objects(&store.config, without_blob).is_err());
        for id in &ids {
            assert!(!stored(&store, id), "{id} was stored");
        }
    }

    #[test]
    fn a_commit_naming_a_missing_parent_refuses_the_request() {
        let store = store("parent");
        let (body, ids) = history();
        // The second commit, after the trees, without the first.
        let mut parts = Vec::new();
        let mut rest = body.as_slice();
        while !rest.is_empty() {
            let (kind, content, tail) = split_posted_object(rest).unwrap();
            parts.push((kind, content.to_vec()));
            rest = tail;
        }
        let mut body = Vec::new();
        for (index, (kind, content)) in parts.iter().enumerate() {
            if index != 3 {
                body.extend(serialized(&kind.to_string(), content));
            }
        }
        assert!(post_objects(&store.config, &body).is_err());
        for id in &ids {
            assert!(!stored(&store, id), "{id} was stored");
        }
    }
}
