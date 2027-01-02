//! The files of a working directory: deterministic walk, basic `.gitignore` and safe writes.

use std::{
    collections::{BTreeMap, BTreeSet},
    ffi::OsStr,
    fs,
    io::Write,
    os::unix::{
        ffi::{OsStrExt, OsStringExt},
        fs::{symlink, OpenOptionsExt, PermissionsExt},
    },
    path::Path,
};

use crate::{
    object::{self, Algo, Kind, Oid},
    Error, Result,
};

pub const STATE_DIR: &str = ".rocaos-sync";
const TRACKED: &str = "tracked";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Entry {
    /// `100644`, `100755`, `120000` or `160000`.
    pub mode: String,
    pub oid: Oid,
}

pub type Manifest = BTreeMap<String, Entry>;

/// A relative path that stays inside the working directory and outside its metadata.
pub fn check_path(path: &str) -> Result<()> {
    let bad = path.split('/').any(|p| {
        p.is_empty() || p == "." || p == ".." || p.eq_ignore_ascii_case(".git") || p == STATE_DIR
    });
    if bad || path.contains('\0') {
        return Err(Error::usage(format!("unsafe path {path:?}")));
    }
    Ok(())
}

/// Content and mode of a file or symlink; `None` for anything else (or nothing).
pub fn read(root: &Path, path: &str) -> Result<Option<(String, Vec<u8>)>> {
    // A tracked path must not be read through a symlink that replaced a directory.
    if check_parents(root, path).is_err() {
        return Ok(None);
    }
    let file = root.join(path);
    let meta = match fs::symlink_metadata(&file) {
        Ok(meta) => meta,
        Err(e) if matches!(e.kind(), std::io::ErrorKind::NotFound | std::io::ErrorKind::NotADirectory) => {
            return Ok(None)
        }
        Err(e) => return Err(e.into()),
    };
    Ok(if meta.is_symlink() {
        Some(("120000".into(), fs::read_link(&file)?.into_os_string().into_vec()))
    } else if meta.is_file() {
        let mode = if meta.permissions().mode() & 0o100 != 0 { "100755" } else { "100644" };
        Some((mode.into(), fs::read(&file)?))
    } else {
        None
    })
}

pub fn entry(mode: String, body: &[u8]) -> Entry {
    Entry { mode, oid: object::hash(Algo::Sha1, Kind::Blob, body) }
}

struct Rule {
    /// Directory of the `.gitignore`, `""` or ending in `/`.
    base: String,
    pattern: Vec<String>,
    negated: bool,
    dir_only: bool,
}

fn parse_ignore(base: &str, text: &str, rules: &mut Vec<Rule>) {
    for line in text.lines() {
        let mut line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let negated = line.starts_with('!');
        line = &line[usize::from(negated)..];
        line = line.strip_prefix('\\').unwrap_or(line);
        let dir_only = line.ends_with('/');
        line = line.trim_end_matches('/');
        let anchored = line.contains('/');
        let mut pattern: Vec<String> =
            line.trim_start_matches('/').split('/').map(str::to_string).collect();
        if !anchored {
            pattern.insert(0, "**".into());
        }
        rules.push(Rule { base: base.into(), pattern, negated, dir_only });
    }
}

/// `*` and `?` inside one path component.
fn matches_name(pattern: &[u8], name: &[u8]) -> bool {
    let (mut p, mut n, mut star) = (0, 0, None);
    while n < name.len() {
        match pattern.get(p) {
            Some(b'*') => {
                star = Some((p, n));
                p += 1;
            }
            Some(&c) if c == b'?' || c == name[n] => {
                p += 1;
                n += 1;
            }
            _ => match star {
                Some((sp, sn)) => {
                    (p, n) = (sp + 1, sn + 1);
                    star = Some((sp, sn + 1));
                }
                None => return false,
            },
        }
    }
    pattern[p..].iter().all(|&c| c == b'*')
}

fn matches(pattern: &[String], path: &[&str]) -> bool {
    match pattern.split_first() {
        None => path.is_empty(),
        Some((first, rest)) if first == "**" => {
            (0..=path.len()).any(|i| matches(rest, &path[i..]))
        }
        Some((first, rest)) => path.split_first().is_some_and(|(name, tail)| {
            matches_name(first.as_bytes(), name.as_bytes()) && matches(rest, tail)
        }),
    }
}

fn ignored(rules: &[Rule], path: &str, is_dir: bool) -> bool {
    let last = rules.iter().rev().find(|r| {
        (!r.dir_only || is_dir)
            && path.strip_prefix(&r.base).is_some_and(|rest| {
                matches(&r.pattern, &rest.split('/').collect::<Vec<_>>())
            })
    });
    last.is_some_and(|r| !r.negated)
}

