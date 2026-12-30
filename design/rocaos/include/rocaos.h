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

/* Opens or creates a `RoCaosDiskStore` at `dir_path`.
 * Pass `max_segment_bytes <= 0` for the default 256 MiB rolling segment cap.
 * Refuses mid-file corruption across WAL, cells, or rolled pack segments with
 * `ROCAOS_ERR_CORRUPTION` (-6) while leaving all on-disk files unchanged.
 * With a valid `index.snap`, slab bytes older than the snapshot are not read at open; damage
 * there is reported by `rocaos_get_object_*` as `ROCAOS_ERR_CORRUPTION`. */
int32_t rocaos_open(const char* dir_path,
                    int32_t grace_epochs,
                    int64_t max_segment_bytes,
                    int32_t sync_every_commit,
                    rocaos_store_t** out_store);

/* Flushes pending writes (and writes `index.snap` if `write_snapshot != 0`), closes all fds,
 * and releases the store handle exactly once. */
int32_t rocaos_close(rocaos_store_t* store, int32_t write_snapshot);

/* Enforces ordered `ext4` durability (`fsync(segments) -> fsync(cells) -> fsync(wal)`). */
int32_t rocaos_sync(rocaos_store_t* store);

/* Atomically writes `index.snap` (`RIS1`) for `< 20 ms` `O(tail)` cold startup. */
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

#ifdef __cplusplus
}
#endif

#endif /* ROCAOS_H */
