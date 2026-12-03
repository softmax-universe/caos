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
use std::process::Command;
use std::sync::atomic::{AtomicU64, Ordering};

use super::oid::{object_id, ObjectKind, Oid};
use super::tree::{
    encode_commit_bytes, encode_tree_bytes, is_canonical_tree_order, parse_commit_bytes,
    parse_tree_bytes, CommitInfo, ObjectStore, StoreError, TreeEntry,
};

static SCRATCH_FILES: AtomicU64 = AtomicU64::new(0);

pub struct CasStore {
    program: String,
    /// Objects already read or written through this store: kind and content.
    cache: RefCell<HashMap<Oid, (ObjectKind, Vec<u8>)>>,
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
        CasStore {
            program: program.to_string(),
            cache: RefCell::new(HashMap::new()),
        }
    }

    fn fetch(&self, oid: &Oid) -> Result<(ObjectKind, Vec<u8>), StoreError> {
        if let Some((kind, bytes)) = self.cache.borrow().get(oid) {
            return Ok((*kind, bytes.clone()));
        }
        let output = Command::new(&self.program)
            .args(["cat-object", oid.as_str()])
            .output()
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
        let output = Command::new(&self.program)
            .args(["put-object", kind.as_str()])
            .arg(&file)
            .output();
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
}
