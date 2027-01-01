# Atomic Write Batches and Git Pack v2 Ingestion (Wave 6.3)

## Write batches

`beginWriteBatch` / `commitWriteBatch` / `abortWriteBatch` on `RoCaosDiskStore`
(`rocaos_begin_batch`, `rocaos_commit_batch`, `rocaos_abort_batch`; `Store::begin_batch` in Rust).

- While a batch is open, object posts (SHA-1 and SHA-256, and the post inside
  `rocaos_apply_delta_put`) are **staged in memory**. They may arrive in any order. No `HEAD`,
  `GET`, reader, GC, snapshot or backup sees them.
- Ref updates staged with `rocaos_batch_cas_ref_sha1` / `_sha256` and
  `rocaos_batch_delete_ref_sha1` / `_sha256` (Rust: `WriteBatch::cas_ref` / `delete_ref`) are part
  of the batch and may name staged objects. Commit compares every expected value first: one stale
  value (`ROCAOS_ERR_CAS_CONFLICT`), a delete of an absent ref (`ROCAOS_ERR_NOT_FOUND`) or a
  missing target (`ROCAOS_ERR_CLOSURE`) rejects the whole batch, objects included. A batch names
  each ref once and holds at most `MaxWriteBatchRefs` (65,536) updates.
- `rocaos_batch_ingest_pack_sha1` / `_sha256` (Rust: `WriteBatch::ingest_pack_*`) stage a pack's
  objects in the open batch.
- All other writes (`rocaos_cas_ref_*`, handles, workspaces, checkpoints, epochs, GC) stay
  immediate and are not part of the batch. An immediate ref update cannot name a staged object.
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
3. After a rollover, the directory is `fsync`ed. Then one WAL write and one `fsync`: a
   `walRollPackSegment` frame per rollover, then a single
   `walPostGitBatch` (op `24`) frame holding `u32 count` and, per object, a `u32` length and a
   `walPostGitObject256` body. A batch with ref updates appends `u32 count` and, per update, a
   `u8` operation (1 set, 2 delete), the ref name (`string16`; SHA-1 refs with their namespace
   prefix) and, for a set, the 32-byte target.
4. Only then is the in-memory index changed.

So a batch is one atomic WAL commit (`walPostGitBatch`) with amortized durability costs: touched
slab segments, the directory on rollover and the WAL are synced once per batch rather than once
per object. Even a one-segment batch takes at least two `fsync`s.

The frame has one tag, so a power cut leaves either every object and ref update of the batch or
none. After a
rollover, a cut may leave unindexed records of the lost batch in a sealed segment; they are dead
space until compaction.

If a write or `fsync` fails, the WAL and then the slab are cut back and the index is untouched. If
even that fails, the handle refuses further syncs; reopen the store.

### Failures after the commit

Once the `walPostGitBatch` frame is `fsync`ed, the batch cannot be rolled back, and replay brings
it back on every open. A later failure has its own code:

| Failure | Code (Nim exception) | Handle |
|---|---|---|
| sealing `.ridx`, flushing touches, periodic `index.snap` | `ROCAOS_ERR_POST_COMMIT = -8` (`RoCaosPostCommitError`) | usable; reopen or retry the maintenance |
| applying the batch to the in-memory index | `ROCAOS_ERR_POISONED = -9` (`RoCaosPoisonedError`) | refuses everything; close and reopen |

Closing a poisoned handle writes neither `index.snap` nor WAL frames, so a partial index never
supersedes the log. Rust has `RocaosError::PostCommit` / `Poisoned`, Python `RocaosPostCommitError`
/ `RocaosPoisonedError`. Tests arm the four failure points in builds with
`-d:rocaosFaultInjection`; production builds do not contain them.

**Downgrade:** builds older than this one do not know op `24`. They treat a batch frame at the end
of the WAL as a torn tail (and drop that batch), and refuse the store as corrupt if frames follow.
The same holds for builds that do not know ref updates and a frame that carries them.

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

`tests/test_rocaos_batch_refs.nim` (shard 1) holds the release gates of multi-ref batches: a stale
ref rejects everything, readers see old or new objects and refs, and images of a power cut at
every WAL byte and around every slab, `.ridx` and snapshot write recover all or nothing.

`tests/test_rocaos_batch_pack.nim` (`ROCAOS_CHECK_STAGE=nim ROCAOS_CHECK_SHARD=3` in `scripts/check_rocaos.sh`):

```sh
nim c -r --threads:off -d:release --assertions:on tests/test_rocaos_batch_pack.nim
```

C ABI and Rust coverage runs in the `ffi` and `rust` stages (`tests/test_rocaos_c_ffi.c`,
`rust/rocaos/tests/store.rs`).
