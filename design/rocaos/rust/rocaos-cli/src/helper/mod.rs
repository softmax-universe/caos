//! The remote-helper line protocol.

mod git;

use std::{
    io::{self, BufRead, Write},
    path::{Path, PathBuf},
    process::ExitCode,
};

use rocaos_cli::{
    object::{self, Algo, Kind, Oid},
    pack,
    repo::{self, Incoming, Objects, RefUpdate, Repo, Snapshot},
    Error, Result, EXIT_CONFLICT, EXIT_NOT_FOUND,
};

/// `rocaos://host:port[/prefix]` names a `rocaos serve`; the HTTP URL to reach it, if so.
fn server_url(url: &str) -> Option<String> {
    let rest = url.strip_prefix("rocaos://")?;
    let authority = rest.split('/').next().unwrap_or_default();
    let host_port = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let (host, port) = host_port.rsplit_once(':')?;
    let local = host.is_empty() || host.starts_with('.');
    (!local && port.parse::<u16>().is_ok()).then(|| format!("http://{rest}"))
}

/// Hands the whole helper conversation to Git's own HTTP helper, which negotiates with the
/// server and asks the usual credential helpers. Returns only if that cannot be started.
fn serve_remote(remote: &str, url: &str) -> Result<()> {
    Err(git::exec(&["remote-http", remote, url]))
}

/// `rocaos:///abs/path`, `rocaos://./rel/path`, or the bare path of `rocaos::<path>`.
fn store_dir(url: &str) -> Result<PathBuf> {
    let path = url.strip_prefix("rocaos://").unwrap_or(url);
    let local = path.starts_with('/') || path.starts_with('.');
    if path.is_empty() || path.contains("://") || (path != url && !local) {
        return Err(Error::usage(format!(
            "unsupported URL {url:?}: use rocaos:///abs/path or rocaos://./rel/path"
        )));
    }
    Ok(PathBuf::from(path))
}

#[derive(Default)]
struct Options {
    object_format: bool,
    dry_run: bool,
    /// `git push --atomic`: every ref and object in one write batch, or none.
    atomic: bool,
    /// `--force-with-lease`: ref and the value it has to have (`None`: absent).
    leases: Vec<(String, Option<Oid>)>,
}

impl Options {
    fn set(&mut self, name: &str, value: &str) -> Result<bool> {
        match name {
            "verbosity" | "progress" | "followtags" | "cloning" => {}
            "object-format" => self.object_format = true,
            "dry-run" => self.dry_run = value == "true",
            "atomic" => self.atomic = value == "true",
            "cas" => {
                let (name, old) = value
                    .rsplit_once(':')
                    .ok_or_else(|| Error::usage("bad cas option"))?;
                let absent = old.bytes().all(|b| b == b'0');
                let old = if absent { None } else { Some(Oid::parse(old)?) };
                self.leases.push((name.into(), old));
            }
            _ => return Ok(false),
        }
        Ok(true)
    }
}

/// The namespace to advertise: the local repository's, unless the store only has refs in the
/// other one and the local repository is still empty (a clone).
fn list_format(repo: &Repo) -> Result<Algo> {
    let local = git::object_format()?;
    let other = if local == Algo::Sha1 { Algo::Sha256 } else { Algo::Sha1 };
    let empty = git::output(&["for-each-ref", "--count=1"])?.is_none_or(|refs| refs.is_empty());
    Ok(if empty && repo.refs(local)?.is_empty() && !repo.refs(other)?.is_empty() {
        other
    } else {
        local
    })
}

fn list(dir: &Path, options: &Options, out: &mut impl Write) -> Result<()> {
    let repo = Repo::open(dir).map_err(|e| {
        Error::new(e.code, format!("{e} (create it with: rocaos init {})", dir.display()))
    })?;
    let algo = list_format(&repo)?;
    if options.object_format {
        writeln!(out, ":object-format {}", algo.name())?;
    }
    for (name, oid) in repo.refs(algo)? {
        writeln!(out, "{oid} {name}")?;
    }
    if let Some(head) = repo.head_ref(algo)? {
        writeln!(out, "@{head} HEAD")?;
    }
    writeln!(out)?;
    Ok(())
}

