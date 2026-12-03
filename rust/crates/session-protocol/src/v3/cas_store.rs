//! An `ObjectStore` over the `caos` command: objects are read with
//! `caos cat-object` and written with `caos put-object`, both straight against
//! the server. There is no repository behind it, not even a temporary one, so
//! opening a session costs the objects the caller reads, not the session's
//! whole history.
//!
//! This is deliberately not a `CodeOps`: merging, merge bases and the like need
//! git, and a caller that needs them builds its own `GitStore`.

use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::process::{Command, Output};
use std::sync::atomic::{AtomicU64, Ordering};

use super::oid::{object_id, ObjectKind, Oid};
use super::refs::{legacy_ref, RefUpdate};
use super::tree::{
    encode_commit_bytes, encode_tree_bytes, is_canonical_tree_order, parse_commit_bytes,
    parse_tree_bytes, CommitInfo, ObjectStore, StoreError, TreeEntry,
};

static SCRATCH_FILES: AtomicU64 = AtomicU64::new(0);

/// Runs `caos` with these arguments. The store's only contact with the outside.
type Runner = Box<dyn Fn(&[String]) -> std::io::Result<Output>>;

pub struct CasStore {
    run: Runner,
    program: String,
    /// Objects already read or written through this store: kind and content.
    cache: RefCell<HashMap<Oid, (ObjectKind, Vec<u8>)>>,
    /// Session refs read under their pre-rename name because the v4 ref did
    /// not exist yet (`refs::legacy_ref`), with the value read. A move whose
    /// expectation is that value expects the v4 ref to be ABSENT instead: it
    /// is the write that creates it.
    legacy_reads: RefCell<HashMap<String, Oid>>,
}

impl Default for CasStore {
    fn default() -> Self {
        CasStore::new()
    }
}

impl CasStore {
    pub fn new() -> CasStore {
        CasStore::with_program("caos")
    }

    /// A store that runs `program` instead of `caos` from the PATH.
    pub fn with_program(program: &str) -> CasStore {
        let command = program.to_string();
        CasStore::with_runner(
            program,
            Box::new(move |args| Command::new(&command).args(args).output()),
        )
    }

    fn with_runner(program: &str, run: Runner) -> CasStore {
        CasStore {
            run,
            program: program.to_string(),
            cache: RefCell::new(HashMap::new()),
            legacy_reads: RefCell::new(HashMap::new()),
        }
    }

    fn fetch(&self, oid: &Oid) -> Result<(ObjectKind, Vec<u8>), StoreError> {
        if let Some((kind, bytes)) = self.cache.borrow().get(oid) {
            return Ok((*kind, bytes.clone()));
        }
        let output = (self.run)(&["cat-object".to_string(), oid.to_string()])
            .map_err(|e| StoreError::Other(format!("running {}: {e}", self.program)))?;
        if !output.status.success() {
            let stderr = String::from_utf8_lossy(&output.stderr);
            return Err(if looks_missing(&stderr) {
                StoreError::Missing(oid.clone())
            } else {
                StoreError::Other(format!("caos cat-object {oid}: {}", stderr.trim()))
            });
        }
        let (kind, content) = parse_cat_object(oid, &output.stdout)?;
        self.cache
            .borrow_mut()
            .insert(oid.clone(), (kind, content.clone()));
        Ok((kind, content))
    }

    fn read_as(&self, oid: &Oid, want: ObjectKind) -> Result<Vec<u8>, StoreError> {
        let (kind, content) = self.fetch(oid)?;
        if kind != want {
            return Err(StoreError::WrongType {
                oid: oid.clone(),
                expected: want.as_str(),
            });
        }
        Ok(content)
    }

