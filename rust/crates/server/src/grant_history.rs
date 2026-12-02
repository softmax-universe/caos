//! The commits a `reader:@@=` covers (SPEC.md, "Secrets"): the locator's
//! `rev` and its first-parent ancestors, back to `since`, or the newest
//! [`DEFAULT_COMMITS`] with no `since`.
//!
//! Only commits are needed here, so a repository this server does not already
//! hold is fetched with `--filter=tree:0` into a staging repo of its own,
//! never into the object database, whose closure check refuses a partial
//! history. Each commit's tree is fetched when it is evaluated
//! ([`crate::approved`]).
//!
//! **Everything a request names is validated before any `git` runs.** The
//! locator, its `ref=` and `since` all come from the request body, and every
//! one of them used to reach a `git` argv as written: a `ref=--upload-pack=…`
//! made `ls-remote` run a command of the caller's choosing. So the locator is
//! parsed with the `:@@=` grammar's own parser, a branch name has to be a
//! well-formed ref name that cannot read as an option, `since` has to be a
//! full commit sha, every positional URL or revision follows a `--`, and a
//! remote is only ever spoken to through the locator fetch's hardened `git`
//! under this server's [`crate::locator::policy`].

use std::collections::HashMap;
use std::fs::{File, OpenOptions};
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Mutex;

use git_locator::GitRef;

use crate::{Config, HttpError};

/// How many commits a reader with no `since=` covers. Each is evaluated when
/// the secret is pushed, so this is what a push costs; a session pinned to an
/// older commit than these needs a `since=` that reaches it.
pub(crate) const DEFAULT_COMMITS: usize = 20;

/// The commits of `git_ref`'s range, newest first.
pub(crate) fn commits(
    config: &Config,
    git_ref: &GitRef,
    since: Option<&str>,
) -> Result<Vec<String>, String> {
    let rev = git_ref
        .rev
        .clone()
        .ok_or("a reader:@@= locator must pin rev=<sha>")?;
    if !git_locator::import::commit(&rev) {
        return Err(format!("rev must be a full-length commit sha, got {rev:?}"));
    }
    if let Some(since) = since {
        check_since(since)?;
    }
    if let Ok(commits) = first_parent_commits(&config.git_dir, &rev, since) {
        return Ok(commits);
    }
    let url = git_ref.fetch_url();
    if url.starts_with("caos://") {
        return Err(format!(
            "commit {rev} is not in this server's object store, and {url} names \
             this server, so there is nowhere to fetch it from"
        ));
    }
    check_remote(&url)?;
    let staging = StagingRepo::open(config, &url)?;
    remote_git(
        &url,
        &staging.path,
        &["fetch", "-q", "--filter=tree:0", "--", "origin", &rev],
    )?;
    first_parent_commits(&staging.path.to_string_lossy(), &rev, since)
}

/// `POST /secrets/commits`: the commits a `reader:@@=` covers, one per line,
/// newest first. The body is `{"locator": "<locator>", "since": "<sha>"}`,
/// `since` optional. `secrets-push` asks this, then asks `/eval` for the tool
/// at each commit (design/secrets.md): resolving a branch and listing its
/// history are the two things `/eval` cannot do for it.
pub(crate) fn commits_endpoint(config: &Config, body: &[u8]) -> Result<Vec<u8>, HttpError> {
    let bad = |e: String| HttpError::new(400, e);
    let json: serde_json::Value =
        serde_json::from_slice(body).map_err(|e| bad(format!("body is not JSON: {e}")))?;
    let locator = json["locator"]
        .as_str()
        .ok_or_else(|| bad("locator must be a string".to_string()))?;
    let since = match &json["since"] {
        serde_json::Value::Null => None,
        serde_json::Value::String(since) => Some(since.as_str()),
        _ => return Err(bad("since must be a string".to_string())),
    };
    // Validate EVERYTHING before any git runs; only then resolve.
    if let Some(since) = since {
        check_since(since).map_err(bad)?;
    }
    let request = Locator::parse(locator).map_err(bad)?;
    let pinned = request.pin(config).map_err(|e| HttpError::new(502, e))?;
    let git_ref = git_locator::parse_git_ref(&pinned).map_err(bad)?;
    let found = commits(config, &git_ref, since).map_err(|e| HttpError::new(502, e))?;
    Ok(format!("{}\n", found.join("\n")).into_bytes())
}

