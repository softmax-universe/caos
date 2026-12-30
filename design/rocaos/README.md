# RoCAOS — `64-Byte` Rotary Packet Substrate, Rolling `ext4` Slabs, `index.snap`, and `256-Bit` Git Engine for CAOS

Zero-dependency **Nim 2.2.6** engine, static C ABI / Rust FFI archive (`librocaos.a` + [`include/rocaos.h`](./include/rocaos.h)), `/usr/bin/git --object-format=sha256 index-pack --strict` & `git fsck --full` interoperability suites, `42/42` synthetic power-cut recovery campaigns, and physical `ext4` benchmarks for [`PROPOSAL.md`](./PROPOSAL.md) and [`CAOS_PITCH.md`](./CAOS_PITCH.md).

## What It Does in Plain Terms

1. **`64-Byte` Rotary Commit Cells (`P = 83` Safe Keyboard Alphabet):**
   Every commit line is `64` safe printable characters (`32` character pairs over the `83` printable ASCII characters free of filename/URL/shell/JSON/Metamath hazards, packing `51` bytes of capacity into one `64-byte` CPU cache line; `64` cells = `1` `4,096-byte` disk page).
   - **Sum = Content Hash (`(u + v) mod 83`), Difference = Rotary Address Dial (`(u - v) mod 83`):** Stepping the first character up and the second character down turns the address dial—updating an **`ArgTree` folder path (`19.8 ns`)** or stamping a **sender's `fd00::/8` Overlay IPv6 address (`272.1 ns`)**—without changing the content sum or breaking deduplication.
   - **No Separate File Body for Small Writes:** Writes up to `32 B` (`Mode 2`), `28 B` + rotatable `ArgTree` path (`Mode 50`), or `17 B` encrypted to a commit-chosen `ReaderACL` (`Mode 1`) sit directly inside a single `64-byte` commit cell in `cells.slab`. Medium writes up to `864 B` sit inside one unfragmented `1,280-byte` IPv6 packet (`1` Head + `1..18` Data cells, zero dummy padding).
2. **Rolling `ext4` Slab Segments (`pack_delta.000001.slab`, ...), `index.snap` (`RIS1`), and Standard Git Pack-Deltas:**
   - **Single-packet edits to large files:** A localized edit to a `16-32 KiB` file produces **`~22-35 bytes`** of standard `gitformat-pack(5)` `COPY`/`INSERT` delta bytecode (`32 B` base blob SHA-256 + delta), shipping as **one `3`-cell (`192 B`) `uvDeltaPut` packet**.
   - **Rolling segments + live-reader-safe GC (`P10`):** Large blobs (`> 864 B`), deltas (`> 832 B`), Git `tree`s, and Git `commit`s append to rolling segments (`256 MiB` default cap, configurable down to `4 KiB`). Sealed `(segId, offset)` coordinates never move; Stage-2 GC physically `unlink`s zero-live sealed segments, and `compactSparseSegments` copy-forward evacuates sparse sealed segments (`fsync(dst) -> fsync(wal) -> unlink(old)`).
   - **`16.17 ms` `O(tail)` startup via `index.snap` (`RIS1`):** Atomic startup snapshots restore a `5,000`-object multi-segment store in **`16.17 ms`** (`240.3x` faster than `3,887.13 ms` byte-`0` replay of the same store; not a comparison with loose-store startup, and not measured beyond `5,000` objects), lazily `pread`ing historical slab payloads on demand and automatically falling back to byte-`0` replay if `index.snap` is corrupted.
3. **Full `256-Bit` (`64-Hex`) Git `blob`/`tree`/`commit` + `160000` Gitlink GC + Static C FFI (`librocaos.a`):**
   - Every blob stored across inline cells, multi-cell packets, `REF_DELTA` chains, and slab segments—alongside direct `postGitObject256` `blob`, `tree`, and `commit` objects—is indexed under its full `256-bit` Git SHA-256 (`P2` write-barrier closure, `P3` touch-epoch retention, `P5` transitive tombstone revival, `P1` `160000` gitlink GC traversal, and `P8` compare-and-swap `pinGitRef256`).
   - Compiles cleanly via `nim c --app:staticLib --noMain --mm:orc --threads:off -d:release` into a zero-dependency `1.16 MiB` C static archive (`librocaos.a` + `include/rocaos.h`) for direct linking into C or Rust (`caosd`).

