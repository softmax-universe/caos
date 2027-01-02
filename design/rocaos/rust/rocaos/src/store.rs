use std::{
    ffi::{c_char, CStr, CString},
    os::unix::ffi::OsStrExt,
    path::Path,
    ptr::{self, NonNull},
    sync::{
        atomic::{AtomicBool, Ordering},
        Arc, Mutex, MutexGuard, PoisonError,
    },
};

use rocaos_sys as sys;

use crate::*;

/// Read side of an object store, served by both [`Store`] and [`Reader`].
pub trait ObjectRead<I: ObjectId> {
    fn head(&self, id: &I) -> Result<HeadStatus>;
    /// [`RocaosError::NotFound`] unless live.
    fn get(&self, id: &I) -> Result<Object>;
}

/// `POST` / `HEAD` / `GET` of a writable store.
pub trait ObjectStore<I: ObjectId>: ObjectRead<I> {
    fn post(&self, kind: ObjectKind, body: &[u8]) -> Result<I>;
}

#[derive(Clone, Copy, Debug)]
pub struct OpenOptions {
    /// GC grace window in epochs.
    pub grace_epochs: u32,
    /// Slab segment cap; `0` is the 256 MiB default.
    pub max_segment_bytes: u64,
    /// `fsync` on every write. Without it, call [`Store::sync`].
    pub sync_every_commit: bool,
    /// WAL segment cap; `0` is the 64 MiB default, smaller values are raised to 4 KiB.
    pub max_wal_segment_bytes: u64,
}

impl Default for OpenOptions {
    fn default() -> Self {
        Self {
            grace_epochs: 2,
            max_segment_bytes: 0,
            sync_every_commit: true,
            max_wal_segment_bytes: 0,
        }
    }
}

impl OpenOptions {
    pub fn open(self, dir: impl AsRef<Path>) -> Result<Store> {
        let dir = cstring(dir.as_ref().as_os_str().as_bytes())?;
        let mut raw = ptr::null_mut();
        let rc = unsafe {
            sys::rocaos_open(
                dir.as_ptr(),
                i32::try_from(self.grace_epochs).unwrap_or(i32::MAX),
                i64::try_from(self.max_segment_bytes).unwrap_or(i64::MAX),
                self.sync_every_commit.into(),
                &mut raw,
            )
        };
        check(rc, last_error)?;
        let raw = NonNull::new(raw).ok_or_else(|| RocaosError::Io("no store handle".into()))?;
        let store = Store { raw: Mutex::new(Raw(raw)), batch_open: AtomicBool::new(false) };
        let wal_cap = i64::try_from(self.max_wal_segment_bytes).unwrap_or(i64::MAX);
        store.call(|s| unsafe { sys::rocaos_set_max_wal_segment_bytes(s, wal_cap) })?;
        Ok(store)
    }
}

struct Raw(NonNull<sys::rocaos_store_t>);

// SAFETY: the engine has no thread affinity (atomic ARC, `malloc`, per-thread error buffer); the
// mutex around `Raw` provides the single-writer serialization the header requires.
unsafe impl Send for Raw {}

/// The single writer of a store directory. Dropping it closes without writing `index.snap`.
pub struct Store {
    raw: Mutex<Raw>,
    /// Set while a [`WriteBatch`] is open. Seen through `&self` it means the batch was leaked.
    batch_open: AtomicBool,
}

impl Store {
    pub fn open(dir: impl AsRef<Path>) -> Result<Self> {
        OpenOptions::default().open(dir)
    }

    fn lock(&self) -> MutexGuard<'_, Raw> {
        // A panic cannot happen inside a C call, so a poisoned lock guards a consistent store.
        self.raw.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs one C call under the lock and reads its error before releasing it.
    fn call(&self, f: impl FnOnce(*mut sys::rocaos_store_t) -> i32) -> Result<i32> {
        let raw = self.lock();
        if self.batch_open.swap(false, Ordering::Relaxed) {
            // A `WriteBatch` borrows the store exclusively, so this one was `mem::forget`ed:
            // abort it rather than letting later posts be staged and lost.
            unsafe { sys::rocaos_abort_batch(raw.0.as_ptr()) };
        }
        check(f(raw.0.as_ptr()), last_error)
    }

