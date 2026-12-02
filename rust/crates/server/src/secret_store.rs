//! The server-held secret store (SPEC.md, "Secrets"): one tree per
//! SecretReaderKey in `secrets.git`, replaced by a signed push.
//!
//! `secrets.git` is never linked to the main object database — no alternates,
//! no fetch endpoint, nothing a worker can name — and keeps no reflog, so a
//! pruned value is gone.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::RwLock;

use caos_world::secrets::{self as fmt, Reader};
use ed25519_dalek::{Signature, VerifyingKey};

use crate::{Config, HttpError};

/// A push (sequence check, ref update, prune) holds this exclusively; a `load`
/// holds it shared, so a prune can never delete a tree between a load
/// resolving a key and reading what the key names.
static STORE: RwLock<()> = RwLock::new(());

/// A secret as the server holds it.
#[derive(Clone, Debug)]
pub(crate) struct Stored {
    pub(crate) name: String,
    pub(crate) entropy: String,
    pub(crate) value: String,
    pub(crate) readers: Vec<Reader>,
    /// The trees the push approved: each tool a `reader:@@=` names, as the
    /// server evaluated it when `secrets-push` asked, and any written by hand.
    pub(crate) trees: Vec<String>,
}

/// `secrets.git` beside the main repository.
pub(crate) fn default_dir(git_dir: &str) -> String {
    Path::new(git_dir)
        .with_file_name("secrets.git")
        .to_string_lossy()
        .into_owned()
}

/// Create `secrets.git` if absent and assert the settings it relies on —
/// including that only this server's user can open it (`0700`), whatever the
/// umask it was created under.
pub(crate) fn init(dir: &str) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    if gix::open(dir).is_err() {
        git(None, &["init", "-q", "--bare", dir])?;
    }
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("restricting {dir} to its owner: {e}"))?;
    git(Some(dir), &["config", "core.logAllRefUpdates", "false"])?;
    git(Some(dir), &["config", "core.sharedRepository", "0600"])?;
    git(Some(dir), &["config", "gc.auto", "0"])?;
    std::fs::create_dir_all(sequence_dir(dir))
        .map_err(|e| format!("creating {}: {e}", sequence_dir(dir).display()))
}

/// `POST /secrets/push`: verify, store, replace the key's tree, prune.
pub(crate) fn push_endpoint(
    config: &Config,
    request: &mut tiny_http::Request,
) -> Result<Vec<u8>, HttpError> {
    let header = |name: &'static str| {
        request
            .headers()
            .iter()
            .find(|h| h.field.equiv(name))
            .map(|h| h.value.as_str().to_string())
            .ok_or_else(|| HttpError::new(400, format!("missing {name}")))
    };
    let reader_key = header(fmt::PUSH_KEY_HEADER)?;
    let sequence: u64 = header(fmt::PUSH_SEQUENCE_HEADER)?
        .parse()
        .map_err(|_| HttpError::new(400, "sequence is not a number"))?;
    let signature = header(fmt::PUSH_SIGNATURE_HEADER)?;
    if !fmt::is_reader_key(&reader_key) {
        return Err(HttpError::new(400, "not a SecretReaderKey"));
    }
    let verifying = unhex::<32>(&reader_key)
        .and_then(|bytes| VerifyingKey::from_bytes(&bytes).ok())
        .ok_or_else(|| HttpError::new(400, "not an ed25519 public key"))?;
    let signature = unhex::<64>(&signature)
        .map(|bytes| Signature::from_bytes(&bytes))
        .ok_or_else(|| HttpError::new(400, "signature is not 128 hex characters"))?;
    let mut body = Vec::new();
    std::io::Read::read_to_end(request.as_reader(), &mut body)?;
    let secrets = parse_body(&body).map_err(|e| HttpError::new(400, e))?;
    apply_push(
        &config.secrets_git,
        &reader_key,
        &verifying,
        &signature,
        sequence,
        &secrets,
    )
}

