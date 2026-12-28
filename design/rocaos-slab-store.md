# RoCAOS: Rolling Append-Only Slabs, Safe 64-Char Rotary IDs, Full 256-Bit Git Objects, and Standard Git Pack-Deltas for `caosd`

`RoCAOS` speaks full `256-bit` (`64-hex`) Git `blob`, `tree` (including `160000` gitlinks), `commit`, and `.pack` v2 streams at the edges of `caosd`—and links directly into Rust or C via a zero-dependency `1.16 MiB` static archive (`librocaos.a` + `include/rocaos.h`)—while replacing millions of `4 KB` loose files and interior folder-tree wrappers with **rolling append-only `ext4` slab segments** (`pack_delta.000001.slab`, `pack_delta.000002.slab`, ...), **`cells.slab`**, **`handles.wal`**, **`index.snap`**, and **live-reader-safe two-stage garbage collection**.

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
   - Once a segment rolls over and seals, its `(segId, offset)` coordinates **never move** under live readers.
   - **Zero-move fast unlink:** When Stage-2 reclaim drops a sealed segment's live+tombstoned record count to `0`, `RoCAOS` commits `walUnlinkPackSegment` to `handles.wal` first and physically `unlink`s the old segment file from `ext4`.
   - **Crash-ordered sparse evacuation (`compactSparseSegments`):** For partially live sealed segments below a configurable live-byte ratio (default `0.25`), surviving records copy forward verbatim into the active head segment under strict crash ordering: **`fsync` destination segment first -> write and `fsync` atomic `walEvacuatePackSegment` in `handles.wal` second -> `unlink` old segment and `fsync` directory last**.
2. **`index.snap` (`RIS1`) Instant `O(tail)` Startup + Automatic Fallback:**
   - `writeIndexSnapshot` atomically writes `index.snap` (`write` temp -> `fsync` -> `rename` -> `fsync` directory) with a `16-byte` SHA-256 checksum chained to the exact `handles.wal` watermark.
   - On startup, `openRoCaosDiskStore` loads `index.snap` without reading or re-hashing historical slab bytes (`16.17 ms` for `5,000` objects across `6` segments vs `3,887.13 ms` full byte-`0` replay: **`240.3x` faster startup**), lazily `pread`ing historical payloads on demand and replaying only WAL tail frames appended after the snapshot. If `index.snap` is corrupted or out of sync with truncated active tails, `RoCAOS` automatically unlinks `index.snap` and falls back to full byte-`0` WAL replay with zero data loss (while refusing to start with an `IOError` rather than truncating history if a committed sealed segment file is missing or truncated).
3. **First-Class Full `256-Bit` (`64-Hex`) Git `/object` API, `160000` Gitlink GC, and Static C FFI (`librocaos.a`):**
   - `postGitObject256`, `headGitObject256`, `getGitObject256`, and compare-and-swap `pinGitRef256` / `unpinGitRef256` (`P8`) handle full `256-bit` SHA-256 `blob`, `tree`, and `commit` objects uniformly—including `<= 28 B` inline rotary cell blobs and `16 KiB` delta chains.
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
| **`5,000`-Object Cold Startup (`index.snap` `RIS1`)** | **`16.17 ms`** (`1.31 MiB` `index.snap`, `6` segments) | `3,887.13 ms` (full byte-`0` slab + WAL scan) | **`240.3x` faster cold startup** (`+50` WAL tail: `95.7 ms`) |
| **Rolling `8 KiB` Segments (`10` Rolled Segments)** | **`3` zero-live `unlink`ed + `5` sparse compacted** | Stock `git repack` rewrites live packs in place | Zero live-reader moves; `29,895 B` reclaimed; `git fsck` clean |
| **Full `256-Bit` Git + `160000` Gitlink GC** | `blob`/`tree`/`commit` + `<= 28 B` cells + `16 KiB` deltas | Stock `git gc` drops unreferenced `160000` commits | `P1` gitlink survival, `P2` closure, `P5` revival, `P8` CAS refs |
| **Power-Cut & Mid-Write Tear Campaigns** | **`42 / 42` passed** (`38` core + `4` rollover/evac/unlink) | Reopen + idempotent 2nd open + `git index-pack --strict` | **`0` crashes, `0` dangling delta bases, lossless snap fallback** |
| **Static C FFI Library (`librocaos.a` + `rocaos.h`)** | **`1,217,936 B` (`1.16 MiB`)** (`0` warnings `-Wall -Wextra -Werror`) | `gcc` link `114.0 ms`, end-to-end `ext4` C test `217.1 ms` | Drop-in `extern "C"` static library for Rust `caosd` |

---

## 4. Practical Rollout Path in `caosd`

1. **Link `librocaos.a` behind `caosd`'s storage trait:** Dual-write `POST /object`, `HEAD /object/<id>`, `GET /object/<id>`, and CAS ref updates through `include/rocaos.h` (`rocaos_post_object_sha256`, `rocaos_get_object_sha256`, `rocaos_cas_ref_sha256`) while keeping `secrets.git` untouched.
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