    /// Starts an atomic write batch: posts through it become visible and durable together at
    /// [`WriteBatch::commit`]; dropping it discards them. The exclusive borrow keeps every other
    /// writer of this store out until then. Readers opened before, or with
    /// [`WriteBatch::reader`], see none of the batch.
    pub fn begin_batch(&mut self) -> Result<WriteBatch<'_>> {
        self.call(|s| unsafe { sys::rocaos_begin_batch(s) })?;
        self.batch_open.store(true, Ordering::Relaxed);
        Ok(WriteBatch { store: self, open: true })
    }

    /// Stores every object of a SHA-1 Git Pack v2 stream (thin packs included) atomically: on an
    /// error nothing is stored, except [`RocaosError::PostCommit`] and [`RocaosError::Poisoned`]
    /// (see [`WriteBatch::commit`]). No ref is moved; annotated tags are stored as blobs.
    pub fn ingest_pack_sha1(&self, pack: &[u8]) -> Result<PackIngest> {
        self.ingest_pack(pack, sys::rocaos_ingest_pack_sha1)
    }

    /// [`Store::ingest_pack_sha1`] for a SHA-256 pack.
    pub fn ingest_pack_sha256(&self, pack: &[u8]) -> Result<PackIngest> {
        self.ingest_pack(pack, sys::rocaos_ingest_pack_sha256)
    }

    fn ingest_pack(&self, pack: &[u8], ingest: IngestFn) -> Result<PackIngest> {
        let mut info = sys::rocaos_pack_ingest_info_t { object_count: 0, tag_count: 0 };
        self.call(|s| unsafe { ingest(s, pack.as_ptr(), pack.len(), &mut info) })?;
        Ok(PackIngest { object_count: info.object_count as u32, tag_count: info.tag_count as u32 })
    }

    /// Closes, optionally writing `index.snap` for a fast reopen.
    pub fn close(self, write_snapshot: bool) -> Result<()> {
        let raw = self.raw.into_inner().unwrap_or_else(PoisonError::into_inner);
        let raw = std::mem::ManuallyDrop::new(raw); // closed here, not by `Drop`
        let rc = unsafe { sys::rocaos_close(raw.0.as_ptr(), write_snapshot.into()) };
        check(rc, last_error).map(drop)
    }

    /// `POST /object` from already framed `<type> <size>\0<content>` bytes.
    pub fn post_raw<I: ObjectId>(&self, raw_object: &[u8]) -> Result<I> {
        let mut hex = [0 as c_char; 65];
        self.call(|s| unsafe {
            (I::ABI.post)(s, raw_object.as_ptr(), raw_object.len(), hex.as_mut_ptr())
        })?;
        parse_hex(&hex)
    }

    /// `HEAD` that does not refresh `P3` retention, unlike [`ObjectRead::head`].
    pub fn peek<I: ObjectId>(&self, id: &I) -> Result<HeadStatus> {
        let hex = hex_cstring(id)?;
        self.call(|s| unsafe { (I::ABI.head)(s, hex.as_ptr(), 0) }).map(head_status)
    }

    pub fn cas_ref<I: ObjectId>(&self, name: &str, target: &I, expect: Expect<I>) -> Result<()> {
        let name = cstring(name.as_bytes())?;
        let target = hex_cstring(target)?;
        let old = expected_cstring(expect)?;
        let old = old.as_ref().map_or(ptr::null(), |o| o.as_ptr());
        self.call(|s| unsafe { (I::ABI.cas_ref)(s, name.as_ptr(), target.as_ptr(), old) })
            .map(drop)
    }

    pub fn delete_ref<I: ObjectId>(&self, name: &str, expected: Option<&I>) -> Result<()> {
        let name = cstring(name.as_bytes())?;
        let old = expected.map(hex_cstring).transpose()?;
        let old = old.as_ref().map_or(ptr::null(), |o| o.as_ptr());
        self.call(|s| unsafe { (I::ABI.delete_ref)(s, name.as_ptr(), old) }).map(drop)
    }

    pub fn get_ref<I: ObjectId>(&self, name: &str) -> Result<Option<I>> {
        let name = cstring(name.as_bytes())?;
        let mut hex = [0 as c_char; 65];
        match self.call(|s| unsafe { (I::ABI.get_ref)(s, name.as_ptr(), hex.as_mut_ptr()) }) {
            Ok(_) => parse_hex(&hex).map(Some),
            Err(RocaosError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Publishes a tree-free checkpoint and returns the root tree id.
    pub fn checkpoint_tree<I: ObjectId>(&self, leaves: &[TreeLeaf<'_, I>]) -> Result<I> {
        let strings = leaves
            .iter()
            .map(|l| {
                Ok([cstring(l.path.as_bytes())?, cstring(l.mode.as_bytes())?, hex_cstring(&l.oid)?])
            })
            .collect::<Result<Vec<_>>>()?;
        let raw: Vec<_> = strings
            .iter()
            .map(|[path, mode, oid]| sys::rocaos_tree_leaf_t {
                path: path.as_ptr(),
                mode: mode.as_ptr(),
                oid_hex: oid.as_ptr(),
            })
            .collect();
        let mut hex = [0 as c_char; 65];
        self.call(|s| unsafe {
            sys::rocaos_checkpoint_tree(s, I::ABI.sha1, raw.as_ptr(), raw.len(), hex.as_mut_ptr())
        })?;
        parse_hex(&hex)
    }

    /// Arms one post-commit failure point of the next batch commit (`FaultPoint` of the engine).
    #[cfg(feature = "fault-injection")]
    pub fn inject_fault(&self, point: i32) -> Result<()> {
        extern "C" {
            fn rocaos_test_inject_fault(store: *mut sys::rocaos_store_t, point: i32) -> i32;
        }
        self.call(|s| unsafe { rocaos_test_inject_fault(s, point) }).map(drop)
    }

    /// Pins a snapshot for lock-free reads. It syncs pending writes and copies the object index
    /// (linear in the object count): share one reader rather than opening one per request.
    pub fn reader(&self) -> Result<Arc<Reader>> {
        let mut out = ptr::null_mut();
        self.call(|s| unsafe { sys::rocaos_reader_open(s, &mut out) })?;
        let raw = NonNull::new(out).ok_or_else(|| RocaosError::Io("no reader handle".into()))?;
        Ok(Arc::new(Reader { raw, torn_tail: false }))
    }

    /// Verifies everything committed so far without blocking the writer: only pinning the
    /// snapshot takes the store lock, the reading does not.
    pub fn scrub_online(&self) -> Result<ScrubReport> {
        self.reader()?.scrub()
    }

    /// Writes `index.snap` and clones the store as of it into `dst`, which must be absent or
    /// empty. Readers go on; writes wait for the clone.
    pub fn hot_backup(&self, dst: impl AsRef<Path>) -> Result<BackupStats> {
        let dst = cstring(dst.as_ref().as_os_str().as_bytes())?;
        // SAFETY: plain integers, for which zero is a value.
        let mut st: sys::rocaos_backup_stats_t = unsafe { std::mem::zeroed() };
        self.call(|s| unsafe { sys::rocaos_hot_backup(s, dst.as_ptr(), &mut st) })?;
        Ok(BackupStats {
            files_linked: st.files_linked,
            files_copied: st.files_copied,
            bytes_linked: st.bytes_linked,
            bytes_copied: st.bytes_copied,
            active_segment_id: st.active_seg_id,
            active_segment_bytes: st.active_seg_bytes,
            cells_count: st.cells_count,
        })
    }

    /// Records the reader's `HEAD`/`GET` traffic as `P3` touches.
    pub fn apply_touches(&self, reader: &Reader) -> Result<()> {
        self.call(|s| unsafe { sys::rocaos_reader_apply_touches(s, reader.raw.as_ptr()) })
            .map(drop)
    }

    pub fn sync(&self) -> Result<()> {
        self.call(|s| unsafe { sys::rocaos_sync(s) }).map(drop)
    }

    pub fn write_snapshot(&self) -> Result<()> {
        self.call(|s| unsafe { sys::rocaos_write_snapshot(s) }).map(drop)
    }

    /// Bounds the commit history that GC keeps behind `refs/heads/*` and `refs/cogora/*` to
    /// `max_parent_depth` parent edges; `0` is unlimited. Persisted in the store.
    pub fn set_commit_horizon(&self, max_parent_depth: u32) -> Result<()> {
        let depth = i32::try_from(max_parent_depth).unwrap_or(i32::MAX);
        self.call(|s| unsafe { sys::rocaos_set_commit_horizon(s, depth) }).map(drop)
    }

    /// The horizon (`0` = unlimited) and whether history may be shallow, which is so once any
    /// horizon was set.
    pub fn commit_horizon(&self) -> Result<(u32, bool)> {
        let (mut depth, mut shallow) = (0, 0);
        self.call(|s| unsafe { sys::rocaos_get_commit_horizon(s, &mut depth, &mut shallow) })?;
        Ok((depth as u32, shallow != 0))
    }

    pub fn advance_epoch(&self) -> Result<()> {
        self.call(|s| unsafe { sys::rocaos_advance_epoch(s) }).map(drop)
    }

    /// Stage 1: tombstones unreachable objects and returns their count.
    pub fn gc_stage1(&self) -> Result<u32> {
        let mut n = 0;
        self.call(|s| unsafe { sys::rocaos_gc_stage1(s, &mut n) })?;
        Ok(n as u32)
    }

    /// Stage 2: reclaims tombstones past the grace window and returns their count.
    pub fn gc_stage2(&self) -> Result<u32> {
        let mut n = 0;
        self.call(|s| unsafe { sys::rocaos_gc_stage2(s, &mut n) })?;
        Ok(n as u32)
    }

    pub fn compact_segments(&self, max_live_ratio: f64) -> Result<CompactionStats> {
        let mut st = sys::rocaos_compaction_stats_t {
            segments_evaluated: 0,
            segments_compacted: 0,
            records_evacuated: 0,
            bytes_copied_forward: 0,
            bytes_reclaimed_on_disk: 0,
        };
        self.call(|s| unsafe { sys::rocaos_compact_segments(s, max_live_ratio, &mut st) })?;
        Ok(CompactionStats {
            segments_evaluated: st.segments_evaluated as u32,
            segments_compacted: st.segments_compacted as u32,
            records_evacuated: st.records_evacuated as u32,
            bytes_copied_forward: st.bytes_copied_forward,
            bytes_reclaimed_on_disk: st.bytes_reclaimed_on_disk,
        })
    }

    pub fn recovery_info(&self) -> Result<RecoveryInfo> {
        let mut i = sys::rocaos_recovery_info_t {
            had_truncation: 0,
            used_index_snapshot: 0,
            snapshot_fallback_used: 0,
            active_seg_id: 0,
            active_segment_count: 0,
            wal_records_replayed: 0,
        };
        self.call(|s| unsafe { sys::rocaos_get_recovery_info(s, &mut i) })?;
        Ok(RecoveryInfo {
            had_truncation: i.had_truncation != 0,
            used_index_snapshot: i.used_index_snapshot != 0,
            snapshot_fallback_used: i.snapshot_fallback_used != 0,
            active_segment_id: i.active_seg_id,
            active_segment_count: i.active_segment_count as u32,
            wal_records_replayed: i.wal_records_replayed as u32,
        })
    }

    /// Creates or opens an `LtHash1024` workspace in object-id namespace `I`.
    pub fn create_workspace<I: ObjectId>(&self, workspace_id: &str) -> Result<()> {
        let wid = cstring(workspace_id.as_bytes())?;
        self.call(|s| unsafe { sys::rocaos_workspace_create(s, wid.as_ptr(), I::ABI.sha1) })
            .map(drop)
    }

    /// Inserts or updates a canonical relative Git path (`100644`/`100755`/`120000`/`160000`).
    pub fn workspace_put_leaf<I: ObjectId>(
        &self,
        workspace_id: &str,
        path: &str,
        mode: &str,
        oid: &I,
    ) -> Result<()> {
        let wid = cstring(workspace_id.as_bytes())?;
        let path = cstring(path.as_bytes())?;
        let mode = cstring(mode.as_bytes())?;
        let hex = hex_cstring(oid)?;
        self.call(|s| unsafe {
            sys::rocaos_workspace_put_leaf(
                s,
                wid.as_ptr(),
                path.as_ptr(),
                mode.as_ptr(),
                hex.as_ptr(),
            )
        })
        .map(drop)
    }

    pub fn workspace_delete_leaf(&self, workspace_id: &str, path: &str) -> Result<()> {
        let wid = cstring(workspace_id.as_bytes())?;
        let path = cstring(path.as_bytes())?;
        self.call(|s| unsafe {
            sys::rocaos_workspace_delete_leaf(s, wid.as_ptr(), path.as_ptr())
        })
        .map(drop)
    }

    /// Pins `child_workspace_id` and mounts it under `prefix` inside `parent_workspace_id` in `O(1)`.
    pub fn workspace_mount(
        &self,
        parent_workspace_id: &str,
        prefix: &str,
        child_workspace_id: &str,
    ) -> Result<()> {
        let parent = cstring(parent_workspace_id.as_bytes())?;
        let prefix = cstring(prefix.as_bytes())?;
        let child = cstring(child_workspace_id.as_bytes())?;
        self.call(|s| unsafe {
            sys::rocaos_workspace_mount(s, parent.as_ptr(), prefix.as_ptr(), child.as_ptr())
        })
        .map(drop)
    }

    pub fn workspace_unmount(&self, parent_workspace_id: &str, prefix: &str) -> Result<()> {
        let parent = cstring(parent_workspace_id.as_bytes())?;
        let prefix = cstring(prefix.as_bytes())?;
        self.call(|s| unsafe {
            sys::rocaos_workspace_unmount(s, parent.as_ptr(), prefix.as_ptr())
        })
        .map(drop)
    }

    /// Atomically re-prefixes an active sub-handle mount in `O(1)`.
    pub fn workspace_move_mount(
        &self,
        parent_workspace_id: &str,
        old_prefix: &str,
        new_prefix: &str,
    ) -> Result<()> {
        let parent = cstring(parent_workspace_id.as_bytes())?;
        let old_p = cstring(old_prefix.as_bytes())?;
        let new_p = cstring(new_prefix.as_bytes())?;
        self.call(|s| unsafe {
            sys::rocaos_workspace_move_mount(s, parent.as_ptr(), old_p.as_ptr(), new_p.as_ptr())
        })
        .map(drop)
    }

    /// Returns the 32-byte `SHA-256` `LtHash1024` step commitment id of `workspace_id`.
    pub fn workspace_step_id(&self, workspace_id: &str) -> Result<Sha256Oid> {
        let wid = cstring(workspace_id.as_bytes())?;
        let mut hex = [0 as c_char; 65];
        self.call(|s| unsafe {
            sys::rocaos_workspace_step_id(s, wid.as_ptr(), hex.as_mut_ptr())
        })?;
        parse_hex(&hex)
    }

    /// 3-way workspace merge (`base_id -> branch_a_id`, `base_id -> branch_b_id`) into `dst_id`.
    pub fn workspace_merge_3way(
        &self,
        base_id: &str,
        branch_a_id: &str,
        branch_b_id: &str,
        dst_id: &str,
    ) -> Result<Sha256Oid> {
        let base = cstring(base_id.as_bytes())?;
        let a = cstring(branch_a_id.as_bytes())?;
        let b = cstring(branch_b_id.as_bytes())?;
        let dst = cstring(dst_id.as_bytes())?;
        let mut hex = [0 as c_char; 65];
        self.call(|s| unsafe {
            sys::rocaos_workspace_merge_3way(
                s,
                base.as_ptr(),
                a.as_ptr(),
                b.as_ptr(),
                dst.as_ptr(),
                hex.as_mut_ptr(),
            )
        })?;
        parse_hex(&hex)
    }

    /// Splices direct leaves and mounted sub-handles into canonical hash-consed Git tree recipes.
    pub fn workspace_checkpoint_tree<I: ObjectId>(&self, workspace_id: &str) -> Result<I> {
        let wid = cstring(workspace_id.as_bytes())?;
        let mut hex = [0 as c_char; 65];
        self.call(|s| unsafe {
            sys::rocaos_workspace_checkpoint_tree(
                s,
                I::ABI.sha1,
                wid.as_ptr(),
                hex.as_mut_ptr(),
            )
        })?;
        parse_hex(&hex)
    }

    /// Encodes a `"RIB1"` Rateless IBLT sketch (`bucket_count >= 1`) for `workspace_id`.
    pub fn workspace_iblt_encode(&self, workspace_id: &str, bucket_count: usize) -> Result<Vec<u8>> {
        let wid = cstring(workspace_id.as_bytes())?;
        let raw = self.lock();
        let (mut out, mut len) = (ptr::null_mut(), 0);
        let rc = unsafe {
            sys::rocaos_workspace_iblt_encode(
                raw.0.as_ptr(),
                wid.as_ptr(),
                bucket_count,
                &mut out,
                &mut len,
            )
        };
        check(rc, last_error)?;
        let bytes = unsafe { std::slice::from_raw_parts(out, len) }.to_vec();
        unsafe { sys::rocaos_free_buffer(out.cast()) };
        Ok(bytes)
    }

    /// Reconciles `remote_sketch` against `local_workspace_id` with `LtHash1024` verification.
    pub fn workspace_iblt_reconcile(
        &self,
        local_workspace_id: &str,
        remote_sketch: &[u8],
        apply_to_local: bool,
    ) -> Result<ReconcileOutcome> {
        let wid = cstring(local_workspace_id.as_bytes())?;
        let (mut added, mut removed) = (0i32, 0i32);
        self.call(|s| unsafe {
            sys::rocaos_workspace_iblt_reconcile(
                s,
                wid.as_ptr(),
                remote_sketch.as_ptr(),
                remote_sketch.len(),
                apply_to_local.into(),
                &mut added,
                &mut removed,
            )
        })?;
        Ok(ReconcileOutcome {
            added_count: added as u32,
            removed_count: removed as u32,
        })
    }

    /// Applies a `gitformat-pack(5)` `COPY`/`INSERT` delta against a live stored `base_oid` blob,
    /// persisting the resulting blob into the rolling delta slab and returning its Git blob OID.
    pub fn apply_delta_put<I: ObjectId>(&self, base_oid: &I, delta: &[u8]) -> Result<I> {
        let base = hex_cstring(base_oid)?;
        let mut hex = [0 as c_char; 65];
        self.call(|s| unsafe {
            sys::rocaos_apply_delta_put(
                s,
                I::ABI.sha1,
                base.as_ptr(),
                delta.as_ptr(),
                delta.len(),
                hex.as_mut_ptr(),
            )
        })?;
        parse_hex(&hex)
    }

    /// Exports the reachable closure from `roots` as a canonical Git `.pack` v2 binary
    /// verifiable by `/usr/bin/git index-pack --strict` and `git fsck --full`.
    pub fn export_pack_v2<I: ObjectId>(&self, roots: &[I]) -> Result<Vec<u8>> {
        let hexes: Vec<CString> = roots.iter().map(hex_cstring).collect::<Result<_>>()?;
        let ptrs: Vec<*const c_char> = hexes.iter().map(|h| h.as_ptr()).collect();
        let raw = self.lock();
        let (mut out, mut len) = (ptr::null_mut(), 0);
        let rc = unsafe {
            sys::rocaos_export_pack_v2(
                raw.0.as_ptr(),
                I::ABI.sha1,
                ptrs.as_ptr(),
                ptrs.len(),
                &mut out,
                &mut len,
            )
        };
        check(rc, last_error)?;
        let bytes = unsafe { std::slice::from_raw_parts(out, len) }.to_vec();
        unsafe { sys::rocaos_free_buffer(out.cast()) };
        Ok(bytes)
    }
}

/// Computes `gitformat-pack(5)` `COPY`/`INSERT` delta bytecode transforming `base` -> `target`.
pub fn create_git_delta(base: &[u8], target: &[u8]) -> Result<Vec<u8>> {
    let (mut out, mut len) = (ptr::null_mut(), 0);
    let rc = unsafe {
        sys::rocaos_create_git_delta(
            base.as_ptr(),
            base.len(),
            target.as_ptr(),
            target.len(),
            &mut out,
            &mut len,
        )
    };
    check(rc, last_error)?;
    let bytes = unsafe { std::slice::from_raw_parts(out, len) }.to_vec();
    unsafe { sys::rocaos_free_buffer(out.cast()) };
    Ok(bytes)
}

impl Drop for Raw {
    fn drop(&mut self) {
        unsafe { sys::rocaos_close(self.0.as_ptr(), 0) };
    }
}

impl<I: ObjectId> ObjectRead<I> for Store {
    fn head(&self, id: &I) -> Result<HeadStatus> {
        let hex = hex_cstring(id)?;
        self.call(|s| unsafe { (I::ABI.head)(s, hex.as_ptr(), 1) }).map(head_status)
    }

    fn get(&self, id: &I) -> Result<Object> {
        let hex = hex_cstring(id)?;
        let raw = self.lock();
        read_object(|out, len, kind| {
            let rc = unsafe { (I::ABI.get)(raw.0.as_ptr(), hex.as_ptr(), out, len, kind) };
            check(rc, last_error)
        })
    }
}

impl<I: ObjectId> ObjectStore<I> for Store {
    fn post(&self, kind: ObjectKind, body: &[u8]) -> Result<I> {
        let mut raw = format!("{} {}\0", kind.as_str(), body.len()).into_bytes();
        raw.extend_from_slice(body);
        self.post_raw(&raw)
    }
}

/// A point-in-time view: it sees what existed when [`Store::reader`] ran, and stays usable after
/// later GC, compaction and even after the store is closed.
pub struct Reader {
    raw: NonNull<sys::rocaos_reader_t>,
    torn_tail: bool,
}

// SAFETY: a C reader is immutable apart from atomic touch flags, `head`/`get` may run on any
// thread, and its errors are thread-local. `Drop` has exclusive access.
unsafe impl Send for Reader {}
unsafe impl Sync for Reader {}

impl Reader {
    /// A reader of the store directory `dir`, without a [`Store`]: it takes no lock and writes
    /// nothing, so it opens while another process holds `rocaos.lock` and never stalls that
    /// writer. It sees the committed prefix of the log as found on disk.
    pub fn open_dir(dir: impl AsRef<Path>) -> Result<Arc<Reader>> {
        let dir = cstring(dir.as_ref().as_os_str().as_bytes())?;
        let mut out = ptr::null_mut();
        let mut torn = 0;
        // SAFETY: a NUL-terminated path and two out-pointers.
        let rc = unsafe { sys::rocaos_reader_open_dir(dir.as_ptr(), &mut out, &mut torn) };
        check(rc, last_error)?;
        let raw = NonNull::new(out).ok_or_else(|| RocaosError::Io("no reader handle".into()))?;
        Ok(Arc::new(Reader { raw, torn_tail: torn != 0 }))
    }

    /// Whether [`Reader::open_dir`] left uncommitted trailing bytes out (an append in progress,
    /// or a torn tail). Always `false` for a reader of a [`Store`].
    pub fn torn_tail(&self) -> bool {
        self.torn_tail
    }

    /// The ref as it was at open, consistent with the objects this reader sees.
    pub fn get_ref<I: ObjectId>(&self, name: &str) -> Result<Option<I>> {
        let name = cstring(name.as_bytes())?;
        let mut hex = [0 as c_char; 65];
        let rc = unsafe {
            (I::ABI.reader_get_ref)(self.raw.as_ptr(), name.as_ptr(), hex.as_mut_ptr())
        };
        match check(rc, || self.error()) {
            Ok(_) => parse_hex(&hex).map(Some),
            Err(RocaosError::NotFound) => Ok(None),
            Err(e) => Err(e),
        }
    }

    /// Every ref as it was at open: SHA-1 first, each namespace sorted by name. Names that are
    /// not UTF-8 are listed with replacement characters.
    pub fn list_refs(&self) -> Result<Vec<RefEntry>> {
        // SAFETY: an integer and a null pointer.
        let mut list: sys::rocaos_ref_list_t = unsafe { std::mem::zeroed() };
        let rc = unsafe { sys::rocaos_reader_list_refs(self.raw.as_ptr(), &mut list) };
        check(rc, || self.error())?;
        let found: &[sys::rocaos_ref_t] = if list.refs.is_null() {
            &[]
        } else {
            // SAFETY: `refs` holds `count` entries until it is freed below.
            unsafe { std::slice::from_raw_parts(list.refs, list.count as usize) }
        };
        let refs = found
            .iter()
            .map(|r| {
                // SAFETY: both strings are NUL-terminated by the library.
                let (name, hex) =
                    unsafe { (c_string(r.name), c_string(r.target_hex.as_ptr())) };
                let target = if r.is_sha1 != 0 {
                    RefTarget::Sha1(hex.parse()?)
                } else {
                    RefTarget::Sha256(hex.parse()?)
                };
                Ok(RefEntry { name, target })
            })
            .collect();
        unsafe { sys::rocaos_ref_list_free(&mut list) };
        refs
    }

    /// Diagnoses the store from this snapshot: space use, a GC and compaction dry run and, with
    /// `full_scrub`, a scrub. Takes no lock and writes nothing, so the writer goes on. Damage is
    /// reported in [`DoctorReport::healthy`], not as an error.
    pub fn doctor(&self, full_scrub: bool) -> Result<DoctorReport> {
        // SAFETY: integers and null pointers.
        let mut raw: sys::rocaos_doctor_report_t = unsafe { std::mem::zeroed() };
        let rc = unsafe {
            sys::rocaos_reader_doctor(self.raw.as_ptr(), full_scrub.into(), &mut raw)
        };
        if rc != sys::ROCAOS_ERR_CORRUPTION {
            check(rc, last_error)?;
        }
        // SAFETY: the arrays hold as many entries as counted until the report is freed below.
        let segments = unsafe { c_slice(raw.segments, raw.segment_count) }
            .iter()
            .map(|s| DoctorSegment {
                id: s.seg_id,
                bytes: s.bytes,
                live_bytes: s.live_bytes,
                tombstoned_bytes: s.tombstoned_bytes,
                dead_bytes: s.dead_bytes,
                cold: s.cold != 0,
            })
            .collect();
        let errors = unsafe { c_slice(raw.errors, raw.error_count) }
            .iter()
            .map(|&e| unsafe { c_string(e) })
            .collect();
        let report = DoctorReport {
            healthy: raw.healthy != 0,
            live_objects: raw.live_objects,
            tombstoned_objects: raw.tombstoned_objects,
            reclaimed_objects: raw.reclaimed_objects,
            cold_tier_objects: raw.cold_tier_objects,
            segments,
            wal_segments: raw.wal_segments,
            wal_tail_frames: raw.wal_tail_frames,
            wal_bytes: raw.wal_bytes,
            index_snapshot: raw.index_snapshot != 0,
            cells_bytes: raw.cells_bytes,
            cells_allocated_bytes: raw.cells_allocated_bytes,
            cells_reclaimable_bytes: raw.cells_reclaimable_bytes,
            commit_horizon: raw.commit_horizon,
            shallow: raw.shallow != 0,
            would_tombstone: raw.would_tombstone,
            tombstoned_unreachable: raw.tombstoned_unreachable,
            segments_compactable: raw.segments_compactable,
            reclaimable_bytes: raw.reclaimable_bytes,
            scrub: (raw.scrubbed != 0).then(|| scrub_report(&raw.scrub)),
            errors,
        };
        unsafe { sys::rocaos_doctor_report_free(&mut raw) };
        Ok(report)
    }

    /// Verifies every byte committed when this reader was opened.
    pub fn scrub(&self) -> Result<ScrubReport> {
        scrub_with(|out| unsafe { sys::rocaos_reader_scrub(self.raw.as_ptr(), out) })
    }

    fn error(&self) -> String {
        unsafe { c_string(sys::rocaos_reader_last_error(self.raw.as_ptr())) }
    }
}

impl<I: ObjectId> ObjectRead<I> for Reader {
    fn head(&self, id: &I) -> Result<HeadStatus> {
        let hex = hex_cstring(id)?;
        let rc = unsafe { (I::ABI.reader_head)(self.raw.as_ptr(), hex.as_ptr()) };
        check(rc, || self.error()).map(head_status)
    }

    fn get(&self, id: &I) -> Result<Object> {
        let hex = hex_cstring(id)?;
        read_object(|out, len, kind| {
            let rc =
                unsafe { (I::ABI.reader_get)(self.raw.as_ptr(), hex.as_ptr(), out, len, kind) };
            check(rc, || self.error())
        })
    }
}

impl Drop for Reader {
    fn drop(&mut self) {
        unsafe { sys::rocaos_reader_close(self.raw.as_ptr()) };
    }
}

/// Scrubs a store directory without opening it: no lock, no writes.
pub fn scrub_dir(dir: impl AsRef<Path>) -> Result<ScrubReport> {
    let dir = cstring(dir.as_ref().as_os_str().as_bytes())?;
    scrub_with(|out| unsafe { sys::rocaos_scrub_dir(dir.as_ptr(), out) })
}

fn scrub_with(f: impl FnOnce(*mut sys::rocaos_scrub_report_t) -> i32) -> Result<ScrubReport> {
    // SAFETY: integers and a null pointer.
    let mut raw: sys::rocaos_scrub_report_t = unsafe { std::mem::zeroed() };
    let rc = f(&mut raw);
    let report = scrub_report(&raw);
    unsafe { sys::rocaos_scrub_report_free(&mut raw) };
    // Corruption with findings is the report; without any it is an error.
    if report.findings.is_empty() || rc != sys::ROCAOS_ERR_CORRUPTION {
        check(rc, last_error)?;
    }
    Ok(report)
}

/// Copies a C scrub report, which the caller still owns.
fn scrub_report(raw: &sys::rocaos_scrub_report_t) -> ScrubReport {
    // SAFETY: `findings` holds `finding_count` entries until the report is freed.
    let findings = unsafe { c_slice(raw.findings, raw.finding_count) }
        .iter()
        .map(|x| {
            // SAFETY: both arrays are NUL-terminated by the library.
            let oid = unsafe { c_string(x.oid_hex.as_ptr()) };
            ScrubFinding {
                segment_id: x.seg_id,
                offset: x.offset,
                oid_hex: (!oid.is_empty()).then_some(oid),
                failure_kind: unsafe { c_string(x.failure_kind.as_ptr()) },
            }
        })
        .collect();
    ScrubReport {
        segments_checked: raw.segments_checked,
        ridx_checked: raw.ridx_checked,
        records_verified: raw.records_verified,
        cells_verified: raw.cells_verified,
        findings,
    }
}

/// # Safety
/// `p` is null or holds `n` entries that outlive `'a`.
unsafe fn c_slice<'a, T>(p: *const T, n: u64) -> &'a [T] {
    if p.is_null() {
        &[]
    } else {
        unsafe { std::slice::from_raw_parts(p, n as usize) }
    }
}

fn read_object(f: impl FnOnce(*mut *mut u8, *mut usize, *mut i32) -> Result<i32>) -> Result<Object> {
    let (mut out, mut len, mut kind) = (ptr::null_mut(), 0, 0);
    f(&mut out, &mut len, &mut kind)?;
    // SAFETY: on success `out` holds `len` bytes until `rocaos_free_buffer`.
    let raw = unsafe { std::slice::from_raw_parts(out, len) }.to_vec();
    unsafe { sys::rocaos_free_buffer(out.cast()) };
    let kind = match kind {
        sys::ROCAOS_OBJ_BLOB => ObjectKind::Blob,
        sys::ROCAOS_OBJ_TREE => ObjectKind::Tree,
        sys::ROCAOS_OBJ_COMMIT => ObjectKind::Commit,
        other => return Err(RocaosError::Corruption(format!("unknown object kind {other}"))),
    };
    Ok(Object { kind, raw })
}

unsafe fn c_string(p: *const c_char) -> String {
    if p.is_null() {
        String::new()
    } else {
        CStr::from_ptr(p).to_string_lossy().into_owned()
    }
}

fn last_error() -> String {
    unsafe { c_string(sys::rocaos_last_error()) }
}

fn check(rc: i32, message: impl FnOnce() -> String) -> Result<i32> {
    Err(match rc {
        0.. => return Ok(rc),
        sys::ROCAOS_ERR_INVALID_ARG => RocaosError::InvalidArgument(message()),
        sys::ROCAOS_ERR_NOT_FOUND => RocaosError::NotFound,
        sys::ROCAOS_ERR_CLOSURE => RocaosError::Closure(message()),
        sys::ROCAOS_ERR_CAS_CONFLICT => RocaosError::CasConflict,
        sys::ROCAOS_ERR_CORRUPTION => RocaosError::Corruption(message()),
        sys::ROCAOS_ERR_LOCKED => RocaosError::Locked(message()),
        sys::ROCAOS_ERR_POST_COMMIT => RocaosError::PostCommit(message()),
        sys::ROCAOS_ERR_POISONED => RocaosError::Poisoned(message()),
        _ => RocaosError::Io(message()),
    })
}

fn head_status(rc: i32) -> HeadStatus {
    match rc {
        sys::ROCAOS_HEAD_LIVE => HeadStatus::Live,
        sys::ROCAOS_HEAD_TOMBSTONED => HeadStatus::Tombstoned,
        _ => HeadStatus::Missing,
    }
}

fn cstring(bytes: &[u8]) -> Result<CString> {
    CString::new(bytes).map_err(|_| RocaosError::InvalidArgument("embedded NUL byte".into()))
}

type IngestFn = unsafe extern "C" fn(
    *mut sys::rocaos_store_t,
    *const u8,
    usize,
    *mut sys::rocaos_pack_ingest_info_t,
) -> i32;

/// An open atomic write batch ([`Store::begin_batch`]). Aborts on drop unless committed.
#[must_use = "dropping a WriteBatch discards it"]
pub struct WriteBatch<'a> {
    store: &'a mut Store,
    open: bool,
}

impl WriteBatch<'_> {
    fn call(&self, f: impl FnOnce(*mut sys::rocaos_store_t) -> i32) -> Result<()> {
        let raw = self.store.lock();
        check(f(raw.0.as_ptr()), last_error).map(drop)
    }

    /// Stages one object and returns its id. Referenced objects may follow later. An error rolls
    /// the whole batch back: later posts and the commit fail.
    pub fn post<I: ObjectId>(&mut self, kind: ObjectKind, body: &[u8]) -> Result<I> {
        let mut raw = format!("{} {}\0", kind.as_str(), body.len()).into_bytes();
        raw.extend_from_slice(body);
        self.post_raw(&raw)
    }

    /// [`WriteBatch::post`] from already framed `<type> <size>\0<content>` bytes.
    pub fn post_raw<I: ObjectId>(&mut self, raw_object: &[u8]) -> Result<I> {
        let mut hex = [0 as c_char; 65];
        self.call(|s| unsafe {
            (I::ABI.post)(s, raw_object.as_ptr(), raw_object.len(), hex.as_mut_ptr())
        })?;
        parse_hex(&hex)
    }

    /// Stages a ref update that commits with the objects, all or nothing. `expect` is compared at
    /// [`WriteBatch::commit`], which fails with [`RocaosError::CasConflict`] if it is stale and
    /// [`RocaosError::Closure`] if `target` is neither stored nor staged. Naming a ref twice
    /// rolls the batch back.
    pub fn cas_ref<I: ObjectId>(
        &mut self,
        name: &str,
        target: &I,
        expect: Expect<I>,
    ) -> Result<()> {
        let name = cstring(name.as_bytes())?;
        let target = hex_cstring(target)?;
        let old = expected_cstring(expect)?;
        let old = old.as_ref().map_or(ptr::null(), |o| o.as_ptr());
        self.call(|s| unsafe { (I::ABI.batch_cas_ref)(s, name.as_ptr(), target.as_ptr(), old) })
    }

    /// Stages a ref deletion; commit fails with [`RocaosError::NotFound`] if the ref is absent.
    pub fn delete_ref<I: ObjectId>(&mut self, name: &str, expected: Option<&I>) -> Result<()> {
        let name = cstring(name.as_bytes())?;
        let old = expected.map(hex_cstring).transpose()?;
        let old = old.as_ref().map_or(ptr::null(), |o| o.as_ptr());
        self.call(|s| unsafe { (I::ABI.batch_delete_ref)(s, name.as_ptr(), old) })
    }

    /// Stages every object of a SHA-1 Git Pack v2 stream (thin packs included). A refused pack
    /// rolls the whole batch back.
    pub fn ingest_pack_sha1(&mut self, pack: &[u8]) -> Result<PackIngest> {
        self.ingest_pack(pack, sys::rocaos_batch_ingest_pack_sha1)
    }

    /// [`WriteBatch::ingest_pack_sha1`] for a SHA-256 pack.
    pub fn ingest_pack_sha256(&mut self, pack: &[u8]) -> Result<PackIngest> {
        self.ingest_pack(pack, sys::rocaos_batch_ingest_pack_sha256)
    }

    fn ingest_pack(&mut self, pack: &[u8], ingest: IngestFn) -> Result<PackIngest> {
        let mut info = sys::rocaos_pack_ingest_info_t { object_count: 0, tag_count: 0 };
        self.call(|s| unsafe { ingest(s, pack.as_ptr(), pack.len(), &mut info) })?;
        Ok(PackIngest { object_count: info.object_count as u32, tag_count: info.tag_count as u32 })
    }

    /// A snapshot of the committed store, without anything staged here.
    pub fn reader(&self) -> Result<Arc<Reader>> {
        let mut out = ptr::null_mut();
        self.call(|s| unsafe { sys::rocaos_reader_open(s, &mut out) })?;
        let raw = NonNull::new(out).ok_or_else(|| RocaosError::Io("no reader handle".into()))?;
        Ok(Arc::new(Reader { raw, torn_tail: false }))
    }

    /// Checks `P2` closure and makes the whole batch durable and visible: one atomic WAL commit
    /// with amortized durability costs. [`RocaosError::PostCommit`] and
    /// [`RocaosError::Poisoned`] mean that the batch IS committed (after the latter, drop the
    /// `Store` and reopen it); on any other error nothing of it is stored.
    pub fn commit(mut self) -> Result<()> {
        self.finish(sys::rocaos_commit_batch)
    }

    pub fn abort(mut self) -> Result<()> {
        self.finish(sys::rocaos_abort_batch)
    }

    fn finish(&mut self, f: unsafe extern "C" fn(*mut sys::rocaos_store_t) -> i32) -> Result<()> {
        self.open = false;
        self.store.batch_open.store(false, Ordering::Relaxed);
        self.call(|s| unsafe { f(s) })
    }
}

impl Drop for WriteBatch<'_> {
    fn drop(&mut self) {
        if self.open {
            let _ = self.finish(sys::rocaos_abort_batch);
        }
    }
}

