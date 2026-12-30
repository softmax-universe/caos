//! `CAOS` integration bridge over `rocaos` and `rocaos-packet`:
//! - Implements `session_protocol::v3::ObjectStore` and `session_protocol::v3::CodeOps` over
//!   `rocaos::Store` (`LtHash1024` `O(1)` 3-way workspace merges + step-delta tree recipes).
//! - Re-exports the `64 + 64 * K` (`<= 1,280 B`) Deictic + `Fermat-65537` `Cornet` + `P = 83`
//!   rotary cell packet plane for `caos-iroh`, `runnerd`, and `server` (`caosd`).

use std::collections::{HashMap, HashSet};

pub use rocaos;
pub use rocaos_packet;

use rocaos::{ObjectKind, ObjectRead, ObjectStore as RoStore, RocaosError, Sha1Oid, Store};
use session_protocol::v3::{
    reconcile::{CodeOps, MergeOutcome},
    CommitInfo, Mode, ObjectStore as SessionObjectStore, Oid, Signature, StoreError, TreeEntry,
};

pub fn to_sha1(oid: &Oid) -> Result<Sha1Oid, StoreError> {
    oid.as_str()
        .parse::<Sha1Oid>()
        .map_err(|e| StoreError::Other(format!("invalid SHA-1 {oid}: {e}")))
}

pub fn from_sha1(id: Sha1Oid) -> Oid {
    Oid::parse(&id.to_string(), "rocaos sha1").expect("Sha1Oid formats as 40 lowercase hex")
}

fn map_ro_err(oid: Option<&Oid>, err: RocaosError) -> StoreError {
    match (oid, err) {
        (Some(id), RocaosError::NotFound) => StoreError::Missing(id.clone()),
        (_, other) => StoreError::Other(other.to_string()),
    }
}

fn format_sig(sig: &Signature) -> String {
    format!("{} <{}> {} {}", sig.name, sig.email, sig.time, sig.offset)
}

fn parse_sig(line: &str) -> Result<Signature, StoreError> {
    let lt = line
        .find(" <")
        .ok_or_else(|| StoreError::Other(format!("malformed signature {line:?}")))?;
    let gt = line[lt + 2..]
        .find("> ")
        .map(|i| lt + 2 + i)
        .ok_or_else(|| StoreError::Other(format!("malformed signature {line:?}")))?;
    let name = line[..lt].to_string();
    let email = line[lt + 2..gt].to_string();
    let mut parts = line[gt + 2..].split_whitespace();
    let time: i64 = parts
        .next()
        .ok_or_else(|| StoreError::Other("missing signature timestamp".into()))?
        .parse()
        .map_err(|e| StoreError::Other(format!("bad timestamp: {e}")))?;
    let offset = parts
        .next()
        .ok_or_else(|| StoreError::Other("missing signature tz offset".into()))?
        .to_string();
    Ok(Signature {
        name,
        email,
        time,
        offset,
    })
}

/// `session_protocol::v3::{ObjectStore, CodeOps}` backed directly by `RoCAOS` rolling delta slabs
/// and `LtHash1024` workspaces (`O(1)` sub-handle mounts & `A + B - base` 3-way merges).
pub struct RoCaosSessionStore {
    pub store: Store,
    commit_workspaces: HashMap<Oid, String>,
    next_merge_id: u64,
}

impl RoCaosSessionStore {
    pub fn new(store: Store) -> Self {
        Self {
            store,
            commit_workspaces: HashMap::new(),
            next_merge_id: 1,
        }
    }

    pub fn bind_commit_workspace(&mut self, commit: Oid, workspace_id: impl Into<String>) {
        self.commit_workspaces.insert(commit, workspace_id.into());
    }

    fn parse_tree_bytes(body: &[u8]) -> Result<Vec<TreeEntry>, StoreError> {
        let mut pos = 0usize;
        let mut entries = Vec::new();
        while pos < body.len() {
            let sp = body[pos..]
                .iter()
                .position(|&b| b == b' ')
                .map(|i| pos + i)
                .ok_or_else(|| StoreError::Other("corrupt git tree mode".into()))?;
            let mode_str = std::str::from_utf8(&body[pos..sp])
                .map_err(|_| StoreError::Other("non-UTF8 tree mode".into()))?;
            let mode = Mode::parse(mode_str).map_err(StoreError::Other)?;
            let nul = body[sp + 1..]
                .iter()
                .position(|&b| b == 0)
                .map(|i| sp + 1 + i)
                .ok_or_else(|| StoreError::Other("corrupt git tree name".into()))?;
            let name = std::str::from_utf8(&body[sp + 1..nul])
                .map_err(|_| StoreError::Other("non-UTF8 tree entry name".into()))?
                .to_string();
            if nul + 21 > body.len() {
                return Err(StoreError::Other("truncated 20-byte SHA-1 in tree".into()));
            }
            let mut id20 = [0u8; 20];
            id20.copy_from_slice(&body[nul + 1..nul + 21]);
            entries.push(TreeEntry {
                name,
                mode,
                oid: from_sha1(Sha1Oid(id20)),
            });
            pos = nul + 21;
        }
        Ok(entries)
    }

