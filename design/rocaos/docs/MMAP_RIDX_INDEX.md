# Sealed-segment `.ridx` indexes

Every sealed `pack_delta.<seg>.slab` has a `pack_delta_<seg>.ridx` beside it: an immutable,
sorted index of the segment's records, mapped read-only (`std/memfiles`). Snapshot readers
search the mapped files instead of copying the writer's tables.

The name has `_`, not `.`, after `pack_delta`: the C test suites take every `pack_delta.*` file to
be a slab and every entry of a store directory to be a regular file.

## Format (big-endian)

| Bytes | Field |
| --- | --- |
| 4 | magic `RRX1` |
| 4 + 4 + 4 | version `1`, segment id, record count `n` |
| 256 x 4 | cumulative count of keys by first byte (fanout) |
| n x 32 | object ids, sorted |
| n x 52 | `offset u64`, `storedLen u32`, `rawLen u32`, `kind u8`, 3 zero bytes, `baseKey 32B` |
| 32 | SHA-256 of all preceding bytes |

`kind` is the `RPK1` record kind (object type, hash namespace, delta and zlib flags). Delta depth
is not stored: it follows from the `baseKey` chain.

## Life cycle

- Written when a segment seals (rollover, including the rollovers compaction causes) as
  temporary file, `fsync`, `rename`, directory `fsync`. Slab data is `fsync`ed first.
- Removed before its slab is unlinked. Readers keep their mapping and their `dup`ed slab
  descriptor.
- At open, each file is checked (magic, lengths, digest, fanout and key order) and compared with
  the recovered index. A missing, damaged or outdated file is **rebuilt**: it holds nothing that
  `index.snap` and the WAL do not. Nothing is written when open refuses a store. Stores from
  earlier builds get their files on first open; earlier builds ignore the files.
- A file that cannot be written (for example on a full disk) leaves its segment uncopied to an
  index; readers then copy those entries, and a later rollover, snapshot or reader open retries.
- Damaged *slab* bytes are still found by the record tag and object hash on read
  (`ROCAOS_ERR_CORRUPTION`).

## Reader open

A reader takes:

1. a reference to each mapped index and its **state bits**, 2 bits per entry (stale, delta base
   only, live, tombstoned), newest segment first;
2. a copy of the **overlay**: records of the active segment, and objects that can be read through
   cells or a tree recipe;
3. a `dup` of each slab descriptor, and one touch flag byte per sealed entry (zeroed memory).

State bits are never changed once shared. A GC sweep builds new ones (one pass over the sealed
entries, as part of the sweep). A revival makes the next reader open do that pass once.

So the cost is `O(segments + overlay)`. It is not `O(1)` in the strict sense: the overlay grows
with the active segment and with the number of cell-backed blobs and tree recipes, which have no
slab record to index. Lookups are a fanout step and a binary search per segment, newest first.

## What this does not do

**The writer's own index is still in memory in full.** `rocaos_open` decodes `index.snap` into
`RoCaosStore` tables, so writer RAM and open time remain `O(objects)`; at open the `.ridx` files
are also hashed and compared once. Making the writer's index disk-backed needs changes to
`rocaos_store.nim`. The static `uccnim -> unftlc` build has not been tried.

## Measurement

`tests/test_rocaos_ridx_scale.nim`, 100,000 blobs in 1 MiB segments (11 sealed), one sandbox
run on an overlay filesystem, `-d:release`:

| | |
| --- | --- |
| reader open p50 / p99 | 6 us / 20 us |
| copying the writer's record table (what open did before, at least) | 6.4 ms |
| random `GET` p50 / p99 (warm cache) | 2.5 us / 6 us |
| writer reopen from `index.snap` | 189 ms |
| whole test | 10 s |

## Source layout

`src/rocaos_disk.nim` keeps the types, open/recovery and the object API; the rest is in
`src/rocaos_disk_{codec,audit,snapshot,sealed,wal,segments,gc,udp,workspaces}.nim` (included, so
private symbols stay private) and `src/rocaos_disk_ridx.nim` (the file format, a module of its
own, re-exported).
