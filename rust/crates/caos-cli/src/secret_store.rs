//! `secrets-init` and `secrets-push`: the user's side of the secret store
//! (SPEC.md, "Secrets"). The local directory is the only copy; the server never
//! returns a value.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

use caos_world::secrets::{self as fmt, Spec, Value};
use ed25519_dalek::{Signer, SigningKey};

/// The SecretWriterKey, inside the directory it signs for. A dotfile, so it is
/// never pushed.
const WRITER_KEY_FILE: &str = ".secret-writer-key";

/// Below this an entropy is guessable out of its `secret-hash`.
const MIN_ENTROPY_LEN: usize = 16;

/// `secrets-init --dir=<d>`: create the directory and its key pair, and print
/// the SecretReaderKey. A directory that has one already just prints it.
pub fn cli_secrets_init(args: &[String]) -> Result<(), String> {
    let (dir, server, max_parallel) = parse_flags(args)?;
    if server.is_some() {
        return Err("secrets-init takes no --server".to_string());
    }
    if max_parallel.is_some() {
        return Err("secrets-init takes no --max-parallel".to_string());
    }
    let key_path = dir.join(WRITER_KEY_FILE);
    if key_path.exists() {
        let key = read_writer_key(&dir)?;
        println!("{}", hex(&key.verifying_key().to_bytes()));
        return Ok(());
    }
    create_private_dir(&dir)?;
    let seed: [u8; 32] = random_bytes()?;
    write_private(&key_path, format!("{}\n", hex(&seed)).as_bytes())?;
    println!(
        "{}",
        hex(&SigningKey::from_bytes(&seed).verifying_key().to_bytes())
    );
    Ok(())
}

/// `secrets-push --dir=<d> [--server=<url>] [--max-parallel=<n>]`: replace the
/// server's tree for this key with the directory's secrets.
pub fn cli_secrets_push(args: &[String]) -> Result<(), String> {
    let (dir, server, max_parallel) = parse_flags(args)?;
    let key = read_writer_key(&dir)?;
    let reader_key = hex(&key.verifying_key().to_bytes());
    let mut secrets = load_dir(&dir)?;
    let server = match server {
        Some(server) => server,
        None => caos::GitTransport::from_cwd()
            .and_then(|t| caos::Transport::server_url(&t))
            .map_err(|e| format!("no --server, and no caos remote here: {e}"))?,
    };
    // Before signing: what is signed is the trees themselves, so the server
    // holds exactly what this user approved and decides nothing later.
    let width = max_parallel.unwrap_or(DEFAULT_MAX_PARALLEL);
    approve(&server, &mut secrets, width)?;

    let tree = tree_oid(&secrets)?;
    let sequence = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_err(|e| format!("reading the clock: {e}"))?
        .as_millis() as u64;
    let signature = key.sign(&fmt::push_message(&reader_key, &tree, sequence));

    let mut body = serde_json::Map::new();
    for (spec, value) in &secrets {
        body.insert(
            spec.name.clone(),
            serde_json::json!({ fmt::PUSHED_SPEC: spec.render_pushed(), fmt::PUSHED_VALUE: value }),
        );
    }
    let body = serde_json::Value::Object(body).to_string();
    let headers = [
        (fmt::PUSH_KEY_HEADER, reader_key.clone()),
        (fmt::PUSH_SEQUENCE_HEADER, sequence.to_string()),
        (fmt::PUSH_SIGNATURE_HEADER, hex(&signature.to_bytes())),
    ];
    let response = caos::server_request(
        &server,
        &caos::ServerRequest {
            method: "POST",
            path: "/secrets/push",
            headers: &headers,
            body: Some(body.as_bytes()),
            timeout_secs: Some(60),
        },
    )?;
    if !(200..300).contains(&response.status) {
        return Err(format!(
            "push refused: {} {}: {}",
            response.status,
            response.reason,
            String::from_utf8_lossy(&response.body).trim()
        ));
    }
    let names: Vec<&str> = secrets.iter().map(|(s, _)| s.name.as_str()).collect();
    println!(
        "pushed {} secret(s) for {reader_key}: {}",
        names.len(),
        names.join(" ")
    );
    Ok(())
}

/// How long one question to the server may take. Evaluating a commit nobody
/// has evaluated runs its expressions, which are jobs.
const ASK_TIMEOUT_SECS: u64 = 600;