    fn git_sort_key(e: &TreeEntry) -> Vec<u8> {
        let mut k = e.name.as_bytes().to_vec();
        if e.mode == Mode::Tree {
            k.push(b'/');
        }
        k
    }

    fn flatten_tree_into_workspace(
        &self,
        tree_oid: &Oid,
        prefix: &str,
        workspace_id: &str,
    ) -> Result<(), String> {
        let entries = self.read_tree(tree_oid).map_err(|e| e.to_string())?;
        for ent in entries {
            let rel = if prefix.is_empty() {
                ent.name.clone()
            } else {
                format!("{prefix}/{}", ent.name)
            };
            if ent.mode == Mode::Tree {
                self.flatten_tree_into_workspace(&ent.oid, &rel, workspace_id)?;
            } else {
                let sha1 = to_sha1(&ent.oid).map_err(|e| e.to_string())?;
                self.store
                    .workspace_put_leaf(workspace_id, &rel, ent.mode.octal(), &sha1)
                    .map_err(|e| e.to_string())?;
            }
        }
        Ok(())
    }

    fn ensure_workspace_for_commit(&mut self, commit: &Oid) -> Result<String, String> {
        if let Some(w) = self.commit_workspaces.get(commit) {
            return Ok(w.clone());
        }
        let info = self.read_commit(commit).map_err(|e| e.to_string())?;
        let wid = format!("__commit_ws/{commit}");
        self.store
            .create_workspace::<Sha1Oid>(&wid)
            .map_err(|e| e.to_string())?;
        self.flatten_tree_into_workspace(&info.tree, "", &wid)?;
        self.commit_workspaces.insert(commit.clone(), wid.clone());
        Ok(wid)
    }
}

impl SessionObjectStore for RoCaosSessionStore {
    fn read_blob(&self, oid: &Oid) -> Result<Vec<u8>, StoreError> {
        let id = to_sha1(oid)?;
        let obj = self.store.get(&id).map_err(|e| map_ro_err(Some(oid), e))?;
        if obj.kind != ObjectKind::Blob {
            return Err(StoreError::WrongType {
                oid: oid.clone(),
                expected: "blob",
            });
        }
        Ok(obj.body().to_vec())
    }

    fn read_tree(&self, oid: &Oid) -> Result<Vec<TreeEntry>, StoreError> {
        let id = to_sha1(oid)?;
        let obj = self.store.get(&id).map_err(|e| map_ro_err(Some(oid), e))?;
        if obj.kind != ObjectKind::Tree {
            return Err(StoreError::WrongType {
                oid: oid.clone(),
                expected: "tree",
            });
        }
        Self::parse_tree_bytes(obj.body())
    }

    fn read_commit(&self, oid: &Oid) -> Result<CommitInfo, StoreError> {
        let id = to_sha1(oid)?;
        let obj = self.store.get(&id).map_err(|e| map_ro_err(Some(oid), e))?;
        if obj.kind != ObjectKind::Commit {
            return Err(StoreError::WrongType {
                oid: oid.clone(),
                expected: "commit",
            });
        }
        let body = obj.body();
        let split = body
            .windows(2)
            .position(|w| w == b"\n\n")
            .ok_or_else(|| StoreError::Other("commit missing header/message separator".into()))?;
        let header_str = std::str::from_utf8(&body[..split])
            .map_err(|_| StoreError::Other("non-UTF8 commit header".into()))?;
        let message = body[split + 2..].to_vec();
        let mut tree: Option<Oid> = None;
        let mut parents = Vec::new();
        let mut author: Option<Signature> = None;
        let mut committer: Option<Signature> = None;
        let mut extra_headers = Vec::new();
        for line in header_str.split('\n') {
            if let Some(rest) = line.strip_prefix("tree ") {
                tree = Some(Oid::parse(rest, "commit tree").map_err(StoreError::Other)?);
            } else if let Some(rest) = line.strip_prefix("parent ") {
                parents.push(Oid::parse(rest, "commit parent").map_err(StoreError::Other)?);
            } else if let Some(rest) = line.strip_prefix("author ") {
                author = Some(parse_sig(rest)?);
            } else if let Some(rest) = line.strip_prefix("committer ") {
                committer = Some(parse_sig(rest)?);
            } else if committer.is_some() {
                extra_headers.extend_from_slice(line.as_bytes());
                extra_headers.push(b'\n');
            }
        }
        Ok(CommitInfo {
            tree: tree.ok_or_else(|| StoreError::Other("commit missing tree".into()))?,
            parents,
            author: author.ok_or_else(|| StoreError::Other("commit missing author".into()))?,
            committer: committer
                .ok_or_else(|| StoreError::Other("commit missing committer".into()))?,
            extra_headers,
            message,
        })
    }