4. **`40-Hex` Git SHA-1 Alongside SHA-256 (`caosd` Compatibility):**
   - `postGitObject160` & co. and `rocaos_*_sha1` store `blob`/`tree`/`commit` objects under Git SHA-1 ids in the same store, with the same closure checks, gitlink GC and compaction. Objects and refs are separate per hash. `exportGitObjectsClosureAsPackV2Sha1` writes packs for `--object-format=sha1` repositories.
   - SHA-1 is computed without collision detection. A store holding SHA-1 data must not be reopened by an older build.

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

See [the format and safety notes](docs/OBJECT_COMPRESSION.md). Tests compare Layer-1
allocated bytes (`st_blocks * 512`, including WAL/snapshot/dirs) against real compressed
loose Git files via Nim and the SHA-1/SHA-256 C ABI, including edited trees, depth-16
chains, reopen, rollover, GC, sparse evacuation, tears and corruption (including corrupting
the last pack record in the active segment followed by valid independent WAL operations in
that same segment, which refuses with `ROCAOS_ERR_CORRUPTION = -6` and zero disk changes).

---

## Layout

- [`AGENTS.md`](./AGENTS.md) — Vulcan Forge lane charter (`emmett/rocaos`), engineering invariants, prioritized `caos#686` roadmap, and `site/` maintenance rules.
- [`CAOS_PITCH.md`](./CAOS_PITCH.md) — Plain-English production architecture & `ext4` benchmark summary for the `caosd` team.
- [`PROPOSAL.md`](./PROPOSAL.md) — Architectural specification and security guardrails.
- [`site/`](./site/) — Softmax internal project web page & [`site/data/rocaos_project.json`](./site/data/rocaos_project.json) live architecture/benchmark/roadmap data (verified by [`scripts/check_site.py`](./scripts/check_site.py), deployed via [`scripts/deploy_site.sh`](./scripts/deploy_site.sh)).
- [`scripts/check_rocaos.sh`](./scripts/check_rocaos.sh) — Single self-contained verification gate (`--checks` for Vulcan & local manager verification).
- [`include/rocaos.h`](./include/rocaos.h) & [`src/rocaos_c_api.nim`](./src/rocaos_c_api.nim) — Zero-dependency C ABI header and library entrypoint (`librocaos.a`, or `librocaos.so` with `--app:lib`).
- [`src/rocaos_crypto.nim`](./src/rocaos_crypto.nim) — SHA-1 (`Digest160` + `40-hex`), SHA-256 (`Digest256` + `64-hex`), `LiquidRing16` / `SolidSisRing1024` prime accumulators, `64-bit` determinant-1 matrix accumulator, `fd00::/8` Overlay IPv6 derivation, and `(2x + b) mod 83` deep path folding.
- [`src/rocaos_git_delta.nim`](./src/rocaos_git_delta.nim) — Authentic `gitformat-pack(5)` 16-byte rolling-window delta encoder (`createGitDelta`), `patch-delta.c` decoder (`applyGitDelta`), and Pack v2 (`OBJ_COMMIT`, `OBJ_TREE`, `OBJ_BLOB`, `OBJ_OFS_DELTA`, `OBJ_REF_DELTA`) builder.
- [`src/rocaos_cell.nim`](./src/rocaos_cell.nim) — `P = 83` cell codecs, 7 disjoint `c`-prefix mode families, single-packet `uvDeltaPut` Git `REF_DELTA` framing, and zero-padding `K * 64 B` packet engine.
- [`src/rocaos_store.nim`](./src/rocaos_store.nim) — `4 KiB` cell pages, unified `256-bit` Git object index (`blob`/`tree`/`commit`/`160000` gitlinks), lazy slab `pread` loaders, handle-pinned merge reducers, `Liquid -> Sealed` checkpoints, two-stage revival GC, and `.pack` v2 export.
- [`src/rocaos_disk.nim`](./src/rocaos_disk.nim) — Rolling `ext4` segment engine (`pack_delta.<seg>.slab`, `cells.slab`, `handles.wal`, `index.snap`), Stage-2 zero-move segment unlink, crash-ordered sparse evacuation, `/object` + CAS ref API, and localhost UDP streamer.
- [`tests/test_rocaos.nim`](./tests/test_rocaos.nim) — 8 core codec, tamper-rejection, delta, GC, and `/usr/bin/git` pack-export test suites.
- [`tests/test_rocaos_disk_crash.nim`](./tests/test_rocaos_disk_crash.nim) — Loopback UDP streaming, `38/38` power-cut & mid-write tear campaigns, and `500`-write physical `ext4` (`st_blocks * 512`) benchmark.
- [`tests/test_rocaos_v2_prod.nim`](./tests/test_rocaos_v2_prod.nim) & [`tests/test_rocaos_c_ffi.c`](./tests/test_rocaos_c_ffi.c) — Rolling `8 KiB` segment GC/compaction + `4/4` segment power-cut tears, `5,000`-object `index.snap` startup benchmark & fault fallbacks, `256-bit` Git + `160000` gitlink GC suite, and `gcc`-linked `librocaos.a` C FFI test.
- [`results/`](./results/) — Recorded JSON benchmarks ([`rocaos_benchmark.json`](./results/rocaos_benchmark.json), [`rocaos_ext4_benchmark.json`](./results/rocaos_ext4_benchmark.json), [`rocaos_v2_prod_benchmark.json`](./results/rocaos_v2_prod_benchmark.json)).
- [`formal/`](./formal/) & [`neural_rope/`](./neural_rope/) — Companion Metamath invariant checks (`53` theorems) and 5-arm rotary representation benchmark.

