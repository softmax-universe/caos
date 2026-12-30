# RoCAOS: Rolling Append-Only Slabs, Safe 64-Char Rotary IDs, Full 256-Bit Git Objects, and Standard Git Pack-Deltas for `caosd`

`RoCAOS` speaks full `256-bit` (`64-hex`) Git `blob`, `tree` (including `160000` gitlinks), `commit`, and `.pack` v2 streams at the edges of `caosd`—and links directly into Rust or C via a zero-dependency `1.16 MiB` static archive (`librocaos.a` + `include/rocaos.h`)—while replacing millions of `4 KB` loose files and interior folder-tree wrappers with **rolling append-only `ext4` slab segments** (`pack_delta.000001.slab`, `pack_delta.000002.slab`, ...), **`cells.slab`**, **`handles.wal`**, **`index.snap`**, and **live-reader-safe two-stage garbage collection**.

## Transparent compression on ordinary `/object` writes (Milestone 2)

`postGitObject160` / `postGitObject256` and both C `rocaos_post_object_*` functions now
choose raw/zlib full objects or standard Git COPY/INSERT deltas automatically for blobs,
trees and commits. Recent same-kind, same-hash size-bucket rings use rolling sketches;
chains have at most 16 edges and compressed bytes are used only when smaller. No handle
API, zlib library or extra C linker dependency is needed. Reclaimed base ids retain their
physical slab records while any surviving delta needs them; those records are counted,
snapshotted and evacuated, so GC never orphans a live chain.

Old raw `RPK1` records and `RIS1` v1/v2 snapshots remain readable. Framed kind bits and
`RIS1` v3 carry exact stored lengths and base metadata. **Do not downgrade a framed store.**
A cold open refuses mid-file damage with `ROCAOS_ERR_CORRUPTION` and no disk mutations. As for
raw records, a snapshot reopen does not read old payloads; damage there is reported as
`ROCAOS_ERR_CORRUPTION` when the object is read. EOF tears still recover. The 16.17-ms
measurement below predates compression.

See [the format and safety notes](rocaos/docs/OBJECT_COMPRESSION.md). Tests compare Layer-1
allocated bytes (`st_blocks * 512`, including WAL/snapshot/dirs) against real compressed
loose Git files via Nim and the SHA-1/SHA-256 C ABI, including edited trees, depth-16
chains, reopen, rollover, GC, sparse evacuation, tears and corruption (including corrupting
the last pack record in the active segment followed by valid independent WAL operations in
that same segment, which refuses with `ROCAOS_ERR_CORRUPTION = -6` and zero disk changes).

---

## 1. What Hurts in `caosd` Today

`caosd` currently faces a painful trade-off between **packs** and **loose files** (`design/loose-object-store.md`, `design/caos-store-and-gc.md`):

1. **The `4 KB` `ext4` Block Tax on Tiny Loose Files (`10.9 GiB` on disk for `1.30M` objects):**
   In `caosd-prod`, `79.8%` of all objects are `<= 2 KiB` and the median object is `294 B`. Because `ext4` allocates a full **`4,096-byte` (`4 KB`) physical block** and **1 inode** per file, exploding `1.30M` objects (`~2.5-3.3 GiB` packed) takes **`10.9 GiB` on disk** (`6.6 GiB` apparent) and `1.30M` inodes, while large fetches burn extra CPU recompressing loose files on the fly.
2. **`63%`-`83%` of Stored Objects Are Just Folder-Tree Wrappers:**
   In `caosd-prod`, `623,181` of `991,823` objects (`62.8%`, median `160 B`) are Git `tree` directory wrappers (`81%-83%` in nested depth-5 working sets). Every single-file update writes and syncs a fresh chain of parent `tree` files up to the root, turning one `20-byte` config update into `6` separate `4 KB` files (`24 KB` on disk) and `6` file `fsync`s.