    fn store(&mut self, kind: ObjectKind, bytes: &[u8]) -> Result<Oid, StoreError> {
        let oid = object_id(kind, bytes);
        if self.cache.borrow().contains_key(&oid) {
            return Ok(oid);
        }
        let file = std::env::temp_dir().join(format!(
            "cas-store-{}-{}",
            std::process::id(),
            SCRATCH_FILES.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&file, bytes)
            .map_err(|e| StoreError::Other(format!("writing {}: {e}", file.display())))?;
        let output = (self.run)(&[
            "put-object".to_string(),
            kind.as_str().to_string(),
            file.display().to_string(),
        ]);
        let _ = std::fs::remove_file(&file);
        let output =
            output.map_err(|e| StoreError::Other(format!("running {}: {e}", self.program)))?;
        if !output.status.success() {
            return Err(StoreError::Other(format!(
                "caos put-object {}: {}",
                kind.as_str(),
                String::from_utf8_lossy(&output.stderr).trim()
            )));
        }
        let printed = String::from_utf8_lossy(&output.stdout).trim().to_string();
        if printed != oid.as_str() {
            return Err(StoreError::Other(format!(
                "caos put-object stored {printed}, expected {oid}"
            )));
        }
        self.cache
            .borrow_mut()
            .insert(oid.clone(), (kind, bytes.to_vec()));
        Ok(oid)
    }

    /// Whether `ancestor` is `descendant` or one of its ancestors, walking
    /// parents for at most `limit` commits. `None` when the walk ran out of
    /// budget before settling it; the caller decides what that means. This reads
    /// each commit once and needs no git.
    pub fn is_ancestor_within(
        &self,
        ancestor: &Oid,
        descendant: &Oid,
        limit: usize,
    ) -> Result<Option<bool>, StoreError> {
        let mut seen = HashSet::new();
        let mut stack = vec![descendant.clone()];
        while let Some(oid) = stack.pop() {
            if &oid == ancestor {
                return Ok(Some(true));
            }
            if !seen.insert(oid.clone()) {
                continue;
            }
            if seen.len() > limit {
                return Ok(None);
            }
            stack.extend(self.read_commit(&oid)?.parents);
        }
        Ok(Some(false))
    }
}

fn looks_missing(stderr: &str) -> bool {
    let lower = stderr.to_ascii_lowercase();
    lower.contains("404") || lower.contains("not found") || lower.contains("no such object")
}

/// Splits `caos cat-object`'s output -- `<kind> <length>` LF, then the content --
/// and checks that the content is the object `oid` names.
pub(crate) fn parse_cat_object(
    oid: &Oid,
    output: &[u8],
) -> Result<(ObjectKind, Vec<u8>), StoreError> {
    let other = |message: String| StoreError::Other(format!("object {oid}: {message}"));
    let newline = output
        .iter()
        .position(|byte| *byte == b'\n')
        .ok_or_else(|| other("no header line".to_string()))?;
    let header =
        std::str::from_utf8(&output[..newline]).map_err(|_| other("header is not UTF-8".into()))?;
    let (kind, length) = header
        .split_once(' ')
        .ok_or_else(|| other(format!("malformed header {header:?}")))?;
    let kind = match kind {
        "blob" => ObjectKind::Blob,
        "tree" => ObjectKind::Tree,
        "commit" => ObjectKind::Commit,
        other_kind => return Err(other(format!("unsupported object kind {other_kind:?}"))),
    };
    let length: usize = length
        .parse()
        .map_err(|_| other(format!("malformed length in {header:?}")))?;
    let content = &output[newline + 1..];
    if content.len() != length {
        return Err(other(format!(
            "header says {length} bytes, got {}",
            content.len()
        )));
    }
    if &object_id(kind, content) != oid {
        return Err(other("content does not hash to its name".to_string()));
    }
    Ok((kind, content.to_vec()))
}

impl ObjectStore for CasStore {
    fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, StoreError> {
        self.read_as(oid, ObjectKind::Blob)
    }

    fn read_tree(&self, oid: &Oid) -> Result<Vec<TreeEntry>, StoreError> {
        let bytes = self.read_as(oid, ObjectKind::Tree)?;
        parse_tree_bytes(oid, &bytes)
    }

    fn read_commit(&self, oid: &Oid) -> Result<CommitInfo, StoreError> {
        let bytes = self.read_as(oid, ObjectKind::Commit)?;
        parse_commit_bytes(oid, &bytes)
    }

    fn write_blob(&mut self, bytes: &[u8]) -> Result<Oid, StoreError> {
        self.store(ObjectKind::Blob, bytes)
    }

    fn write_tree(&mut self, entries: &[TreeEntry]) -> Result<Oid, StoreError> {
        if !is_canonical_tree_order(entries) {
            return Err(StoreError::Other(
                "tree entries are not in canonical order".to_string(),
            ));
        }
        self.store(ObjectKind::Tree, &encode_tree_bytes(entries))
    }