/// Packs what the local repository lacks of the wanted objects and adds it in one step.
fn fetch(dir: &Path, wants: &[Oid], out: &mut impl Write) -> Result<()> {
    let snapshot = Snapshot::open(dir)?;
    let mut local = git::CatFile::new(false)?;
    let mut objects = Vec::new();
    let boundary = repo::walk(&snapshot, wants, |oid| local.has(oid), |_, kind, body| {
        objects.push((kind, body));
        Ok(())
    })?;
    if let (false, Some(want)) = (objects.is_empty(), wants.first()) {
        if let Some(keep) = git::index_pack(&pack::write(want.algo(), &objects))? {
            writeln!(out, "lock {keep}")?;
        }
    }
    // Commits whose parents the store pruned: record them, or git reports missing objects.
    git::add_shallow(&boundary)?;
    writeln!(out)?;
    Ok(())
}

/// Whether `old` is `new` or one of its ancestors.
fn is_ancestor(repo: &Repo, old: Oid, new: Oid) -> Result<bool> {
    let mut seen = std::collections::HashSet::new();
    let mut stack = vec![new];
    while let Some(oid) = stack.pop() {
        if oid == old {
            return Ok(true);
        }
        if !seen.insert(oid) {
            continue;
        }
        let (kind, body) = match repo.get(&oid) {
            Err(e) if repo.shallow() && e.code == EXIT_NOT_FOUND => continue,
            found => found?,
        };
        if kind == Kind::Commit {
            stack.extend(object::parents(oid.algo(), &body)?);
        }
    }
    Ok(false)
}

/// Applies one `[+]<src>:<dst>`; the error is the reason git shows for `dst`.
fn push_one(
    repo: &mut Repo,
    local: &mut git::CatFile,
    options: &Options,
    algo: Algo,
    force: bool,
    src: &str,
    dst: &str,
) -> Result<()> {
    let old = repo.get_ref(algo, dst)?;
    let lease = options.leases.iter().find(|(name, _)| name == dst);
    if lease.is_some_and(|(_, expected)| *expected != old) {
        return Err(Error::new(EXIT_CONFLICT, "stale info"));
    }
    if src.is_empty() {
        return match old {
            Some(old) if !options.dry_run => repo.delete_ref(algo, dst, Some(old)),
            _ => Ok(()),
        };
    }
    let hex = git::output(&["rev-parse", "--verify", "--quiet", "--end-of-options", src])?
        .ok_or_else(|| Error::not_found(format!("cannot resolve {src}")))?;
    let new = Oid::parse(&hex)?;
    if options.dry_run {
        return Ok(());
    }
    // A no-op for what `push_pack` stored; else the same walk into one write batch.
    repo.import_atomic(&[new], |oid| local.read(oid))?;
    if dst.starts_with("refs/heads/") && repo.get(&new)?.0 != Kind::Commit {
        return Err(Error::usage("a branch has to point to a commit"));
    }
    if let Some(old) = old.filter(|&old| old != new && !force && lease.is_none()) {
        if dst.starts_with("refs/tags/") {
            return Err(Error::new(EXIT_CONFLICT, "already exists"));
        }
        if !is_ancestor(repo, old, new)? {
            return Err(Error::new(EXIT_CONFLICT, "non-fast-forward"));
        }
    }
    repo.set_ref(dst, new, Some(old))
}

/// A pack of what the store lacks of all pushed tips; the tips of the store's refs that the
/// local repository has bound it. `None` if nothing is lacking.
fn pushed_pack(repo: &Repo, algo: Algo, specs: &[String]) -> Result<Option<Vec<u8>>> {
    let mut wants = Vec::new();
    for spec in specs {
        let src = spec.trim_start_matches('+').split_once(':').map_or("", |s| s.0);
        if src.is_empty() {
            continue;
        }
        // An unresolvable source is reported for its ref.
        let args = ["rev-parse", "--verify", "--quiet", "--end-of-options", src];
        if let Some(hex) = git::output(&args)? {
            let oid = Oid::parse(&hex)?;
            if !repo.contains(&oid)? {
                wants.push(oid.to_string());
            }
        }
    }
    if wants.is_empty() {
        return Ok(None);
    }
    let mut local = git::CatFile::new(false)?;
    for (_, have) in repo.refs(algo)? {
        if local.has(&have)? {
            wants.push(format!("^{have}"));
        }
    }
    Ok(Some(git::pack_objects(&wants)?))
}

