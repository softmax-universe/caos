//! The operator's blacklist: reader keys and workers this server refuses.
//!
//! There is no identity on a request and no way to cancel a job, so when one
//! user's work swamps the runners the only lever used to be rotating the client
//! ticket, which cuts everyone off. This is a narrower one: a file the operator
//! edits on the host, read again whenever it changes, so a block takes effect on
//! the next request and lifting it needs nothing but the edit.
//!
//! One entry per line, `#` comments and blank lines ignored; anything after the
//! value is a reason, quoted back in the refusal:
//!
//! ```text
//! reader-key <sha256 of the key, hex>   requests presenting that key
//! oid <git oid>                         a job whose ArgTree, or any top-level
//!                                       arg of it, is that object
//! image <sha256 digest>                 a job that runs that docker image
//! ```
//!
//! A key is a credential, so it is named by digest, the same digest the
//! active-keys set in redis holds. A tool's worker is named by the oid of its
//! script arg (`worker1`, as `git ls-tree <arg tree>` shows it): that is what
//! stays the same across every call of the tool. Do not block a `base`: one
//! image is the base of every tool written on it.
//!
//! Keys are checked at admission and again at every dispatch, because a run
//! carries its keys into every sub-run, so a session already in flight is
//! stopped at its next job. A refused job is a failure, and failures are not
//! cached, so lifting a block lets the same work run.
//!
//! A line that does not parse fails every request with 500 until it is fixed:
//! skipping it would leave unblocked what the operator meant to block, and say
//! nothing. Write the file elsewhere and `mv` it into place.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Mutex;
use std::time::SystemTime;

use sha2::Digest;

use crate::{Config, HttpError};

#[derive(Clone, Copy, PartialEq, Debug)]
enum Kind {
    ReaderKey,
    Oid,
    Image,
}

#[derive(Clone, PartialEq, Debug)]
struct Entry {
    kind: Kind,
    value: String,
    reason: String,
    line: usize,
}

/// The file as last read: its (mtime, length), or None when absent, and what it
/// parsed to.
struct Loaded {
    stamp: Option<(SystemTime, u64)>,
    parsed: Result<Vec<Entry>, String>,
}

static LOADED: Mutex<Option<Loaded>> = Mutex::new(None);

/// `blacklist` beside the git dir, as `secrets.git` is.
pub(crate) fn default_path(git_dir: &str) -> String {
    Path::new(git_dir)
        .with_file_name("blacklist")
        .to_string_lossy()
        .into_owned()
}

/// How a reader key is named here and in the active-keys set.
pub(crate) fn key_digest(key: &str) -> String {
    format!("{:x}", sha2::Sha256::digest(key.as_bytes()))
}

/// Refuse a request that presents a blocked reader key.
pub(crate) fn check_reader_keys(config: &Config, digests: &[String]) -> Result<(), HttpError> {
    let entries = entries(config)?;
    match entries
        .iter()
        .find(|e| e.kind == Kind::ReaderKey && digests.contains(&e.value))
    {
        Some(entry) => Err(refusal(config, entry, "a reader key this request presents")),
        None => Ok(()),
    }
}

/// Refuse a job that a blocked entry names: by its keys, its ArgTree, any
/// top-level arg, or the image it runs.
pub(crate) fn check_job(
    config: &Config,
    digests: &[String],
    arg_tree: &str,
    arg_entries: &BTreeMap<String, String>,
    image_ref: &str,
) -> Result<(), HttpError> {
    check_reader_keys(config, digests)?;
    let entries = entries(config)?;
    let image_digest = image_ref.rsplit_once("sha256:").map(|(_, hex)| hex);
    for entry in &entries {
        let what = match entry.kind {
            Kind::ReaderKey => continue,
            Kind::Oid if entry.value == arg_tree => format!("arg tree {arg_tree}"),
            Kind::Oid => match arg_entries.iter().find(|(_, oid)| **oid == entry.value) {
                Some((name, _)) => format!("arg `{name}` of arg tree {arg_tree}"),
                None => continue,
            },
            Kind::Image if image_digest == Some(entry.value.as_str()) => {
                format!("image {image_ref}, for arg tree {arg_tree}")
            }
            Kind::Image => continue,
        };
        return Err(refusal(config, entry, &what));
    }
    Ok(())
}

fn refusal(config: &Config, entry: &Entry, what: &str) -> HttpError {
    let mut message = format!(
        "blocked: {what} is on the operator's blacklist ({} line {})",
        config.blacklist, entry.line
    );
    if !entry.reason.is_empty() {
        message.push_str(": ");
        message.push_str(&entry.reason);
    }
    eprintln!("{message}");
    HttpError::new(403, message)
}

