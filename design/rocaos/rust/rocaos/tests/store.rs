use std::{
    fs,
    path::PathBuf,
    sync::atomic::{AtomicBool, AtomicU32, Ordering},
    thread,
};

use rocaos::*;

struct TempDir(PathBuf);

impl TempDir {
    fn new(name: &str) -> Self {
        let dir = std::env::temp_dir().join(format!("rocaos_rs_{name}_{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        Self(dir)
    }
}

impl Drop for TempDir {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn small_segments() -> OpenOptions {
    OpenOptions { max_segment_bytes: 4096, ..Default::default() }
}

/// Incompressible, so that segments fill up.
fn noise(seed: u64) -> Vec<u8> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    (0..700)
        .map(|_| {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x as u8
        })
        .collect()
}

fn commit_body(tree: impl std::fmt::Display) -> Vec<u8> {
    format!("tree {tree}\nauthor a <a@b> 1 +0000\ncommitter a <a@b> 1 +0000\n\nm\n").into_bytes()
}

#[test]
fn git_ids_parse_and_round_trip() {
    let tmp = TempDir::new("ids");
    let store = Store::open(&tmp.0).unwrap();
    let a: Sha1Oid = store.post(ObjectKind::Blob, b"hello\n").unwrap();
    let b: Sha256Oid = store.post(ObjectKind::Blob, b"hello\n").unwrap();
    assert_eq!(a.to_string(), "ce013625030ba8dba906f756967f9e9ca394464a");
    assert_eq!(b.to_string(), "2cf8d83d9ee29543b34a87727421fdecb7e3f3a183d337639025de576db9ebb4");
    assert_eq!(a, a.to_string().parse().unwrap());
    assert!("ce01".parse::<Sha1Oid>().is_err());
    assert!("+".repeat(40).parse::<Sha1Oid>().is_err());

    let reader = store.reader().unwrap();
    let object = reader.get(&a).unwrap();
    assert_eq!((object.kind, object.body()), (ObjectKind::Blob, &b"hello\n"[..]));
    assert_eq!(object.raw(), b"blob 6\0hello\n");
    assert_eq!(store.get(&b).unwrap(), reader.get(&b).unwrap());
    let absent = Sha1Oid([7; 20]);
    assert_eq!(store.head(&absent).unwrap(), HeadStatus::Missing);
    assert_eq!(reader.head(&absent).unwrap(), HeadStatus::Missing);
    assert_eq!(reader.get(&absent), Err(RocaosError::NotFound));
}

#[test]
fn closure_refs_checkpoints_and_reopen() {
    let tmp = TempDir::new("refs");
    let store = Store::open(&tmp.0).unwrap();
    let bad: Result<Sha1Oid> = store.post(ObjectKind::Commit, &commit_body(Sha1Oid([1; 20])));
    assert!(matches!(bad, Err(RocaosError::Closure(_))), "{bad:?}");

    let blob: Sha1Oid = store.post(ObjectKind::Blob, b"leaf").unwrap();
    let leaf = TreeLeaf { path: "dir/file", mode: "100644", oid: blob };
    let tree = store.checkpoint_tree(&[leaf]).unwrap();
    let commit: Sha1Oid = store.post(ObjectKind::Commit, &commit_body(tree)).unwrap();

    store.cas_ref("refs/heads/main", &commit, Expect::Absent).unwrap();
    assert_eq!(
        store.cas_ref("refs/heads/main", &blob, Expect::Absent),
        Err(RocaosError::CasConflict)
    );
    assert_eq!(
        store.cas_ref("refs/heads/main", &blob, Expect::Current(blob)),
        Err(RocaosError::CasConflict)
    );
    store.cas_ref("refs/heads/main", &commit, Expect::Current(commit)).unwrap();
    assert_eq!(store.get_ref("refs/heads/main").unwrap(), Some(commit));
    assert_eq!(store.get_ref::<Sha256Oid>("refs/heads/main").unwrap(), None);
    store.close(true).unwrap();

    let store = Store::open(&tmp.0).unwrap();
    assert!(store.recovery_info().unwrap().used_index_snapshot);
    let reader = store.reader().unwrap();
    assert_eq!(reader.get(&tree).unwrap().kind, ObjectKind::Tree);
    assert_eq!(reader.get(&commit).unwrap().kind, ObjectKind::Commit);
    store.delete_ref("refs/heads/main", Some(&commit)).unwrap();
    assert_eq!(store.get_ref::<Sha1Oid>("refs/heads/main").unwrap(), None);
}

#[test]
fn two_stage_gc_revives_and_reclaims() {
    let tmp = TempDir::new("gc");
    let store = Store::open(&tmp.0).unwrap();
    let revived: Sha256Oid = store.post(ObjectKind::Blob, b"revive me").unwrap();
    let dropped: Sha256Oid = store.post(ObjectKind::Blob, b"drop me").unwrap();
    assert_eq!(store.gc_stage1().unwrap(), 2);
    assert_eq!(store.peek(&dropped).unwrap(), HeadStatus::Tombstoned);
    assert_eq!(store.get(&dropped), Err(RocaosError::NotFound));
    let _: Sha256Oid = store.post(ObjectKind::Blob, b"revive me").unwrap();
    store.cas_ref("refs/keep", &revived, Expect::Any).unwrap();
    for _ in 0..3 {
        store.advance_epoch().unwrap();
    }
    assert_eq!(store.gc_stage2().unwrap(), 1);
    assert_eq!(store.head(&revived).unwrap(), HeadStatus::Live);
    assert_eq!(store.head(&dropped).unwrap(), HeadStatus::Missing);
}

/// One writer and one reader thread (the host caps us at two).
#[test]
fn reader_survives_concurrent_gc_and_compaction() {
    let tmp = TempDir::new("concurrent");
    let store = small_segments().open(&tmp.0).unwrap();
    let mut objects = Vec::new();
    for i in 0..48u64 {
        let id: Sha1Oid = store.post(ObjectKind::Blob, &noise(i)).unwrap();
        if i % 4 == 0 {
            store.cas_ref(&format!("refs/keep/{i}"), &id, Expect::Absent).unwrap();
        }
        objects.push((id, noise(i)));
    }
    let reader = store.reader().unwrap();
    let done = AtomicBool::new(false);
    let passes = AtomicU32::new(0);
    thread::scope(|scope| {
        scope.spawn(|| loop {
            let last = done.load(Ordering::SeqCst);
            for (id, body) in &objects {
                assert_eq!(reader.get(id).unwrap().body(), body);
            }
            passes.fetch_add(1, Ordering::SeqCst);
            if last {
                break;
            }
        });
        for i in 100..140u64 {
            let _: Sha1Oid = store.post(ObjectKind::Blob, &noise(i)).unwrap();
        }
        store.gc_stage1().unwrap();
        for _ in 0..3 {
            store.advance_epoch().unwrap();
        }
        assert!(store.gc_stage2().unwrap() >= 36);
        assert!(store.compact_segments(0.9).unwrap().segments_compacted > 0);
        done.store(true, Ordering::SeqCst);
    });
    assert!(passes.load(Ordering::SeqCst) >= 1);
    let fresh = store.reader().unwrap();
    assert_eq!(fresh.head(&objects[1].0).unwrap(), HeadStatus::Missing);
    assert_eq!(fresh.get(&objects[0].0).unwrap().body(), objects[0].1);
    store.apply_touches(&reader).unwrap();
    drop(store);
    thread::spawn(move || assert_eq!(reader.get(&objects[1].0).unwrap().body(), objects[1].1))
        .join()
        .unwrap();
}

#[test]
fn damage_is_corruption_not_absence() {
    let tmp = TempDir::new("corrupt");
    let store = Store::open(&tmp.0).unwrap();
    let id: Sha1Oid = store.post(ObjectKind::Blob, &noise(5)).unwrap();
    let reader = store.reader().unwrap();
    let slab = tmp.0.join("pack_delta.000001.slab");
    let mut bytes = fs::read(&slab).unwrap();
    let last = bytes.len() - 1;
    bytes[last] ^= 1;
    fs::write(&slab, &bytes).unwrap();
    for result in [reader.get(&id), store.reader().unwrap().get(&id)] {
        assert!(matches!(result, Err(RocaosError::Corruption(ref m)) if !m.is_empty()), "{result:?}");
    }
}

#[test]
fn workspaces_mounts_3way_merge_checkpoint_and_rateless_iblt() {
    let tmp = TempDir::new("lthash_ws");
    let store = Store::open(&tmp.0).unwrap();

    let b1: Sha256Oid = store.post(ObjectKind::Blob, b"dataset-shard-0\n").unwrap();
    let b2: Sha256Oid = store.post(ObjectKind::Blob, b"root-config\n").unwrap();
    let b3: Sha256Oid = store.post(ObjectKind::Blob, b"branch-b-feature\n").unwrap();
    let b4: Sha256Oid = store.post(ObjectKind::Blob, b"conflict-edit\n").unwrap();

    store.create_workspace::<Sha256Oid>("dataset").unwrap();
    store.workspace_put_leaf("dataset", "train/s0.bin", "100644", &b1).unwrap();
    let ds_step0 = store.workspace_step_id("dataset").unwrap();

    store.create_workspace::<Sha256Oid>("base").unwrap();
    store.workspace_put_leaf("base", "config.toml", "100644", &b2).unwrap();
    store.workspace_mount("base", "inputs/data", "dataset").unwrap();

    // COW isolation when mounted child mutates later
    store.workspace_put_leaf("dataset", "train/s1.bin", "100644", &b2).unwrap();
    assert_ne!(store.workspace_step_id("dataset").unwrap(), ds_step0);

    // Disjoint 3-way merge commutativity
    let base_step = store.workspace_step_id("base").unwrap();
    assert_eq!(store.workspace_merge_3way("base", "base", "base", "branch_a").unwrap(), base_step);
    assert_eq!(store.workspace_merge_3way("base", "base", "base", "branch_b").unwrap(), base_step);

    store.workspace_move_mount("branch_a", "inputs/data", "cached/data").unwrap();
    store.workspace_put_leaf("branch_b", "src/lib.rs", "100644", &b3).unwrap();

    let merged_ab = store.workspace_merge_3way("base", "branch_a", "branch_b", "merged_ab").unwrap();
    let merged_ba = store.workspace_merge_3way("base", "branch_b", "branch_a", "merged_ba").unwrap();
    assert_eq!(merged_ab, merged_ba);

    // In-place 3-way merge regressions (dst aliasing branch_a, branch_b, and base)
    store.workspace_merge_3way("base", "branch_a", "branch_a", "ip_main").unwrap();
    assert_eq!(
        store.workspace_merge_3way("base", "ip_main", "branch_b", "ip_main").unwrap(),
        merged_ab
    );
    store.workspace_merge_3way("base", "branch_b", "branch_b", "ip_feat").unwrap();
    assert_eq!(
        store.workspace_merge_3way("base", "branch_a", "ip_feat", "ip_feat").unwrap(),
        merged_ab
    );
    store.workspace_merge_3way("base", "base", "base", "ip_base").unwrap();
    assert_eq!(
        store.workspace_merge_3way("ip_base", "branch_a", "branch_b", "ip_base").unwrap(),
        merged_ab
    );

    // Colliding 3-way merge returns CasConflict
    store.workspace_put_leaf("branch_a", "src/lib.rs", "100644", &b4).unwrap();
    assert_eq!(
        store.workspace_merge_3way("base", "branch_a", "branch_b", "conflict_out"),
        Err(RocaosError::CasConflict)
    );

    // Pre-WAL namespace mismatch check on workspace_checkpoint_tree
    let wal_path = tmp.0.join("handles.000001.wal");
    let wal_len_before = fs::metadata(&wal_path).unwrap().len();
    assert!(matches!(
        store.workspace_checkpoint_tree::<Sha1Oid>("merged_ab"),
        Err(RocaosError::InvalidArgument(_))
    ));
    assert_eq!(fs::metadata(&wal_path).unwrap().len(), wal_len_before);

    // Spliced Git tree checkpoint readable through concurrent snapshot Reader
    let tree_root: Sha256Oid = store.workspace_checkpoint_tree("merged_ab").unwrap();
    let reader = store.reader().unwrap();
    assert_eq!(reader.get(&tree_root).unwrap().kind, ObjectKind::Tree);

    // 1-RTT Rateless IBLT sync from merged_ab -> sync_peer + 0-byte & Byzantine corruption refusal
    assert_eq!(store.workspace_merge_3way("base", "base", "base", "sync_peer").unwrap(), base_step);
    assert!(matches!(
        store.workspace_iblt_reconcile("sync_peer", &[], true),
        Err(RocaosError::Corruption(_))
    ));
    let mut sketch = store.workspace_iblt_encode("merged_ab", 24).unwrap();

    // Tampered sketch byte -> RocaosError::Corruption with zero local mutation
    sketch[16] ^= 0x80;
    let bad = store.workspace_iblt_reconcile("sync_peer", &sketch, true);
    assert!(matches!(bad, Err(RocaosError::Corruption(_))), "{bad:?}");
    assert_eq!(store.workspace_step_id("sync_peer").unwrap(), base_step);

    sketch[16] ^= 0x80;
    let outcome = store.workspace_iblt_reconcile("sync_peer", &sketch, true).unwrap();
    assert_eq!(outcome, ReconcileOutcome { added_count: 2, removed_count: 1 });
    assert_eq!(store.workspace_step_id("sync_peer").unwrap(), merged_ab);

    // Persist RIS1 v5 index.snap and verify reopen
    store.close(true).unwrap();
    let reopened = Store::open(&tmp.0).unwrap();
    assert!(reopened.recovery_info().unwrap().used_index_snapshot);
    assert_eq!(reopened.workspace_step_id("sync_peer").unwrap(), merged_ab);
    reopened.workspace_unmount("sync_peer", "cached/data").unwrap();
    reopened.workspace_delete_leaf("sync_peer", "src/lib.rs").unwrap();
}

#[test]
fn write_batches_are_atomic_and_abort_on_drop() {
    let tmp = TempDir::new("batch");
    let mut store = Store::open(&tmp.0).unwrap();
    let blob: Sha1Oid = {
        // The id of the blob, learned without storing it.
        let mut batch = store.begin_batch().unwrap();
        batch.post(ObjectKind::Blob, b"batched").unwrap()
    };
    assert_eq!(store.head(&blob).unwrap(), HeadStatus::Missing);
    let mut tree = b"100644 f\0".to_vec();
    tree.extend_from_slice(&blob.0);

    let mut batch = store.begin_batch().unwrap();
    let _: Sha1Oid = batch.post(ObjectKind::Tree, &tree).unwrap();
    assert!(matches!(batch.commit(), Err(RocaosError::Closure(_))));

    let before = store.reader().unwrap();
    let mut batch = store.begin_batch().unwrap();
    let root: Sha1Oid = batch.post(ObjectKind::Tree, &tree).unwrap();
    batch.post::<Sha1Oid>(ObjectKind::Blob, b"batched").unwrap();
    assert_eq!(batch.reader().unwrap().head(&root).unwrap(), HeadStatus::Missing);
    batch.commit().unwrap();
    assert_eq!(before.head(&root).unwrap(), HeadStatus::Missing);
    assert_eq!(store.get(&blob).unwrap().body(), b"batched");
    assert_eq!(store.head(&root).unwrap(), HeadStatus::Live);

    // A leaked batch is aborted by the next call, so that later posts are not lost in it.
    std::mem::forget(store.begin_batch().unwrap());
    let later: Sha1Oid = store.post(ObjectKind::Blob, b"after a leak").unwrap();
    assert_eq!(store.head(&later).unwrap(), HeadStatus::Live);
}

#[test]
fn git_packs_are_ingested_atomically() {
    use std::process::{Command, Stdio};
    let tmp = TempDir::new("pack");
    for (format, dir) in [("sha1", "one"), ("sha256", "two")] {
        let repo = tmp.0.join(dir);
        fs::create_dir_all(&repo).unwrap();
        let git = |args: &[&str]| {
            let out = Command::new("git")
                .arg("-C")
                .arg(&repo)
                .args(["-c", "user.name=t", "-c", "user.email=t@t"])
                .args(args)
                .stdin(Stdio::null())
                .output()
                .unwrap();
            assert!(out.status.success(), "{args:?}");
            out.stdout
        };
        git(&["init", "-q", &format!("--object-format={format}")]);
        fs::write(repo.join("file"), b"packed\n").unwrap();
        git(&["add", "file"]);
        git(&["commit", "-q", "-m", "m"]);
        let pack = git(&["pack-objects", "-q", "--all", "--revs", "--stdout"]);
        let store = Store::open(tmp.0.join(format!("store-{dir}"))).unwrap();
        let ingest = |p: &[u8]| match format {
            "sha1" => store.ingest_pack_sha1(p),
            _ => store.ingest_pack_sha256(p),
        };
        let cut = ingest(&pack[..pack.len() - 1]);
        assert!(matches!(cut, Err(RocaosError::Corruption(_))), "{cut:?}");
        assert_eq!(ingest(&pack).unwrap(), PackIngest { object_count: 3, tag_count: 0 });
    }
}

#[test]
fn batches_move_refs_atomically_and_readers_diagnose() {
    let tmp = TempDir::new("batch-refs");
    let mut store = Store::open(&tmp.0).unwrap();
    let old: Sha256Oid = store.post(ObjectKind::Blob, b"old").unwrap();
    store.cas_ref("refs/heads/main", &old, Expect::Absent).unwrap();
    let before = store.reader().unwrap();

    let mut batch = store.begin_batch().unwrap();
    let new: Sha256Oid = batch.post(ObjectKind::Blob, b"new").unwrap();
    batch.cas_ref("refs/heads/main", &new, Expect::Absent).unwrap();
    assert_eq!(batch.commit(), Err(RocaosError::CasConflict));
    assert_eq!(store.peek(&new).unwrap(), HeadStatus::Missing);

    let mut batch = store.begin_batch().unwrap();
    let new: Sha256Oid = batch.post(ObjectKind::Blob, b"new").unwrap();
    let short: Sha1Oid = batch.post(ObjectKind::Blob, b"new").unwrap();
    batch.cas_ref("refs/heads/main", &new, Expect::Current(old)).unwrap();
    batch.cas_ref("refs/heads/main", &short, Expect::Absent).unwrap();
    batch.delete_ref::<Sha256Oid>("refs/heads/none", None).unwrap();
    assert_eq!(batch.commit(), Err(RocaosError::NotFound));

    let mut batch = store.begin_batch().unwrap();
    let new: Sha256Oid = batch.post(ObjectKind::Blob, b"new").unwrap();
    let short: Sha1Oid = batch.post(ObjectKind::Blob, b"new").unwrap();
    batch.cas_ref("refs/heads/main", &new, Expect::Current(old)).unwrap();
    batch.cas_ref("refs/heads/main", &short, Expect::Absent).unwrap();
    batch.commit().unwrap();

    assert_eq!(before.get_ref("refs/heads/main").unwrap(), Some(old));
    assert_eq!(before.get_ref::<Sha1Oid>("refs/heads/main").unwrap(), None);
    let after = store.reader().unwrap();
    let main = |target| RefEntry { name: "refs/heads/main".into(), target };
    assert_eq!(
        after.list_refs().unwrap(),
        [main(RefTarget::Sha1(short)), main(RefTarget::Sha256(new))]
    );

    let report = after.doctor(true).unwrap();
    assert!(report.healthy, "{:?}", report.errors);
    assert_eq!((report.live_objects, report.would_tombstone), (3, 1));
    assert!(report.scrub.unwrap().is_clean());
    assert!(after.doctor(false).unwrap().scrub.is_none());
    assert_eq!(before.doctor(false).unwrap().live_objects, 1);

    let mut batch = store.begin_batch().unwrap();
    batch.delete_ref("refs/heads/main", Some(&new)).unwrap();
    batch.commit().unwrap();
    assert_eq!(store.get_ref::<Sha256Oid>("refs/heads/main").unwrap(), None);
}