    fn write_blob(&mut self, bytes: &[u8]) -> Result<Oid, StoreError> {
        let id: Sha1Oid = self
            .store
            .post(ObjectKind::Blob, bytes)
            .map_err(|e| map_ro_err(None, e))?;
        Ok(from_sha1(id))
    }

    fn write_tree(&mut self, entries: &[TreeEntry]) -> Result<Oid, StoreError> {
        let mut sorted = entries.to_vec();
        sorted.sort_by(|a, b| Self::git_sort_key(a).cmp(&Self::git_sort_key(b)));
        let mut raw = Vec::with_capacity(sorted.len() * 36);
        for ent in &sorted {
            let id = to_sha1(&ent.oid)?;
            raw.extend_from_slice(ent.mode.octal().as_bytes());
            raw.push(b' ');
            raw.extend_from_slice(ent.name.as_bytes());
            raw.push(0);
            raw.extend_from_slice(&id.0);
        }
        let tree_id: Sha1Oid = self
            .store
            .post(ObjectKind::Tree, &raw)
            .map_err(|e| map_ro_err(None, e))?;
        Ok(from_sha1(tree_id))
    }

    fn write_commit(&mut self, commit: &CommitInfo) -> Result<Oid, StoreError> {
        let mut raw = Vec::new();
        raw.extend_from_slice(format!("tree {}\n", commit.tree).as_bytes());
        for p in &commit.parents {
            raw.extend_from_slice(format!("parent {p}\n").as_bytes());
        }
        raw.extend_from_slice(format!("author {}\n", format_sig(&commit.author)).as_bytes());
        raw.extend_from_slice(format!("committer {}\n", format_sig(&commit.committer)).as_bytes());
        raw.extend_from_slice(&commit.extra_headers);
        raw.push(b'\n');
        raw.extend_from_slice(&commit.message);
        let id: Sha1Oid = self
            .store
            .post(ObjectKind::Commit, &raw)
            .map_err(|e| map_ro_err(None, e))?;
        Ok(from_sha1(id))
    }
}

impl CodeOps for RoCaosSessionStore {
    fn is_ancestor(&self, ancestor: &Oid, descendant: &Oid) -> Result<bool, String> {
        if ancestor == descendant {
            return Ok(true);
        }
        let mut seen = HashSet::new();
        let mut stack = vec![descendant.clone()];
        while let Some(cur) = stack.pop() {
            if !seen.insert(cur.clone()) {
                continue;
            }
            if &cur == ancestor {
                return Ok(true);
            }
            let info = self.read_commit(&cur).map_err(|e| e.to_string())?;
            for p in info.parents {
                stack.push(p);
            }
        }
        Ok(false)
    }

    fn tree_of(&self, commit: &Oid) -> Result<Oid, String> {
        Ok(self.read_commit(commit).map_err(|e| e.to_string())?.tree)
    }

    fn merge(&mut self, base: &Oid, ours: &Oid, theirs: &Oid) -> Result<MergeOutcome, String> {
        let w_base = self.ensure_workspace_for_commit(base)?;
        let w_ours = self.ensure_workspace_for_commit(ours)?;
        let w_theirs = self.ensure_workspace_for_commit(theirs)?;
        let dst_id = format!("__merged_ws/{}", self.next_merge_id);
        self.next_merge_id += 1;
        match self
            .store
            .workspace_merge_3way(&w_base, &w_ours, &w_theirs, &dst_id)
        {
            Ok(_step_id) => {
                let root: Sha1Oid = self
                    .store
                    .workspace_checkpoint_tree(&dst_id)
                    .map_err(|e| e.to_string())?;
                Ok(MergeOutcome::Merged {
                    tree: from_sha1(root),
                })
            }
            Err(RocaosError::CasConflict) => Ok(MergeOutcome::Conflict {
                paths: vec!["<LtHash1024 workspace 3-way conflict>".into()],
            }),
            Err(other) => Err(other.to_string()),
        }
    }

    fn commit(
        &mut self,
        tree: &Oid,
        parents: &[Oid],
        message: &str,
        signature: &Signature,
    ) -> Result<Oid, String> {
        self.write_commit(&CommitInfo {
            tree: tree.clone(),
            parents: parents.to_vec(),
            author: signature.clone(),
            committer: signature.clone(),
            extra_headers: Vec::new(),
            message: message.as_bytes().to_vec(),
        })
        .map_err(|e| e.to_string())
    }

    fn implementation(&self) -> String {
        "rocaos-lthash1024-3way".to_string()
    }
}