/// Verify a parsed push and, if it verifies and is newer than the key's last,
/// make it the key's tree. Returns the tree's oid.
fn apply_push(
    dir: &str,
    reader_key: &str,
    verifying: &VerifyingKey,
    signature: &Signature,
    sequence: u64,
    secrets: &[(fmt::Spec, String)],
) -> Result<Vec<u8>, HttpError> {
    // The tree's oid is computed WITHOUT writing anything: the signature is
    // over it, and nothing an unauthenticated caller sends may reach the
    // store (or make it prune) before that signature verifies.
    let planned = plan_tree(secrets).map_err(|e| HttpError::new(500, e))?;
    let tree = planned.root.to_string();
    let message = fmt::push_message(reader_key, &tree, sequence);
    if verifying.verify_strict(&message, signature).is_err() {
        return Err(HttpError::new(403, "signature does not verify"));
    }

    // Exclusive from here: the sequence check and the ref update are one step,
    // and a prune must never run while a `load` is between resolving a key and
    // reading its tree (it would delete the tree the read is about to open).
    let _guard = STORE.write().unwrap_or_else(|e| e.into_inner());
    let last = last_sequence(dir, reader_key).map_err(|e| HttpError::new(500, e))?;
    if sequence <= last {
        return Err(HttpError::new(
            409,
            format!("sequence {sequence} is not after {last}: an old push cannot be replayed"),
        ));
    }
    // The sequence is recorded BEFORE the ref moves: a crash between the two
    // leaves a consumed sequence and the old tree (the pusher retries with the
    // next one), never the new tree with a sequence that would let this same
    // signed push be replayed.
    record_sequence(dir, reader_key, sequence).map_err(|e| HttpError::new(500, e))?;
    let result = store_tree(dir, &planned).and_then(|()| {
        git(
            Some(dir),
            &["update-ref", &format!("refs/keys/{reader_key}"), &tree],
        )
    });
    // Always, so a failed write leaves nothing unreachable behind either.
    prune(dir);
    result.map_err(|e| HttpError::new(500, e))?;
    // Neither the key nor the tree: the tree's oid is a hash over the values,
    // so a log reader could test guesses at a weak secret against it.
    eprintln!(
        "secrets: replaced the tree under reader key {}… (sequence {sequence})",
        &reader_key[..8]
    );
    Ok(format!("{tree}\n").into_bytes())
}

/// The secrets under each SecretReaderKey, merged, with the tree each key
/// resolved to. A name under two keys is an error; an unknown key holds
/// nothing.
pub(crate) fn load(config: &Config, keys: &[String]) -> Result<(Vec<Stored>, Vec<String>), String> {
    load_from(&config.secrets_git, keys)
}

fn load_from(dir: &str, keys: &[String]) -> Result<(Vec<Stored>, Vec<String>), String> {
    let _guard = STORE.read().unwrap_or_else(|e| e.into_inner());
    let mut merged: Vec<Stored> = Vec::new();
    let mut trees = Vec::new();
    for key in keys {
        if !fmt::is_reader_key(key) {
            return Err(format!("{key:?} is not a SecretReaderKey"));
        }
        let Some(tree) = resolve_key(dir, key)? else {
            continue;
        };
        for secret in read_tree(dir, &tree)? {
            if merged.iter().any(|s| s.name == secret.name) {
                return Err(format!(
                    "secret {:?} is defined under two keys",
                    secret.name
                ));
            }
            merged.push(secret);
        }
        trees.push(tree);
    }
    Ok((merged, trees))
}

fn parse_body(body: &[u8]) -> Result<Vec<(fmt::Spec, String)>, String> {
    let json: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| format!("body is not JSON: {e}"))?;
    let object = json.as_object().ok_or("body is not a JSON object")?;
    let mut secrets = Vec::new();
    for (name, entry) in object {
        let field = |key: &str| {
            entry
                .get(key)
                .and_then(|v| v.as_str())
                .ok_or_else(|| format!("secret {name:?} has no {key}"))
        };
        let spec = fmt::parse_spec(name, field(fmt::PUSHED_SPEC)?)?;
        if spec.name != *name || spec.value.is_some() {
            return Err(format!(
                "secret {name:?}: a pushed spec names no name and no value"
            ));
        }
        secrets.push((spec, field(fmt::PUSHED_VALUE)?.to_string()));
    }
    Ok(secrets)
}

/// A push's tree, hashed but not yet written: the blobs and trees it needs,
/// and the root's oid (what the pusher signed).
struct Planned {
    blobs: Vec<Vec<u8>>,
    trees: Vec<gix::objs::Tree>,
    root: gix::ObjectId,
}