3. **Packing and Garbage Collection Are Off:**
   - **Live-reader crashes:** Stock `git repack` rewrites `.pack` files underneath live in-process `gix` readers (triggering fixed slot-table panics and truncated `upload-pack` streams), yet leaving pushes unpacked grew `caosd-dev` to `8,583` packs and slowed tests from `2m 28s` to `68m 39s`.
   - **Reachability != liveness (including `160000` gitlinks):** About `90%` of the store (`ArgTree`s, sub-run outputs, trace blobs, and `160000` gitlinked source commits attached inside session trees) is addressed by bare hash from Redis, tickets, context windows, or gitlinks rather than direct `refs/`. Running stock `git gc` deletes live data and gitlinked source commits.

---

## 2. How `RoCAOS` Solves All Three in Production

### A. `64-Character` Safe-Keyboard Rotary IDs (`Sum = Content`, `Difference = Context`)

Every commit record is a fixed **`64-byte` ASCII string** (`1` CPU cache line; `64` records = `1` `4,096-byte` `ext4` page) built from **`83` safe keyboard characters** (printable non-space ASCII minus `11` quote, backtick, backslash, dollar, slash, wildcard, and URL hazard characters).

Each record holds `32` character pairs `(u, v)`. Arithmetic modulo `83` splits every pair cleanly in two:
- **Content Sum `(u + v) mod 83`:** The immutable **`200-bit` SHA-256 content fingerprint** plus a record-type tag. Internal deduplication indexes by this sum, while every plain blob is simultaneously indexed under its full **`256-bit` (`64-hex`) Git blob SHA-256** (`SHA256("blob <len>\0<body>")`).
- **Address Dial `(u - v) mod 83`:** Holds the **5-level `ArgTree` folder path**, **sender `fd00::/8` overlay IPv6 address**, and **reader permission ID**.

