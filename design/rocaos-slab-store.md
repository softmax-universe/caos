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
that same segment, which refuses with `ROCAOS_ERR_CORRUPTION = -6` and zero disk changes). These are synthetic
regressions, not the four-way replay benchmark (item #4a). No new ext4 numbers are
published here: the implementation worker has overlayfs `/tmp`; ext4-only canonical tests
remain mandatory on the target runner. Existing numeric tables are historical.

---

## Old steps stay addressable without stored trees (`caos#686` item #4b)

A step on the tree-free rotary path that will be asked for by its Git `tree` hash has to be
published (`rocaos_checkpoint_tree` / `checkpointHandleTree`). RoCAOS then logs the changed
directory entries only and rebuilds that step's root or subtree on demand, byte for byte.
Unpublished steps have no hash, and unpinned checkpoints are garbage collected. Details and
costs: [rocaos/docs/HISTORICAL_ARGTREE.md](rocaos/docs/HISTORICAL_ARGTREE.md).

---

## Ring commitments vs. Merkle trees: trusted clusters and federated peers

Replacing per-step interior Merkle trees with an additive ring commitment trades tree-structured witnesses for `O(1)` step naming and algebraic linearity:

- **What improves (`O(T)` vs. `O(T * depth * fanout)`):** Every intermediate computation step gets an `O(1)` state name without allocating directory trees, and disjoint or commuting worker diffs merge by vector addition (`merge(base, A, B) = A + B - base`).
- **Wagner `k`-sum sizing & single-gear `SHAKE128` (`16,384` bits = `2,176` serialized bytes):** Against adversarial multi-collisions, `LtHash1024` in `src/rocaos_crypto.nim` uses **`1,024` lanes mod `65537`** (`0..65536`, matching Bellare–Micciancio `LtHash` for `>= 128`-bit post-quantum `SIS_{1024, 65537}` security). Squeezing all `1,024` lanes from one FIPS 202 `SHAKE128` XOF stream with exact zero-bias division-free `2^16 == -1 (mod 65537)` reduction (`lo - hi` on `w != 0xFFFFFFFF`) executes in **`10.14 us/op`** on `ext4` (**`8.66x` faster** than `87.74 us/op` 128-call SHA-256 `SolidSisRing1024`).
- **COW `O(1)` sub-handle mounts instead of Cayley path hashes:** Full-path `LtHash1024` (`H_Lt("L", ns, mode, path, blob_oid) in F_65537^1024`) has zero `SL_2(F_p)` Cayley-hash surface, and `rocaos_workspace_mount` / `rocaos_workspace_move_mount` record child workspaces as copy-on-write domain-separated mount entries (`H_Lt("M", ns, prefix, child_step_id)`), mounting a **`50,000`-file** sub-handle durably on `ext4` in **`12.68 us`** and re-prefixing it in **`22.61 us`** (persisted via `handles.wal` ops `15..21` and `RIS1` v5 `index.snap`, and spliced into canonical SHA-1/SHA-256 Git tree recipes via `rocaos_workspace_checkpoint_tree`).
- **1-RTT `O(Delta)` Rateless IBLT sync vs. untrusted single-file lazy reads:** `src/rocaos_iblt.nim` (`rocaos_workspace_iblt_encode` / `rocaos_workspace_iblt_reconcile`) reconciles `10,000`-entry depth-8 workspaces in 1 RTT (`7,608 B` wire sketch for `Delta = 5`, `30,264 B` for `Delta = 50`) verified against the `16,384`-bit `LtHash1024` commitment (`43` total exported C functions in `include/rocaos.h` + `rust/rocaos::Store`, `61` `Forematics`-verified Metamath theorems). For untrusted single-file lazy fetches—where an unconstrained remainder `root - H(p, x)` proves nothing on its own—callers verify at sub-handle mount boundaries (`verifyMountedSubhandleEntries`), pin boundary Merkle/op-14 checkpoints, or generate an on-demand transparent Module-SIS binary-preimage opening (*LaBRADOR* / *Greyhound* over `Z_65537[X]/(X^64 + 1)`, `~40–50 KiB`, no pairings or trusted setup) off the hot write path.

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
   - Once a segment rolls over and seals, its `(segId, offset)` coordinates **never move** on disk. Concurrency scope (`include/rocaos.h`): calls on a `rocaos_store_t*` writer handle are serialized under one caller mutex, while `rocaos_reader_*` snapshot handles `pread` without it, also during `rocaos_compact_segments` (their `dup`ed descriptors keep unlinked segments readable). A reader sees the state at `rocaos_reader_open`, which is linear in the object count; concurrent read throughput has not been benchmarked. The safe Rust wrapper is in `rust/rocaos`.
   - **Zero-move fast unlink:** When Stage-2 reclaim drops a sealed segment's live+tombstoned record count to `0`, `RoCAOS` commits `walUnlinkPackSegment` to `handles.wal` first and physically `unlink`s the old segment file from `ext4`.
   - **Crash-ordered sparse evacuation (`compactSparseSegments`):** For partially live sealed segments below a configurable live-byte ratio (default `0.25`), surviving records copy forward verbatim into the active head segment under strict crash ordering: **`fsync` destination segment first -> write and `fsync` atomic `walEvacuatePackSegment` in `handles.wal` second -> `unlink` old segment and `fsync` directory last**.
2. **`index.snap` (`RIS1`) Instant `O(tail)` Startup + Automatic Fallback:**
   - `writeIndexSnapshot` atomically writes `index.snap` (`write` temp -> `fsync` -> `rename` -> `fsync` directory) with a `16-byte` SHA-256 checksum chained to the exact `handles.wal` watermark.
   - On startup, `openRoCaosDiskStore` loads `index.snap` without reading or re-hashing historical slab bytes (`16.17 ms` vs `3,887.13 ms` byte-`0` replay on the earlier raw `5,000`-object store, and **`13.31 ms` / `45.23 ms` / `146.03 ms`** across **`5,000` / `20,000` / `50,000`** compressed+delta objects in `RIS1` v3 — linear slope **`2.95 ms / 1,000 objects`**, `8.0x–9.9x` faster than `23.46 ms / 1k` byte-`0` WAL replay; note that a loose-object store needs `0 ms` index load at open and `1.78 ms / 1k` if enumerated, and linear `RIS1` loading projects to `~3.8 s` / `~207 MiB` at `1.3M` objects unless switched to a flat `mmap` index). Warm `index.snap` open checks committed sealed segment existence/lengths and scans the post-snapshot active tail without re-reading older historical payloads at open; any damaged byte in the checkpointed prefix returns `ROCAOS_ERR_CORRUPTION` (`-6`) when read via `rocaos_get_object_*`. If `index.snap` itself is corrupted or out of sync with truncated active tails, `RoCAOS` falls back to full byte-`0` WAL replay (refusing with `ROCAOS_ERR_CORRUPTION` and zero disk mutations whenever valid data or WAL frames follow a corrupt record).
3. **First-Class Full `256-Bit` (`64-Hex`) Git `/object` API, `160000` Gitlink GC, and Static C FFI (`librocaos.a`):**
   - `postGitObject256`, `headGitObject256`, `getGitObject256`, and compare-and-swap `pinGitRef256` / `unpinGitRef256` (`P8`) handle full `256-bit` SHA-256 `blob`, `tree`, and `commit` objects uniformly—including `<= 28 B` inline rotary cell blobs and `16 KiB` delta chains.
   - The same operations exist for `40-hex` Git SHA-1 ids (`postGitObject160`, `rocaos_*_sha1`), which is what live `caosd` uses, with `.pack` v2 export for `--object-format=sha1` repositories. SHA-1 is computed without collision detection.
   - Enforces CAOS `P2` write-barrier closure on `tree` and `commit` uploads, `P3` touch-epoch grace extension on `HEAD`/`GET`, `P5` transitive tombstone revival (`410 Gone, Recoverable -> 200 OK` when referenced by a new tree or commit), and **`P1` `160000` gitlink traversal** during GC so imported source commits attached inside session trees survive Stage-1 and Stage-2 collection.
   - Compiles to a standalone C static archive (`1.16 MiB` as measured before concurrent readers) (`librocaos.a` + `include/rocaos.h`) with zero external runtime dependencies (`-lm` only), ready to link directly into `caosd` via Rust `extern "C"` FFI.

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

### Real Captured `caosd` `server-repo.git` Replay (`5,197` SHA-1 Objects, `16` `refs/caos/{req,res}/*`) on Linux `ext4`

`src/bench_caos_replay.nim --full --caosd-only --caosd-archive-repo <caos_repo>` materializes the captured `caosd` runtime store (`d2fab2c1:.caos-data/server-repo.git`: `5,197` real SHA-1 objects = `4,181` blobs + `1,016` `ArgTree` trees, `70.76 MiB` uncompressed, `74.1% <= 2 KiB`, up to `4.52 MiB` binaries; `16` real `refs/caos/{req,res}/*` pins keeping `5,013` objects live + `184` unpinned historical objects) and replays all `5,197` objects in `32`-object durable batches (`results/rocaos_real_caosd_objects_replay.json`):

| Metric (`5,197` Real `caosd` Objects on `ext4` `0xef53`) | Loose `ext4` Git (`zlib`, fanout + `fsync` + `rename`) | Arm B: Layer-1 Ring-Free Slabs (`rocaos_post_object_sha1`, `16 MiB` slabs) | Measured Ratio / Outcome |
| :--- | ---: | ---: | :--- |
| **Physical `ext4` Disk (`st_blocks * 512`)** | `47,603,712 B` (`45.40 MiB`; `28.74 MiB` apparent) | **`27,377,664 B` (`26.11 MiB`; `26.09 MiB` apparent)** | **`1.74x` smaller physical disk** (`-20.23 MiB`: eliminates `ext4` `4 KiB` block slack + `2.79 MiB` delta savings) |
| **Filesystem Inodes (`regular_files`)** | `5,456` (`5,197` files) | **`6` (`5` files)** | **`909.3x` fewer inodes** |
| **Durable `32`-Object Batched Writes** | `141.6 obj/s` (`6,717` `fsync`s) | **`174.5 obj/s` (`328` `fsync`s)** | **`1.23x` faster writes, `20.5x` fewer `fsync`s** |
| **Pinned Live `GET` `p50 / p95 / p99` (`5,014` reads)** | `26.7 / 433.6 / 2,281.8 us` | **`17.5 / 556.0 / 3,042.4 us`** | **`1.53x` faster `p50`** (`p99` is `2–4.5 MiB` blob inflate on both arms) |
| **Historical Unpinned `GET` `p50 / p95 / p99` (`5,000` reads)** | `8.9 / 11.8 / 24.3 us` | **`2.8 / 5.1 / 12.4 us`** | **`2.0x–3.2x` faster across `p50`, `p95`, and `p99`** |
| **All `5,197` Objects Read Once (`p50 / p95 / p99`)** | `24.0 / 440.2 / 2,652.0 us` | **`13.1 / 481.6 / 3,120.7 us`** | **`1.84x` faster `p50`**; Pack v2 `git index-pack --strict` & `fsck` clean |
| **Two-Stage GC (`184` Unpinned) & Reopen** | `547.5 ms` GC (`0 ms` open, `12.5 ms` dir scan) | **`495.6 ms` GC; `13.57 ms` `index.snap` reopen** | `184/184` reclaimed, `5,013/5,013` pinned intact (`4,665.4 ms` cold WAL replay) |

### Four-Way Synthetic Multi-Edit Replay (`5,000`-Read `p50 / p95 / p99`, HEAD & Historical) and `5k -> 50k` `index.snap` Scaling on Linux `ext4`

`src/bench_caos_replay.nim --full` replays one `142`-step deterministic synthetic multi-edit trace (`383` logical file edits producing `1,350` canonical SHA-1 Git objects: `383` blobs [`76.2% <= 2 KiB`], `825` trees [`61.1%`], `142` commits; not captured production traffic) through four arms with `5,000` warm-cache random `GET` samples (`results/rocaos_4way_replay_benchmark.json`):

| Arm (`142` synthetic steps, `1,350` SHA-1 objects on `ext4`) | Physical Disk | Inodes | Batched Writes/s (`fsync`s) | HEAD `GET` `p50 / p95 / p99` (`5k`) | Historical `GET` `p50 / p95 / p99` (`5k`) | GC + Compaction | History Contract |
| :--- | ---: | ---: | ---: | ---: | ---: | ---: | :--- |
| **(a) Loose `ext4` Git (`zlib -1`, fanout + `fsync` + `rename`)** | `6,606,848 B` | `1,608` | `64.9 /s` (`2,907`) | `11.0 / 86.2 / 148.7 us` | `8.8 / 55.1 / 103.6 us` | `419.4 ms` | Full (`142` commits) |
| **(b) Layer-1 Pure Slabs + zlib/deltas (`rocaos_post_object_sha1`, zero rings)** | **`999,424 B` (`6.61x`)** | **`17` (`94.6x`)** | **`263.2 /s` (`293`, `4.05x`)** | **`2.8 / 85.8 / 165.6 us`** | **`1.7 / 47.3 / 105.8 us`** | **`32.8 ms` (`12.8x`)** | Full (`142` commits) |
| **(c) Layer-1 Slabs + `LiquidRing16` / `SolidSisRing1024` rings** | `1,048,576 B` | `18` | `201.0 /s` (`443`) | `2.9 / 88.1 / 168.7 us` | `1.9 / 50.5 / 114.7 us` | `28.5 ms` | Full + ring digests |
| **(d) Layer-2 Ephemeral Rotary Stream (`8` boundary Git seals)** | `565,248 B` (`11.69x`) | `14` | `514.1 /s` (`179`) | `3.0 / 90.7 / 170.4 us` | n/a (not stored) | `10.6 ms` | **Ephemeral workspace only** (`8` seals; no WAL/torn-tail repair on `stream.log`) |

> **Scope note on Arm D vs. `rocaos_checkpoint_tree`:** Arm D's benchmark `stream.log` retains only `8` boundary checkpoints and has no WAL or torn-tail repair, so it is scoped strictly as an ephemeral-workspace representation, not a drop-in Git-store replacement. For durable historical `ArgTree` lookup by Git `tree` hash without interior slab records, `rocaos_checkpoint_tree` (`design/rocaos/docs/HISTORICAL_ARGTREE.md`) records step-delta tree recipes in `handles.wal` (op 14) and `RIS1` v4 with full tear/corruption safety.

- **`5k -> 20k -> 50k` `index.snap` (`RIS1` v3) Scaling (`ext4`, warm page cache):** Reopen takes **`12.39 ms`** (`5k`, `816 KiB` snap) -> **`52.85 ms`** (`20k`, `3.19 MiB` snap) -> **`176.76 ms`** (`50k`, `7.96 MiB` snap) — linear slope **`3.65 ms / 1,000 objects`** (`7.5x–9.2x` faster than byte-`0` cold WAL replay at `26.80 ms / 1k`; loose `open` needs `0 ms` index load and `2.07 ms / 1k` if enumerated; post-reopen random `GET` `p50 / p99` stays flat at `18.0–19.9 us` / `40.5–49.1 us`).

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
