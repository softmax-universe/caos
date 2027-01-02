//! The local repository, through `git` subprocesses (they inherit `GIT_DIR`).

use std::{
    collections::{BTreeSet, HashSet},
    io::{BufRead, BufReader, Read, Write},
    os::unix::process::CommandExt,
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
};

use rocaos_cli::{
    object::{Algo, Kind, Oid},
    Error, Result,
};

fn git_bin() -> &'static str {
    if std::path::Path::new("/usr/bin/git").is_file() {
        "/usr/bin/git"
    } else {
        "git"
    }
}

/// Replaces this process by git; returns only the error if that fails.
pub fn exec(args: &[&str]) -> Error {
    Error::io(format!("cannot run git: {}", Command::new(git_bin()).args(args).exec()))
}

/// Runs git to completion; `None` if it exits unsuccessfully.
pub fn output(args: &[&str]) -> Result<Option<String>> {
    let out = Command::new(git_bin()).args(args).stderr(Stdio::null()).output()?;
    Ok(out.status.success().then(|| String::from_utf8_lossy(&out.stdout).trim().to_string()))
}

/// The object format of the local repository (SHA-1 if there is none).
pub fn object_format() -> Result<Algo> {
    Ok(match output(&["rev-parse", "--show-object-format"])?.as_deref() {
        Some("sha256") => Algo::Sha256,
        _ => Algo::Sha1,
    })
}

/// Adds commits to `.git/shallow`, under git's own lock file.
pub fn add_shallow(commits: &HashSet<Oid>) -> Result<()> {
    if commits.is_empty() {
        return Ok(());
    }
    let path = output(&["rev-parse", "--git-path", "shallow"])?
        .ok_or_else(|| Error::io("cannot locate the shallow file"))?;
    let path = std::path::absolute(path)?;
    let lock = path.with_extension("lock");
    let mut file = std::fs::File::options().write(true).create_new(true).open(&lock)?;
    let mut lines: BTreeSet<String> = match std::fs::read_to_string(&path) {
        Ok(text) => text.lines().map(str::to_string).collect(),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => BTreeSet::new(),
        Err(e) => {
            let _ = std::fs::remove_file(&lock);
            return Err(e.into());
        }
    };
    lines.extend(commits.iter().map(Oid::to_string));
    let text: String = lines.iter().map(|line| format!("{line}\n")).collect();
    let written = file.write_all(text.as_bytes()).and_then(|()| std::fs::rename(&lock, &path));
    if written.is_err() {
        let _ = std::fs::remove_file(&lock);
    }
    Ok(written?)
}

/// A long-running `git cat-file`.
pub struct CatFile {
    child: Child,
    input: ChildStdin,
    output: BufReader<ChildStdout>,
    contents: bool,
}

impl CatFile {
    /// `contents` selects `--batch`, otherwise `--batch-check`.
    pub fn new(contents: bool) -> Result<CatFile> {
        let mut child = Command::new(git_bin())
            .args(["cat-file", if contents { "--batch" } else { "--batch-check" }])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .spawn()?;
        let input = child.stdin.take().ok_or_else(|| Error::io("no pipe to git"))?;
        let output = child.stdout.take().ok_or_else(|| Error::io("no pipe from git"))?;
        Ok(CatFile { child, input, output: BufReader::new(output), contents })
    }

    /// Sends one query; returns the type and size, or `None` if the object is absent.
    fn query(&mut self, oid: &Oid) -> Result<Option<(Kind, usize)>> {
        writeln!(self.input, "{oid}")?;
        self.input.flush()?;
        let mut header = String::new();
        self.output.read_line(&mut header)?;
        let mut words = header.split_whitespace().skip(1);
        match (words.next(), words.next()) {
            (Some(kind), Some(size)) => {
                let size = size.parse().map_err(|_| Error::io("bad git cat-file reply"))?;
                Ok(Some((Kind::parse(kind)?, size)))
            }
            (Some("missing"), None) => Ok(None),
            _ => Err(Error::io(format!("bad git cat-file reply: {header:?}"))),
        }
    }

    pub fn has(&mut self, oid: &Oid) -> Result<bool> {
        debug_assert!(!self.contents);
        Ok(self.query(oid)?.is_some())
    }

    pub fn read(&mut self, oid: &Oid) -> Result<(Kind, Vec<u8>)> {
        debug_assert!(self.contents);
        let (kind, size) = self
            .query(oid)?
            .ok_or_else(|| Error::not_found(format!("local object {oid} is missing")))?;
        let mut body = vec![0; size + 1]; // and the trailing newline
        self.output.read_exact(&mut body)?;
        body.pop();
        Ok((kind, body))
    }
}

impl Drop for CatFile {
    fn drop(&mut self) {
        let _ = self.child.kill();
        let _ = self.child.wait();
    }
}

/// A pack of what `revs` (ids, `^id` to exclude) name in the local repository.
pub fn pack_objects(revs: &[String]) -> Result<Vec<u8>> {
    let mut child = Command::new(git_bin())
        .args(["pack-objects", "--revs", "--stdout", "--delta-base-offset", "-q"])
        .env("GIT_NO_REPLACE_OBJECTS", "1")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    let input: String = revs.iter().map(|r| format!("{r}\n")).collect();
    // git reads all of stdin before it writes the pack.
    child.stdin.take().ok_or_else(|| Error::io("no pipe to git"))?.write_all(input.as_bytes())?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(Error::io("git pack-objects failed"));
    }
    Ok(out.stdout)
}

/// Adds a pack to the local repository; returns the `.keep` file that protects it until git
/// has updated its refs.
pub fn index_pack(pack: &[u8]) -> Result<Option<String>> {
    let mut child = Command::new(git_bin())
        .args(["index-pack", "--stdin", "--keep=git-remote-rocaos"])
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .spawn()?;
    child.stdin.take().ok_or_else(|| Error::io("no pipe to git"))?.write_all(pack)?;
    let out = child.wait_with_output()?;
    if !out.status.success() {
        return Err(Error::io("git index-pack failed"));
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let Some(hash) = text.trim().strip_prefix("keep\t") else { return Ok(None) };
    let dir = output(&["rev-parse", "--git-path", "objects/pack"])?
        .ok_or_else(|| Error::io("cannot locate the pack directory"))?;
    let dir = std::path::absolute(dir)?;
    Ok(Some(format!("{}/pack-{hash}.keep", dir.display())))
}
