//! `import-git` and `export-git`: whole repositories into and out of a store, through
//! `/usr/bin/git`.

use std::{
    fs,
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

use rocaos_cli::{
    object::{self, Algo, Kind, Oid},
    pack,
    repo::{self, Incoming, Objects, RefUpdate, Repo, Usage},
    Error, Result, EXIT_CLOSURE, EXIT_CONFLICT, EXIT_CORRUPTION,
};

use super::{line, path, Args};

fn git(dir: &Path, args: &[&str]) -> Command {
    let program = Path::new("/usr/bin/git");
    let mut command = Command::new(if program.exists() { program } else { Path::new("git") });
    command.arg("-C").arg(dir).args(args);
    for var in ["GIT_DIR", "GIT_WORK_TREE", "GIT_OBJECT_DIRECTORY", "GIT_NAMESPACE"] {
        command.env_remove(var);
    }
    command.env("GIT_NO_REPLACE_OBJECTS", "1");
    command
}

/// Runs git with `input` on stdin and returns its stdout.
fn run(dir: &Path, args: &[&str], input: &[u8]) -> Result<Vec<u8>> {
    let mut child = git(dir, args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| Error::io(format!("cannot run git: {e}")))?;
    let mut stdin = child.stdin.take().expect("piped");
    // Written aside, so that neither pipe can fill up.
    let out = std::thread::scope(|scope| {
        scope.spawn(move || {
            let _ = stdin.write_all(input);
        });
        child.wait_with_output()
    })?;
    if !out.status.success() {
        return Err(Error::io(format!(
            "git {} failed: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

fn text(dir: &Path, args: &[&str]) -> Result<String> {
    Ok(String::from_utf8_lossy(&run(dir, args, b"")?).trim().to_string())
}

fn git_refs(dir: &Path) -> Result<Vec<(String, Oid)>> {
    text(dir, &["for-each-ref", "--format=%(objectname) %(refname)"])?
        .lines()
        .map(|l| {
            let (oid, name) = l.split_once(' ').ok_or_else(|| Error::io("bad for-each-ref"))?;
            Ok((name.to_string(), Oid::parse(oid)?))
        })
        .collect()
}

fn report(json: bool, fields: &[(&str, String)]) -> Result<()> {
    if json {
        let body: Vec<String> = fields.iter().map(|(k, v)| format!("\"{k}\":{v}")).collect();
        line(format!("{{{}}}", body.join(",")))
    } else {
        fields.iter().try_for_each(|(k, v)| line(format!("{k}: {}", v.trim_matches('"'))))
    }
}

/// Reads the object every ref names and, through tags and commits, its root tree.
fn read_roots(repo: &Repo, refs: &[(String, Oid)]) -> Result<()> {
    for (name, oid) in refs {
        let mut oid = *oid;
        loop {
            let (kind, body) = repo
                .get(&oid)
                .map_err(|e| Error::new(EXIT_CORRUPTION, format!("{name}: {e}")))?;
            if !matches!(kind, Kind::Commit | Kind::Tag) {
                break;
            }
            oid = object::references(oid.algo(), kind, &body)?[0];
        }
    }
    Ok(())
}

pub fn import_git(args: &Args) -> Result<()> {
    args.allow(&["--verify", "--json"])?;
    let [source, store] = args.exactly(1)?;
    let (source, store) = (path(source), path(store));
    let common = text(source, &["rev-parse", "--git-common-dir"])?;
    let common: PathBuf = source.join(common);
    let algo = match text(source, &["rev-parse", "--show-object-format"])?.as_str() {
        "sha1" => Algo::Sha1,
        "sha256" => Algo::Sha256,
        other => return Err(Error::usage(format!("unknown object format {other}"))),
    };
    if text(source, &["rev-parse", "--is-shallow-repository"])? == "true" {
        return Err(Error::new(EXIT_CLOSURE, "shallow repositories cannot be imported"));
    }
    let before = Usage::of(&common)?;
    let (refs, skipped): (Vec<_>, Vec<_>) =
        git_refs(source)?.into_iter().partition(|(n, _)| repo::check_ref_name(n).is_ok());
    for (name, _) in &skipped {
        eprintln!("rocaos: skipping reserved or unusable ref {name}");
    }
    // HEAD may be detached.
    let head = text(source, &["symbolic-ref", "-q", "HEAD"]).ok();
    let revs: String = refs.iter().map(|(_, oid)| format!("{oid}\n")).collect();
    let command = ["pack-objects", "--revs", "--stdout", "--delta-base-offset", "-q"];
    let data = run(source, &command, revs.as_bytes())?;
    // A large pack is imported object by object, which needs little more than the pack itself.
    let batched = (data.len() <= repo::BATCH_PACK_BYTES).then(|| data.clone());
    let mut pack = pack::Indexed::new(algo, data)?;
    let order = pack.order.clone();
    let objects = order.len();

    let mut repo = Repo::open_or_create(store)?;
    let roots: Vec<Oid> = refs.iter().map(|r| r.1).collect();
    let mut source_of = |oid: &Oid| {
        pack.get(oid).unwrap_or_else(|| {
            let what = format!("object {oid} is not in the repository's pack");
            Err(Error::new(EXIT_CLOSURE, what))
        })
    };
    let mut missing = 0;
    for oid in &order {
        missing += usize::from(!repo.contains(oid)?);
    }
    let head = head.filter(|h| refs.iter().any(|r| r.0 == *h));
    // The objects, every ref and HEAD in one write batch, unless that is too large.
    let incoming = match &batched {
        // Nothing is there yet: the pack goes to the engine as it is.
        Some(data) if missing == objects => Some(Incoming::Pack(algo, data)),
        Some(_) => repo
            .missing_objects(&roots, &mut source_of)?
            .map(|new| Incoming::Objects(algo, new)),
        None => None,
    };
    let mut atomic = None;
    if let Some(incoming) = incoming {
        let mut updates = Vec::new();
        for (name, oid) in &refs {
            let old = repo.get_ref(algo, name)?;
            if old != Some(*oid) {
                let (name, new) = (name.clone(), Some(*oid));
                updates.push(RefUpdate { algo, name, new, expect: Some(old) });
            }
        }
        let heads: Vec<_> = head.iter().map(|h| (algo, h.clone())).collect();
        let count = match &incoming {
            Incoming::Objects(_, new) => new.len(),
            _ => missing,
        };
        match repo.apply_atomic(incoming, &updates, &heads, false) {
            Ok(_) => atomic = Some(count),
            Err(refused) if refused.is_too_large() => {}
            Err(refused) => return Err(refused.error),
        }
    }
    let stored = match atomic {
        Some(stored) => stored,
        // Too large: object by object, then one flush for all the refs.
        None => {
            let stored = repo.import_bulk(&roots, &mut source_of)?;
            repo.deferred(|repo| {
                repo.reserve_names(algo, refs.iter().map(|r| r.0.as_str()))?;
                for (name, oid) in &refs {
                    let old = repo.get_ref(algo, name)?;
                    if old != Some(*oid) {
                        repo.set_ref(name, *oid, Some(old))?;
                    }
                }
                if let Some(head) = &head {
                    repo.set_head(algo, head)?;
                }
                Ok(())
            })?;
            stored
        }
    };
    repo.close(true)?;

    if args.has("--verify") {
        let repo = Repo::open(store)?;
        for (name, oid) in &refs {
            if repo.get_ref(algo, name)? != Some(*oid) {
                return Err(Error::new(EXIT_CONFLICT, format!("{name} was not installed")));
            }
        }
        read_roots(&repo, &refs)?;
        repo::fsck(&repo, None)?;
    }
    let after = Usage::of(store)?;
    report(
        args.has("--json"),
        &[
            ("object_format", format!("\"{}\"", algo.name())),
            ("refs", refs.len().to_string()),
            ("skipped_refs", skipped.len().to_string()),
            ("objects", objects.to_string()),
            ("objects_stored", stored.to_string()),
            ("source_bytes", before.physical.to_string()),
            ("source_inodes", before.inodes.to_string()),
            ("store_bytes", after.physical.to_string()),
            ("store_inodes", after.inodes.to_string()),
            ("verified", args.has("--verify").to_string()),
        ],
    )
}

pub fn export_git(args: &Args) -> Result<()> {
    args.allow(&["--verify", "--json"])?;
    let [store, dest] = args.exactly(1)?;
    let (store, dest) = (path(store), path(dest));
    if fs::read_dir(dest).is_ok_and(|mut d| d.next().is_some()) {
        return Err(Error::new(EXIT_CONFLICT, format!("{} is not empty", dest.display())));
    }
    let repo = Repo::open(store)?;
    let before = Usage::of(store)?;
    let mut namespaces = Vec::new();
    for algo in Algo::ALL {
        if args.algo_flag().is_none_or(|a| a == algo) && !repo.refs(algo)?.is_empty() {
            namespaces.push(algo);
        }
    }
    let algo = match namespaces[..] {
        [] => args.algo(),
        [algo] => algo,
        _ => return Err(Error::usage("the store has both formats; pass --sha1 or --sha256")),
    };
    let refs = repo.refs(algo)?;
    let roots: Vec<Oid> = refs.iter().map(|r| r.1).collect();
    let mut pack = pack::Writer::new();
    let boundary = repo::walk(&repo, &roots, |_| Ok(false), |_, kind, body| {
        pack.add(kind, &body);
        Ok(())
    })?;

    fs::create_dir_all(dest)?;
    let format = format!("--object-format={}", algo.name());
    run(dest, &["init", "-q", "--bare", &format], b"")?;
    if !boundary.is_empty() {
        let mut lines: Vec<String> = boundary.iter().map(|o| format!("{o}\n")).collect();
        lines.sort();
        fs::write(dest.join("shallow"), lines.concat())?;
    }
    let count = pack.count();
    if count > 0 {
        run(dest, &["index-pack", "--strict", "--stdin"], &pack.finish(algo))?;
    }
    let updates: String = refs.iter().map(|(n, o)| format!("create {n} {o}\n")).collect();
    run(dest, &["update-ref", "--stdin"], updates.as_bytes())?;
    if let Some(head) = repo.head_ref(algo)? {
        run(dest, &["symbolic-ref", "HEAD", &head], b"")?;
    }

    if args.has("--verify") {
        run(dest, &["fsck", "--full"], b"")?;
        let mut got = git_refs(dest)?;
        got.sort_by(|a, b| a.0.cmp(&b.0));
        if got != refs {
            return Err(Error::corruption("the exported refs differ from the store's"));
        }
    }
    let after = Usage::of(dest)?;
    report(
        args.has("--json"),
        &[
            ("object_format", format!("\"{}\"", algo.name())),
            ("refs", refs.len().to_string()),
            ("objects", count.to_string()),
            ("shallow_commits", boundary.len().to_string()),
            ("store_bytes", before.physical.to_string()),
            ("store_inodes", before.inodes.to_string()),
            ("git_bytes", after.physical.to_string()),
            ("git_inodes", after.inodes.to_string()),
            ("verified", args.has("--verify").to_string()),
        ],
    )
}