/// `since` names a commit, and nothing else: a full sha cannot be an option
/// (`--output=…`), a range or a revision expression.
fn check_since(since: &str) -> Result<(), String> {
    if git_locator::import::commit(since) {
        Ok(())
    } else {
        Err(format!(
            "since must be a full-length commit sha, got {since:?}"
        ))
    }
}

/// A grant's locator, checked: the `:@@=` grammar with one extension, a
/// `ref=<branch>` that [`Locator::pin`] replaces with the commit it names now.
#[derive(Debug, PartialEq, Eq)]
struct Locator {
    url: String,
    branch: Option<String>,
    /// The query pairs other than `ref=`, in order.
    rest: Vec<String>,
}

/// A stand-in rev, so a `ref=` locator can be checked by the grammar's own
/// parser before the branch is resolved.
const PLACEHOLDER_REV: &str = "0000000000000000000000000000000000000000";

impl Locator {
    fn parse(locator: &str) -> Result<Self, String> {
        let (url, query) = locator.split_once('?').unwrap_or((locator, ""));
        let mut branch = None;
        let mut rest = Vec::new();
        for pair in query.split('&').filter(|p| !p.is_empty()) {
            match pair.split_once('=') {
                Some(("ref", value)) => {
                    if branch.replace(value.to_string()).is_some() {
                        return Err(format!("locator {locator:?}: ref given twice"));
                    }
                }
                _ => rest.push(pair.to_string()),
            }
        }
        // The grammar's parser checks the scheme, the query keys and the rev.
        // With a `ref=`, the rev is the placeholder the pin will replace — and
        // a `rev=` beside a `ref=` is refused as "rev given twice".
        let checked = match &branch {
            Some(name) => {
                if !is_branch_name(name) {
                    return Err(format!(
                        "locator {locator:?}: ref {name:?} is not a branch or tag name"
                    ));
                }
                let mut pairs = rest.clone();
                pairs.push(format!("rev={PLACEHOLDER_REV}"));
                format!("{url}?{}", pairs.join("&"))
            }
            None => locator.to_string(),
        };
        let git_ref = git_locator::parse_git_ref(&checked)?;
        if git_ref.is_plain_dir() {
            return Err(format!(
                "locator {locator:?}: a `path:` names a directory on the machine that \
                 wrote it, which this server cannot read"
            ));
        }
        // The URL as git will see it: no option, no whitespace, no control
        // byte, whatever the policy then decides about its scheme and host.
        let fetch_url = git_ref.fetch_url();
        if fetch_url.starts_with('-')
            || fetch_url.bytes().any(|c| c <= b' ' || c >= 127)
            || !fetch_url.contains("://")
        {
            return Err(format!("locator {locator:?}: {fetch_url:?} is not a URL"));
        }
        Ok(Self {
            url: url.to_string(),
            branch,
            rest,
        })
    }

    /// The locator with any `ref=` replaced by the commit the branch names
    /// now. `git+caos://` is this server, so its refs are read here; any other
    /// URL is asked with `ls-remote`, remembered for [`REF_TTL`].
    fn pin(&self, config: &Config) -> Result<String, String> {
        let mut pairs = self.rest.clone();
        if let Some(name) = &self.branch {
            let rev = resolve_branch(config, &self.url, name)?;
            pairs.push(format!("rev={rev}"));
        }
        Ok(if pairs.is_empty() {
            self.url.clone()
        } else {
            format!("{}?{}", self.url, pairs.join("&"))
        })
    }
}

