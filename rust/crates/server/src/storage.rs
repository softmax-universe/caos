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
/// as for one object at a time. Blobs and trees are checked and written as
/// they come; then the commits are checked by git together, once, and
/// written. A refused object stops the request: what was written before it is
/// complete in itself, and nothing after it is written.
pub(crate) fn post_objects(config: &Config, body: &[u8]) -> Result<Vec<u8>, HttpError> {
    let mut objects = Vec::new();
    let mut rest = body;
    while !rest.is_empty() {
        let (kind, content, tail) = split_posted_object(rest)?;
        objects.push((kind, content));
        rest = tail;
    }
    let mut ids = vec![None; objects.len()];
    let mut commits = Vec::new();
    for (index, (kind, content)) in objects.iter().enumerate() {
        if *kind == gix::object::Kind::Commit {
            commits.push(index);
        } else {
            ids[index] = Some(store_part(config, *kind, content)?);
        }
    }
    let contents: Vec<&[u8]> = commits.iter().map(|&index| objects[index].1).collect();
    for (index, id) in commits.iter().zip(store_commits(config, &contents)?) {
        ids[*index] = Some(id);
    }
    let mut out = String::new();
    for id in ids.into_iter().flatten() {
        out.push_str(&format!("{id}\n"));
    }
    Ok(out.into_bytes())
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
    validate_commits_with_git(config, contents)?;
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
/// closure.
fn validate_commits_with_git(config: &Config, contents: &[&[u8]]) -> Result<(), HttpError> {
    use std::path::PathBuf;
    use std::sync::atomic::{AtomicU64, Ordering};
    static NEXT: AtomicU64 = AtomicU64::new(0);

    struct Staged(PathBuf);
    impl Drop for Staged {
        fn drop(&mut self) {
            if let Err(error) = std::fs::remove_dir_all(&self.0) {
                eprintln!(
                    "cannot remove commit validation directory {}: {error}",
                    self.0.display()
                );
            }
        }
    }

    let root = std::path::Path::new(&config.git_dir).join("caos-commit-checks");
    std::fs::create_dir_all(&root)?;
    let staged = loop {
        let path = root.join(format!(
            "{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, Ordering::Relaxed)
        ));
        match std::fs::create_dir(&path) {
            Ok(()) => break Staged(path),
            // Another process, or a directory left by an earlier crashed one.
            Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => continue,
            Err(error) => return Err(error.into()),
        }
    };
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
    std::fs::write(
        staged.0.join("objects/info/alternates"),
        format!("{}\n", objects.display()),
    )?;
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