Stepping `u` up by `k` and `v` down by `k` (`(u + k, v - k) mod 83`) shifts the address dial while `(u + v) mod 83` stays **unchanged**. Mounting or currying an `ArgTree` under a new folder prefix takes **`~20 ns` per record** (and stamping a sender's IPv6 route takes **`~272 ns`**) with **zero rehashing and zero interior Git `tree` objects**.

### B. Body-less Inline Small Commits, Zero-Padding UDP Packets, and Standard Git Pack-Deltas

- **Tiny writes live inside the `64-byte` ID itself:** Writes up to `28 B` (with a rotatable `ArgTree` path), `32 B` raw, or `17 B` encrypted to a reader permission ID sit directly inside one `64-byte` record in `cells.slab` with **no separate blob file**.
- **Medium writes fit in one UDP packet:** Payloads up to **`864 B`** pack into `1` head record + `1..18` continuation records (`K * 64 B`, `1 <= K <= 19`, `<= 1,216 B` payload inside `1,280 B` IPv6 MTU) with **zero dummy padding**.
- **Git's own `COPY`/`INSERT` pack-deltas (`gitformat-pack(5)`):** A small edit to a `16-32 KB` file produces `~22-35 B` of standard Git delta bytecode (`32 B` base Git blob SHA-256 + delta), shipping over UDP as **one `192-byte` (`3`-record) commit** and exporting stored `OBJ_OFS_DELTA` streams directly into `.pack` v2 files accepted by `/usr/bin/git index-pack --strict` and `git fsck --full`.

### C. Rolling Slab Segments, Zero-Move Reclamation, `index.snap` Fast Startup, and Full `256-Bit` Git + C FFI

1. **Rolling Append-Only Slab Segments + Live-Reader-Safe Reclamation (`P10`):**
   - Large blobs (`> 864 B`), large deltas (`> 832 B`), Git `tree`s, and Git `commit`s append to numbered segments `pack_delta.000001.slab`, `pack_delta.000002.slab`, ... (`256 MiB` default cap, configurable down to `4 KiB` in tests; jumbo single objects larger than the cap land cleanly in dedicated segments).
   - Once a segment rolls over and seals, its `(segId, offset)` coordinates **never move** on disk. Note on concurrency scope (`include/rocaos.h`): all C ABI calls on a `rocaos_store_t*` handle are currently serialized under one caller mutex, so decoupled lock-free `pread` readers running concurrently alongside `rocaos_compact_segments` are not yet enabled.
   - **Zero-move fast unlink:** When Stage-2 reclaim drops a sealed segment's live+tombstoned record count to `0`, `RoCAOS` commits `walUnlinkPackSegment` to `handles.wal` first and physically `unlink`s the old segment file from `ext4`.
   - **Crash-ordered sparse evacuation (`compactSparseSegments`):** For partially live sealed segments below a configurable live-byte ratio (default `0.25`), surviving records copy forward verbatim into the active head segment under strict crash ordering: **`fsync` destination segment first -> write and `fsync` atomic `walEvacuatePackSegment` in `handles.wal` second -> `unlink` old segment and `fsync` directory last**.
2. **`index.snap` (`RIS1`) Instant `O(tail)` Startup + Automatic Fallback:**
   - `writeIndexSnapshot` atomically writes `index.snap` (`write` temp -> `fsync` -> `rename` -> `fsync` directory) with a `16-byte` SHA-256 checksum chained to the exact `handles.wal` watermark.
   - On startup, `openRoCaosDiskStore` loads `index.snap` without reading or re-hashing historical slab bytes (`16.17 ms` vs `3,887.13 ms` byte-`0` replay on the earlier raw `5,000`-object store, and **`13.31 ms` / `45.23 ms` / `146.03 ms`** across **`5,000` / `20,000` / `50,000`** compressed+delta objects in `RIS1` v3 — linear slope **`2.95 ms / 1,000 objects`**, `8.0x–9.9x` faster than `23.46 ms / 1k` byte-`0` WAL replay; note that a loose-object store needs `0 ms` index load at open and `1.78 ms / 1k` if enumerated, and linear `RIS1` loading projects to `~3.8 s` / `~207 MiB` at `1.3M` objects unless switched to a flat `mmap` index). Warm `index.snap` open checks committed sealed segment existence/lengths and scans the post-snapshot active tail without re-reading older historical payloads at open; any damaged byte in the checkpointed prefix returns `ROCAOS_ERR_CORRUPTION` (`-6`) when read via `rocaos_get_object_*`. If `index.snap` itself is corrupted or out of sync with truncated active tails, `RoCAOS` falls back to full byte-`0` WAL replay (refusing with `ROCAOS_ERR_CORRUPTION` and zero disk mutations whenever valid data or WAL frames follow a corrupt record).
3. **First-Class Full `256-Bit` (`64-Hex`) Git `/object` API, `160000` Gitlink GC, and Static C FFI (`librocaos.a`):**
   - `postGitObject256`, `headGitObject256`, `getGitObject256`, and compare-and-swap `pinGitRef256` / `unpinGitRef256` (`P8`) handle full `256-bit` SHA-256 `blob`, `tree`, and `commit` objects uniformly—including `<= 28 B` inline rotary cell blobs and `16 KiB` delta chains.
   - The same operations exist for `40-hex` Git SHA-1 ids (`postGitObject160`, `rocaos_*_sha1`), which is what live `caosd` uses, with `.pack` v2 export for `--object-format=sha1` repositories. SHA-1 is computed without collision detection.
   - Enforces CAOS `P2` write-barrier closure on `tree` and `commit` uploads, `P3` touch-epoch grace extension on `HEAD`/`GET`, `P5` transitive tombstone revival (`410 Gone, Recoverable -> 200 OK` when referenced by a new tree or commit), and **`P1` `160000` gitlink traversal** during GC so imported source commits attached inside session trees survive Stage-1 and Stage-2 collection.
   - Compiles to a standalone `1.16 MiB` C static archive (`librocaos.a` + `include/rocaos.h`) with zero external runtime dependencies (`-lm` only), ready to link directly into `caosd` via Rust `extern "C"` FFI.

---

## 3. Measured `ext4` Disk, Startup, Compaction, Power-Cut, and C FFI Results

Measured on Linux `ext4` (`statfs` magic `0xef53`, `4,096 B` blocks) across the `500`-write depth-5 working-set benchmark (`results/rocaos_ext4_benchmark.json`) and the `5,000`-object rolling-segment, snapshot, `256-bit` Git, and C FFI benchmark (`results/rocaos_v2_prod_benchmark.json`):

| Metric on Linux `ext4` (`4,096 B` Blocks) | `RoCAOS` Engine | Loose Git / Cold Baseline | Measured Ratio / Outcome |
| :--- | ---: | ---: | :--- |
| **Physical `ext4` Disk (`500`-Write Depth-5 Trace)** | **`311,296 B` (`304 KiB`)** | `13,950,976 B` (`13.30 MiB`) | **`44.82x` less physical disk** |
| **Apparent File Bytes (`st_size`)** | **`295,989 B`** | `2,113,204 B` | **`7.14x` fewer logical bytes** |
| **Filesystem Inodes Consumed** | **`4` inodes** (`1` dir + `3` files) | `3,259` inodes (`3,000` files + `259` dirs) | **`814.8x` fewer inodes** |
| **Interior + Root Git `tree` Files Written** | **`0` interior** (built on demand at Git edge) | `2,500` trees (`83.3%` of `3,000` objects) | Eliminates per-write folder-tree churn |
| **Durable `16`-Op Batch Write Throughput** | **`1,455 writes/s`** (`343.7 ms`, `69` `fsync`s) | `49.0 writes/s` (`10,210.2 ms`, `5,494` `fsync`s) | **`29.71x` higher durable throughput** |
| **Unbatched `1`-Op Durable `fsync` Rate** | **`147.7 writes/s`** | `25.9 writes/s` (`~6` objects synced/write) | **`5.70x` faster single-request sync** |
| **`5,000`-Object Cold Startup (`index.snap` `RIS1`)** | **`16.17 ms`** (`1.31 MiB` `index.snap`, `6` segments) | `3,887.13 ms` (full byte-`0` slab + WAL scan) | **`240.3x` faster than byte-`0` replay** at `5,000` objects only, not vs loose startup (`+50` WAL tail: `95.7 ms`) |
| **Rolling `8 KiB` Segments (`10` Rolled Segments)** | **`3` zero-live `unlink`ed + `5` sparse compacted** | Stock `git repack` rewrites live packs in place | Zero live-reader moves; `29,895 B` reclaimed; `git fsck` clean |
| **Full `256-Bit` Git + `160000` Gitlink GC** | `blob`/`tree`/`commit` + `<= 28 B` cells + `16 KiB` deltas | Stock `git gc` drops unreferenced `160000` commits | `P1` gitlink survival, `P2` closure, `P5` revival, `P8` CAS refs |
| **Power-Cut & Mid-Write Tear Campaigns** | **`42 / 42` passed** (`38` core + `4` rollover/evac/unlink) | Reopen + idempotent 2nd open + `git index-pack --strict` | **`0` crashes, `0` dangling delta bases, lossless snap fallback** |
| **Static C FFI Library (`librocaos.a` + `rocaos.h`)** | **`1,217,936 B` (`1.16 MiB`)** (`0` warnings `-Wall -Wextra -Werror`) | `gcc` link `114.0 ms`, end-to-end `ext4` C test `217.1 ms` | Drop-in `extern "C"` static library for Rust `caosd` |

### Four-Way Replay (Separating Ring-Free Compressed Slabs from Ring & Tree-Free Paths) and `5k -> 50k` `index.snap` Scaling on Linux `ext4`

`src/bench_caos_replay.nim` replays one `142`-step multi-edit trace (`383` logical file edits producing `1,350` canonical SHA-1 Git objects: `383` blobs [`76.2% <= 2 KiB`], `825` trees [`61.1%`], `142` commits) through four arms on Linux `ext4` (`0xef53`; `results/rocaos_4way_replay_benchmark.json`):

| Arm (`142` steps, `1,350` SHA-1 objects on `ext4`) | Physical Disk (`st_blocks * 512`) | Inodes | Batched Writes/s (`fsync`s) | Random `GET` `p50 / p99` | Two-Stage GC + Compaction | History Retained |
| :--- | ---: | ---: | ---: | ---: | ---: | :--- |
| **(a) Loose `ext4` Git store (`zlib -1`, fanout + `fsync` + `rename`)** | `6,606,848 B` (`6.30 MiB`) | `1,608` | `58.1 /s` (`2,907`) | `15.8 / 25.0 us` | `417.0 ms` | Full (`142` commits) |
| **(b) Layer-1 Pure Slabs + zlib/deltas (`rocaos_post_object_sha1`, zero ring math)** | **`987,136 B` (`6.69x` smaller)** | **`17` (`94.6x` fewer)** | **`254.6 /s` (`293`, `4.38x`)** | **`15.7 / 23.0 us`** | **`37.2 ms` (`11.2x`)** | Full (`142` commits) |
| **(c) Layer-1 Slabs + `LiquidRing16` / `SolidSisRing1024` rings** | `1,052,672 B` (`6.28x` smaller) | `18` | `178.5 /s` (`443`, `3.07x`) | `15.6 / 23.1 us` | `35.1 ms` | Full + ring digests |
| **(d) Layer-2 Tree-Free `64-Byte` Rotary Stream + `8` boundary Git seals** | **`565,248 B` (`11.69x` smaller)** | **`14`** | **`469.4 /s` (`159`, `8.07x`)** | **`16.5 / 26.8 us`** | **`11.0 ms`** | `8` boundary seals |

- **`5k -> 20k -> 50k` `index.snap` (`RIS1` v3) Scaling (`ext4`, warm page cache):** Reopen takes **`13.31 ms`** (`5k`, `835 KiB` snap) -> **`45.23 ms`** (`20k`, `3.19 MiB` snap) -> **`146.03 ms`** (`50k`, `7.96 MiB` snap) — linear slope **`2.95 ms / 1,000 objects`** (`8.0x–9.9x` faster than byte-`0` cold WAL replay at `23.46 ms / 1k`; loose `open` needs `0 ms` index load and `1.78 ms / 1k` if enumerated; post-reopen random `GET` `p50` stays flat at `19.4–21.1 us`).

---

## 4. Practical Rollout Path in `caosd`

1. **Link `librocaos.a` behind `caosd`'s storage trait:** Dual-write `POST /object`, `HEAD /object/<id>`, `GET /object/<id>`, and CAS ref updates through `include/rocaos.h` (`rocaos_post_object_sha1`, `rocaos_get_object_sha1`, `rocaos_cas_ref_sha1`, or their `_sha256` forms) while keeping `secrets.git` untouched.
2. **Keep `/usr/bin/git` at import and fetch edges:** Ingest incoming `git push` / `POST /git/import` packs directly into rolling `pack_delta.<seg>.slab` files without exploding into `4 KB` loose files, and serve `upload-pack` from stored `COPY`/`INSERT` `OBJ_OFS_DELTA` streams.
3. **Enable `index.snap` checkpoints + two-stage segment GC:** Write `index.snap` periodically and on clean shutdown for `< 20 ms` restarts, run Stage-1 tombstoning across two grace windows so revival counters confirm zero unexpected root misses, and enable Stage-2 zero-live segment `unlink` plus background `compactSparseSegments(0.25)`.

### Reproduce All `ext4`, Rolling-Segment, `index.snap`, `256-Bit` Git, C FFI, and Power-Cut Suites

```sh
OMP_NUM_THREADS=2 nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
  --nimcache:/tmp/nimcache_rocaos_ext4 -o:/tmp/test_rocaos_disk_crash \
  design/rocaos/tests/test_rocaos_disk_crash.nim && /tmp/test_rocaos_disk_crash

OMP_NUM_THREADS=2 nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
  --nimcache:/tmp/nimcache_rocaos_v2 -o:/tmp/test_rocaos_v2_prod \
  design/rocaos/tests/test_rocaos_v2_prod.nim && /tmp/test_rocaos_v2_prod

rm -rf /tmp/nimcache_rocaos_ext4 /tmp/nimcache_rocaos_v2 /tmp/test_rocaos_disk_crash /tmp/test_rocaos_v2_prod
```