---

## Measured `ext4` & Production Extension Results (`Nim 2.2.6 -d:release`, Single Thread)

| Metric | `RoCAOS` | Loose Git / Baseline | Measured Result |
| :--- | ---: | ---: | :--- |
| **Physical `ext4` Disk (`500`-Write Depth-5 Trace)** | **`311,296 B`** (`4` inodes) | `13,950,976 B` (`13.30 MiB`, `3,259` inodes) | **`44.82x` smaller physical disk, `814.8x` fewer inodes** |
| **Durable `16`-Op Batch Write Throughput (`ext4`)** | **`1,455 writes/s`** (`69` `fsync`s) | `49.0 writes/s` (`5,494` `fsync`s) | **`29.71x` higher durable throughput** (`5.70x` single-op) |
| **`5,000`-Object Cold Reopen (`index.snap` `RIS1`)** | **`16.17 ms`** (`1.31 MiB` snapshot) | `3,887.13 ms` (byte-`0` full scan) | **`240.3x` faster than byte-`0` replay** at `5,000` objects only, not vs loose startup (`+50` WAL tail: `95.7 ms`) |
| **Rolling `8 KiB` Slab GC & Sparse Compaction** | `10` rolled -> `3` `unlink`ed + `5` compacted | In-place `git repack` moves live offsets | `29,895 B` reclaimed; `4/4` segment tear tests & `git fsck` clean |
| **Power-Cut & Corruption Recovery Campaigns** | **`42 / 42` passed** (`38` core + `4` segment) | Mid-slab, mid-delta, mid-WAL, bit-flipped `index.snap` | `0` crashes, `0` dangling delta bases, lossless snap fallback |
| **Static C FFI Archive (`librocaos.a` + `rocaos.h`)** | **`1,217,936 B`** (`0` warnings `-Wall -Wextra -Werror`) | `gcc` link `114.0 ms`, `ext4` C test `217.1 ms` | Ready for Rust `extern "C"` FFI in `caosd` |

---

## 4-Way Replay & `index.snap` Scaling Harness