/// Stores the pushed pack in one write batch.
fn push_pack(repo: &mut Repo, algo: Algo, specs: &[String]) -> Result<()> {
    // Else `push_one` stores it from `git cat-file`, in little memory.
    match pushed_pack(repo, algo, specs)? {
        Some(pack) if pack.len() <= repo::BATCH_PACK_BYTES => repo.ingest_pack(algo, &pack),
        _ => Ok(()),
    }
}

/// `[+]<src>:<dst>` as `(forced, src, dst)`.
fn refspec(spec: &str) -> Result<(bool, &str, &str)> {
    let (force, spec) = match spec.strip_prefix('+') {
        Some(rest) => (true, rest),
        None => (false, spec),
    };
    let (src, dst) =
        spec.split_once(':').ok_or_else(|| Error::usage(format!("bad refspec {spec:?}")))?;
    Ok((force, src, dst))
}

/// The update one refspec of an atomic push asks for. Ancestry is asked of the local
/// repository, as the store does not hold the new commits yet.
fn planned(
    repo: &Repo,
    options: &Options,
    algo: Algo,
    (force, src, dst): (bool, &str, &str),
) -> Result<RefUpdate> {
    let old = repo.get_ref(algo, dst)?;
    let lease = options.leases.iter().find(|(name, _)| name == dst);
    if lease.is_some_and(|(_, expected)| *expected != old) {
        return Err(Error::new(EXIT_CONFLICT, "stale info"));
    }
    let new = match src {
        "" => None,
        src => {
            let args = ["rev-parse", "--verify", "--quiet", "--end-of-options", src];
            let hex = git::output(&args)?
                .ok_or_else(|| Error::not_found(format!("cannot resolve {src}")))?;
            Some(Oid::parse(&hex)?)
        }
    };
    let moved = old.zip(new).filter(|(old, new)| old != new && !force && lease.is_none());
    if let Some((old, new)) = moved {
        if dst.starts_with("refs/tags/") {
            return Err(Error::new(EXIT_CONFLICT, "already exists"));
        }
        let args = ["merge-base", "--is-ancestor", &old.to_string(), &new.to_string()];
        if git::output(&args)?.is_none() {
            return Err(Error::new(EXIT_CONFLICT, "non-fast-forward"));
        }
    }
    Ok(RefUpdate { algo, name: dst.into(), new, expect: Some(old) })
}

/// `git push --atomic`: all refs and objects in one write batch, or nothing. Returns the
/// status lines.
fn push_atomic(
    repo: &mut Repo,
    options: &Options,
    algo: Algo,
    specs: &[String],
    fresh: bool,
) -> Result<Vec<u8>> {
    let specs = specs.iter().map(|s| refspec(s)).collect::<Result<Vec<_>>>()?;
    let full: Vec<String> = specs.iter().map(|(_, src, dst)| format!("{src}:{dst}")).collect();
    let mut updates = Vec::new();
    // The ref that cannot be updated (`None`: the whole push) and why.
    let mut refused: Option<(Option<String>, Error)> = None;
    for &spec in &specs {
        match planned(repo, options, algo, spec) {
            Ok(update) => updates.push(update),
            Err(e) => {
                refused = Some((Some(spec.2.to_string()), e));
                break;
            }
        }
    }
    if refused.is_none() && !options.dry_run {
        let mut heads = Vec::new();
        // The first push of a repository makes its checked-out branch the default.
        if fresh && repo.recorded_head(algo).is_none() {
            if let Some(head) = git::output(&["symbolic-ref", "--quiet", "HEAD"])? {
                if updates.iter().any(|u| u.name == head && u.new.is_some()) {
                    heads.push((algo, head));
                }
            }
        }
        refused = match pushed_pack(repo, algo, &full) {
            Ok(pack) => {
                let incoming = match &pack {
                    Some(pack) => Incoming::Pack(algo, pack),
                    None => Incoming::None,
                };
                let applied = repo.apply_atomic(incoming, &updates, &heads, true);
                applied.err().map(|r| (r.name, r.error))
            }
            Err(e) => Some((None, e)),
        };
    }
    let mut report = Vec::new();
    for (_, _, dst) in specs {
        match &refused {
            None => writeln!(report, "ok {dst}")?,
            Some((name, e)) if name.as_ref().is_none_or(|n| n == dst) => {
                writeln!(report, "error {dst} {}", e.message.replace('\n', " "))?
            }
            Some(_) => writeln!(report, "error {dst} atomic push failed")?,
        }
    }
    Ok(report)
}

