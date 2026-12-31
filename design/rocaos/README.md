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
   - Compiles cleanly via `nim c --app:staticLib --noMain --mm:atomicArc --threads:on -d:useMalloc -d:release` into a zero-dependency C static archive (`librocaos.a` + `include/rocaos.h`) for direct linking into C or Rust (`caosd`).

4. **`40-Hex` Git SHA-1 Alongside SHA-256 (`caosd` Compatibility):**
   - `postGitObject160` & co. and `rocaos_*_sha1` store `blob`/`tree`/`commit` objects under Git SHA-1 ids in the same store, with the same closure checks, gitlink GC and compaction. Objects and refs are separate per hash. `exportGitObjectsClosureAsPackV2Sha1` writes packs for `--object-format=sha1` repositories.
   - SHA-1 is computed without collision detection. A store holding SHA-1 data must not be reopened by an older build.

## Concurrent readers and the Rust wrapper (Milestone 5)

A `rocaos_store_t*` is still a single writer. `rocaos_reader_open` (called under the writer lock)
returns an immutable `rocaos_reader_t*`: `rocaos_reader_head_object_sha1`/`sha256` and
`rocaos_reader_get_object_sha1`/`sha256` then take no lock, on any number of threads, while the
writer appends, rolls segments, runs both GC stages and compacts. Reads are verified like writer
reads; damage is `ROCAOS_ERR_CORRUPTION`, described by `rocaos_reader_last_error`.

- A reader sees the objects that existed at open. Opening one syncs pending writes and costs time
  and memory linear in the object count, so share it rather than opening one per request.
- It holds one descriptor per segment and keeps unlinked segments' blocks until
  `rocaos_reader_close`.
- Its reads refresh `P3` retention only after `rocaos_reader_apply_touches` (a writer call).
- Build the library with `--threads:on --mm:atomicArc -d:useMalloc` (older `--threads:off --mm:orc`
  command lines now fail to compile).

[`rust/`](./rust/) holds `rocaos-sys` (raw bindings; `build.rs` builds `librocaos.a` with `nim`, or
links `$ROCAOS_LIB_DIR`), `rocaos` (safe `Store` and `Reader`, `Send + Sync`), and `rocaos-packet`
(zero-dependency Phase 5 `64 + 64*K <= 1,280 B` Deictic IPv6 + `Fermat-65537` `Cornet` rotary packet
plane for distributed `CAOS` `runnerd` / `caosd` / `caos-iroh` sessions):

```sh
cargo test --manifest-path rust/Cargo.toml --jobs 2
```

## Historical `ArgTree` steps by tree hash (Milestone 4)

Rotary writes create no Git trees. `checkpointHandleTree` (Nim) or `rocaos_checkpoint_tree` (C,
over leaf references) publishes a step: its root and interior SHA-1 or SHA-256 ids then return
the exact canonical tree bytes through the ordinary `head`/`get` calls, also after reopen.
Only step deltas of the changed directories are logged; no interior tree goes to the slabs.
Pin the steps to keep with a CAS ref: unpinned ones are garbage collected like any tree.
Stores with a checkpoint are `RIS1` v4 and **must not be downgraded**. Format, limits and
failure behaviour: [docs/HISTORICAL_ARGTREE.md](docs/HISTORICAL_ARGTREE.md).

## Ring commitments vs. Merkle trees (`16,384`-bit `LtHash1024`, sub-handle mounts, & 1-RTT Rateless IBLT)