fn hash_of(kind: gix::objs::Kind, data: &[u8]) -> Result<gix::ObjectId, String> {
    gix::objs::compute_hash(gix::hash::Kind::Sha1, kind, data)
        .map_err(|e| format!("hashing a {kind}: {e}"))
}

/// Lay the push out as `<name>/{spec,value}`, computing every oid in memory.
fn plan_tree(secrets: &[(fmt::Spec, String)]) -> Result<Planned, String> {
    use gix::objs::tree::{Entry, EntryKind};
    use gix::objs::{Kind, WriteTo};
    let mut planned = Planned {
        blobs: Vec::new(),
        trees: Vec::new(),
        root: gix::ObjectId::null(gix::hash::Kind::Sha1),
    };
    let blob = |planned: &mut Planned, bytes: &[u8]| {
        let oid = hash_of(Kind::Blob, bytes)?;
        planned.blobs.push(bytes.to_vec());
        Ok::<_, String>(oid)
    };
    let tree = |planned: &mut Planned, mut entries: Vec<Entry>| {
        entries.sort();
        let tree = gix::objs::Tree { entries };
        let mut encoded = Vec::new();
        tree.write_to(&mut encoded)
            .map_err(|e| format!("encoding a tree: {e}"))?;
        let oid = hash_of(Kind::Tree, &encoded)?;
        planned.trees.push(tree);
        Ok::<_, String>(oid)
    };
    let mut top = Vec::new();
    for (spec, value) in secrets {
        let entries = vec![
            Entry {
                mode: EntryKind::Blob.into(),
                filename: fmt::PUSHED_SPEC.into(),
                oid: blob(&mut planned, spec.render_pushed().as_bytes())?,
            },
            Entry {
                mode: EntryKind::Blob.into(),
                filename: fmt::PUSHED_VALUE.into(),
                oid: blob(&mut planned, value.as_bytes())?,
            },
        ];
        top.push(Entry {
            mode: EntryKind::Tree.into(),
            filename: spec.name.as_str().into(),
            oid: tree(&mut planned, entries)?,
        });
    }
    planned.root = tree(&mut planned, top)?;
    Ok(planned)
}

/// Write a planned tree's objects, checking each lands at the oid it was
/// planned (and signed) under.
fn store_tree(dir: &str, planned: &Planned) -> Result<(), String> {
    let repo = gix::open(dir).map_err(|e| format!("opening {dir}: {e}"))?;
    for bytes in &planned.blobs {
        repo.write_blob(bytes)
            .map_err(|e| format!("writing a blob: {e}"))?;
    }
    let mut last = None;
    for tree in &planned.trees {
        last = Some(
            repo.write_object(tree)
                .map_err(|e| format!("writing a tree: {e}"))?
                .detach(),
        );
    }
    if last != Some(planned.root) {
        return Err(format!(
            "wrote tree {last:?}, but the push signed {}",
            planned.root
        ));
    }
    Ok(())
}

/// Store the push as `<name>/{spec,value}` and return the tree's oid.
#[cfg(test)]
fn write_tree(dir: &str, secrets: &[(fmt::Spec, String)]) -> Result<String, String> {
    let planned = plan_tree(secrets)?;
    store_tree(dir, &planned)?;
    Ok(planned.root.to_string())
}

/// The old write path, kept only to prove `plan_tree` hashes as git stores.
#[cfg(test)]
fn write_tree_directly(dir: &str, secrets: &[(fmt::Spec, String)]) -> Result<String, String> {
    use gix::objs::tree::{Entry, EntryKind};
    let repo = gix::open(dir).map_err(|e| format!("opening {dir}: {e}"))?;
    let blob = |bytes: &[u8]| {
        repo.write_blob(bytes)
            .map(|id| id.detach())
            .map_err(|e| format!("writing a blob: {e}"))
    };
    let tree = |mut entries: Vec<Entry>| {
        entries.sort();
        repo.write_object(gix::objs::Tree { entries })
            .map(|id| id.detach())
            .map_err(|e| format!("writing a tree: {e}"))
    };
    let mut top = Vec::new();
    for (spec, value) in secrets {
        let entries = vec![
            Entry {
                mode: EntryKind::Blob.into(),
                filename: fmt::PUSHED_SPEC.into(),
                oid: blob(spec.render_pushed().as_bytes())?,
            },
            Entry {
                mode: EntryKind::Blob.into(),
                filename: fmt::PUSHED_VALUE.into(),
                oid: blob(value.as_bytes())?,
            },
        ];
        top.push(Entry {
            mode: EntryKind::Tree.into(),
            filename: spec.name.as_str().into(),
            oid: tree(entries)?,
        });
    }
    Ok(tree(top)?.to_string())
}