fn walk_into(root: &Path, prefix: &str, rules: &mut Vec<Rule>, out: &mut Manifest) -> Result<()> {
    let dir = root.join(prefix);
    let mark = rules.len();
    if let Ok(text) = fs::read_to_string(dir.join(".gitignore")) {
        parse_ignore(prefix, &text, rules);
    }
    let mut names = Vec::new();
    for item in fs::read_dir(&dir)? {
        let item = item?;
        names.push((item.file_name(), item.file_type()?.is_dir()));
    }
    names.sort();
    for (name, is_dir) in names {
        if name.as_bytes().eq_ignore_ascii_case(b".git") || name == OsStr::new(STATE_DIR) {
            continue;
        }
        let name = name
            .to_str()
            .ok_or_else(|| Error::usage(format!("non-UTF-8 file name {name:?} in {dir:?}")))?;
        let path = format!("{prefix}{name}");
        if ignored(rules, &path, is_dir) {
            continue;
        }
        if is_dir {
            walk_into(root, &format!("{path}/"), rules, out)?;
        } else if let Some((mode, body)) = read(root, &path)? {
            out.insert(path, entry(mode, &body));
        }
    }
    rules.truncate(mark);
    Ok(())
}

/// Every file of `root` that is not ignored.
pub fn walk(root: &Path) -> Result<Manifest> {
    let mut out = Manifest::new();
    walk_into(root, "", &mut Vec::new(), &mut out)?;
    Ok(out)
}

/// The paths of the last push or pull.
pub fn tracked(root: &Path) -> Result<BTreeSet<String>> {
    match fs::read(root.join(STATE_DIR).join(TRACKED)) {
        Ok(text) => Ok(text
            .split(|&b| b == 0)
            .filter(|p| !p.is_empty())
            .map(|p| String::from_utf8_lossy(p).into_owned())
            // The file may come from anywhere: it must not point outside the directory.
            .filter(|p| check_path(p).is_ok())
            .collect()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(BTreeSet::new()),
        Err(e) => Err(e.into()),
    }
}

pub fn set_tracked<'a>(root: &Path, paths: impl IntoIterator<Item = &'a String>) -> Result<()> {
    let text: Vec<u8> = paths.into_iter().flat_map(|p| p.bytes().chain([0])).collect();
    fs::create_dir_all(root.join(STATE_DIR))?;
    write(root, &format!("{STATE_DIR}/{TRACKED}"), "100644", &text)
}

/// Refuses to reach `path` through a symlink, which could lead outside `root`.
pub fn check_parents(root: &Path, path: &str) -> Result<()> {
    let mut at = root.to_path_buf();
    let mut parts = path.split('/').peekable();
    while let Some(part) = parts.next() {
        if parts.peek().is_none() {
            break;
        }
        at.push(part);
        match fs::symlink_metadata(&at) {
            Ok(m) if !m.is_dir() => {
                return Err(Error::new(
                    crate::EXIT_CONFLICT,
                    format!("{path}: {} is not a directory (try --delete)", at.display()),
                ))
            }
            _ => {}
        }
    }
    Ok(())
}

/// Replaces `path` atomically through a temporary file in the same directory.
pub fn write(root: &Path, path: &str, mode: &str, body: &[u8]) -> Result<()> {
    check_parents(root, path)?;
    let target = root.join(path);
    let parent = target.parent().unwrap_or(root);
    fs::create_dir_all(parent)?;
    let temp = parent.join(format!(".rocaos-tmp-{}", std::process::id()));
    let _ = fs::remove_file(&temp);
    if mode == "120000" {
        symlink(OsStr::from_bytes(body), &temp)?;
    } else {
        let bits = if mode == "100755" { 0o755 } else { 0o644 };
        let mut file = fs::File::options().write(true).create_new(true).mode(bits).open(&temp)?;
        file.write_all(body)?;
        // The umask must not change the mode.
        file.set_permissions(fs::Permissions::from_mode(bits))?;
    }
    // An empty directory may stand where a file goes now.
    if fs::symlink_metadata(&target).is_ok_and(|m| m.is_dir()) {
        fs::remove_dir(&target)?;
    }
    fs::rename(&temp, &target).inspect_err(|_| {
        let _ = fs::remove_file(&temp);
    })?;
    Ok(())
}

/// Removes a file and the directories it leaves empty.
pub fn remove(root: &Path, path: &str) -> Result<()> {
    if read(root, path)?.is_none() {
        return Ok(());
    }
    fs::remove_file(root.join(path))?;
    let mut at = path;
    while let Some((parent, _)) = at.rsplit_once('/') {
        if fs::remove_dir(root.join(parent)).is_err() {
            break;
        }
        at = parent;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gitignore_patterns() {
        let mut rules = Vec::new();
        parse_ignore("", "*.o\n!keep.o\n/top\nbuild/\na/**/z\n", &mut rules);
        for (path, dir, want) in [
            ("x.o", false, true),
            ("d/x.o", false, true),
            ("keep.o", false, false),
            ("top", false, true),
            ("d/top", false, false),
            ("build", true, true),
            ("build", false, false),
            ("a/z", false, true),
            ("a/b/c/z", false, true),
        ] {
            assert_eq!(ignored(&rules, path, dir), want, "{path}");
        }
    }
}