/// How many questions to the server are in flight at once, unless
/// `--max-parallel=<n>` says otherwise. Each is a walk the server runs on a
/// thread of its own, and a cold one dispatches jobs.
const DEFAULT_MAX_PARALLEL: usize = 8;

/// Add to each secret's `trees` the tree of each tool its `reader:@@=` lines
/// name, at every commit they cover, as the server evaluates it
/// (design/secrets.md).
///
/// A commit where the path does not exist approves nothing, quietly: the
/// newest of a branch's commits routinely include ones older than the tool.
/// One that fails to evaluate is reported and approves nothing either. Neither
/// fails the push.
///
/// The questions are asked `width` at a time, and each once: secrets commonly
/// share a reader (one per key a tool reads), and a reader's commits are
/// independent of one another. What is reported, and in which order, is what
/// asking them one by one reported.
fn approve(server: &str, secrets: &mut [(Spec, String)], width: usize) -> Result<(), String> {
    let readers = |spec: &Spec| -> Vec<(String, Option<String>)> {
        let mut found = Vec::new();
        for reader in &spec.readers {
            if let fmt::Reader::Locator { locator, since } = reader {
                found.push((locator.clone(), since.clone()));
            }
        }
        found
    };

    // Which commits each reader covers.
    let mut ranges: Vec<(String, Option<String>)> = Vec::new();
    for (spec, _) in secrets.iter() {
        for range in readers(spec) {
            if !ranges.contains(&range) {
                ranges.push(range);
            }
        }
    }
    let listed = in_parallel(&ranges, width, |(locator, since)| {
        commits_of(server, locator, since.as_deref())
    });
    let mut commits: HashMap<&(String, Option<String>), Vec<String>> = HashMap::new();
    for (range, listed) in ranges.iter().zip(listed) {
        match listed {
            Ok(listed) => commits.insert(range, listed),
            Err(e) => {
                // The first secret that names it, as when they were asked in order.
                let name = secrets
                    .iter()
                    .find(|(spec, _)| readers(spec).contains(range))
                    .map_or("", |(spec, _)| spec.name.as_str());
                return Err(format!("secret {name}: {}: {e}", range.0));
            }
        };
    }

    // The tool at each of them.
    let mut asks: Vec<(String, String)> = Vec::new();
    for range in &ranges {
        for commit in &commits[range] {
            let ask = (range.0.clone(), commit.clone());
            if !asks.contains(&ask) {
                asks.push(ask);
            }
        }
    }
    let answers = in_parallel(&asks, width, |(locator, commit)| {
        tool_tree(server, locator, commit)
    });
    let tools: HashMap<&(String, String), Result<Option<String>, String>> =
        asks.iter().zip(answers).collect();

    for (spec, _) in secrets.iter_mut() {
        let name = spec.name.clone();
        let mut trees = std::mem::take(&mut spec.trees);
        for range in readers(spec) {
            let locator = &range.0;
            let commits = &commits[&range];
            let mut found = 0;
            for commit in commits {
                match &tools[&(locator.clone(), commit.clone())] {
                    Ok(Some(tree)) => {
                        found += 1;
                        if !trees.contains(tree) {
                            trees.push(tree.clone());
                        }
                    }
                    Ok(None) => {}
                    Err(e) => eprintln!("{name}: warning: {locator} at {commit}: {e}"),
                }
            }
            let total = commits.len();
            if found == 0 {
                eprintln!("{name}: warning: {locator} approves nothing ({total} commit(s) tried)");
            } else {
                eprintln!("{name}: {locator}: the tool at {found} of {total} commit(s)");
            }
        }
        trees.sort();
        spec.trees = trees;
    }
    Ok(())
}

/// `ask` of every item, at most `width` at a time, answers in the items'
/// order. A fixed set of threads pulling an index, as the server maps a
/// `map-then`: chunks of `width` would hold each group to its slowest member.
fn in_parallel<T: Sync, R: Send>(
    items: &[T],
    width: usize,
    ask: impl Fn(&T) -> R + Sync,
) -> Vec<R> {
    let next = AtomicUsize::new(0);
    let slots: Vec<Mutex<Option<R>>> = items.iter().map(|_| Mutex::new(None)).collect();
    std::thread::scope(|scope| {
        for _ in 0..width.clamp(1, items.len().max(1)) {
            scope.spawn(|| loop {
                let i = next.fetch_add(1, Ordering::Relaxed);
                let Some(item) = items.get(i) else { return };
                let answer = ask(item);
                *slots[i].lock().expect("answer slot") = Some(answer);
            });
        }
    });
    slots
        .into_iter()
        .map(|slot| slot.into_inner().expect("answer slot"))
        .map(|answer| answer.expect("every item was asked"))
        .collect()
}