fn expected_cstring<I: ObjectId>(expect: Expect<I>) -> Result<Option<CString>> {
    Ok(match expect {
        Expect::Any => None,
        Expect::Absent => Some(CString::default()),
        Expect::Current(id) => Some(hex_cstring(&id)?),
    })
}

fn hex_cstring<I: ObjectId>(id: &I) -> Result<CString> {
    cstring(id.to_string().as_bytes())
}

fn parse_hex<I: ObjectId>(buf: &[c_char; 65]) -> Result<I> {
    let bytes: Vec<u8> = buf.iter().take_while(|&&c| c != 0).map(|&c| c as u8).collect();
    String::from_utf8_lossy(&bytes).parse()
}

#[cfg(test)]
mod writer_lock_and_wal_tests {
    use super::*;
    use std::{fs, path::PathBuf};

    struct TmpDir(PathBuf);

    impl TmpDir {
        fn new(name: &str) -> Self {
            let dir = std::env::temp_dir().join(format!("rocaos-{name}-{}", std::process::id()));
            let _ = fs::remove_dir_all(&dir);
            Self(dir)
        }
    }

    impl Drop for TmpDir {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    #[test]
    fn post_commit_codes_are_not_plain_io_errors() {
        let map = |rc| check(rc, || "m".into());
        let post = map(sys::ROCAOS_ERR_POST_COMMIT);
        assert_eq!(post, Err(RocaosError::PostCommit("m".into())));
        let poisoned = map(sys::ROCAOS_ERR_POISONED);
        assert_eq!(poisoned, Err(RocaosError::Poisoned("m".into())));
        assert_eq!(map(sys::ROCAOS_ERR_IO), Err(RocaosError::Io("m".into())));
    }

