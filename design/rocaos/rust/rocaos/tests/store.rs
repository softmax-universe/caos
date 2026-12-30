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
