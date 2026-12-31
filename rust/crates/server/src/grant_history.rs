//! The commits a `reader:@@=` covers (SPEC.md, "Secrets"): the locator's
//! `rev` and its first-parent ancestors, back to `since`, or the newest
//! [`DEFAULT_COMMITS`] with no `since`.
//!
//! Only commits are needed here, so a repository this server does not already
//! hold is fetched with `--filter=tree:0` into a staging repo of its own,
//! never into the object database, whose closure check refuses a partial
//! history. Each commit's tree is fetched when it is evaluated
//! ([`crate::approved`]).

use std::collections::HashMap;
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
    if let Ok(commits) = first_parent_commits(&config.git_dir, &rev, since) {
        return Ok(commits);
    }
    // ONE AT A TIME. `secrets-push` asks about several readers at once, and
    // readers of one repository share a staging repo: creating it is a check
    // followed by `git init` and `remote add`, and two of those in one
    // directory fail (the mock key's four readers got `502 … git ["init",
    // "-q", "--bare"]` the first time they named a commit this server had to
    // fetch). The fetch writes into the same repo, so it is under the lock too.
    static STAGING: Mutex<()> = Mutex::new(());
    let _staging = STAGING.lock().unwrap_or_else(|e| e.into_inner());
    let staging = staging_repo(config, &git_ref.fetch_url())?;
    git(
        &staging,
        &["fetch", "-q", "--filter=tree:0", "origin", &rev],
    )?;
    first_parent_commits(&staging.to_string_lossy(), &rev, since)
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
    let since = json["since"].as_str();
    let pinned = pin(config, locator).map_err(|e| HttpError::new(502, e))?;
    let git_ref = git_locator::parse_git_ref(&pinned).map_err(bad)?;
    let found = commits(config, &git_ref, since).map_err(|e| HttpError::new(502, e))?;
    Ok(format!("{}\n", found.join("\n")).into_bytes())
}

/// Where the tool a locator approves is remembered, one ref per commit and
/// directory: `refs/caos/approved/<commit>/<digest of dir>`, pointing at the
/// tool's tree, or at the empty blob when the commit has no such directory.
pub(crate) const APPROVED_REF_PREFIX: &str = "refs/caos/approved/";

/// `GET /secrets/tool-tree?locator=<locator pinned to one commit>`: the tree
/// that locator approves at its commit, as one line, or nothing when the
/// commit has no such directory. It is the tool's directory as a walk from the
/// commit's root holds it when it is about to apply the tool's own
/// `.caos-expr` (design/secrets.md), so answering means evaluating every
/// expression above the tool; a repository's root is its tree as committed.
///
/// REMEMBERED PER COMMIT, outside the result cache. That cache is keyed by the
/// build of caos (`CAOS_CACHE_NAMESPACE`), so each deploy forgot every walk,
/// and the next `secrets-push` evaluated all the commits its readers cover
/// again: about 14 root walks and four minutes on prod, for commits that had
/// not changed. What a reader approves is the directory, and the directory is
/// a property of the commit: its parents' expressions are run by the commit's
/// own core, and nothing in it is built by this server. The answer is kept in
/// a ref so it outlives a deploy and a redis flush. A request that presents
/// reader keys is not remembered and does not read the memo, because under
/// secrets a walk decides and records grants.
///
/// The memo is wrong only if a later server evaluates a parent expression to a
/// different directory. Then a grant made from it does not match what a run
/// forms, and the fix is to delete `refs/caos/approved/` and push again.
pub(crate) fn tool_tree_endpoint(
    config: &Config,
    query: &str,
    secrets: &crate::secrets::Context,
    token: Option<&str>,
) -> Result<Vec<u8>, HttpError> {
    let bad = |e: String| HttpError::new(400, e);
    let locator = crate::compute::query_param(query, "locator")
        .ok_or_else(|| bad("tool-tree needs ?locator=<pinned locator>".to_string()))?;
    let git_ref = git_locator::parse_git_ref(&locator).map_err(bad)?;
    let rev = git_ref
        .rev
        .clone()
        .ok_or_else(|| bad("tool-tree needs a locator that pins rev=<sha>".to_string()))?;
    let dir = git_ref.dir.clone().unwrap_or_default();
    let digest =
        gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, dir.as_bytes())
            .map_err(|e| HttpError::new(500, format!("hashing {dir:?}: {e}")))?;
    let memo = format!("{APPROVED_REF_PREFIX}{rev}/{digest}");
    let git_dir = Path::new(&config.git_dir);
    let answer = |tree: Option<&str>| match tree {
        Some(tree) => format!("{tree}\n").into_bytes(),
        None => Vec::new(),
    };
    // The empty blob marks "no such directory at this commit": a tool is a
    // tree, so a memo that is not one cannot be mistaken for an approval.
    let absent = git(git_dir, &["hash-object", "-w", "-t", "blob", "/dev/null"])
        .map_err(|e| HttpError::new(500, e))?;
    let absent = absent.trim();
    if secrets.is_empty() {
        if let Ok(found) = git(git_dir, &["rev-parse", "--verify", "--quiet", &memo]) {
            let found = found.trim();
            return Ok(answer((found != absent).then_some(found)));
        }
    }

    let (url, _) = locator.split_once('?').unwrap_or((&locator, ""));
    let parts: Vec<&str> = dir.split('/').filter(|c| !c.is_empty()).collect();
    let evaluate = |at: &str| {
        let found = crate::compute::eval_locator(config, at, secrets, token, Some("secrets-push"))?;
        let text = String::from_utf8_lossy(&found).trim().to_string();
        text.split_once(' ')
            .map(|(kind, hash)| (kind.to_string(), hash.to_string()))
            .ok_or_else(|| HttpError::new(500, format!("malformed result {text:?}")))
    };
    let tree = match parts.split_last() {
        // The repository's root is the tool: its tree as committed.
        None => Some(evaluate(&format!("{url}?rev={rev}&raw=1"))?.1),
        Some((name, parents)) => {
            let mut at = format!("{url}?rev={rev}");
            if !parents.is_empty() {
                at.push_str(&format!("&dir={}", parents.join("/")));
            }
            let holder = match evaluate(&at) {
                Ok((kind, holder)) => (kind == "tree").then_some(holder),
                Err(e) if e.message().contains("no such path") => None,
                Err(e) => return Err(e),
            };
            match holder {
                None => None,
                Some(holder) => crate::storage::fetch_tree(config, &holder)
                    .map_err(|e| HttpError::new(500, e))?
                    .into_iter()
                    .find(|entry| entry.name == *name && entry.mode.is_tree())
                    .map(|entry| entry.oid.to_string()),
            }
        }
    };
    if secrets.is_empty() {
        if let Some(rocaos) = &config.rocaos {
            let _ = rocaos.cas_ref(&memo, tree.as_deref().unwrap_or(absent), None);
        } else {
            git(
                git_dir,
                &["update-ref", &memo, tree.as_deref().unwrap_or(absent)],
            )
            .map_err(|e| HttpError::new(500, e))?;
        }
    }
    Ok(answer(tree.as_deref()))
}