/// Whether `name` may be handed to `ls-remote`/`rev-parse` as a branch or
/// tag: `git check-ref-format --allow-onelevel`'s rules, over a conservative
/// character set, and never something that starts like an option.
fn is_branch_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= 255
        && !name.starts_with('-')
        && !name.starts_with('/')
        && !name.ends_with('/')
        && !name.ends_with('.')
        && name != "@"
        && !name.contains("..")
        && !name.contains("//")
        && !name.contains("@{")
        && name
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._/-@+".contains(&c))
        && name
            .split('/')
            .all(|part| !part.starts_with('.') && !part.ends_with(".lock"))
}

/// How long a remote branch's answer is trusted.
const REF_TTL: std::time::Duration = std::time::Duration::from_secs(60);

type Resolved = HashMap<(String, String), (std::time::Instant, String)>;
static BRANCHES: Mutex<Option<Resolved>> = Mutex::new(None);

fn resolve_branch(config: &Config, url: &str, name: &str) -> Result<String, String> {
    if !is_branch_name(name) {
        return Err(format!("{name:?} is not a branch or tag name"));
    }
    if url.starts_with("git+caos://") {
        let out = git(
            Path::new(&config.git_dir),
            &[
                "rev-parse",
                "--verify",
                "--quiet",
                "--end-of-options",
                &format!("{name}^{{commit}}"),
            ],
        )
        .map_err(|_| format!("{name} names no commit on this server"))?;
        return Ok(out.trim().to_string());
    }
    let key = (url.to_string(), name.to_string());
    if let Some((at, rev)) = BRANCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_ref()
        .and_then(|m| m.get(&key).cloned())
    {
        if at.elapsed() < REF_TTL {
            return Ok(rev);
        }
    }
    let fetch_url = url.strip_prefix("git+").unwrap_or(url);
    let fetch_url = match fetch_url.strip_prefix("github:") {
        Some(repo) => format!("https://github.com/{repo}"),
        None => fetch_url.to_string(),
    };
    check_remote(&fetch_url)?;
    let staging = StagingRepo::open(config, &fetch_url)?;
    let out = remote_git(
        &fetch_url,
        &staging.path,
        &["ls-remote", "--", &fetch_url, name],
    )?;
    let rev = out
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
        .filter(|rev| git_locator::import::commit(rev))
        .ok_or_else(|| format!("{fetch_url} has no {name}"))?
        .to_string();
    BRANCHES
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .get_or_insert_with(HashMap::new)
        .insert(key, (std::time::Instant::now(), rev.clone()));
    Ok(rev)
}

/// `rev` and its first-parent ancestors, newest first: back to and including
/// `since`, or [`DEFAULT_COMMITS`] of them. First-parent, so a branch forked
/// before `since` and merged after it does not bring back the code `since`
/// excluded.
fn first_parent_commits(dir: &str, rev: &str, since: Option<&str>) -> Result<Vec<String>, String> {
    if !git_locator::import::commit(rev) {
        return Err(format!("rev must be a full-length commit sha, got {rev:?}"));
    }
    if let Some(since) = since {
        check_since(since)?;
    }
    let dir = Path::new(dir);
    let range = match since {
        Some(since) => {
            git(dir, &["merge-base", "--is-ancestor", since, rev])
                .map_err(|_| format!("since={since} is not an ancestor of {rev}"))?;
            format!("^{since}")
        }
        None => format!("--max-count={DEFAULT_COMMITS}"),
    };
    let args = [
        "log",
        "--first-parent",
        "--format=%H",
        range.as_str(),
        rev,
        "--",
    ];
    let mut commits: Vec<String> = git(dir, &args)?.lines().map(str::to_string).collect();
    if let Some(since) = since {
        commits.push(since.to_string());
    }
    Ok(commits)
}

/// A bare repo per URL, beside `secrets.git`, set up as a treeless partial
/// clone of it, and LOCKED for as long as this value lives: two requests for
/// one URL would otherwise race to create it, and fetch into it at once.
struct StagingRepo {
    path: PathBuf,
    _lock: File,
}