[`src/bench_caos_replay.nim`](./src/bench_caos_replay.nim) replays one synthetic 142-step trace (`1,350` canonical SHA-1 Git objects: `383` blobs [`76.2% <= 2 KiB`], `825` trees [`61.1%`], `142` commits) through all four arms and measures `index.snap` (`RIS1` v3) scaling across `5,000`, `20,000`, and `50,000` compressed/delta objects on Linux `ext4` (`statfs 0xef53`; full JSON in [`results/rocaos_4way_replay_benchmark.json`](./results/rocaos_4way_replay_benchmark.json)):

- **4-Way Replay (`ext4` `st_blocks * 512`, `383` logical file edits across `142` steps):**
  - **(a) Loose `ext4` Git objects:** `6,606,848 B` (`1,608` inodes), `58.1` batched writes/s (`2,907` `fsync`s), random `GET` `p50 = 15.8 us`, GC `417.0 ms`.
  - **(b) Layer-1 Pure Slabs + zlib/deltas (zero ring math, full Git history):** **`987,136 B`** (`17` inodes — **`6.69x` smaller physical disk**, **`94.6x` fewer inodes**), **`254.6` batched writes/s** (**`4.38x` faster**, `293` `fsync`s), `GET` `p50 = 15.7 us`, `index.snap` reopen `3.13 ms` vs `169.7 ms` cold WAL replay, GC + sparse compaction `37.2 ms` (`11.2x` faster).
  - **(c) Layer-1 Slabs + `LiquidRing16` / `SolidSisRing1024` rings:** `1,052,672 B` (`18` inodes); ring arithmetic takes `35.1 ms` CPU across all `142` steps (`0.25 ms/step`), while syncing a separate ring log adds `150` `fsync`s (`178.5` writes/s).
  - **(d) Layer-2 Tree-Free `64-Byte` Rotary Stream + Boundary Git Export (`8` seals; intermediate step trees not retained):** **`565,248 B`** (`14` inodes — **`11.69x` smaller than loose**, `1.75x` smaller than Layer-1 slabs), **`469.4` batched writes/s** (`8.07x` faster than loose).
- **`5k -> 20k -> 50k` `index.snap` (`RIS1` v3) Scaling (`ext4`, warm page cache):** Reopen takes **`13.31 ms`** (`5k`, `835 KiB` snap) -> **`45.23 ms`** (`20k`, `3.19 MiB` snap) -> **`146.03 ms`** (`50k`, `7.96 MiB` snap) — linear slope **`2.95 ms / 1,000 objects`** (`8.0x–9.9x` faster than byte-`0` cold WAL replay at `23.46 ms / 1k`; loose `open` needs `0 ms` index load and `1.78 ms / 1k` if enumerated; post-reopen random `GET` `p50` stays flat at `19.4–21.1 us`).

`check_rocaos.sh` runs `--smoke` on `ext4` (set `ROCAOS_ALLOW_NON_EXT4=1` for a functional run elsewhere). To reproduce `results/rocaos_4way_replay_benchmark.json` on an `ext4` host:

```sh
OMP_NUM_THREADS=2 nim c -r --parallelBuild:2 --threads:off -d:release --assertions:on \
  --nimcache:/tmp/nimcache_replay -o:/tmp/bench_caos_replay src/bench_caos_replay.nim --full
```

## Reproducing All Test & Benchmark Suites (`<= 2` CPU Threads)

```sh
OMP_NUM_THREADS=2 nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
  --nimcache:/tmp/nimcache_rocaos_test -o:/tmp/test_rocaos tests/test_rocaos.nim && /tmp/test_rocaos

OMP_NUM_THREADS=2 nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
  --nimcache:/tmp/nimcache_rocaos_ext4 -o:/tmp/test_rocaos_disk_crash tests/test_rocaos_disk_crash.nim && /tmp/test_rocaos_disk_crash

OMP_NUM_THREADS=2 nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
  --nimcache:/tmp/nimcache_rocaos_v2 -o:/tmp/test_rocaos_v2_prod tests/test_rocaos_v2_prod.nim && /tmp/test_rocaos_v2_prod

rm -rf /tmp/nimcache_rocaos_test /tmp/nimcache_rocaos_ext4 /tmp/nimcache_rocaos_v2 \
  /tmp/test_rocaos /tmp/test_rocaos_disk_crash /tmp/test_rocaos_v2_prod
```
