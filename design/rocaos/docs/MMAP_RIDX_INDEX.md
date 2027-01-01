# Sealed-segment `.ridx` indexes

Every sealed `pack_delta.<seg>.slab` has a `pack_delta_<seg>.ridx` beside it: an immutable,
sorted index of the segment's records, mapped read-only (`std/memfiles`). Snapshot readers
search the mapped files instead of copying the writer's tables, and the writer keeps the clean
objects of sealed segments only there.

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

An index is a function of its slab's record headers: one entry per id, the last record wins,
superseded records included (readers and the writer mark those stale). So a lost file can be
rebuilt byte for byte.

## Life cycle

- Written when a segment seals (rollover, including the rollovers compaction causes) as
  temporary file, `fsync`, `rename`, directory `fsync`. Slab data is `fsync`ed first.
- Removed before its slab is unlinked. Readers keep their mapping and their `dup`ed slab
  descriptor.
- At open, each file is checked. A segment with cold keys (below) is proved by the 64-bit
  checksum that the SHA-256-authenticated `index.snap` records for it; any other by its own
  SHA-256 and a comparison with its slab's headers. A missing, damaged or outdated file is
  **rebuilt** from the slab. Nothing is written when open refuses a store. A slab whose records
  do not all verify their tags is not re-indexed: the file on disk stays and those records are
  served from the writer's memory.
- A file that cannot be written (for example on a full disk) leaves its segment's records in the
  writer's memory; a later rollover, snapshot or reader open retries.
- Damaged *slab* bytes are still found by the record tag and object hash on read
  (`ROCAOS_ERR_CORRUPTION`).

## Reader open

A reader takes:

1. a reference to each mapped index and its **state bits**, 2 bits per entry (stale, delta base
   only, live, tombstoned), newest segment first;
2. a copy of the **overlay**: records of the active segment, and objects that can be read through
   cells or a tree recipe;
3. a `dup` of each slab descriptor and one touch flag byte per sealed entry (zeroed memory). No
   sealed `.ridx` is opened: the shared mapping survives a compaction's unlink
   (`docs/READER_DOCTOR.md`, descriptors and `ext4` scaling).

State bits are never changed once shared. A GC sweep builds new ones (one pass over the sealed
entries, as part of the sweep). A revival makes the next reader open do that pass once.

So the cost is `O(segments + overlay)`. It is not `O(1)` in the strict sense: the overlay grows
with the active segment and with the number of cell-backed blobs and tree recipes, which have no
slab record to index. Lookups are a fanout step and a binary search per segment, newest first.

## The writer's cold tier

`gitObjects256`, `packBlobs`, `packObjectLocs` and `packBlobLocs` are `TierTable`s: a hot
`Table` plus the cold entries of the sealed indexes, behind the same operations. A key is in one
of the two, never both. An object leaves the hot tables at rollover, `index.snap` or open when its
records can be rebuilt exactly from its `.ridx` entry and a small *class* (lifecycle, epochs,
delta depth). A cold entry costs 5 bytes of heap plus 2 bits of state for readers. A write that
changes a cold record moves it back to the hot table until the next rollover or snapshot.

What stays hot: the active segment, blobs a handle refers to, cell-backed blobs, tree recipes,
logical `REF_DELTA` blobs, and records of reclaimed objects.

Costs of a cold object:

- A lookup is a binary search per sealed segment, newest first.
- Tree and commit edges are read from the slab, hashed and parsed (a bounded cache of 4096). GC
  does that for every cold tree and commit. A record that cannot be read raises
  `RoCaosCorruptionError`; it is never taken for a missing object.
- Cold blob payloads are not cached.
- GC sweeps, the full audit and the open that replays a WAL tail still visit every object, and
  take temporary memory for the list of ids.

Before a segment is unlinked its keys move back to the hot tables, and if the `index.snap` on disk
omitted any of them a new one is written first. A crash after the unlink therefore never needs
the removed index.

### `index.snap`

A snapshot with cold entries is `v6` (or `v7` for a shallow history) with bit `0x80` set on the
ring-kind byte of its header, and lists hot records only. After the record table: per segment
the id, entry count and checksum, 2 bits per entry (not cold, live, tombstoned), the classes,
and run lengths of classes over the cold entries. Every earlier snapshot is still read. Earlier
builds refuse a flagged one: they cannot open such a store from its snapshot, and if WAL history
was already pruned they cannot open it at all. A snapshot without cold entries is written as
before. The header layout is unchanged, so the scrubber reads it as it did.

## Measurement

`tests/test_rocaos_ridx_scale.nim`, 100,000 blobs in 1 MiB segments (11 sealed), one sandbox
run on an overlay filesystem, `-d:release`:

| | |
| --- | --- |
| writer open from `index.snap`, all sealed (best of 5) | 4 ms |
| reader open p50 / p99 | 8 us / 22 us |
| random `GET` p50 / p99 (warm cache) | 2.4 us / 4 us |
| writer reopen after GC reclaimed 98,000 objects (their records stay hot) | 184 ms |

The static `uccnim -> unftlc` build has not been tried.

## Source layout

`src/rocaos_disk.nim` keeps the types, open/recovery and the object API; the rest is in
`src/rocaos_disk_{codec,audit,cold,snapshot,sealed,wal,segments,gc,udp,workspaces}.nim` (included, so
private symbols stay private) and `src/rocaos_disk_ridx.nim` (the file format, a module of its
own, re-exported).