- **Wagner `k`-sum sizing & single-gear `SHAKE128`:** `LtHash1024` (`src/rocaos_crypto.nim`) is `1,024` lanes mod `65537` (`0..65536`, serialized losslessly in `2,176` bytes; Bellare–Micciancio `LtHash` dimension for `>= 128`-bit post-quantum `SIS_{1024, 65537}` security). Single-stream FIPS 202 `SHAKE128` XOF expansion with exact zero-bias division-free `2^16 == -1 (mod 65537)` reduction (`lo - hi` on `w != 0xFFFFFFFF`) runs in **`10.14 us/op`** on `ext4` (**`8.66x` faster** than `87.74 us/op` 128-call SHA-256 `SolidSisRing1024`).
- **Zero-Cayley `O(1)` subtree moves via COW sub-handle mounts:** Full-path `LtHash1024` avoids `SL_2(F_p)` Cayley lifting attacks while keeping `O(1)` leaf writes and `O(1)` disjoint 3-way merges (`rocaos_workspace_merge_3way`); `rocaos_workspace_mount` and `rocaos_workspace_move_mount` pin a child workspace snapshot as `H_Lt("M", ns, prefix, child_step_id)`, mounting a **`50,000`-file** sub-handle durably on `ext4` in **`12.68 us`** and re-prefixing it in **`22.61 us`**, journaled via `handles.wal` ops `15..21` + `RIS1` v5 `index.snap` and spliced into canonical SHA-1/SHA-256 Git tree recipes via `rocaos_workspace_checkpoint_tree`.
- **1-RTT Rateless IBLT sync & partial verification:** `src/rocaos_iblt.nim` (`rocaos_workspace_iblt_encode` / `rocaos_workspace_iblt_reconcile`) reconciles `10,000`-entry depth-8 workspaces in 1 RTT (`7,608 B` wire sketch for `Delta = 5`, `30,264 B` for `Delta = 50`) verified against the `16,384`-bit `LtHash1024` step commitment. Because an unconstrained flat sum cannot prove isolated single-leaf membership (`root - H(p, x)` is computable for any `x`), untrusted partial fetches verify at sub-handle mount boundaries (`verifyMountedSubhandleEntries`), boundary Merkle/op-14 checkpoints, or via on-demand transparent Module-SIS binary-preimage openings (*LaBRADOR* / *Greyhound* over `Z_65537[X]/(X^64 + 1)`).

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
that same segment, which refuses with `ROCAOS_ERR_CORRUPTION = -6` and zero disk changes). These are synthetic
regressions, not the four-way replay benchmark (item #4a). No new ext4 numbers are
published here: the implementation worker has overlayfs `/tmp`; ext4-only canonical tests
remain mandatory on the target runner. Existing numeric tables are historical.

---

## Layout

- [`AGENTS.md`](./AGENTS.md) — Vulcan Forge lane charter (`emmett/rocaos`), engineering invariants, prioritized `caos#686` roadmap, and `site/` maintenance rules.
- [`CAOS_PITCH.md`](./CAOS_PITCH.md) — Plain-English production architecture & `ext4` benchmark summary for the `caosd` team.
- [`PROPOSAL.md`](./PROPOSAL.md) — Architectural specification and security guardrails.
- [`site/`](./site/) — Softmax internal project web page & [`site/data/rocaos_project.json`](./site/data/rocaos_project.json) live architecture/benchmark/roadmap data (verified by [`scripts/check_site.py`](./scripts/check_site.py), deployed via [`scripts/deploy_site.sh`](./scripts/deploy_site.sh)).
- [`scripts/check_rocaos.sh`](./scripts/check_rocaos.sh) — Single self-contained verification gate (`--checks` for Vulcan & local manager verification).
- [`include/rocaos.h`](./include/rocaos.h) & [`src/rocaos_c_api.nim`](./src/rocaos_c_api.nim) — Zero-dependency C ABI header (`57` exported `rocaos_*` C functions) and library entrypoint (`librocaos.a`, or `librocaos.so` with `--app:lib`).
- [`python/rocaos/`](./python/rocaos/) & [`docs/PYTHON_SDK.md`](./docs/PYTHON_SDK.md) — Zero-dependency Python 3.12+ SDK (`ctypes.CDLL` over `librocaos.so`, GIL-releasing `Reader`, `O(1)` `LtHash1024` `Workspace` mounts, 1-RTT Rateless IBLT sync, Pack v2 export, online `scrub`, and `hot_backup`).
- [`src/rocaos_reader.nim`](./src/rocaos_reader.nim) & [`rust/`](./rust/) — Concurrent snapshot readers, the safe Rust wrapper (`Store`, `Reader`, `ReconcileOutcome`), `rust/rocaos-packet` (`64 + 64*K <= 1,280 B` Deictic IPv6 + `Fermat-65537` `Cornet` SACK rotary packet plane), and `rust/rocaos-cli` (`rocaos` CLI including zero-checkout `log`/`ls-tree`/`diff`/`archive`/`replicate`, `git-remote-rocaos`, `rocaos serve` native Git Smart-HTTP + `/log`, `/tree`, `/diff`, `/archive`, `/replicate`, OpenMetrics `/metrics` & `/admin/{stats,scrub,backup,gc}`, and `rocaos remote-admin`).
- [`src/rocaos_crypto.nim`](./src/rocaos_crypto.nim) — SHA-1 (`Digest160` + `40-hex`), SHA-256 (`Digest256` + `64-hex`), FIPS 202 `SHAKE128`/`SHAKE256`, zero-bias `LtHash1024` (`F_65537^1024`), `LiquidRing16` / `SolidSisRing1024` prime accumulators, `64-bit` determinant-1 matrix accumulator, `fd00::/8` Overlay IPv6 derivation, and `(2x + b) mod 83` deep path folding.
- [`src/rocaos_iblt.nim`](./src/rocaos_iblt.nim) — Pure-integer `SHAKE128` 1-RTT `O(Delta)` Rateless IBLT set reconciler (`isqrt64`, `214`-byte multi-chunk path symbols up to `65,535` B, `"RIB1"` wire codec, and `LtHash1024` Byzantine verification).
- [`src/rocaos_git_delta.nim`](./src/rocaos_git_delta.nim) — Authentic `gitformat-pack(5)` 16-byte rolling-window delta encoder (`createGitDelta`), `patch-delta.c` decoder (`applyGitDelta`), and Pack v2 (`OBJ_COMMIT`, `OBJ_TREE`, `OBJ_BLOB`, `OBJ_OFS_DELTA`, `OBJ_REF_DELTA`) builder.
- [`src/rocaos_cell.nim`](./src/rocaos_cell.nim) — `P = 83` cell codecs, 7 disjoint `c`-prefix mode families, single-packet `uvDeltaPut` Git `REF_DELTA` framing, and zero-padding `K * 64 B` packet engine.
- [`src/rocaos_store.nim`](./src/rocaos_store.nim) — `4 KiB` cell pages, unified `256-bit` Git object index (`blob`/`tree`/`commit`/`160000` gitlinks), lazy slab `pread` loaders, handle-pinned merge reducers, `Liquid -> Sealed` checkpoints, two-stage revival GC, and `.pack` v2 export.
- [`src/rocaos_disk.nim`](./src/rocaos_disk.nim) — Rolling `ext4` segment engine (`pack_delta.<seg>.slab`, `cells.slab`, `handles.wal`, `index.snap`), Stage-2 zero-move segment unlink, crash-ordered sparse evacuation, `/object` + CAS ref API, and localhost UDP streamer.
- [`tests/test_rocaos.nim`](./tests/test_rocaos.nim) — 8 core codec, tamper-rejection, delta, GC, and `/usr/bin/git` pack-export test suites.
- [`tests/test_rocaos_disk_crash.nim`](./tests/test_rocaos_disk_crash.nim) — Loopback UDP streaming, `38/38` power-cut & mid-write tear campaigns, and `500`-write physical `ext4` (`st_blocks * 512`) benchmark.
- [`tests/test_rocaos_v2_prod.nim`](./tests/test_rocaos_v2_prod.nim), [`tests/test_rocaos_lthash_mounts.nim`](./tests/test_rocaos_lthash_mounts.nim) & [`tests/test_rocaos_c_ffi.c`](./tests/test_rocaos_c_ffi.c) — Rolling `8 KiB` segment GC/compaction + `4/4` segment power-cut tears, `5,000`-object `index.snap` startup benchmark & fault fallbacks, `256-bit` Git + `160000` gitlink GC suite, `LtHash1024` + `50,000`-file `O(1)` sub-handle mounts + `RIS1` v5 + `10,000`-entry Rateless IBLT suite, and `gcc`-linked `librocaos.a` / `librocaos.so` C FFI tests.
- [`results/`](./results/) — Recorded JSON benchmarks ([`rocaos_benchmark.json`](./results/rocaos_benchmark.json), [`rocaos_ext4_benchmark.json`](./results/rocaos_ext4_benchmark.json), [`rocaos_v2_prod_benchmark.json`](./results/rocaos_v2_prod_benchmark.json), [`rocaos_phase5_packet_plane_benchmark.json`](./results/rocaos_phase5_packet_plane_benchmark.json)).
- [`formal/`](./formal/) & [`neural_rope/`](./neural_rope/) — Companion Metamath invariant checks (`61` theorems verified by `Forematics`) and 5-arm rotary representation benchmark.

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

## Real Captured `caosd` Replay & 4-Way Synthetic Benchmark Harness

[`src/bench_caos_replay.nim`](./src/bench_caos_replay.nim) measures both:
1. **Real captured `caosd` runtime objects** (`--full --caosd-only --caosd-archive-repo <caos_repo>`, replaying `d2fab2c1:.caos-data/server-repo.git` — `5,197` real SHA-1 objects: `4,181` blobs + `1,016` `ArgTree` trees, `70.76 MiB` raw, `74.1% <= 2 KiB`, `16` `refs/caos/{req,res}/*` pins keeping `5,013` live + `184` unpinned historical -> [`results/rocaos_real_caosd_objects_replay.json`](./results/rocaos_real_caosd_objects_replay.json)):
   - **(a) Loose `ext4` Git (`zlib`):** `47,603,712 B` (`45.40 MiB` physical, `28.74 MiB` apparent, `5,456` inodes), `141.6` obj/s (`6,717` `fsync`s), pinned live `GET` (`5,014` reads) `p50/p95/p99 = 26.7 / 433.6 / 2,281.8 us`, unpinned historical `GET` (`5,000` reads) `8.9 / 11.8 / 24.3 us`, GC `547.5 ms`.
   - **(b) Layer-1 Ring-Free Slabs (`rocaos_post_object_sha1`, `16 MiB` slabs, zero ring math):** **`27,377,664 B` (`26.11 MiB` physical — `1.74x` smaller, `-20.23 MiB`, `6` inodes = `909.3x` fewer)**, **`174.5` obj/s (`328` `fsync`s, `1.23x` faster)**, pinned live `GET` **`p50/p95/p99 = 17.5 / 556.0 / 3,042.4 us` (`1.53x` faster `p50`)**, unpinned historical `GET` **`2.8 / 5.1 / 12.4 us` (`2.0x–3.2x` faster)**, `index.snap` reopen **`13.57 ms`** (`343.7x` faster than `4,665.4 ms` cold WAL replay), two-stage GC **`495.6 ms`** (`184/184` reclaimed, Pack v2 `git fsck --full --strict` clean).
2. **4-Way Synthetic Multi-Edit Trace & `5k -> 50k` `index.snap` Scaling** (`142` steps, `1,350` SHA-1 objects, `5,000` random `GET` samples -> [`results/rocaos_4way_replay_benchmark.json`](./results/rocaos_4way_replay_benchmark.json)):
   - **(a) Loose `ext4` Git objects:** `6,606,848 B` (`1,608` inodes), `64.9` batched writes/s (`2,907` `fsync`s), HEAD `GET` `p50/p95/p99 = 11.0 / 86.2 / 148.7 us`, historical `GET` `8.8 / 55.1 / 103.6 us`, GC `419.4 ms`.
   - **(b) Layer-1 Pure Slabs + zlib/deltas (zero ring math, full Git history):** **`999,424 B`** (`17` inodes — **`6.61x` smaller physical disk**, **`94.6x` fewer inodes**), **`263.2` batched writes/s** (**`4.05x` faster**, `293` `fsync`s), HEAD `GET` **`2.8 / 85.8 / 165.6 us`**, historical `GET` **`1.7 / 47.3 / 105.8 us`**, GC + sparse compaction **`32.8 ms`** (`12.8x` faster).
   - **(c) Layer-1 Slabs + `LiquidRing16` / `SolidSisRing1024` rings:** `1,048,576 B` (`18` inodes), `201.0` writes/s (`443` `fsync`s), HEAD `GET` `2.9 / 88.1 / 168.7 us`, historical `GET` `1.9 / 50.5 / 114.7 us`.
   - **(d) Layer-2 Ephemeral Rotary Stream (`8` boundary Git seals; ephemeral workspace only, intermediate step trees not retained and `stream.log` has no WAL/torn-tail repair):** **`565,248 B`** (`14` inodes — `11.69x` smaller than loose), `514.1` batched writes/s (`8.95x` faster than loose), HEAD `GET` `3.0 / 90.7 / 170.4 us`.
   - **`5k -> 20k -> 50k` `index.snap` (`RIS1` v3) Scaling (`ext4`):** Reopen takes **`12.39 ms`** (`5k`) -> **`52.85 ms`** (`20k`) -> **`176.76 ms`** (`50k`, slope `3.65 ms / 1k` vs `26.80 ms / 1k` cold WAL replay; post-reopen `GET` `p50/p99` flat at `18.0–19.9 us` / `40.5–49.1 us`).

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