/// The entries in force, reading the file again if it changed since last time.
fn entries(config: &Config) -> Result<Vec<Entry>, HttpError> {
    let stamp = match std::fs::metadata(&config.blacklist) {
        Ok(meta) => Some((meta.modified()?, meta.len())),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => None,
        Err(error) => {
            return Err(HttpError::new(
                500,
                format!("cannot read the blacklist {}: {error}", config.blacklist),
            ))
        }
    };
    let mut loaded = LOADED.lock().unwrap_or_else(|e| e.into_inner());
    if loaded.as_ref().is_none_or(|l| l.stamp != stamp) {
        let parsed = match stamp {
            None => Ok(Vec::new()),
            Some(_) => parse(&std::fs::read_to_string(&config.blacklist)?),
        };
        match &parsed {
            Ok(entries) => eprintln!(
                "blacklist: {} entries from {}",
                entries.len(),
                config.blacklist
            ),
            Err(error) => eprintln!("blacklist: {} is malformed: {error}", config.blacklist),
        }
        *loaded = Some(Loaded { stamp, parsed });
    }
    let parsed = &loaded.as_ref().expect("loaded above").parsed;
    parsed.clone().map_err(|error| {
        HttpError::new(
            500,
            format!(
                "the blacklist {} is malformed, and nothing runs until it is fixed: {error}",
                config.blacklist
            ),
        )
    })
}

fn parse(text: &str) -> Result<Vec<Entry>, String> {
    let mut entries = Vec::new();
    for (index, raw) in text.lines().enumerate() {
        let line = index + 1;
        let content = raw.trim();
        if content.is_empty() || content.starts_with('#') {
            continue;
        }
        let mut words = content.split_whitespace();
        let kind = words.next().expect("a non-empty line has a first word");
        let value = words
            .next()
            .ok_or_else(|| format!("line {line}: `{kind}` needs a value"))?;
        let reason = words.collect::<Vec<_>>().join(" ");
        let (kind, value, len) = match kind {
            "reader-key" => (Kind::ReaderKey, value, 64),
            "oid" => (Kind::Oid, value, 40),
            "image" => (
                Kind::Image,
                value.strip_prefix("sha256:").unwrap_or(value),
                64,
            ),
            other => {
                return Err(format!(
                    "line {line}: unknown kind `{other}` (reader-key, oid or image)"
                ))
            }
        };
        // A prefix or a typo would block nothing, and say so nowhere.
        let hex = value
            .bytes()
            .all(|b| b.is_ascii_digit() || matches!(b, b'a'..=b'f'));
        if value.len() != len || !hex {
            return Err(format!(
                "line {line}: `{value}` is not {len} lowercase hex digits"
            ));
        }
        entries.push(Entry {
            kind,
            value: value.to_string(),
            reason,
            line,
        });
    }
    Ok(entries)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_kinds_reasons_and_comments() {
        let oid = "0".repeat(40);
        let digest = "a".repeat(64);
        let text = format!(
            "# header\n\noid {oid} stress tool pegs runners\nreader-key {digest}\nimage sha256:{digest}\n"
        );
        let entries = parse(&text).unwrap();
        assert_eq!(entries.len(), 3);
        assert_eq!(entries[0].kind, Kind::Oid);
        assert_eq!(entries[0].reason, "stress tool pegs runners");
        assert_eq!(entries[0].line, 3);
        assert_eq!(entries[2].value, digest);
    }

    #[test]
    fn refuses_a_short_or_unknown_entry() {
        assert!(parse("oid 00bf3d16").unwrap_err().contains("line 1"));
        assert!(parse("worker abc").unwrap_err().contains("unknown kind"));
        assert!(parse("oid").unwrap_err().contains("needs a value"));
    }

    #[test]
    fn blocks_a_job_by_arg_image_and_key() {
        let dir = std::env::temp_dir().join(format!("caos-blacklist-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("blacklist");
        let config = Config {
            registry_push_url: String::new(),
            registry_pull_host: String::new(),
            redis_addr: String::new(),
            cache_namespace: String::new(),
            trace_root: String::new(),
            git_dir: dir.display().to_string(),
            secrets_git: dir.display().to_string(),
            blacklist: path.display().to_string(),
            repo: gix::init_bare(dir.join("git")).unwrap().into_sync(),
            rocaos: None,
            metrics: std::sync::Arc::default(),
        };
        let worker = "1".repeat(40);
        let entries = BTreeMap::from([("worker1".to_string(), worker.clone())]);
        let tree = "2".repeat(40);
        let image = format!("localhost:5000/caos@sha256:{}", "3".repeat(64));
        let key = crate::blacklist::key_digest("some-reader-key");

        // Absent file: nothing is blocked.
        check_job(&config, std::slice::from_ref(&key), &tree, &entries, &image).unwrap();

        for line in [
            format!("oid {worker} too hot"),
            format!("oid {tree}"),
            format!("image {}", "3".repeat(64)),
            format!("reader-key {key}"),
        ] {
            std::fs::write(&path, &line).unwrap();
            // Same length and possibly the same mtime as the last write: force a reread.
            *LOADED.lock().unwrap() = None;
            let error = check_job(&config, std::slice::from_ref(&key), &tree, &entries, &image)
                .unwrap_err();
            assert_eq!(error.status(), 403, "{line}");
        }
        std::fs::write(&path, "oid nonsense").unwrap();
        *LOADED.lock().unwrap() = None;
        let error = check_job(&config, &[], &tree, &entries, &image).unwrap_err();
        assert_eq!(error.status(), 500);
        std::fs::remove_dir_all(dir).unwrap();
    }
}
