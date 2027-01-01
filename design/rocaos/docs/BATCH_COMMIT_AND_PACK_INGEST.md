# Atomic Write Batches and Git Pack v2 Ingestion (Wave 6.3)

## Write batches

`beginWriteBatch` / `commitWriteBatch` / `abortWriteBatch` on `RoCaosDiskStore`
(`rocaos_begin_batch`, `rocaos_commit_batch`, `rocaos_abort_batch`; `Store::begin_batch` in Rust).

- While a batch is open, object posts (SHA-1 and SHA-256, and the post inside
  `rocaos_apply_delta_put`) are **staged in memory**. They may arrive in any order. No `HEAD`,
  `GET`, reader, GC, snapshot or backup sees them.
- All other writes (refs, handles, workspaces, checkpoints, epochs, GC) stay immediate and are not
  part of the batch. A ref cannot name a staged object: commit first.
- Commit checks `P2` closure over (stored ∪ staged). A missing or wrong-kind reference refuses the
  whole batch before anything changes.
- A refused post (malformed object, size limit) rolls the batch back at once. Later posts are
  refused until commit or abort, so that they do not turn into immediate writes.
- A batch holds at most `MaxWriteBatchBytes` (2 GiB) of object bytes, and its WAL frame at most
  `MaxSlabPayloadBytes` (128 MiB).
- Commit is durable also with `syncEveryCommit = false`.
- Rust: `begin_batch` borrows the `Store` exclusively, so no other writer can slip into the batch.
  `WriteBatch` aborts on drop.

### On disk

1. Pending earlier writes are synced; the file ends are the rollback points.
2. All records are appended to the active slab segment (rolling as usual) and `fsync`ed: one
   `fsync` per segment the batch touches.
3. One WAL write and one `fsync`: a `walRollPackSegment` frame per rollover, then a single
   `walPostGitBatch` (op `24`) frame holding `u32 count` and, per object, a `u32` length and a
   `walPostGitObject256` body.
4. Only then is the in-memory index changed.

The frame has one tag, so a power cut leaves either every object of the batch or none. After a
rollover, a cut may leave unindexed records of the lost batch in a sealed segment; they are dead
space until compaction.

If a write or `fsync` fails, the WAL and then the slab are cut back and the index is untouched. If
even that fails, the handle refuses further syncs; reopen the store.

**Downgrade:** builds older than this one do not know op `24`. They treat a batch frame at the end
of the WAL as a torn tail (and drop that batch), and refuse the store as corrupt if frames follow.

## Pack v2 ingestion

`ingestGitPackSha1` / `ingestGitPackSha256` (`rocaos_ingest_pack_sha1` / `_sha256`;
`Store::ingest_pack_sha1` / `_sha256`).

1. The trailing SHA-1 / SHA-256 is checked first. A wrong or missing checksum, bad framing, bad
   zlib stream or bad delta is `ROCAOS_ERR_CORRUPTION`.
2. `OBJ_OFS_DELTA` and `OBJ_REF_DELTA` are resolved against the pack (in any order for
   `REF_DELTA`), then against live or tombstoned stored objects (thin packs). A missing base is
   `ROCAOS_ERR_CLOSURE`.
3. All objects are committed as one write batch (refused while another batch is open).

The store picks its own compression and deltas; the pack's are not kept. No ref is moved, so set
refs before the next GC.

### Annotated tags

The engine has no tag object type. The body of an `OBJ_TAG` is stored as a **blob**, the same
representation `rocaos` CLI imports use, and its target must be in the pack or the store. The tag id
itself does not resolve, and no CLI tag catalog entry is written. `tag_count` in the result says how
many there were; callers that need tags by id keep using `rocaos import-pack`.

## Verification

`tests/test_rocaos_batch_pack.nim` (`ROCAOS_CHECK_STAGE=nim ROCAOS_CHECK_SHARD=3` in `scripts/check_rocaos.sh`):

```sh
nim c -r --threads:off -d:release --assertions:on tests/test_rocaos_batch_pack.nim
```

C ABI and Rust coverage runs in the `ffi` and `rust` stages (`tests/test_rocaos_c_ffi.c`,
`rust/rocaos/tests/store.rs`).