impl StagingRepo {
    fn open(config: &Config, url: &str) -> Result<Self, String> {
        let digest =
            gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, url.as_bytes())
                .map_err(|e| format!("hashing {url}: {e}"))?;
        let root = Path::new(&config.secrets_git).with_file_name("grant-history");
        std::fs::create_dir_all(&root).map_err(|e| format!("creating {}: {e}", root.display()))?;
        let lock_path = root.join(format!("{digest}.lock"));
        let lock = OpenOptions::new()
            .create(true)
            .truncate(false)
            .read(true)
            .write(true)
            .open(&lock_path)
            .map_err(|e| format!("opening {}: {e}", lock_path.display()))?;
        lock.lock()
            .map_err(|e| format!("locking {}: {e}", lock_path.display()))?;
        let path = root.join(format!("{digest}.git"));
        if !path.join("HEAD").is_file() {
            // Built aside and renamed in, so a crash part-way leaves nothing a
            // later request would mistake for a finished repo.
            let building = root.join(format!("{digest}.git.new"));
            if building.exists() {
                std::fs::remove_dir_all(&building)
                    .map_err(|e| format!("clearing {}: {e}", building.display()))?;
            }
            std::fs::create_dir_all(&building)
                .map_err(|e| format!("creating {}: {e}", building.display()))?;
            git(&building, &["init", "-q", "--bare"])?;
            git(&building, &["remote", "add", "origin", "--", url])?;
            git(&building, &["config", "remote.origin.promisor", "true"])?;
            git(
                &building,
                &["config", "remote.origin.partialclonefilter", "tree:0"],
            )?;
            git(&building, &["config", "extensions.partialClone", "origin"])?;
            if path.exists() {
                std::fs::remove_dir_all(&path)
                    .map_err(|e| format!("clearing {}: {e}", path.display()))?;
            }
            std::fs::rename(&building, &path)
                .map_err(|e| format!("publishing {}: {e}", path.display()))?;
        }
        Ok(Self { path, _lock: lock })
    }
}

/// Refuse a remote this server's policy will not fetch BEFORE a staging repo
/// is made for it, so a refused URL costs no disk.
fn check_remote(url: &str) -> Result<(), String> {
    git_locator::locator::server_fetch_command(url, None, crate::locator::policy()).map(|_| ())
}