/// A grant's locator with any `ref=` replaced by the commit the branch names
/// now. `git+caos://` is this server, so its refs are read here; any other URL
/// is asked with `ls-remote`, remembered for [`REF_TTL`].
pub(crate) fn pin(config: &Config, locator: &str) -> Result<String, String> {
    let (url, query) = locator.split_once('?').unwrap_or((locator, ""));
    let mut name = None;
    let mut rest = Vec::new();
    for pair in query.split('&').filter(|p| !p.is_empty()) {
        match pair.split_once('=') {
            Some(("ref", value)) => name = Some(value),
            _ => rest.push(pair.to_string()),
        }
    }
    let Some(name) = name else {
        return Ok(locator.to_string());
    };
    let rev = resolve_branch(config, url, name)?;
    rest.push(format!("rev={rev}"));
    Ok(format!("{url}?{}", rest.join("&")))
}

/// How long a remote branch's answer is trusted.
const REF_TTL: std::time::Duration = std::time::Duration::from_secs(60);

type Resolved = HashMap<(String, String), (std::time::Instant, String)>;
static BRANCHES: Mutex<Option<Resolved>> = Mutex::new(None);

fn resolve_branch(config: &Config, url: &str, name: &str) -> Result<String, String> {
    if url.starts_with("git+caos://") {
        let out = git(
            Path::new(&config.git_dir),
            &[
                "rev-parse",
                "--verify",
                "--quiet",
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
    let out = git(Path::new(&config.git_dir), &["ls-remote", &fetch_url, name])?;
    let rev = out
        .lines()
        .next()
        .and_then(|line| line.split_whitespace().next())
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
    let dir = Path::new(dir);
    let range = match since {
        Some(since) => {
            git(dir, &["merge-base", "--is-ancestor", since, rev])
                .map_err(|_| format!("since={since} is not an ancestor of {rev}"))?;
            format!("^{since}")
        }
        None => format!("--max-count={DEFAULT_COMMITS}"),
    };
    let args = ["log", "--first-parent", "--format=%H", range.as_str(), rev];
    let mut commits: Vec<String> = git(dir, &args)?.lines().map(str::to_string).collect();
    if let Some(since) = since {
        commits.push(since.to_string());
    }
    Ok(commits)
}

/// A bare repo per URL, beside `secrets.git`, set up as a treeless partial
/// clone of it.
fn staging_repo(config: &Config, url: &str) -> Result<PathBuf, String> {
    let digest =
        gix::objs::compute_hash(gix::hash::Kind::Sha1, gix::objs::Kind::Blob, url.as_bytes())
            .map_err(|e| format!("hashing {url}: {e}"))?;
    let dir = Path::new(&config.secrets_git)
        .with_file_name("grant-history")
        .join(format!("{digest}.git"));
    if !dir.join("HEAD").is_file() {
        std::fs::create_dir_all(&dir).map_err(|e| format!("creating {}: {e}", dir.display()))?;
        git(&dir, &["init", "-q", "--bare"])?;
        git(&dir, &["remote", "add", "origin", url])?;
        git(&dir, &["config", "remote.origin.promisor", "true"])?;
        git(
            &dir,
            &["config", "remote.origin.partialclonefilter", "tree:0"],
        )?;
        git(&dir, &["config", "extensions.partialClone", "origin"])?;
    }
    Ok(dir)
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

    #[test]
    fn first_parent_back_to_since() {
        let dir = std::env::temp_dir().join(format!(
            "caos-grant-history-{}-{:?}",
            std::process::id(),
            std::time::Instant::now()
        ));
        std::fs::create_dir_all(&dir).unwrap();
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
        let _ = std::fs::remove_dir_all(&dir);
    }
}
