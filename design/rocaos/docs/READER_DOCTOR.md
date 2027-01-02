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
tree and commit, plus the scrub. The examination and scrub run without holding `storeLock` or
`rocaos.lock` (only `rocaos_reader_open` acquires `storeLock` briefly to duplicate slab descriptors,
while `rocaos_reader_open_dir` takes no writer lock at all). On physical `ext4` (`20,000` preloaded
objects, `1 MiB` slabs, `150` durable `syncEveryCommit = true` 4-object + 2-ref `WriteBatch` commits
in [`src/bench_reader_doctor_ext4.nim`](../src/bench_reader_doctor_ext4.nim), recorded in
[`results/rocaos_wave8_ext4_reader_doctor.json`](../results/rocaos_wave8_ext4_reader_doctor.json)):

| Concurrent diagnostic arm | Full-scrub runs | Writer `WriteBatch` commit `p50 / p95 / p99` | Writer `storeLock` wait `p99` |
|---|---:|---:|---:|
| Writer alone | `0` | `6,836.2 / 7,732.7 / 8,127.5 µs` | `0.6 µs` |
| Beside `openLockFreeReader` + `doctor(fullScrub=true)` (`rocaos doctor`) | `3` (`3` healthy) | `7,129.2 / 8,016.5 / 8,453.2 µs` | `0.5 µs` |
| Beside `openSnapshotReader` + `doctor(fullScrub=true)` (`GET /admin/doctor`) | `3` (`3` healthy) | `7,046.0 / 8,035.9 / 8,715.4 µs` | `0.4 µs` |

Writer lock wait stays sub-microsecond at `p99` (`0.4–0.6 µs`), demonstrating near-zero lock
contention while background full-scrub disk reads add modest storage I/O tail latency (`8.13 ms`
alone vs `8.45 ms` with directory doctor and `8.72 ms` with shared-reader doctor).

`rocaos doctor`, `GET /admin/doctor` and the web UI are built on this call
([`FAST_PACK_PUSH_AND_DOCTOR.md`](FAST_PACK_PUSH_AND_DOCTOR.md)).

## Descriptors and `ext4` scaling

A reader `dup`s `cells.slab` and every slab: `N_sealed + 2` descriptors. A sealed segment's
`.ridx` is `mmap`ed once by the writer and shared by all readers, so no reader opens it. The
mapping keeps the inode alive after a compaction unlinks the file. `scrub` opens a `.ridx` by name
only while it checks that segment (one extra descriptor per running scrub) and, if the file has
been unlinked, reads the mapping instead. Only a sealed segment without a mapped index (a damaged
slab, or a failed index write) still has its `.ridx` descriptor taken at open.

With `R` readers open on a store of `N` sealed segments, the process holds `R * (N + 2)` reader
descriptors (before Wave 8.1 at `e671720`: `R * (2N + 2)`), and `rocaos_reader_open` makes `N`
fewer path lookups on `ext4`. Measured on physical Linux `ext4` (`100,000` cold-tiered objects,
`overlay = 0`, `300` opens/arm, `/proc/self/fd` inspection; `RLIMIT_NOFILE` raised above default
`1024` for the `175+`-segment `8`-reader stress arm):

| Arm (`100k` objects, `ext4`) | Version | Segs (`Total / Sealed`) | Writer FDs | `+1` Reader FDs (`+8` Readers, post-close leak) | `rocaos_reader_open` `p50 / p95 / p99` |
|---|---|---:|---:|---:|---:|
| `16 MiB` slabs | Pre-Wave 8.1 (`e671720`) | `2 / 1` | `+5` | `+4` (`+32`, leak `0`) | `4.50 / 4.70 / 8.38 µs` |
| `16 MiB` slabs | Wave 8.1+ (shared `.ridx` `mmap`) | `2 / 1` | `+5` | `+3` (`+24`, leak `0`) | `3.41 / 3.84 / 9.80 µs` |
| `1 MiB` slabs | Pre-Wave 8.1 (`e671720`) | `13 / 12` | `+16` | `+26` (`+208`, leak `0`) | `23.66 / 31.70 / 40.29 µs` |
| `1 MiB` slabs | Wave 8.1+ (shared `.ridx` `mmap`) | `12 / 11` | `+15` | `+13` (`+104`, leak `0`) | `7.39 / 10.58 / 16.08 µs` |
| `64 KiB` slabs | Pre-Wave 8.1 (`e671720`) | `183 / 182` | `+186` | `+366` (`+2,928`, leak `0`) | `332.01 / 356.50 / 366.62 µs` |
| `64 KiB` slabs | Wave 8.1+ (shared `.ridx` `mmap`) | `176 / 175` | `+179` | `+177` (`+1,416`, leak `0`) | `65.00 / 80.91 / 88.19 µs` |

Eliminating per-segment `ext4` pathname `.ridx` `open` syscalls drops per-sealed-segment open cost
from `~1.82 µs` and `+2` FDs to `~0.37 µs` (`dup` only) and `+1` FD (`5.1x` faster `p50` and `4.2x`
faster `p99` on the `64 KiB` high-segment-count arm, and `3.2x` faster `p50` on the `1 MiB` arm; at
`16 MiB` with `1` sealed segment `p50` drops from `4.50` to `3.41 µs` while `p99` single-syscall
jitter is `8.38` vs `9.80 µs`).

**`RLIMIT_NOFILE` sizing requirement:** Although descriptor usage per reader is halved from
`2N_sealed + 2` to `N_sealed + 2`, a process holding one writer (`3 + N_total` FDs) and `R`
concurrent snapshot readers still requires `3 + N_total + R * (N_sealed + 2)` file descriptors
(e.g., `+1,416` reader FDs across `8` concurrent readers at `175` sealed segments, exceeding a
default `1024` soft `ulimit -n`). Size `RLIMIT_NOFILE` to at least
`3 + N_total + R_max * (N_sealed + 2) + 256` (or keep production `segment_mb >= 16..64` so
`N_sealed` stays small). Descriptors of an
unlinked slab keep its blocks allocated until the last reader closes, so long-lived readers delay
the space that compaction gives back. The mappings add address space and page cache, not
descriptors. `rocaos_reader_open` also copies the refs and the handle and workspace roots, so its
cost grows linearly with their number.