    #[test]
    fn second_writer_is_locked_until_the_first_closes() {
        let tmp = TmpDir::new("lock");
        let first = Store::open(&tmp.0).unwrap();
        let id: Sha256Oid = first.post(ObjectKind::Blob, b"one writer").unwrap();
        let reader = first.reader().unwrap();
        assert!(matches!(Store::open(&tmp.0), Err(RocaosError::Locked(_))));
        assert_eq!(reader.get(&id).unwrap().body(), b"one writer");
        first.close(false).unwrap();
        Store::open(&tmp.0).unwrap();
    }

    #[test]
    fn wal_rolls_and_a_snapshot_reclaims_it() {
        let tmp = TmpDir::new("wal");
        let options = OpenOptions { max_wal_segment_bytes: 4096, ..Default::default() };
        let store = options.open(&tmp.0).unwrap();
        for i in 0..200u32 {
            let _: Sha256Oid = store.post(ObjectKind::Blob, format!("blob {i}").as_bytes()).unwrap();
        }
        let segments = || {
            fs::read_dir(&tmp.0)
                .unwrap()
                .filter(|e| e.as_ref().unwrap().file_name().to_string_lossy().ends_with(".wal"))
                .count()
        };
        assert!(segments() >= 3);
        store.close(true).unwrap();
        assert_eq!(segments(), 1);
        fs::write(tmp.0.join("index.snap"), b"damaged").unwrap();
        assert!(matches!(Store::open(&tmp.0), Err(RocaosError::Corruption(_))));
    }
}