fn read_tree(dir: &str, tree: &str) -> Result<Vec<Stored>, String> {
    let repo = gix::open(dir).map_err(|e| format!("opening {dir}: {e}"))?;
    let entries = |oid: gix::ObjectId| -> Result<Vec<(String, gix::ObjectId)>, String> {
        let object = repo
            .find_object(oid)
            .map_err(|e| format!("secret tree {oid}: {e}"))?;
        let tree = object
            .try_into_tree()
            .map_err(|e| format!("secret tree {oid}: {e}"))?;
        let decoded = tree
            .decode()
            .map_err(|e| format!("secret tree {oid}: {e}"))?;
        Ok(decoded
            .entries
            .iter()
            .map(|e| (e.filename.to_string(), e.oid.to_owned()))
            .collect())
    };
    let blob = |oid: gix::ObjectId| -> Result<String, String> {
        let object = repo
            .find_object(oid)
            .map_err(|e| format!("secret blob {oid}: {e}"))?;
        String::from_utf8(object.data.clone()).map_err(|e| format!("secret blob {oid}: {e}"))
    };
    let root = gix::ObjectId::from_hex(tree.as_bytes()).map_err(|e| format!("{tree}: {e}"))?;
    let mut out = Vec::new();
    for (name, oid) in entries(root)? {
        let parts = entries(oid)?;
        let part = |key: &str| -> Result<gix::ObjectId, String> {
            parts
                .iter()
                .find(|(n, _)| n == key)
                .map(|(_, oid)| *oid)
                .ok_or_else(|| format!("secret {name:?} has no {key}"))
        };
        let spec = fmt::parse_spec(&name, &blob(part(fmt::PUSHED_SPEC)?)?)?;
        out.push(Stored {
            name: name.clone(),
            entropy: spec.entropy.unwrap_or_default(),
            value: blob(part(fmt::PUSHED_VALUE)?)?,
            readers: spec.readers,
            trees: spec.trees,
        });
    }
    Ok(out)
}

