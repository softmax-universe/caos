# Power-cut, bit-flip and concurrent-reader soak

`tests/test_rocaos_powercut_soak.nim` drives the whole engine with seeded random operations and
damages copies of the store on the way. `scripts/check_rocaos.sh` runs it, then
`tests/test_rocaos_soak_regressions.nim`, one deterministic case per defect found.

## Running it

| Variable | Default | Meaning |
| --- | --- | --- |
| `ROCAOS_SOAK_STEPS` | 160 | operations per seed; a campaign every 40 |
| `ROCAOS_SOAK_SEEDS` | 4 | seeds `1..N` |
| `ROCAOS_SOAK_SEED` | unset | run this one seed |
| `ROCAOS_SOAK_KEEP` | unset | keep the store directories under `$TMPDIR` |
| `ROCAOS_LIB_PATH` | unset | `librocaos.so`; also checks the C ABI's `-6` |

```sh
nim c --threads:on --mm:atomicArc -d:useMalloc -d:release --assertions:on \
  -o:/tmp/soak tests/test_rocaos_powercut_soak.nim
ROCAOS_SOAK_SEEDS=50 ROCAOS_SOAK_STEPS=1200 /tmp/soak
```

The default run takes about 10 s (compiling not counted) in a sandbox on an overlay filesystem.
A failure names its seed and step; the same seed and step count replay it.

## Operations

SHA-1 and SHA-256 commits with `160000` gitlinks, compressible and similar blobs (zlib, delta
chains), handle writes into cells and slabs, workspace leaves, mounts, moves, 3-way merges,
round trips through the cached 128-bucket IBLT prefix, spliced tree checkpoints, both GC
stages, a commit horizon of 4..11, sparse compaction, `index.snap`, hot backups and reopen.
Segments and WAL files are 4 KiB, so rollover and eviction to `.ridx` happen all the time.
One second thread holds a snapshot reader, reads and scrubs while the writer goes on.

The test keeps its own copy of everything written. No successful read may differ from it, and
all that is reachable within the horizon, from handles and from workspaces must be readable.

## Power cuts

`M` is the synced store; one more write is in flight. In a copy, the newest WAL file is cut
inside the write's last frame, the newest slab and `cells.slab` anywhere at or past their length
in `M`, and unfinished `index.snap.tmp.*` and `.ridx.tmp` files are added. Open must give back
exactly `M`, scrub clean, and take further writes.

This models ordered `fsync`, not reordering inside the device, and does not cut in the middle of
a GC, compaction or checkpoint.

## Bit flips

One bit per copy, always in the interior: the test first writes one more frame. Damage in what
the very last WAL frame commits cannot be told from a torn write, so open rolls that commit back
(`tests/test_rocaos_disk_crash.nim`, campaigns 22, 37 and 38); `scrub_dir` run before such an
open still reports damaged cells and slab records, but not a damaged last frame of the newest
WAL file.

`scrub_dir` (and `rocaos_scrub_dir`) must report the place and change
nothing. Then open:

| Damaged | Finding | Open and reads |
| --- | --- | --- |
| sealed `.slab` | `record_header` / `record_checksum` at the record | refused, or the record reads as damaged; no write; `reader.scrub` finds it |
| `cells.slab` (committed span) | `cell_*`, segment 0, inside the span | the same |
| WAL, any frame but the newest file's last | `wal_frame` at the frame | refused, or nothing lost because `index.snap` supersedes it |
| `.ridx` | `ridx_*` | derived data: rebuilt byte for byte, nothing lost |
| `index.snap` | `snapshot_checksum` | refused if it holds the only history, else rebuilt from the whole WAL |

"Refused" means `ROCAOS_ERR_CORRUPTION` with every file unchanged. Refusal is not required
for the last two rows because the other copy is complete; the test checks that nothing
observable differs.

One blind spot remains, as documented for the scrubber: an external-reference head cell carries
no check of its own, so `scrub_dir` can only judge it once `index.snap` names its span. When
that happens the run counts it (`unnamed`) and `reader.scrub` still has to find it.

## Defects found and fixed

1. A sealed tree or commit stored as a delta could become unreadable during WAL replay, so an
   intact store refused to open after a power cut: compaction had removed a segment in the
   delta chain that the `index.snap` on disk still pointed into. The snapshot is now renewed
   before such a segment is unlinked.
2. The same symptom when the base had been copied past the snapshot's watermark: replay now
   reads everything the frames before have committed.
3. A damaged record header in a sealed slab made open rebuild its `.ridx` from that header. A
   slab that does not verify is no longer re-indexed.
4. `scrub_dir` took a damaged last frame of an older WAL file for a write in progress.
5. A damaged cell reused by a replayed commit raised `AssertionDefect` out of open.
6. The empty SHA-1 and SHA-256 workspaces have the same step id, so mounting one replaced the
   pinned snapshot of the other and the store failed its own audit and snapshot checks.