/// The commits `locator` covers, newest first. The server answers, because it
/// can resolve a `ref=` and read the history wherever the repository is.
fn commits_of(server: &str, locator: &str, since: Option<&str>) -> Result<Vec<String>, String> {
    let body = serde_json::json!({ "locator": locator, "since": since }).to_string();
    let answer = request(server, "/secrets/commits", Some(body.as_bytes()))?;
    let text = String::from_utf8_lossy(&answer);
    Ok(text.split_whitespace().map(str::to_string).collect())
}

/// The tree `locator` approves at `commit`: the tool's directory as a walk
/// from the commit's root holds it when it is about to apply the tool's own
/// `.caos-expr`. `None` when the commit has no such directory.
///
/// The directory, and not the image the tool builds. The image always depends
/// on the build of caos that built it, and on what the tool's own dependencies
/// were granted, so one computed here would not be the one a run forms. The
/// directory depends on the build only where a parent expression builds
/// something into it, which caos's do not. design/secrets.md sets out what
/// pushing the image would take and cost.
fn tool_tree(server: &str, locator: &str, commit: &str) -> Result<Option<String>, String> {
    let (url, query) = locator.split_once('?').unwrap_or((locator, ""));
    let mut dir = "";
    for pair in query.split('&') {
        if let Some(value) = pair.strip_prefix("dir=") {
            dir = value;
        }
    }
    let parts: Vec<&str> = dir.split('/').filter(|c| !c.is_empty()).collect();
    let Some((name, parents)) = parts.split_last() else {
        // The repository's root is the tool: its tree as committed.
        let (_, root) = eval(server, &format!("{url}?rev={commit}&raw=1"))?;
        return Ok(Some(root));
    };
    let mut at = format!("{url}?rev={commit}");
    if !parents.is_empty() {
        at.push_str(&format!("&dir={}", parents.join("/")));
    }
    let (kind, holder) = match eval(server, &at) {
        Ok(answer) => answer,
        Err(e) if e.contains("no such path") => return Ok(None),
        Err(e) => return Err(e),
    };
    if kind != "tree" {
        return Ok(None);
    }
    let object = request(server, &format!("/object/{holder}"), None)?;
    child_tree(&object, name)
}

/// Ask the server to evaluate a pinned locator: `GET /eval?root:@@=`, the
/// question `caos-cli run` asks for a `:@@=` argument. `for=` says in the
/// server's trace whose walk this is.
fn eval(server: &str, locator: &str) -> Result<(String, String), String> {
    let path = format!("/eval?root:@@={}&for=secrets-push", percent_encode(locator));
    let answer = request(server, &path, None)?;
    let text = String::from_utf8_lossy(&answer).trim().to_string();
    let Some((kind, hash)) = text.split_once(' ') else {
        return Err(format!("unexpected answer {text:?}"));
    };
    Ok((kind.to_string(), hash.to_string()))
}

/// One request to the server, a POST when it has a body. It carries no
/// SecretReaderKey: what a reader approves is the same whoever asks.
fn request(server: &str, path: &str, body: Option<&[u8]>) -> Result<Vec<u8>, String> {
    let response = caos::server_request(
        server,
        &caos::ServerRequest {
            method: if body.is_some() { "POST" } else { "GET" },
            path,
            headers: &[],
            body,
            timeout_secs: Some(ASK_TIMEOUT_SECS),
        },
    )?;
    if !(200..300).contains(&response.status) {
        return Err(format!(
            "{} {}: {}",
            response.status,
            response.reason,
            String::from_utf8_lossy(&response.body).trim()
        ));
    }
    Ok(response.body)
}

/// The tree named `name` in a serialized tree object (`tree <size>\0…`), or
/// `None` when it has no such entry or the entry is not a directory.
fn child_tree(object: &[u8], name: &str) -> Result<Option<String>, String> {
    let start = object.iter().position(|byte| *byte == 0);
    let start = start.ok_or("the server sent a malformed object")?;
    let tree = gix::objs::TreeRef::from_bytes(&object[start + 1..], gix::hash::Kind::Sha1)
        .map_err(|e| format!("the server sent a malformed tree: {e}"))?;
    let mut entries = tree.entries.iter();
    let entry = entries.find(|entry| entry.filename == name.as_bytes());
    let Some(entry) = entry else {
        return Ok(None);
    };
    if !entry.mode.is_tree() {
        return Ok(None);
    }
    Ok(Some(entry.oid.to_string()))
}