/// `git <args>` against a remote, run as the locator fetch's hardened `git`
/// (cleared environment, no ambient credentials, protocol whitelist) under this
/// server's policy, in `git_dir`.
fn remote_git(url: &str, git_dir: &Path, args: &[&str]) -> Result<String, String> {
    let mut command =
        git_locator::locator::server_fetch_command(url, None, crate::locator::policy())?;
    let output = command
        .arg("--git-dir")
        .arg(git_dir)
        .args(args)
        .output()
        .map_err(|e| format!("running git {:?}: {e}", args.first()))?;
    if !output.status.success() {
        // `server_fetch_command` discards a remote's stderr (it can echo a
        // credential), so say what was asked instead.
        return Err(format!(
            "`git {}` failed for {url}: check the repository and this server's \
             access to it",
            args.first().copied().unwrap_or("")
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    let output = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .output()
        .map_err(|e| format!("running git {args:?}: {e}"))?;
    if !output.status.success() {
        return Err(format!(
            "git {args:?} in {}: {}",
            dir.display(),
            String::from_utf8_lossy(&output.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&output.stdout).into_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    const SHA: &str = "0123456789abcdef0123456789abcdef01234567";

    fn scratch(name: &str) -> PathBuf {
        // No spaces: these paths become `git+file://` locators.
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "caos-grant-history-{name}-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn first_parent_back_to_since() {
        let dir = scratch("history");
        let run = |args: &[&str]| git(&dir, args).unwrap();
        run(&["init", "-q", "-b", "main"]);
        let commit = |msg: &str| {
            std::fs::write(dir.join("f"), msg).unwrap();
            run(&["add", "f"]);
            run(&[
                "-c",
                "user.name=t",
                "-c",
                "user.email=t@t",
                "commit",
                "-q",
                "-m",
                msg,
            ]);
            run(&["rev-parse", "HEAD"]).trim().to_string()
        };
        let a = commit("a");
        run(&["checkout", "-q", "-b", "side"]);
        let side = commit("side");
        run(&["checkout", "-q", "main"]);
        let b = commit("b");
        run(&[
            "-c",
            "user.name=t",
            "-c",
            "user.email=t@t",
            "merge",
            "-q",
            "--no-edit",
            "-X",
            "ours",
            "side",
        ]);
        let c = run(&["rev-parse", "HEAD"]).trim().to_string();

        let d = dir.to_str().unwrap();
        let back_to_b = first_parent_commits(d, &c, Some(&b)).unwrap();
        assert_eq!(back_to_b, [c.as_str(), b.as_str()]);
        // With no `since`, the newest few; a merged branch is not first-parent.
        let newest = first_parent_commits(d, &c, None).unwrap();
        assert_eq!(newest, [c.as_str(), b.as_str(), a.as_str()]);
        assert!(first_parent_commits(d, &b, Some(&side)).is_err());
        // Neither end may be anything but a full sha, so never an option.
        let out = dir.join("pwned");
        let option = format!("--output={}", out.display());
        assert!(first_parent_commits(d, &c, Some(&option)).is_err());
        assert!(first_parent_commits(d, &option, None).is_err());
        assert!(first_parent_commits(d, &c, Some("HEAD~1")).is_err());
        assert!(!out.exists());
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn a_branch_name_cannot_be_an_option_or_a_revision_expression() {
        for name in [
            "main",
            "refs/heads/main",
            "release/v1.2",
            "v1.0.0",
            "a-b_c+d",
        ] {
            assert!(is_branch_name(name), "{name}");
        }
        for name in [
            "",
            "-",
            "--upload-pack=touch /tmp/pwned",
            "--upload-pack=sh",
            "-oProxyCommand=x",
            "main^{commit}",
            "main~1",
            "HEAD@{1}",
            "@",
            "a..b",
            "a//b",
            "/main",
            "main/",
            "main.",
            ".hidden",
            "a/.b",
            "main.lock",
            "ma in",
            "ma\nin",
            "ma:in",
            "ma*in",
            "ma[in",
            "ma\\in",
            "ma?in",
            "ma$(id)in",
            "ma;in",
        ] {
            assert!(!is_branch_name(name), "{name:?} was accepted");
        }
    }

    #[test]
    fn a_locator_is_checked_before_anything_runs() {
        let ok = Locator::parse("git+https://github.com/o/r?ref=main&dir=x").unwrap();
        assert_eq!(ok.branch.as_deref(), Some("main"));
        assert_eq!(ok.rest, ["dir=x"]);
        assert!(Locator::parse(&format!("github:o/r?rev={SHA}")).is_ok());
        assert!(Locator::parse("git+caos://local?ref=refs/caos/dev&dir=d").is_ok());
        for locator in [
            // The reported exploit and its relatives.
            "git+https://github.com/o/r?ref=--upload-pack=touch /tmp/pwned",
            "git+https://github.com/o/r?ref=--upload-pack%3Dsh",
            "git+https://github.com/o/r?ref=-x",
            "git+--upload-pack=touch /tmp/pwned?ref=main",
            "git+-uhttps://h/r?ref=main",
            "git+ext::sh -c id?ref=main",
            "git+https://h/r x?ref=main",
            // Not the grammar.
            "--upload-pack=sh?ref=main",
            "https://h/r?ref=main",
            "path:/etc?ref=main",
            "git+https://h/r",
            "git+https://h/r?rev=abc",
            "git+https://h/r?ref=main&ref=dev",
            &format!("git+https://h/r?ref=main&rev={SHA}"),
            "git+https://h/r?ref=main&frob=1",
        ] {
            assert!(Locator::parse(locator).is_err(), "{locator:?} was accepted");
        }
    }

    #[test]
    fn since_must_be_a_full_sha() {
        assert!(check_since(SHA).is_ok());
        for since in [
            "",
            "HEAD",
            "abc",
            "--output=/tmp/x",
            "-p",
            &format!("{SHA}x"),
        ] {
            assert!(check_since(since).is_err(), "{since:?}");
        }
    }

    /// The whole endpoint, end to end, against the reported exploit: the
    /// request is refused with a 400 and the payload never runs.
    #[test]
    fn the_endpoint_refuses_injection_without_running_it() {
        let dir = scratch("endpoint");
        let git_dir = dir.join("git");
        git(&dir, &["init", "-q", "--bare", git_dir.to_str().unwrap()]).unwrap();
        let config = test_config(&dir);
        let marker = dir.join("pwned");
        let payload = format!("--upload-pack=touch {}", marker.display());
        for body in [
            serde_json::json!({"locator": format!("git+https://github.com/o/r?ref={payload}")}),
            serde_json::json!({"locator": format!("git+{payload}?ref=main")}),
            serde_json::json!({"locator": format!("git+file://{}?ref=main", git_dir.display()),
                               "since": payload}),
            serde_json::json!({"locator": format!("git+https://github.com/o/r?rev={SHA}"),
                               "since": payload}),
            serde_json::json!({"locator": format!("git+https://github.com/o/r?rev={SHA}"),
                               "since": 7}),
        ] {
            let error = commits_endpoint(&config, body.to_string().as_bytes())
                .expect_err(&format!("{body} was accepted"));
            assert_eq!(error.status, 400, "{body}: {}", error.message);
        }
        assert!(!marker.exists(), "the injected command ran");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// A strict server (the default) never reaches a `file://` or private
    /// remote, even through a well-formed locator.
    #[test]
    fn a_strict_server_does_not_fetch_local_or_private_remotes() {
        let dir = scratch("strict");
        let git_dir = dir.join("git");
        git(&dir, &["init", "-q", "--bare", git_dir.to_str().unwrap()]).unwrap();
        let config = test_config(&dir);
        if crate::locator::policy() != git_locator::locator::ServerPolicy::Strict {
            return; // the environment running the tests opened it
        }
        for locator in [
            format!("git+file://{}?ref=main", git_dir.display()),
            "git+http://127.0.0.1:1/r?ref=main".to_string(),
            "git+https://169.254.169.254/r?ref=main".to_string(),
        ] {
            let body = serde_json::json!({ "locator": locator }).to_string();
            let error = commits_endpoint(&config, body.as_bytes()).unwrap_err();
            assert_eq!(error.status, 502, "{locator}: {}", error.message);
            assert!(error.message.contains("strict"), "{}", error.message);
        }
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn concurrent_requests_share_one_staging_repo() {
        let dir = scratch("staging");
        let git_dir = dir.join("git");
        git(&dir, &["init", "-q", "--bare", git_dir.to_str().unwrap()]).unwrap();
        let config = std::sync::Arc::new(test_config(&dir));
        let threads: Vec<_> = (0..8)
            .map(|_| {
                let config = config.clone();
                std::thread::spawn(move || {
                    let repo = StagingRepo::open(&config, "https://example.com/o/r").unwrap();
                    git(&repo.path, &["config", "remote.origin.url"]).unwrap()
                })
            })
            .collect();
        for thread in threads {
            assert_eq!(thread.join().unwrap().trim(), "https://example.com/o/r");
        }
        let entries: Vec<_> = std::fs::read_dir(dir.join("grant-history"))
            .unwrap()
            .map(|e| e.unwrap().file_name().into_string().unwrap())
            .filter(|name| name.ends_with(".git") || name.ends_with(".new"))
            .collect();
        assert_eq!(entries.len(), 1, "{entries:?}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    fn test_config(dir: &Path) -> Config {
        let git_dir = dir.join("git");
        Config {
            registry_push_url: String::new(),
            registry_pull_host: String::new(),
            redis_addr: String::new(),
            cache_namespace: String::new(),
            git_dir: git_dir.to_string_lossy().into_owned(),
            secrets_git: dir.join("secrets.git").to_string_lossy().into_owned(),
            repo: gix::ThreadSafeRepository::open(&git_dir).unwrap(),
        }
    }
}