fn resolve_key(dir: &str, key: &str) -> Result<Option<String>, String> {
    let output = Command::new("git")
        .args(["-C", dir, "rev-parse", "--verify", "--quiet"])
        .arg(format!("refs/keys/{key}^{{tree}}"))
        .output()
        .map_err(|e| format!("running git: {e}"))?;
    match output.status.code() {
        Some(0) => Ok(Some(
            String::from_utf8_lossy(&output.stdout).trim().to_string(),
        )),
        Some(1) => Ok(None),
        _ => Err(format!(
            "resolving refs/keys/{key}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

fn sequence_dir(dir: &str) -> PathBuf {
    Path::new(dir).join("caos-sequence")
}

/// Record `sequence` as `key`'s last, atomically and durably: a temp file in
/// the same directory, fsynced, then renamed over the old record. A crash
/// leaves the old number or the new one, never a torn or empty file that
/// `last_sequence` would read as corrupt (and so refuse every later push).
fn record_sequence(dir: &str, key: &str, sequence: u64) -> Result<(), String> {
    use std::io::Write;
    let seq_dir = sequence_dir(dir);
    let tmp = seq_dir.join(format!(".{key}.tmp"));
    let error = |e: std::io::Error| format!("recording the sequence for {key}: {e}");
    let mut file = std::fs::File::create(&tmp).map_err(error)?;
    file.write_all(format!("{sequence}\n").as_bytes())
        .map_err(error)?;
    file.sync_all().map_err(error)?;
    drop(file);
    std::fs::rename(&tmp, seq_dir.join(key)).map_err(error)?;
    std::fs::File::open(&seq_dir)
        .and_then(|d| d.sync_all())
        .map_err(error)
}

fn last_sequence(dir: &str, key: &str) -> Result<u64, String> {
    match std::fs::read_to_string(sequence_dir(dir).join(key)) {
        Ok(text) => text
            .trim()
            .parse()
            .map_err(|_| format!("corrupt sequence for {key}: {text:?}")),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(0),
        Err(e) => Err(format!("reading the sequence for {key}: {e}")),
    }
}

/// Drop every object no key's ref reaches. A failure only delays it to the
/// next push, so it is logged rather than returned.
fn prune(dir: &str) {
    if let Err(e) = git(Some(dir), &["prune", "--expire=now"]) {
        eprintln!("secrets: prune failed: {e}");
    }
}

fn git(dir: Option<&str>, args: &[&str]) -> Result<(), String> {
    let mut command = Command::new("git");
    if let Some(dir) = dir {
        command.args(["-C", dir]);
    }
    let output = command
        .args(args)
        .output()
        .map_err(|e| format!("running git {args:?}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?}: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(())
}

fn unhex<const N: usize>(s: &str) -> Option<[u8; N]> {
    if s.len() != N * 2 {
        return None;
    }
    let mut out = [0u8; N];
    for (i, byte) in out.iter_mut().enumerate() {
        *byte = u8::from_str_radix(s.get(2 * i..2 * i + 2)?, 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn spec(name: &str, readers: &str) -> (fmt::Spec, String) {
        let spec = fmt::parse_spec(name, &format!("entropy=0123456789abcdef\n{readers}")).unwrap();
        (spec, format!("value-of-{name}"))
    }

    #[test]
    fn a_written_tree_reads_back_and_prunes_what_it_replaced() {
        let tmp = std::env::temp_dir().join(format!(
            "caos-secret-store-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        let dir = tmp.join("secrets.git");
        let dir = dir.to_str().unwrap();
        init(dir).unwrap();
        let key = "a".repeat(64);

        let first = write_tree(dir, &[spec("gh", "reader:@=x session=c\n")]).unwrap();
        git(
            Some(dir),
            &["update-ref", &format!("refs/keys/{key}"), &first],
        )
        .unwrap();
        let read = read_tree(dir, &first).unwrap();
        assert_eq!(read.len(), 1);
        assert_eq!(read[0].value, "value-of-gh");
        assert_eq!(read[0].entropy, "0123456789abcdef");

        let second = write_tree(dir, &[spec("npm", "")]).unwrap();
        git(
            Some(dir),
            &["update-ref", &format!("refs/keys/{key}"), &second],
        )
        .unwrap();
        prune(dir);
        assert!(
            read_tree(dir, &first).is_err(),
            "the replaced tree must be gone"
        );
        assert_eq!(resolve_key(dir, &key).unwrap(), Some(second));
        assert_eq!(resolve_key(dir, &"b".repeat(64)).unwrap(), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    fn store(name: &str) -> (PathBuf, String) {
        let tmp = std::env::temp_dir().join(format!(
            "caos-secret-store-{name}-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        let dir = tmp.join("secrets.git");
        init(dir.to_str().unwrap()).unwrap();
        (tmp, dir.to_string_lossy().into_owned())
    }

    fn objects(dir: &str) -> usize {
        let out = Command::new("git")
            .args(["-C", dir, "count-objects", "-v"])
            .output()
            .unwrap();
        String::from_utf8_lossy(&out.stdout)
            .lines()
            .filter_map(|l| l.strip_prefix("count: ").or(l.strip_prefix("in-pack: ")))
            .map(|n| n.trim().parse::<usize>().unwrap())
            .sum()
    }

    struct Pusher {
        signing: ed25519_dalek::SigningKey,
        key: String,
    }

    impl Pusher {
        fn new(seed: u8) -> Self {
            let signing = ed25519_dalek::SigningKey::from_bytes(&[seed; 32]);
            let key: String = signing
                .verifying_key()
                .to_bytes()
                .iter()
                .map(|b| format!("{b:02x}"))
                .collect();
            Pusher { signing, key }
        }

        fn sign(&self, secrets: &[(fmt::Spec, String)], sequence: u64) -> Signature {
            use ed25519_dalek::Signer;
            let tree = plan_tree(secrets).unwrap().root.to_string();
            self.signing
                .sign(&fmt::push_message(&self.key, &tree, sequence))
        }

        fn push(
            &self,
            dir: &str,
            secrets: &[(fmt::Spec, String)],
            sequence: u64,
            signature: &Signature,
        ) -> Result<Vec<u8>, HttpError> {
            apply_push(
                dir,
                &self.key,
                &self.signing.verifying_key(),
                signature,
                sequence,
                secrets,
            )
        }
    }

    /// `plan_tree` hashes in memory exactly what git stores, or every
    /// signature would be over the wrong oid.
    #[test]
    fn a_planned_tree_hashes_as_git_writes_it() {
        let (tmp, dir) = store("plan");
        let secrets = [spec("gh", "reader:@=x session=c\n"), spec("npm", "")];
        assert_eq!(
            plan_tree(&secrets).unwrap().root.to_string(),
            write_tree_directly(&dir, &secrets).unwrap()
        );
        assert_eq!(
            plan_tree(&[]).unwrap().root.to_string(),
            write_tree_directly(&dir, &[]).unwrap()
        );
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// An unauthenticated push writes nothing: not an object, not a sequence.
    #[test]
    fn a_push_that_does_not_verify_writes_nothing() {
        let (tmp, dir) = store("unsigned");
        let pusher = Pusher::new(1);
        let stranger = Pusher::new(2);
        let secrets = [spec("gh", "")];
        let forged = stranger.sign(&secrets, 5);
        let error = pusher.push(&dir, &secrets, 5, &forged).unwrap_err();
        assert_eq!(error.status, 403);
        assert_eq!(objects(&dir), 0);
        assert!(!sequence_dir(&dir).join(&pusher.key).exists());
        assert_eq!(resolve_key(&dir, &pusher.key).unwrap(), None);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn a_signed_push_lands_and_cannot_be_replayed() {
        let (tmp, dir) = store("replay");
        let pusher = Pusher::new(3);
        let first = [spec("gh", "")];
        let signed = pusher.sign(&first, 1);
        let tree = pusher.push(&dir, &first, 1, &signed).unwrap();
        let tree = String::from_utf8(tree).unwrap().trim().to_string();
        assert_eq!(resolve_key(&dir, &pusher.key).unwrap(), Some(tree.clone()));
        assert_eq!(last_sequence(&dir, &pusher.key).unwrap(), 1);
        // The same signed push again: refused, and the store unchanged.
        let error = pusher.push(&dir, &first, 1, &signed).unwrap_err();
        assert_eq!(error.status, 409);
        let second = [spec("npm", "")];
        let newer = pusher.sign(&second, 2);
        pusher.push(&dir, &second, 2, &newer).unwrap();
        // The replaced tree is pruned.
        assert!(read_tree(&dir, &tree).is_err());
        assert!(!sequence_dir(&dir).read_dir().unwrap().any(|e| e
            .unwrap()
            .file_name()
            .to_string_lossy()
            .ends_with(".tmp")));
        let _ = std::fs::remove_dir_all(&tmp);
    }

    #[test]
    fn the_store_is_private_to_its_owner() {
        use std::os::unix::fs::PermissionsExt;
        let (tmp, dir) = store("perms");
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        init(&dir).unwrap();
        let mode = std::fs::metadata(&dir).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode, 0o700);
        let _ = std::fs::remove_dir_all(&tmp);
    }

    /// Loads racing pushes always see a whole tree: before the shared lock a
    /// prune could delete the tree a load had just resolved.
    #[test]
    fn a_load_never_reads_a_tree_a_push_pruned() {
        let (tmp, dir) = store("race");
        let pusher = Pusher::new(4);
        let secrets = |n: u64| [spec(&format!("s{n}"), "")];
        pusher
            .push(&dir, &secrets(1), 1, &pusher.sign(&secrets(1), 1))
            .unwrap();
        let stop = std::sync::atomic::AtomicBool::new(false);
        std::thread::scope(|scope| {
            let loader = scope.spawn(|| {
                let mut loads = 0;
                while !stop.load(std::sync::atomic::Ordering::Relaxed) {
                    let (secrets, _) = load_from(&dir, &[pusher.key.clone()]).unwrap();
                    assert_eq!(secrets.len(), 1);
                    loads += 1;
                }
                loads
            });
            for n in 2..40 {
                pusher
                    .push(&dir, &secrets(n), n, &pusher.sign(&secrets(n), n))
                    .unwrap();
            }
            stop.store(true, std::sync::atomic::Ordering::Relaxed);
            assert!(loader.join().unwrap() > 0);
        });
        let _ = std::fs::remove_dir_all(&tmp);
    }
}