fn push(dir: &Path, specs: &[String], options: &Options, out: &mut impl Write) -> Result<()> {
    let mut repo = Repo::open(dir)?;
    let algo = git::object_format()?;
    let mut local = git::CatFile::new(true)?;
    let fresh = !repo.refs(algo)?.iter().any(|(name, _)| name.starts_with("refs/heads/"));
    if options.atomic {
        let report = push_atomic(&mut repo, options, algo, specs, fresh)?;
        out.write_all(&report)?;
        // The push is decided and reported; closing cannot take it back.
        if let Err(e) = repo.close(true) {
            eprintln!("git-remote-rocaos: warning: closing the store failed: {e}");
        }
        writeln!(out)?;
        return Ok(());
    }
    if !options.dry_run {
        // `push_one` stores whatever is still missing and reports what cannot be stored.
        if let Err(e) = push_pack(&mut repo, algo, specs) {
            eprintln!("git-remote-rocaos: storing ref by ref ({})", e.message.replace('\n', " "));
        }
    }
    // Reported only once the one flush for all the refs has made them durable.
    let mut report = Vec::new();
    repo.deferred(|repo| {
        for spec in specs {
            let (force, src, dst) = refspec(spec)?;
            match push_one(repo, &mut local, options, algo, force, src, dst) {
                Ok(()) => writeln!(report, "ok {dst}")?,
                Err(e) => {
                    writeln!(report, "error {dst} {}", e.message.replace('\n', " "))?;
                    // The reader may be mid-object after a failed read.
                    local = git::CatFile::new(true)?;
                }
            }
        }
        // The first push of a repository makes its checked-out branch the default.
        if fresh && !options.dry_run && repo.recorded_head(algo).is_none() {
            if let Some(head) = git::output(&["symbolic-ref", "--quiet", "HEAD"])? {
                if repo.get_ref(algo, &head)?.is_some() {
                    repo.set_head(algo, &head)?;
                }
            }
        }
        Ok(())
    })?;
    out.write_all(&report)?;
    repo.close(true)?;
    writeln!(out)?;
    Ok(())
}

fn serve(dir: &Path) -> Result<()> {
    let mut lines = io::stdin().lock().lines();
    let mut out = io::stdout().lock();
    let mut options = Options::default();
    // `fetch` and `push` come in batches ended by a blank line.
    let mut wants = Vec::new();
    let mut specs = Vec::new();
    while let Some(line) = lines.next().transpose()? {
        let (command, rest) = line.split_once(' ').unwrap_or((&line, ""));
        match command {
            "capabilities" => writeln!(out, "option\nfetch\npush\nobject-format\n")?,
            "option" => {
                let (name, value) = rest.split_once(' ').unwrap_or((rest, ""));
                let supported = options.set(name, value)?;
                writeln!(out, "{}", if supported { "ok" } else { "unsupported" })?;
            }
            "list" => list(dir, &options, &mut out)?,
            "fetch" => wants.push(Oid::parse(rest.split(' ').next().unwrap_or_default())?),
            "push" => specs.push(rest.to_string()),
            "" if !wants.is_empty() => fetch(dir, &std::mem::take(&mut wants), &mut out)?,
            "" if !specs.is_empty() => {
                push(dir, &std::mem::take(&mut specs), &options, &mut out)?
            }
            "" => break,
            _ => return Err(Error::usage(format!("unsupported command {line:?}"))),
        }
        out.flush()?;
    }
    Ok(())
}

pub fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.first().map(String::as_str) == Some("--version") {
        println!("git-remote-rocaos {}", env!("CARGO_PKG_VERSION"));
        return ExitCode::SUCCESS;
    }
    let result = match args.get(1).or_else(|| args.first()) {
        Some(url) => match server_url(url) {
            Some(http) => serve_remote(args.first().map_or("origin", String::as_str), &http),
            None => store_dir(url).and_then(|dir| serve(&dir)),
        },
        None => Err(Error::usage("usage: git-remote-rocaos <remote> <url> (run by git)")),
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("git-remote-rocaos: {e}");
            ExitCode::from(e.code)
        }
    }
}
