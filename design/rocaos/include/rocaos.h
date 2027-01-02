#ifndef ROCAOS_H
#define ROCAOS_H

#include <stddef.h>
#include <stdint.h>

#ifdef __cplusplus
extern "C" {
#endif

/* Link against `librocaos.a` (`--app:staticLib`) or `librocaos.so` (`--app:lib`); the shared
 * library exports only the functions declared here. */

/* Opaque handle to a `RoCaosDiskStore` instance (`ext4` rolling slab engine).
 *
 * Thread-safety contract:
 *   `rocaos_store_t*` is a single-writer engine without internal OS-thread mutexes.
 *   Multi-threaded hosts (such as Rust `caosd` async worker pools) MUST serialize calls on
 *   a given `rocaos_store_t*` behind an external `Mutex` (or dedicated storage actor thread).
 *   Different stores are independent. Reads that must not wait for that lock go through a
 *   `rocaos_reader_t*` (below). Link with `-lpthread` where libc does not include it. */
typedef struct rocaos_store rocaos_store_t;

/* Status & error return codes */
#define ROCAOS_OK                0
#define ROCAOS_ERR_INVALID_ARG  -1
#define ROCAOS_ERR_NOT_FOUND    -2
#define ROCAOS_ERR_CLOSURE      -3
#define ROCAOS_ERR_CAS_CONFLICT -4
#define ROCAOS_ERR_IO           -5
#define ROCAOS_ERR_CORRUPTION   -6
#define ROCAOS_ERR_LOCKED       -7
/* Both mean that a write batch IS durably committed (see "Atomic write batches"). */
#define ROCAOS_ERR_POST_COMMIT  -8 /* committed; the maintenance after the commit failed */
#define ROCAOS_ERR_POISONED     -9 /* committed; the handle is unusable, close and reopen */

/* `rocaos_head_object_sha256` existence & lifecycle codes */
#define ROCAOS_HEAD_MISSING      0
#define ROCAOS_HEAD_LIVE         1
#define ROCAOS_HEAD_TOMBSTONED   2

/* Canonical Git object type codes */
#define ROCAOS_OBJ_BLOB          0
#define ROCAOS_OBJ_TREE          1
#define ROCAOS_OBJ_COMMIT        2

typedef struct rocaos_compaction_stats {
    int32_t segments_evaluated;
    int32_t segments_compacted;
    int32_t records_evacuated;
    int64_t bytes_copied_forward;
    int64_t bytes_reclaimed_on_disk;
} rocaos_compaction_stats_t;

typedef struct rocaos_recovery_info {
    int32_t  had_truncation;
    int32_t  used_index_snapshot;
    int32_t  snapshot_fallback_used;
    uint32_t active_seg_id;
    int32_t  active_segment_count;
    int32_t  wal_records_replayed;
} rocaos_recovery_info_t;

typedef struct rocaos_pack_ingest_info {
    int32_t object_count; /* entries of the ingested pack */
    int32_t tag_count;    /* annotated tags among them, stored as blobs (see below) */
} rocaos_pack_ingest_info_t;

/* Opens or creates a `RoCaosDiskStore` at `dir_path`.
 * Pass `max_segment_bytes <= 0` for the default 256 MiB rolling segment cap.
 * Refuses mid-file corruption across WAL, cells, or rolled pack segments with
 * `ROCAOS_ERR_CORRUPTION` (-6) while leaving all on-disk files unchanged.
 * With a valid `index.snap`, slab bytes older than the snapshot are not read at open; damage
 * there is reported by `rocaos_get_object_*` as `ROCAOS_ERR_CORRUPTION`.
 *
 * A store has one writer at a time: the handle holds `flock(LOCK_EX)` on `<dir>/rocaos.lock`
 * until `rocaos_close`. While another handle (in this or any process) holds it, open returns
 * `ROCAOS_ERR_LOCKED` at once and changes nothing. A forked child must not use or close its
 * parent's handle; the lock lasts while any inherited descriptor stays open and unreleased.
 * Readers (`rocaos_reader_*`) take no lock. */
int32_t rocaos_open(const char* dir_path,
                    int32_t grace_epochs,
                    int64_t max_segment_bytes,
                    int32_t sync_every_commit,
                    rocaos_store_t** out_store);

/* Caps a write-ahead log segment (`handles.<seq>.wal`): the log rolls to a new segment at the
 * first frame boundary at or past the cap. `max_bytes <= 0` is the default 64 MiB; smaller
 * positive values are raised to 4 KiB. Not persisted: set it after each open. */
int32_t rocaos_set_max_wal_segment_bytes(rocaos_store_t* store, int64_t max_bytes);

/* Flushes pending writes (and writes `index.snap` if `write_snapshot != 0`), closes all fds,
 * and releases the store handle exactly once. A poisoned handle (`ROCAOS_ERR_POISONED`) writes
 * nothing, whatever `write_snapshot` says, and returns `ROCAOS_OK`. */
int32_t rocaos_close(rocaos_store_t* store, int32_t write_snapshot);

/* Enforces ordered `ext4` durability (`fsync(segments) -> fsync(cells) -> fsync(wal)`). */
int32_t rocaos_sync(rocaos_store_t* store);

/* Atomic write batches (docs/BATCH_COMMIT_AND_PACK_INGEST.md).
 *
 * Between `rocaos_begin_batch` and commit/abort, `rocaos_post_object_*` (and the post inside
 * `rocaos_apply_delta_put`) only stage: ids are returned, objects may arrive in any order, and no
 * head/get/reader sees them. All other writes stay immediate and are not part of the batch.
 * `rocaos_commit_batch` checks `P2` closure over stored plus staged objects, makes the slab data
 * durable, and publishes the whole batch with one atomic WAL commit (`walPostGitBatch`), with
 * amortized durability costs: touched slab segments, the directory on rollover and the WAL are
 * synced once per batch, not once per object (also with `sync_every_commit == 0`). It ends the
 * batch in every case. The result says what is on disk:
 *
 *   `ROCAOS_OK`               Committed: durable and visible.
 *   `ROCAOS_ERR_CLOSURE`, `ROCAOS_ERR_INVALID_ARG` (refused post or size limit),
 *   `ROCAOS_ERR_CORRUPTION`, `ROCAOS_ERR_IO`
 *                             Rejected before the WAL commit: nothing of the batch was stored.
 *                             (Should cutting the files back after an I/O error fail as well,
 *                             the handle refuses further writes; reopen to see what is there.)
 *   `ROCAOS_ERR_POST_COMMIT`  The batch is durably committed to the WAL and survives reopen, but
 *                             the maintenance after it (`.ridx` sealing, flushing touches or a
 *                             periodic `index.snap`) failed. The handle stays usable: reopen,
 *                             or retry the maintenance (`rocaos_sync`, `rocaos_write_snapshot`).
 *   `ROCAOS_ERR_POISONED`     The batch is durably committed to the WAL, but applying it to the
 *                             handle's in-memory index failed. The handle is poisoned: every
 *                             later call on it returns `ROCAOS_ERR_POISONED` until it is closed
 *                             and the store reopened, which replays the batch. `rocaos_close`
 *                             writes no `index.snap`. Readers opened earlier stay valid.
 *
 * Do not treat the last two as a rollback. A post refused inside a batch rolls the whole batch
 * back at once; further posts are refused until commit or abort. `rocaos_close` drops an open
 * batch. */
int32_t rocaos_begin_batch(rocaos_store_t* store);
int32_t rocaos_commit_batch(rocaos_store_t* store);
int32_t rocaos_abort_batch(rocaos_store_t* store);

/* Ref updates of the open batch. They commit with its objects, all or nothing, in the same atomic
 * WAL commit; `rocaos_cas_ref_*` / `rocaos_delete_ref_*` stay immediate. `expected_old_hex` is as
 * for those calls (NULL: any; for a CAS "" : create only) and is compared at
 * `rocaos_commit_batch`, which then returns `ROCAOS_ERR_CAS_CONFLICT` (a stale expected value),
 * `ROCAOS_ERR_NOT_FOUND` (deleting an absent ref) or `ROCAOS_ERR_CLOSURE` (target neither stored
 * nor staged) and stores nothing, neither objects nor refs. A target may be staged after its ref.
 * Staging needs an open batch; naming a ref twice in one batch, or another malformed update, is
 * `ROCAOS_ERR_INVALID_ARG` and rolls the batch back like a refused post. */
int32_t rocaos_batch_cas_ref_sha1(rocaos_store_t* store, const char* ref_name,
                                  const char* target_hex40, const char* expected_old_hex40);
int32_t rocaos_batch_delete_ref_sha1(rocaos_store_t* store, const char* ref_name,
                                     const char* expected_old_hex40);
int32_t rocaos_batch_cas_ref_sha256(rocaos_store_t* store, const char* ref_name,
                                    const char* target_hex64, const char* expected_old_hex64);
int32_t rocaos_batch_delete_ref_sha256(rocaos_store_t* store, const char* ref_name,
                                       const char* expected_old_hex64);

/* Stores every object of a Git Pack v2 stream (`OBJ_OFS_DELTA`, `OBJ_REF_DELTA` also against
 * stored objects, i.e. thin packs) in one write batch of its own. A truncated stream or a wrong
 * trailing checksum is `ROCAOS_ERR_CORRUPTION`; a missing referenced object or delta base is
 * `ROCAOS_ERR_CLOSURE`; on any error the store is unchanged, except `ROCAOS_ERR_POST_COMMIT` and
 * `ROCAOS_ERR_POISONED`, which mean that the pack's objects are committed (see above; `out_info`
 * is then left zeroed). Refused with
 * `ROCAOS_ERR_INVALID_ARG` while a batch is open. No ref is moved. The engine has no tag type:
 * an annotated tag's body is stored as a blob (its target must exist), so the tag id itself does
 * not resolve. `out_info` may be NULL. */
int32_t rocaos_ingest_pack_sha1(rocaos_store_t* store, const uint8_t* pack, size_t pack_len,
                                rocaos_pack_ingest_info_t* out_info);
int32_t rocaos_ingest_pack_sha256(rocaos_store_t* store, const uint8_t* pack, size_t pack_len,
                                  rocaos_pack_ingest_info_t* out_info);

/* Stages a pack's objects in the open batch instead (thin-pack bases may be stored or staged).
 * A refused pack rolls the whole batch back. */
int32_t rocaos_batch_ingest_pack_sha1(rocaos_store_t* store, const uint8_t* pack, size_t pack_len,
                                      rocaos_pack_ingest_info_t* out_info);
int32_t rocaos_batch_ingest_pack_sha256(rocaos_store_t* store, const uint8_t* pack, size_t pack_len,
                                        rocaos_pack_ingest_info_t* out_info);

/* Atomically writes `index.snap` (`RIS1`) for `< 20 ms` `O(tail)` cold startup, then unlinks
 * the WAL segments it supersedes and reclaims dead `cells.slab` space. Call it periodically:
 * without snapshots the WAL only grows. After a segment has been unlinked, `index.snap` is the
 * only copy of that history, and `rocaos_open` returns `ROCAOS_ERR_CORRUPTION` if it is
 * missing or damaged. */
int32_t rocaos_write_snapshot(rocaos_store_t* store);

/* Validates `<type> <size>\0<content>` (`blob`, `tree` incl. `160000` gitlinks, `commit`),
 * enforces CAOS `P2` closure + `P5` tombstone revival, persists durably, and writes the
 * NUL-terminated 64-character lowercase hex SHA-256 OID into `out_hex64` (65 bytes). */
/* Transparent RFC 1950/1951 compression and same-kind Git deltas (depth <=16).
 * Stored representations never change the returned Git id or canonical GET bytes.
 * New framed stores must not be reopened by older binaries (no downgrade). */
int32_t rocaos_post_object_sha256(rocaos_store_t* store,
                                  const uint8_t* raw_git_obj,
                                  size_t raw_len,
                                  char out_hex64[65]);

/* Probes a 64-char hex SHA-256 OID. Returns:
 *   `ROCAOS_HEAD_LIVE` (1)       -> `200 OK`
 *   `ROCAOS_HEAD_TOMBSTONED` (2) -> `410 Gone (recoverable within grace window)`
 *   `ROCAOS_HEAD_MISSING` (0)    -> `404 Not Found`
 *   `< 0`                        -> error (`ROCAOS_ERR_*`) */
int32_t rocaos_head_object_sha256(rocaos_store_t* store,
                                  const char* hex64,
                                  int32_t count_touch);

/* Reads & SHA-256-verifies `<type> <size>\0<content>` for `hex64`, allocating `*out_raw_git_obj`
 * with `malloc` (free with `rocaos_free_buffer`). `out_obj_kind` may be NULL.
 * Returns `ROCAOS_ERR_NOT_FOUND` when the object is absent or not live, and
 * `ROCAOS_ERR_CORRUPTION` when it is live but its stored bytes cannot be read back intact. */
int32_t rocaos_get_object_sha256(rocaos_store_t* store,
                                 const char* hex64,
                                 uint8_t** out_raw_git_obj,
                                 size_t* out_raw_len,
                                 int32_t* out_obj_kind);

/* Frees a buffer returned by `rocaos_get_object_sha256`. Safe on NULL. */
void rocaos_free_buffer(void* buf);

/* Atomic compare-and-swap (`P8`) ref update:
 *   - `expected_old_hex64 == NULL`: unconditional pin/update.
 *   - `expected_old_hex64 == ""` or 64 `'0'`s: create-only (must not exist yet).
 *   - 64-char hex SHA-256: requires current ref target to match `expected_old_hex64`. */
int32_t rocaos_cas_ref_sha256(rocaos_store_t* store,
                              const char* ref_name,
                              const char* target_hex64,
                              const char* expected_old_hex64);

/* Deletes `ref_name` (checking `expected_old_hex64` when non-NULL). */
int32_t rocaos_delete_ref_sha256(rocaos_store_t* store,
                                 const char* ref_name,
                                 const char* expected_old_hex64);

/* Resolves `ref_name` into `out_hex64` (65 bytes, NUL-terminated). */
int32_t rocaos_get_ref_sha256(rocaos_store_t* store,
                              const char* ref_name,
                              char out_hex64[65]);

/* ------------------------------------------------------------------------------------------
 * 40-hex Git SHA-1 namespace. Semantics, return codes and buffer ownership match the
 * `*_sha256` functions above. SHA-1 and SHA-256 objects and refs coexist in one store but are
 * independent: a ref name set here is not visible to `rocaos_get_ref_sha256` and vice versa.
 * Tree entries carry 20-byte ids; commit `tree`/`parent` headers carry 40 hex characters.
 * SHA-1 ids are computed without collision detection: the first object stored under an id wins.
 * ------------------------------------------------------------------------------------------ */

/* Writes the NUL-terminated 40-character lowercase hex SHA-1 id into `out_hex40` (41 bytes). */
int32_t rocaos_post_object_sha1(rocaos_store_t* store,
                                const uint8_t* raw_git_obj,
                                size_t raw_len,
                                char out_hex40[41]);

int32_t rocaos_head_object_sha1(rocaos_store_t* store,
                                const char* hex40,
                                int32_t count_touch);

/* Free `*out_raw_git_obj` with `rocaos_free_buffer`. */
int32_t rocaos_get_object_sha1(rocaos_store_t* store,
                               const char* hex40,
                               uint8_t** out_raw_git_obj,
                               size_t* out_raw_len,
                               int32_t* out_obj_kind);

/* `expected_old_hex40`: NULL (unconditional), "" or 40 '0's (create-only), or the current id. */
int32_t rocaos_cas_ref_sha1(rocaos_store_t* store,
                            const char* ref_name,
                            const char* target_hex40,
                            const char* expected_old_hex40);

int32_t rocaos_delete_ref_sha1(rocaos_store_t* store,
                               const char* ref_name,
                               const char* expected_old_hex40);

int32_t rocaos_get_ref_sha1(rocaos_store_t* store,
                            const char* ref_name,
                            char out_hex40[41]);

/* Tree-free checkpoint publication. Each leaf is a relative slash-separated Git path, a
 * canonical mode (100644/100755/120000/160000), and a namespace-local hex object id.
 * Blobs must already exist; a 160000 gitlink may name an absent external commit. Directories
 * are derived, canonically sorted and hash-consed as immutable recipes in handles.wal and
 * RIS1 v4, never as interior slab records. Invalid input/closure changes nothing.
 * sha1 must be 0 (SHA-256) or 1 (SHA-1). out_hex needs 65 or 41 bytes, respectively.
 * The returned root AND every interior hash are addressable through existing HEAD/GET APIs,
 * including after snapshot or byte-0 WAL reopen. Earlier checkpoints are NOT overwritten.
 * Checkpoints follow normal two-stage GC: CAS-pin any historical root/commit to keep it;
 * unpinned history is recoverable only until its Stage-2 grace window expires.
 * v1/v2/v3 stores remain readable; do not downgrade a recipe-bearing v4 store. */
typedef struct rocaos_tree_leaf {
    const char* path;
    const char* mode;
    const char* oid_hex;
} rocaos_tree_leaf_t;
int32_t rocaos_checkpoint_tree(rocaos_store_t* store, int32_t sha1,
                               const rocaos_tree_leaf_t* leaves, size_t leaf_count,
                               char* out_hex);

/* Advances store GC epoch (`cells.slab` page-aligned). */
/* Commit-history horizon (docs/HORIZON_COMMIT_GC.md). `max_parent_depth <= 0` (default) keeps
 * unlimited history. `>= 1`: GC keeps at most that many parent edges behind each `refs/heads/...`
 * and `refs/cogora/...` tip; `refs/tags/...` and `refs/rocaos/...` keep their exact target commit
 * and tree; other refs keep full history. Older commits become ordinary garbage, and the oldest
 * kept commit is a shallow boundary whose parent is gone. Persisted across reopen. */
int32_t rocaos_set_commit_horizon(rocaos_store_t* store, int32_t max_parent_depth);
/* `*out_depth` is the current horizon (0 = unlimited); `*out_shallow` is 1 if a horizon was ever
 * set, so parents may be missing. Either pointer may be NULL. */
int32_t rocaos_get_commit_horizon(rocaos_store_t* store, int32_t* out_depth, int32_t* out_shallow);

int32_t rocaos_advance_epoch(rocaos_store_t* store);

/* Runs Stage-1 tombstoning (`Live -> Tombstoned` across handles & `gitRefs256`, walking
 * `commit -> tree + parents -> subtrees + blobs + stored 160000 gitlinks`). */
int32_t rocaos_gc_stage1(rocaos_store_t* store, int32_t* out_tombstoned);

/* Runs Stage-2 reclamation (`Tombstoned -> Reclaimed` after grace window) and physically
 * `unlink`s zero-live sealed `pack_delta.<seg>.slab` files. */
int32_t rocaos_gc_stage2(rocaos_store_t* store, int32_t* out_reclaimed);

/* Copy-forward compacts sparse sealed slab segments (`live_ratio <= max_live_ratio`). */
int32_t rocaos_compact_segments(rocaos_store_t* store,
                                double max_live_ratio,
                                rocaos_compaction_stats_t* out_stats);

/* Populates startup/recovery telemetry (`used_index_snapshot`, `active_seg_id`, etc.). */
int32_t rocaos_get_recovery_info(rocaos_store_t* store,
                                 rocaos_recovery_info_t* out_info);

/* Returns the most recent NUL-terminated diagnostic error string (empty if none).
 * The buffer is per calling thread and overwritten by that thread's next `rocaos_*` store call.
 * Errors of `rocaos_reader_*` reads are reported by `rocaos_reader_last_error` instead. */
const char* rocaos_last_error(void);

/* ------------------------------------------------------------------------------------------
 * Concurrent snapshot readers.
 *
 * `rocaos_reader_open` is a STORE call (hold the store lock). It first syncs pending writes, then
 * pins a point-in-time copy of the object index and `dup`s the slab descriptors; its cost is
 * linear in the number of objects, so reuse a reader instead of opening one per request.
 *
 * `rocaos_reader_head_*` / `get_*` take NO lock and may run on any number of threads, on the same
 * or different readers, while the writer appends, rolls segments, runs GC and compacts, and even
 * after `rocaos_close`. A reader sees exactly the objects and lifecycles that existed at open:
 * open a new one to see later writes. It costs one file descriptor per slab segment, and keeps
 * the disk blocks of segments unlinked since open allocated until it is closed.
 *
 * Reads do not by themselves refresh `P3` retention. A host that wants them to must call
 * `rocaos_reader_apply_touches` (a STORE call) before closing the reader, or periodically.
 *
 * `rocaos_reader_close` must not run concurrently with another call on the same reader.
 * ------------------------------------------------------------------------------------------ */
typedef struct rocaos_reader rocaos_reader_t;

int32_t rocaos_reader_open(rocaos_store_t* store, rocaos_reader_t** out_reader);

/* Safe on NULL. */
void rocaos_reader_close(rocaos_reader_t* reader);

/* `ROCAOS_HEAD_*` or `< 0`. Does not read or verify the stored bytes. */
int32_t rocaos_reader_head_object_sha1(const rocaos_reader_t* reader, const char* hex40);
int32_t rocaos_reader_head_object_sha256(const rocaos_reader_t* reader, const char* hex64);

/* As `rocaos_get_object_*`: verified bytes to free with `rocaos_free_buffer`,
 * `ROCAOS_ERR_NOT_FOUND` if not live at open, `ROCAOS_ERR_CORRUPTION` if damaged. */
int32_t rocaos_reader_get_object_sha1(const rocaos_reader_t* reader, const char* hex40,
                                      uint8_t** out_raw_git_obj, size_t* out_raw_len,
                                      int32_t* out_obj_kind);
int32_t rocaos_reader_get_object_sha256(const rocaos_reader_t* reader, const char* hex64,
                                        uint8_t** out_raw_git_obj, size_t* out_raw_len,
                                        int32_t* out_obj_kind);

/* Diagnostic of the CALLING THREAD's latest head/get on `reader`; empty if that call succeeded
 * or the thread's latest reader call was on another reader. Valid until its next reader call. */
const char* rocaos_reader_last_error(const rocaos_reader_t* reader);

int32_t rocaos_reader_apply_touches(rocaos_store_t* store, rocaos_reader_t* reader);

/* Refs as they were at `rocaos_reader_open`, captured together with the object index: a reader
 * sees the objects and refs of a batch both or neither. `ROCAOS_ERR_NOT_FOUND` if absent. */
int32_t rocaos_reader_get_ref_sha1(const rocaos_reader_t* reader, const char* ref_name,
                                   char* out_hex40 /* 41 bytes */);
int32_t rocaos_reader_get_ref_sha256(const rocaos_reader_t* reader, const char* ref_name,
                                     char* out_hex64 /* 65 bytes */);

typedef struct {
    const char* name;
    char target_hex[65]; /* 40 or 64 hex characters */
    int32_t is_sha1;
} rocaos_ref_t;

typedef struct {
    uint64_t count;
    rocaos_ref_t* refs; /* free with rocaos_ref_list_free */
} rocaos_ref_list_t;

/* Every ref of both namespaces: SHA-1 first, each sorted by name. */
int32_t rocaos_reader_list_refs(const rocaos_reader_t* reader, rocaos_ref_list_t* out_list);
void rocaos_ref_list_free(rocaos_ref_list_t* list);

/* ------------------------------------------------------------------------------------------
 * Online scrub and point-in-time hot backup (docs/ONLINE_SCRUB_AND_HOT_BACKUP.md).
 * ------------------------------------------------------------------------------------------ */
typedef struct {
    uint32_t seg_id;       /* pack segment; 0 for cells.slab and index.snap; WAL number for wal_frame */
    uint32_t reserved;
    uint64_t offset;       /* byte offset of the damaged record, cell or field */
    char oid_hex[72];      /* 40 or 64 hex, empty when no object is involved */
    char failure_kind[32]; /* "record_checksum", "ridx_entry_mismatch", "cell_group", ... */
} rocaos_scrub_finding_t;

typedef struct {
    uint64_t segments_checked;
    uint64_t ridx_checked;
    uint64_t records_verified;
    uint64_t cells_verified;
    uint64_t finding_count;           /* at most 4096 are collected */
    rocaos_scrub_finding_t* findings; /* free with rocaos_scrub_report_free */
} rocaos_scrub_report_t;

typedef struct {
    uint32_t files_linked;
    uint32_t files_copied;
    uint64_t bytes_linked;
    uint64_t bytes_copied;     /* holes and zero blocks are not written */
    uint32_t active_seg_id;
    uint32_t reserved;
    uint64_t active_seg_bytes; /* watermark of the copied active segment */
    uint64_t cells_count;      /* watermark of the copied cells.slab */
} rocaos_backup_stats_t;

/* Verifies, by `pread`, every record, sealed `.ridx` and cell that was committed when `reader`
 * was opened. Takes no lock, writes nothing and may run while the writer goes on. Returns
 * `ROCAOS_OK` when intact, `ROCAOS_ERR_CORRUPTION` with `out_report->findings` when not, or
 * another `ROCAOS_ERR_*`. The diagnostic is in `rocaos_last_error`. */
int32_t rocaos_reader_scrub(const rocaos_reader_t* reader, rocaos_scrub_report_t* out_report);

/* The same from the files of a store directory, without opening the store: no lock, no recovery,
 * no writes, so it works next to a writer in any process and on a store that refuses to open. */
int32_t rocaos_scrub_dir(const char* dir_path, rocaos_scrub_report_t* out_report);

/* Safe on NULL and on a report without findings. */
void rocaos_scrub_report_free(rocaos_scrub_report_t* report);

/* Store doctor over a snapshot reader (docs/READER_DOCTOR.md): space use, GC and compaction dry
 * run and, with `full_scrub` non-zero, a scrub of every committed byte. No lock, no write, no
 * copy of the store; the writer goes on. Returns `ROCAOS_OK` when healthy and
 * `ROCAOS_ERR_CORRUPTION` with the filled report when not. Free the report in both cases. */
typedef struct {
    uint32_t seg_id;
    int32_t cold; /* has a sealed `.ridx` index */
    uint64_t bytes, live_bytes, tombstoned_bytes, dead_bytes;
} rocaos_doctor_segment_t;

typedef struct {
    uint64_t live_objects, tombstoned_objects, reclaimed_objects, cold_tier_objects;
    uint64_t wal_segments, wal_tail_frames, wal_bytes;
    uint64_t cells_bytes, cells_allocated_bytes, cells_reclaimable_bytes;
    uint64_t commit_horizon; /* 0 is unlimited */
    uint64_t would_tombstone, tombstoned_unreachable, segments_compactable, reclaimable_bytes;
    int32_t index_snapshot, shallow, scrubbed, healthy;
    uint64_t segment_count;
    rocaos_doctor_segment_t* segments;
    rocaos_scrub_report_t scrub;
    uint64_t error_count;
    char** errors; /* why part of the report is missing, or a broken reference */
} rocaos_doctor_report_t;

/* A snapshot reader of the store directory `dir_path`, without a store handle. It takes no lock
 * and writes nothing, so it opens while another process holds `rocaos.lock` and never stalls
 * that writer. It sees the committed prefix of the log as found on disk. `out_torn_tail`
 * (optional) is set to 1 if uncommitted trailing bytes were left out (an append in progress, or
 * a torn tail). Close it with rocaos_reader_close. */
int32_t rocaos_reader_open_dir(const char* dir_path, rocaos_reader_t** out_reader,
                               int32_t* out_torn_tail);
int32_t rocaos_reader_doctor(const rocaos_reader_t* reader, int32_t full_scrub,
                             rocaos_doctor_report_t* out_report);
void rocaos_doctor_report_free(rocaos_doctor_report_t* report);

/* STORE call (hold the store lock). Writes `index.snap`, then clones the store as of it into
 * `dst_dir`, which must be absent or empty and outside the store. Sealed `.slab` and `.ridx`
 * files are hard-linked where the filesystem allows, else copied; `dst_dir` appears only when
 * complete. Readers go on undisturbed. `out_stats` may be NULL. */
int32_t rocaos_hot_backup(rocaos_store_t* store, const char* dst_dir,
                          rocaos_backup_stats_t* out_stats);

/* ------------------------------------------------------------------------------------------
 * First-Class `LtHash1024` Workspaces, `O(1)` Sub-Handle Mounts, 3-Way Merge & Rateless IBLT.
 *
 * Each workspace maintains a homomorphic `16,384`-bit (`1,024`-lane `F_65537`) `LtHash1024`
 * accumulator over domain-separated leaf files (`"L"`) and mounted sub-handles (`"M"`),
 * persisted durably in `handles.wal` (ops 15..21) and `RIS1` v5 `index.snap`.
 * ------------------------------------------------------------------------------------------ */

/* Creates an empty workspace (`sha1 == 0` for SHA-256, `sha1 == 1` for SHA-1). Idempotent if
 * `workspace_id` already exists in the same namespace; `ROCAOS_ERR_INVALID_ARG` on mismatch. */
int32_t rocaos_workspace_create(rocaos_store_t* store,
                                const char* workspace_id,
                                int32_t sha1);

/* Inserts or updates a canonical relative Git path (`100644`/`100755`/`120000`/`160000`).
 * Enforces `O(depth)` prefix non-shadowing against leaves & mounts and `P2` blob closure. */
int32_t rocaos_workspace_put_leaf(rocaos_store_t* store,
                                  const char* workspace_id,
                                  const char* path,
                                  const char* mode,
                                  const char* oid_hex);

/* Removes `path` from `workspace_id` (`ROCAOS_ERR_NOT_FOUND` if absent). */
int32_t rocaos_workspace_delete_leaf(rocaos_store_t* store,
                                     const char* workspace_id,
                                     const char* path);

/* Pins `child_workspace_id`'s current `LtWorkspaceState` snapshot (copy-on-write) and mounts it
 * at `prefix` inside `parent_workspace_id` in `O(1)` (`~10 us` regardless of child file count). */
int32_t rocaos_workspace_mount(rocaos_store_t* store,
                               const char* parent_workspace_id,
                               const char* prefix,
                               const char* child_workspace_id);

/* Unmounts `prefix` from `parent_workspace_id` in `O(1)`. */
int32_t rocaos_workspace_unmount(rocaos_store_t* store,
                                 const char* parent_workspace_id,
                                 const char* prefix);

/* Atomically re-prefixes an active sub-handle mount from `old_prefix` to `new_prefix` in `O(1)`. */
int32_t rocaos_workspace_move_mount(rocaos_store_t* store,
                                    const char* parent_workspace_id,
                                    const char* old_prefix,
                                    const char* new_prefix);

/* Writes the 64-character lowercase hex SHA-256 `LtHash1024` step commitment id into
 * `out_step_hex64` (65 bytes, NUL-terminated). */
int32_t rocaos_workspace_step_id(rocaos_store_t* store,
                                 const char* workspace_id,
                                 char out_step_hex64[65]);

/* 3-way workspace merge (`base_id -> branch_a_id`, `base_id -> branch_b_id`) into `dst_id`,
 * writing `dst_id`'s resulting 64-hex step id into `out_step_hex64`.
 * Returns `ROCAOS_ERR_CAS_CONFLICT` on colliding or prefix-shadowing edits. */
int32_t rocaos_workspace_merge_3way(rocaos_store_t* store,
                                    const char* base_id,
                                    const char* branch_a_id,
                                    const char* branch_b_id,
                                    const char* dst_id,
                                    char out_step_hex64[65]);

/* Splices direct leaves and recursively mounted sub-handle snapshots into hash-consed Git tree
 * recipes (`sha1 == 0` for 64-hex SHA-256, `sha1 == 1` for 40-hex SHA-1; returns
 * `ROCAOS_ERR_INVALID_ARG` with zero WAL writes if `sha1` mismatches the workspace namespace). */
int32_t rocaos_workspace_checkpoint_tree(rocaos_store_t* store,
                                         int32_t sha1,
                                         const char* workspace_id,
                                         char out_root_hex[65]);

/* Encodes a 1-RTT `"RIB1"` Rateless IBLT sketch (`bucket_count >= 1`) for `workspace_id`.
 * Free `*out_sketch_buf` with `rocaos_free_buffer`. */
int32_t rocaos_workspace_iblt_encode(rocaos_store_t* store,
                                     const char* workspace_id,
                                     size_t bucket_count,
                                     uint8_t** out_sketch_buf,
                                     size_t* out_sketch_len);

/* Reconciles `remote_sketch_buf` against `local_workspace_id` and cryptographically verifies
 * the peeled symmetric difference against `LtHash1024`:
 *   - `ROCAOS_OK`: verified peel (`*out_added_count`, `*out_removed_count` populated if non-NULL;
 *     applied durably to `local_workspace_id` when `apply_to_local != 0`).
 *   - `ROCAOS_ERR_CAS_CONFLICT`: more Rateless IBLT buckets needed to peel.
 *   - `ROCAOS_ERR_CORRUPTION`: malformed sketch or Byzantine `LtHash1024` commitment mismatch.
 *   - `ROCAOS_ERR_CLOSURE`: `apply_to_local != 0` and an incoming blob/mounted snapshot is missing. */
int32_t rocaos_workspace_iblt_reconcile(rocaos_store_t* store,
                                        const char* local_workspace_id,
                                        const uint8_t* remote_sketch_buf,
                                        size_t remote_sketch_len,
                                        int32_t apply_to_local,
                                        int32_t* out_added_count,
                                        int32_t* out_removed_count);

/* ------------------------------------------------------------------------------------------
 * Phase 5 `P = 83` Rotary Packet Cells (`64 + 64*K <= 1,280 B`), `uvDeltaPut` & Pack v2 Export.
 *
 * Exposes `src/rocaos_cell.nim` and `src/rocaos_git_delta.nim` so distributed `CAOS` runners
 * and `rust/rocaos-packet` can frame single-packet `uvDeltaPut` (`gitformat-pack(5)` `COPY`/
 * `INSERT`), counter-rotate `fd00::/8` IPv6 endpoints in `O(1)` (`~272 ns`, `c[0..31]` invariant),
 * and flush canonical SHA-1 / SHA-256 Git `.pack` v2 streams at commit/push boundaries.
 * ------------------------------------------------------------------------------------------ */

/* `UclVerb` wire codes matching `src/rocaos_cell.nim`. */
#define ROCAOS_VERB_PUT       0
#define ROCAOS_VERB_GET       1
#define ROCAOS_VERB_CURRY     2
#define ROCAOS_VERB_MOUNT     3
#define ROCAOS_VERB_EXEC      4
#define ROCAOS_VERB_SEAL      5
#define ROCAOS_VERB_DELETE    6
#define ROCAOS_VERB_MERGE     7
#define ROCAOS_VERB_GRANT     8
#define ROCAOS_VERB_DELTA_PUT 9

/* Computes standard `gitformat-pack(5)` `COPY`/`INSERT` delta bytecode transforming
 * `base_buf[0..base_len)` into `target_buf[0..target_len)`. Free `*out_delta_buf` via
 * `rocaos_free_buffer`. */
int32_t rocaos_create_git_delta(const uint8_t* base_buf,
                                size_t base_len,
                                const uint8_t* target_buf,
                                size_t target_len,
                                uint8_t** out_delta_buf,
                                size_t* out_delta_len);

/* Resolves live base blob `base_oid_hex` (`sha1 == 1` for 40-hex SHA-1, `sha1 == 0` for 64-hex
 * SHA-256; `ROCAOS_ERR_CLOSURE` if absent/not a blob), applies `delta_buf[0..delta_len)`
 * (`ROCAOS_ERR_CORRUPTION` on invalid delta bytecode), stores the resulting Git blob into the
 * rolling delta slab, and writes its 40-hex or 64-hex OID into `out_target_hex` (65 bytes). */
int32_t rocaos_apply_delta_put(rocaos_store_t* store,
                               int32_t sha1,
                               const char* base_oid_hex,
                               const uint8_t* delta_buf,
                               size_t delta_len,
                               char out_target_hex[65]);

/* Exports the reachable Git object closure (`commit -> tree + parents -> subtrees + blobs +
 * stored 160000 gitlinks`, reusing stored `OBJ_OFS_DELTA` chains) from `root_oids_hex`
 * (`root_count >= 1`) as a canonical Git `.pack` v2 binary (`sha1 == 1` for SHA-1, `sha1 == 0`
 * for SHA-256) accepted by `/usr/bin/git index-pack --strict` and `git fsck --full`.
 * Free `*out_pack_buf` via `rocaos_free_buffer`. */
int32_t rocaos_export_pack_v2(rocaos_store_t* store,
                              int32_t sha1,
                              const char* const* root_oids_hex,
                              size_t root_count,
                              uint8_t** out_pack_buf,
                              size_t* out_pack_len);

/* Encodes a `0..864`-byte commit (`verb` in `0..9`; for `ROCAOS_VERB_DELTA_PUT`, `payload` must
 * be `32-byte base OID || >= 2-byte gitformat-pack delta`) into `1..19` rigid `64-byte` `P = 83`
 * printable-ASCII rotary cells written to `out_cells_buf` (capacity `max_cells * 64` bytes,
 * `max_cells >= 19` recommended) with zero dummy padding. */
int32_t rocaos_cell_encode_commit(uint8_t verb,
                                  uint32_t reader_acl,
                                  const uint8_t* payload,
                                  size_t payload_len,
                                  const uint8_t ipv6[16],
                                  const uint8_t arg_path[5],
                                  uint8_t route_flags,
                                  int32_t prefer_arg_tree_inline,
                                  char* out_cells_buf,
                                  size_t max_cells,
                                  size_t* out_cell_count);

/* `O(1)` (`~272 ns`) `(u + d, v - d) mod 83` counter-rotation of pairs `6..26` on a Mode-0 Head
 * cell (`theta[0] in 0..19`), re-homing its 128-bit `fd00::/8` IPv6 endpoint and 5-bit
 * `new_route_flags` while leaving all 32 content sums `c[0..31]` bit-for-bit unchanged. */
int32_t rocaos_cell_rehome_ipv6(const char in_cell[64],
                                const uint8_t new_ipv6[16],
                                uint8_t new_route_flags,
                                char out_cell[64]);

/* `O(1)` (`~19 ns`) counter-rotation of `ArgTree` coordinate pair `27 + mount_level`
 * (`0 <= mount_level < 5`) on a Mode-0 or Mode-50 rotary cell (`c[0..31]` unchanged). */
int32_t rocaos_cell_curry_path(const char in_cell[64],
                               int32_t mount_level,
                               int32_t shift_offset,
                               char out_cell[64]);

/* Scans and cryptographically verifies an atomic `1..19`-cell commit from `cells_buf`
 * (`cell_count * 64` ASCII bytes), returning `ROCAOS_ERR_CORRUPTION` on any invalid alphabet
 * byte, broken rolling continuation link, truncated cell group, or SHA-256 lock mismatch.
 * Free `*out_payload_buf` via `rocaos_free_buffer`. */
int32_t rocaos_cell_unpack_single(const char* cells_buf,
                                  size_t cell_count,
                                  uint8_t* out_verb,
                                  uint32_t* out_reader_acl,
                                  uint8_t out_ipv6[16],
                                  uint8_t out_arg_path[5],
                                  uint8_t* out_route_flags,
                                  uint8_t** out_payload_buf,
                                  size_t* out_payload_len);

#ifdef __cplusplus
}
#endif

#endif /* ROCAOS_H */