    fn write_commit(&mut self, commit: &CommitInfo) -> Result<Oid, StoreError> {
        self.store(ObjectKind::Commit, &encode_commit_bytes(commit))
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::rc::Rc;

    fn blob_output(content: &[u8]) -> (Oid, Vec<u8>) {
        let mut out = format!("blob {}\n", content.len()).into_bytes();
        out.extend_from_slice(content);
        (object_id(ObjectKind::Blob, content), out)
    }

    #[test]
    fn parses_what_cat_object_prints() {
        let (oid, out) = blob_output(b"hello\nworld");
        let (kind, content) = parse_cat_object(&oid, &out).unwrap();
        assert_eq!(kind, ObjectKind::Blob);
        assert_eq!(content, b"hello\nworld");
    }

    #[test]
    fn refuses_content_that_is_not_the_named_object() {
        let (oid, _) = blob_output(b"one");
        let (_, other) = blob_output(b"two");
        assert!(parse_cat_object(&oid, &other).is_err());
    }

    #[test]
    fn refuses_a_truncated_object() {
        let (oid, mut out) = blob_output(b"hello");
        out.pop();
        assert!(parse_cat_object(&oid, &out).is_err());
    }

    #[test]
    fn refuses_a_malformed_header() {
        let (oid, _) = blob_output(b"x");
        assert!(parse_cat_object(&oid, b"blob\nx").is_err());
        assert!(parse_cat_object(&oid, b"tag 1\nx").is_err());
        assert!(parse_cat_object(&oid, b"no newline").is_err());
    }

    #[test]
    fn an_absent_program_is_an_error_not_a_missing_object() {
        let store = CasStore::with_program("/nonexistent/caos");
        let (oid, _) = blob_output(b"x");
        assert!(matches!(store.read_blob(&oid), Err(StoreError::Other(_))));
    }

    type Objects = Rc<RefCell<HashMap<String, Vec<u8>>>>;

    /// A stand-in for `caos` that keeps what `put-object` is given and prints
    /// what `cat-object` is asked for, in the real command's output format, so
    /// the real `CasStore` -- parsing, hash check, cache -- runs without a server.
    fn fake_caos(objects: &Objects) -> Runner {
        use std::os::unix::process::ExitStatusExt;
        let objects = Rc::clone(objects);
        Box::new(move |args| {
            let (code, stdout, stderr) = match args[0].as_str() {
                "put-object" => {
                    let bytes = std::fs::read(&args[2])?;
                    let kind = match args[1].as_str() {
                        "blob" => ObjectKind::Blob,
                        "tree" => ObjectKind::Tree,
                        _ => ObjectKind::Commit,
                    };
                    let oid = object_id(kind, &bytes);
                    let mut stored = format!("{} {}\n", args[1], bytes.len()).into_bytes();
                    stored.extend_from_slice(&bytes);
                    objects.borrow_mut().insert(oid.to_string(), stored);
                    (0, format!("{oid}\n").into_bytes(), Vec::new())
                }
                "cat-object" => match objects.borrow().get(&args[1]) {
                    Some(stored) => (0, stored.clone(), Vec::new()),
                    None => (1, Vec::new(), b"404 not found".to_vec()),
                },
                other => panic!("unexpected caos subcommand {other}"),
            };
            Ok(Output {
                status: std::process::ExitStatus::from_raw(code << 8),
                stdout,
                stderr,
            })
        })
    }

    #[test]
    fn a_session_written_through_the_store_opens_through_another() {
        use super::super::fixtures::golden;
        use super::super::tree::MemoryStore;
        use super::super::view::Session;

        let objects: Objects = Rc::default();
        let mut writer = CasStore::with_runner("caos", fake_caos(&objects));
        let head = golden(&mut writer);
        // The same session built in memory has the same head: the store wrote
        // exactly the objects git would have.
        let mut memory = MemoryStore::new();
        let expected = golden(&mut memory);
        assert_eq!(head, expected);
        assert!(objects.borrow().len() > 1);

        // A store with an empty cache reads it all back through `cat-object`.
        let reader = CasStore::with_runner("caos", fake_caos(&objects));
        let session = Session::open(&reader, &head).unwrap();
        let reference = Session::open(&memory, &expected).unwrap();
        assert_eq!(session.tree(), reference.tree());
        assert_eq!(session.kind(), reference.kind());
        assert_eq!(session.parent(), reference.parent());

        // The parent walk needs no git: the parent is an ancestor, the head is
        // not an ancestor of its parent.
        let parent = session.parent().unwrap().clone();
        assert_eq!(
            reader.is_ancestor_within(&parent, &head, 100),
            Ok(Some(true))
        );
        assert_eq!(
            reader.is_ancestor_within(&head, &parent, 100),
            Ok(Some(false))
        );
        assert_eq!(reader.is_ancestor_within(&parent, &head, 0), Ok(None));

        // An object nobody stored is Missing, not an error of the program.
        let nothing = Oid::parse(&"0".repeat(40), "oid").unwrap();
        assert_eq!(
            reader.read_blob(&nothing),
            Err(StoreError::Missing(nothing))
        );
    }
}