/// Percent-encode a URL component: everything but the unreserved set, as the
/// server decodes it (`compute::percent_decode`).
fn percent_encode(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    for byte in s.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'.' | b'_' | b'~' => {
                out.push(byte as char)
            }
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// `--dir`, `--server` and `--max-parallel`, the last two when given.
fn parse_flags(args: &[String]) -> Result<(PathBuf, Option<String>, Option<usize>), String> {
    let mut dir = None;
    let mut server = None;
    let mut max_parallel = None;
    for arg in args {
        if let Some(d) = arg.strip_prefix("--dir=") {
            dir = Some(expand_home(d)?);
        } else if let Some(s) = arg.strip_prefix("--server=") {
            server = Some(s.to_string());
        } else if let Some(n) = arg.strip_prefix("--max-parallel=") {
            match n.parse::<usize>() {
                Ok(n) if n > 0 => max_parallel = Some(n),
                _ => {
                    return Err(format!(
                        "--max-parallel wants a positive integer, got {n:?}"
                    ))
                }
            }
        } else {
            return Err(format!("unknown argument {arg:?}"));
        }
    }
    // No default: the directory is the only copy of your secrets, so it goes
    // where you will find it and back it up.
    let dir = dir.ok_or("--dir=<d> is required: the directory that holds your secrets")?;
    Ok((dir, server, max_parallel))
}

/// `d` with a leading `~` expanded: a shell leaves the one in `--dir=~/…`
/// alone, since it is not at the start of a word.
fn expand_home(d: &str) -> Result<PathBuf, String> {
    let rest = match d.strip_prefix('~') {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => rest.trim_start_matches('/'),
        _ => return Ok(PathBuf::from(d)),
    };
    let home = std::env::var_os("HOME").ok_or("--dir starts with ~, and $HOME is not set")?;
    Ok(PathBuf::from(home).join(rest))
}

/// The SecretReaderKeys this process presents, space-separated. Named by
/// `--secret-readers=<key …>` on the command line, which is how a harness that
/// writes the argv of its own hooks says it (a hook command is not a shell, so it
/// cannot set an environment variable); else the
/// checkout's `caos.secret-readers` (`git config caos.secret-readers <key>`).
pub fn reader_keys() -> Vec<String> {
    let split =
        |text: &str| -> Vec<String> { text.split_whitespace().map(str::to_string).collect() };
    if let Some(named) =
        std::env::args().find_map(|a| a.strip_prefix("--secret-readers=").map(split))
    {
        return named;
    }
    let Ok(out) = std::process::Command::new("git")
        .args(["config", "--get", "caos.secret-readers"])
        .stderr(std::process::Stdio::null())
        .output()
    else {
        return Vec::new();
    };
    split(&String::from_utf8_lossy(&out.stdout))
}

/// One line naming the keys [`reader_keys`] presents, for a transcript. A
/// session presenting no key is granted nothing, and from inside a cloud
/// session that was invisible: its pushes failed as "uncertain" for a day
/// while the store and grant were correct. Only a prefix is shown, because a
/// SecretReaderKey is a credential and this text is quoted into a model's
/// context; it is enough to compare with what `secrets-init` prints.
pub fn reader_summary() -> String {
    let keys = reader_keys();
    if keys.is_empty() {
        return "secret readers: none -- no --secret-readers or \
                caos.secret-readers is set, so no secret can be granted"
            .to_string();
    }
    let shown: Vec<String> = keys
        .iter()
        .map(|k| format!("{}…", &k[..k.len().min(8)]))
        .collect();
    format!("secret readers: {}", shown.join(" "))
}

fn read_writer_key(dir: &Path) -> Result<SigningKey, String> {
    let path = dir.join(WRITER_KEY_FILE);
    let text = std::fs::read_to_string(&path).map_err(|e| {
        format!(
            "reading {}: {e} (run secrets-init to create one)",
            path.display()
        )
    })?;
    let seed: [u8; 32] = unhex(text.trim())
        .and_then(|bytes| bytes.try_into().ok())
        .ok_or_else(|| format!("{} is not 64 hex characters", path.display()))?;
    Ok(SigningKey::from_bytes(&seed))
}

/// Every secret in `dir`, with its value resolved, sorted by name. A missing
/// entropy is generated and written back, so it survives the next push.
fn load_dir(dir: &Path) -> Result<Vec<(Spec, String)>, String> {
    let mut files = Vec::new();
    for entry in std::fs::read_dir(dir).map_err(|e| format!("reading {}: {e}", dir.display()))? {
        let path = entry
            .map_err(|e| format!("reading {}: {e}", dir.display()))?
            .path();
        let name = path
            .file_name()
            .and_then(|n| n.to_str())
            .unwrap_or_default()
            .to_string();
        if !name.starts_with('.') && path.is_file() {
            files.push((name, path));
        }
    }
    files.sort();
    let mut secrets: Vec<(Spec, String)> = Vec::new();
    for (file_name, path) in files {
        let mut text =
            std::fs::read_to_string(&path).map_err(|e| format!("reading {file_name}: {e}"))?;
        let mut spec = fmt::parse_spec(&file_name, &text)?;
        match &spec.entropy {
            None => {
                let entropy = hex(&random_bytes::<16>()?);
                if !text.is_empty() && !text.ends_with('\n') {
                    text.push('\n');
                }
                text.push_str(&format!("entropy={entropy}\n"));
                std::fs::write(&path, &text).map_err(|e| format!("writing {file_name}: {e}"))?;
                eprintln!("{file_name}: added entropy");
                spec.entropy = Some(entropy);
            }
            Some(entropy) if entropy.len() < MIN_ENTROPY_LEN => {
                return Err(format!(
                    "{file_name}: weak entropy ({} chars < {MIN_ENTROPY_LEN})",
                    entropy.len()
                ))
            }
            Some(_) => {}
        }
        let value = match spec.value.take() {
            None => return Err(format!("secret {file_name}: no value= line")),
            Some(Value::Inline(value)) => value,
            Some(Value::File(rel)) => {
                let bytes = std::fs::read(dir.join(&rel))
                    .map_err(|e| format!("secret {file_name} value:@={rel}: {e}"))?;
                String::from_utf8(bytes)
                    .map_err(|e| format!("secret {file_name} value not UTF-8: {e}"))?
            }
        };
        if let Some((other, _)) = secrets.iter().find(|(s, _)| s.name == spec.name) {
            return Err(format!("two files declare the secret {:?}", other.name));
        }
        secrets.push((spec, value));
    }
    secrets.sort_by(|a, b| a.0.name.cmp(&b.0.name));
    Ok(secrets)
}

/// The git tree the server will build from this push: `<name>/{spec,value}`.
/// Computed, not stored — nothing here may reach an object database.
fn tree_oid(secrets: &[(Spec, String)]) -> Result<String, String> {
    use gix::objs::tree::{Entry, EntryKind};
    let blob = |bytes: &[u8]| {
        gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, bytes)
            .map_err(|e| format!("hashing: {e}"))
    };
    let tree = |mut entries: Vec<Entry>| -> Result<gix::ObjectId, String> {
        use gix::objs::WriteTo;
        entries.sort();
        let mut data = Vec::new();
        gix::objs::Tree { entries }
            .write_to(&mut data)
            .map_err(|e| format!("encoding tree: {e}"))?;
        gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Tree, &data)
            .map_err(|e| format!("hashing: {e}"))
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

fn create_private_dir(dir: &Path) -> Result<(), String> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::create_dir_all(dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))
        .map_err(|e| format!("chmod {}: {e}", dir.display()))
}

fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(path)
        .map_err(|e| format!("creating {}: {e}", path.display()))?;
    file.write_all(bytes)
        .map_err(|e| format!("writing {}: {e}", path.display()))
}

fn random_bytes<const N: usize>() -> Result<[u8; N], String> {
    use std::io::Read;
    let mut buf = [0u8; N];
    std::fs::File::open("/dev/urandom")
        .and_then(|mut f| f.read_exact(&mut buf))
        .map_err(|e| format!("reading /dev/urandom: {e}"))?;
    Ok(buf)
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(s.get(i..i + 2)?, 16).ok())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn push_fills_entropy_and_resolves_values() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("gh"), "value:@=gh.tok\n").unwrap();
        std::fs::write(dir.path().join("gh.tok"), "t0k").unwrap();
        std::fs::write(dir.path().join(".ignored"), "not a secret").unwrap();
        // `gh.tok` is itself a file in the directory, so it must parse as a
        // secret too — which it does not. Keep value files under a subdir.
        assert!(load_dir(dir.path()).is_err());

        std::fs::remove_file(dir.path().join("gh.tok")).unwrap();
        std::fs::create_dir(dir.path().join("values")).unwrap();
        std::fs::write(dir.path().join("values/gh"), "t0k").unwrap();
        std::fs::write(dir.path().join("gh"), "value:@=values/gh\n").unwrap();
        let secrets = load_dir(dir.path()).unwrap();
        assert_eq!(secrets.len(), 1);
        assert_eq!(secrets[0].1, "t0k");
        let written = std::fs::read_to_string(dir.path().join("gh")).unwrap();
        assert!(written.contains("entropy="), "{written}");
        // Stable: the second load reads the entropy it wrote.
        assert_eq!(tree_oid(&secrets), tree_oid(&load_dir(dir.path()).unwrap()));
    }

    #[test]
    fn a_leading_tilde_is_home() {
        let home = PathBuf::from(std::env::var_os("HOME").unwrap());
        assert_eq!(expand_home("~/x/y").unwrap(), home.join("x/y"));
        assert_eq!(expand_home("~").unwrap(), home);
        assert_eq!(expand_home("/a/~b").unwrap(), PathBuf::from("/a/~b"));
        assert_eq!(expand_home("~other/x").unwrap(), PathBuf::from("~other/x"));
    }

    #[test]
    fn a_tool_is_a_directory_of_the_tree_that_holds_it() {
        use gix::objs::tree::{Entry, EntryKind};
        use gix::objs::WriteTo;
        let oid = gix::ObjectId::from_hex(b"4b825dc642cb6eb9a060e54bf8d69288fbee4904").unwrap();
        let entries = vec![
            Entry {
                mode: EntryKind::Blob.into(),
                filename: "file".into(),
                oid,
            },
            Entry {
                mode: EntryKind::Tree.into(),
                filename: "tool".into(),
                oid,
            },
        ];
        let mut object = b"tree 0\0".to_vec();
        gix::objs::Tree { entries }.write_to(&mut object).unwrap();
        let tool = child_tree(&object, "tool").unwrap();
        assert_eq!(tool, Some(oid.to_string()));
        assert_eq!(child_tree(&object, "file").unwrap(), None);
        assert_eq!(child_tree(&object, "absent").unwrap(), None);
        assert!(child_tree(b"no header", "tool").is_err());
        assert_eq!(percent_encode("a?b=c&d"), "a%3Fb%3Dc%26d");
    }

    #[test]
    fn questions_are_asked_a_few_at_a_time_and_answered_in_order() {
        let items: Vec<usize> = (0..40).collect();
        let (now, most) = (AtomicUsize::new(0), AtomicUsize::new(0));
        let doubled = in_parallel(&items, 3, |n| {
            most.fetch_max(now.fetch_add(1, Ordering::SeqCst) + 1, Ordering::SeqCst);
            std::thread::sleep(std::time::Duration::from_millis(2));
            now.fetch_sub(1, Ordering::SeqCst);
            n * 2
        });
        assert_eq!(doubled, items.iter().map(|n| n * 2).collect::<Vec<_>>());
        let most = most.load(Ordering::SeqCst);
        assert!((2..=3).contains(&most), "{most} in flight at once");
        // Nothing to ask, and a width of more than there is to ask.
        assert!(in_parallel(&[] as &[usize], 3, |n| *n).is_empty());
        assert_eq!(in_parallel(&[7], 0, |n| *n), [7]);
    }

    #[test]
    fn max_parallel_is_a_positive_integer() {
        let flags = |args: &[&str]| {
            parse_flags(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>())
        };
        assert_eq!(flags(&["--dir=d"]).unwrap().2, None);
        assert_eq!(flags(&["--dir=d", "--max-parallel=4"]).unwrap().2, Some(4));
        assert!(flags(&["--dir=d", "--max-parallel=0"]).is_err());
        assert!(flags(&["--dir=d", "--max-parallel=many"]).is_err());
    }

    #[test]
    fn hex_round_trips() {
        assert_eq!(unhex(&hex(&[0, 1, 254, 255])), Some(vec![0, 1, 254, 255]));
        assert_eq!(unhex("zz"), None);
        assert_eq!(unhex("abc"), None);
    }
}
