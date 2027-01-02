# Reader doctor, ref snapshots and reader descriptors

## Ref snapshots

`rocaos_reader_open` captures the refs of both namespaces together with the object index, under
the writer's serialization. A reader therefore sees the objects and ref updates of a write batch
both or neither, and keeps that view while the writer goes on. `rocaos_reader_get_ref_sha1`,
`rocaos_reader_get_ref_sha256` and `rocaos_reader_list_refs` read it without a lock (Rust:
`Reader::get_ref`, `Reader::list_refs`).

## Lock-free open: `rocaos_reader_open_dir` (`Reader::open_dir`)

A reader of a store directory without a store handle. It takes no `rocaos.lock`, creates,
truncates and unlinks nothing and copies no file, so it opens while another process writes. It
runs the engine's recovery in memory only: it sees the committed prefix of the log as found on
disk, and what a recovering writer would cut off is left out and reported as a torn tail (which
may simply be an append in progress). It measures the WAL before the slabs and cells, which a
writer makes durable first. An attempt that a reclaiming writer (compaction, index snapshot)
overtook is repeated, up to 200 times.

Writes that a writer still queues in memory are not in the view. A batch whose WAL frame is
written but not yet `fsync`ed may be. A store too damaged to index fails to open.

## `rocaos_reader_doctor` (`Reader::doctor`)

Diagnoses the store from one snapshot reader, while a writer holds `rocaos.lock`. It takes no
lock, calls nothing on the store, leaves no `P3` touches and writes nothing: no scratch copy, no
bytes in `TMPDIR`.

It reports:

* live, tombstoned and reclaimed objects with a pack record, and per segment the live,
  tombstoned and dead bytes;
* WAL segments and bytes, frames since `index.snap`, `cells.slab` size and unreferenced cells;
* a GC and compaction dry run computed in memory: live objects that stage 1 would tombstone,
  tombstoned objects that stage 2 reclaims once their grace is over, and sealed segments below
  half live with their dead bytes;
* with `full_scrub`, the findings of `Reader::scrub` over every committed byte;
* broken references (a ref, tree or commit naming a missing or unreadable object).

Limits, compared with `rocaos doctor` (which opens a private copy and runs GC and compaction on
it):

* Reachability starts at refs, handle entries, workspace leaves and pinned mount snapshots and
  follows the commit horizon, like GC. Cells are not part of the dry run.
* The dry run does not predict how many bytes compaction would write; `reclaimable_bytes` is the
  dead bytes of the compactable segments now.
* The WAL is listed as it is on disk during the call; everything else is as of the reader's open.
* The report has no torn-tail flag; a lock-free reader has one beside it
  (`Reader::torn_tail`).

The cost of the call is linear in the number of indexed records, plus reading every reachable
tree and commit, plus the scrub. The call itself does not stall the writer. Only
`rocaos_reader_open` is a store call.

`rocaos doctor`, `GET /admin/doctor` and the web UI are built on this call
([`FAST_PACK_PUSH_AND_DOCTOR.md`](FAST_PACK_PUSH_AND_DOCTOR.md)).

## Descriptors and `ext4` scaling

A reader `dup`s `cells.slab` and every slab: `N_sealed + 2` descriptors. A sealed segment's
`.ridx` is `mmap`ed once by the writer and shared by all readers, so no reader opens it. The
mapping keeps the inode alive after a compaction unlinks the file. `scrub` opens a `.ridx` by name
only while it checks that segment (one extra descriptor per running scrub) and, if the file has
been unlinked, reads the mapping instead. Only a sealed segment without a mapped index (a damaged
slab, or a failed index write) still has its `.ridx` descriptor taken at open.

With `R` readers open on a store of `N` sealed segments, the process holds about `R * (N + 2)`
descriptors (before: `R * (2N + 2)`), and `rocaos_reader_open` makes `N` fewer path lookups on
`ext4`. Descriptors of an unlinked slab keep its blocks allocated until the last reader closes,
so long-lived readers delay the space that compaction gives back. The mappings add address space
and page cache, not descriptors. `rocaos_reader_open` also copies the refs and the handle and
workspace roots, so its cost grows linearly with their number.
