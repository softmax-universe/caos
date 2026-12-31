# Writer lock, rolling WAL and bounded reclamation

## Files

| File | Role |
| --- | --- |
| `rocaos.lock` | Empty; carries the writer's `flock`. Never delete it while a store is open. |
| `handles.<seq>.wal` | WAL segments, `seq >= 1`, six digits or more. The highest one is active. |
| `handles.wal` | Legacy single-file WAL, treated as segment `0`. Read, never appended to. |
| `index.snap` | `RIS1` v6 snapshot, v7 once a [commit horizon](HORIZON_COMMIT_GC.md) was set (v1..v5 are still read). |
| `cells.slab` | 64-byte cells at stable indices; sparse after compaction. |

## One writer

`openRoCaosDiskStore` / `rocaos_open` take `flock(LOCK_EX | LOCK_NB)` on `rocaos.lock` before
reading or changing anything, and hold it until `close`. A second writer, in another process or
the same one, gets `RoCaosLockedError` / `ROCAOS_ERR_LOCKED (-7)` / `RocaosError::Locked` and
nothing on disk changes. The kernel drops the lock when the holder exits. An open that fails for
another reason removes a lock file it had just created.

Snapshot readers take no lock. A forked child must not use or close its parent's handle; a child
that keeps running keeps the inherited descriptor, so the lock survives a parent that dies
without closing. The descriptor is close-on-exec. `flock` is advisory and unreliable on some
network filesystems.

## Rolling WAL

A segment that has reached `maxWalSegmentBytes` (default 64 MiB, minimum 4 KiB,
`rocaos_set_max_wal_segment_bytes`) is closed before the next frame is appended. The old segment
is `fsync`ed first; the new one starts with a `walSegmentHeader` frame (opcode 22) naming the
predecessor's number, length and last 16-byte tag, and is `fsync`ed with the directory.

Recovery reads the segments as one stream and refuses with `ROCAOS_ERR_CORRUPTION`, changing
nothing, on: a gap in the numbering, a header that does not match its predecessor (a shortened or
replaced segment), or a damaged frame followed by a valid one in any later position. A torn tail
of the newest data is truncated, and a segment left empty by that is removed.

## Checkpoints and pruning

`index.snap` v6 records `(coveredWalSegId, coveredWalOffset, coveredWalFrameHash)`. Order:

1. `syncOrdered` (slabs, cells, WAL).
2. `fsync(index.snap.tmp)`, `rename` to `index.snap`, `fsync(dir)`.
3. Unlink every segment older than `coveredWalSegId`, `fsync(dir)`.
4. Compact `cells.slab` if worthwhile.

A power cut between 2 and 3 is finished by the next open. A snapshot of a store still on
`handles.wal` first rolls to a segment, so that the legacy file can be removed.

**After a segment is unlinked, `index.snap` is the only copy of that history.** If it is then
missing or damaged, open returns `ROCAOS_ERR_CORRUPTION` and changes nothing; restore it from a
backup. While every segment from the start is still present, a bad snapshot falls back to a full
replay as before.

## `cells.slab` compaction

Once history has been pruned, a checkpoint rewrites `cells.slab` when the dead space is at least
`max(64 KiB, live space)`: the 4 KiB blocks holding live spans are copied to the same offsets in a
sparse temporary file, which is `fsync`ed and renamed over `cells.slab`, then `fsync(dir)`. Cell
indices never change, so the WAL, the snapshot and readers need no remapping; an open reader keeps
the old file (and its disk space) until it closes. It never runs while a byte-0 replay is still
possible, because that replay needs dead cells too.

## What is and is not bounded

- WAL: only checkpoints free it. Call `rocaos_write_snapshot` periodically (or use
  `snapshotEveryWalFrames` in Nim). Afterwards one segment remains. Expired tree recipes
  (opcode 14) go with the segments that held them.
- `cells.slab`: allocated blocks follow live cells, at worst one 4 KiB block per live span, plus
  what was written since the last checkpoint. The apparent file length keeps growing, so copy
  stores with a sparse-aware tool. The filesystem must support sparse files to save space.
- Pack slabs: unchanged (Stage-2 GC and `compactSparseSegments`).
- **Not bounded yet:** `index.snap` and the in-memory index keep a row for every reclaimed object,
  so both still grow with the number of objects ever written.

## Upgrade

Old stores open unchanged and new writes go to `handles.000001.wal`. There is no downgrade: an
older engine takes no lock, would ignore the new segments and cannot read a v6 snapshot. Stop
every old writer before starting a new one.
