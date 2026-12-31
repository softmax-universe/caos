# `RoCAOS` — Peer-Systems Architecture, Protocol Specs & Verification Substance

This document records the verified engineering substance, mathematical constructions, C ABI signatures, and Linux `ext4` benchmarks backing [`site/index.html`](../site/index.html) and [`site/data/rocaos_project.json`](../site/data/rocaos_project.json) across all four chapters:
- **`Overview` (`#overview`)**
- **`Storage & Rotary Protocol` (`#engine`)**
- **`UCC & uccnim` (`#ucc`)**
- **`M³ / M₄ & Forematics` (`#metamath`)**

---

## Chapter 1 — `Overview` (`#overview`)

### From `SHRINCS+` to `caosd` (`#origin`)

Bram Cohen asked us to look at [`bramcohen/shrincsplus-ring-golf`](https://github.com/bramcohen/shrincsplus-ring-golf), his quantum-exploit-resistant hash-based signature scheme. Looking into its odd-ring construction (`(2x + b) mod (2^k + 1)`), we noticed that the state-commitment problem it addresses is closely related to Merkle trees and gives many of the same integrity guarantees—**except where a Merkle tree commits to hierarchical state through nested parent hashes so mutating a single leaf forces rehashing and allocating every ancestor node up to the root, an odd-modulus ring (`mod 2^k + 1`, where `2` has a multiplicative inverse) commits to path-weighted leaves additively so updating a leaf or re-prefixing a subtree updates the root accumulator in `O(1)` by subtracting the old weighted term and adding the new one, with zero interior tree nodes.**

We got excited because that mapped directly onto an acute bottleneck in `caosd`. Across CAOS `ArgTree` execution traces, `61%–73%` of all written Git objects are ephemeral interior `tree` nodes, and `caosd` storage had been caught between two failure modes:
- **`gix` pack proliferation:** Appending ~4 `.pack` files/minute drove `gix` to linear scans across `8,583` `.idx` files (`dev` test wall-clock degraded from `2.5 min` to `68 min`, marching toward `gix`'s `32,767` pack-slot ceiling), while live `git repack -d` unlinked active `.pack` files out from under concurrent readers.
- **Loose `ext4` object files (`caos#414`):** Writing one file per Git object eliminated reader-under-repack races because written paths never move, at the cost of `4 KiB` minimum `ext4` block allocation per small object, temp-file `fsync` + directory-rename amplification, and thousands of inodes dominated by short-lived interior `tree` wrappers.

Digging deeper into that bottleneck led to three connected systems components: a dual-hash rolling slab store with two-stage `160000`-gitlink GC and opt-in two-gear ring accumulators (`librocaos.a`), a `P = 83` rotary `64-byte` commit-cell protocol, and a zero-glibc / zero-placeholder verification stack (`uccnim -> unftlc` + `M³`/`M₄`/`Forematics`).

### Dual-Hash Rolling Slab Store, Two-Stage Gitlink GC & Two-Gear Rings (`#architecture`)

`librocaos.a` (`include/rocaos.h`, 50 `extern "C"` entrypoints, `~1.25 MiB` static archive) is structured in two cleanly separable layers:

1. **Layer 1 — Drop-in behind `caosd` `/object` and `/pin` (zero protocol, hash, or `ArgTree` changes):**
   - **Coexisting SHA-1 and SHA-256 namespaces:** Serves canonical `40-hex` SHA-1 (`rocaos_*_sha1`, matching live `caosd` today) and `64-hex` SHA-256 (`rocaos_*_sha256`) in one store with independent object and ref tables.
   - **Automatic `/object` compression & bounded Git pack-deltas:** Behind `rocaos_post_object_sha1` and `rocaos_post_object_sha256`, six recent-candidate rings (`blob`/`tree`/`commit` × `SHA-1`/`SHA-256`, `32` `log2` size buckets × `8` entries holding 8 bottom-`k` rolling 16-byte sketches) compare raw and RFC-1950 `zlib` full bodies against depth-`<=16` `gitformat-pack(5)` `COPY`/`INSERT` deltas, writing whichever representation is smallest into `256 MiB` rolling `pack_delta.<seg>.slab` files (`RPK1` kind bits `0x20` delta, `0x40` zlib; pure-Nim LZ77/Huffman/Adler-32 codec). Reads execute via single-`pread` record fetches backed by a 64-slot (`<=8 MiB`) decoded delta-base cache.
   - **Ordered WAL watermarks & `RIS1` v4 `index.snap`:** Flushes `fsync(segments) -> fsync(cells) -> fsync(handles.wal)` before acknowledging durable batches, and atomically checkpoints the hash index, refs, and segment watermarks into `index.snap` chained to the covered WAL frame hash.
   - **Two-stage `160000`-gitlink GC with transitive revival:** Enforces canonical Git tree sort order on write (`040000` directories sorted as `name/` vs. regular files and `160000` gitlinks sorted as `name`), traverses locally present `160000` gitlink commits during mark, transitions unreferenced objects past the touch-epoch grace window into `410 Gone` (`ROCAOS_HEAD_TOMBSTONED = 2`) with full transitive revival (including delta bases and gitlinks) when a bottom-up `eval` worker posts a late parent, and reclaims sealed segments in Stage 2 via zero-move `unlink` (or crash-ordered copy-forward compaction at `<=25%` live ratio).

2. **Layer 2 — Opt-in tree-free workspaces via single-gear `16,384`-bit `SHAKE128` `LtHash1024` (`F_65537^1024`), `O(1)` COW sub-handle mounts, 1-RTT Rateless IBLT & WAL op-14/15..21 durability:**
   - Names every intermediate computation step in `O(1)` (`state' = state + H_Lt(path, new) - H_Lt(path, old)`) and merges commuting/disjoint worker branches by vector addition (`merge(base, A, B) = A + B - base`) with zero interior Git `tree` allocations (`3.5x–8.2x` smaller warm-worker delta sync metadata).
   - **Wagner `k`-sum sizing & single-gear `SHAKE128` (`16,384` bits = `2,176` serialized bytes):** `LtHash1024` in `src/rocaos_crypto.nim` holds **`1,024` lanes mod `65537`** (`0..65536`, serialized losslessly as `2,048` low-16-bit bytes + `128`-byte bit-16 overflow bitmap rejecting illegal residues `> 65536`), matching the Bellare–Micciancio `LtHash` dimension required for `>= 128`-bit post-quantum `SIS_{1024, 65537}` security. Squeezing all `1,024` lanes from one FIPS 202 `SHAKE128` XOF stream with exact zero-bias division-free `2^16 == -1 (mod 65537)` reduction (`lo - hi` on `w != 0xFFFFFFFF`, since `65535 * 65537 = 2^32 - 1`) executes in **`10.14 us/op`** on `ext4` (**`8.66x` faster** than `87.74 us/op` 128-call SHA-256 `SolidSisRing1024`).
   - **COW `O(1)` sub-handle mounts instead of Cayley path hashes:** Hashing full canonical leaf paths directly via `H_Lt("L", ns, mode, path, oid)` eliminates `SL_2(F_p)` Cayley lifting attacks completely, while `rocaos_workspace_mount` pins a child workspace's copy-on-write snapshot as `H_Lt("M", ns, prefix, child_step_id)` in **`12.68 us` durably on `ext4`** (`10.38 us` in memory) and `rocaos_workspace_move_mount` re-prefixes a **`50,000`-file** mounted sub-handle in **`22.61 us` durably** (`21.09 us` in memory), persisted via `handles.wal` opcodes `15..21` and `RIS1` v5 `index.snap`.
   - **1-RTT Rateless IBLT sync & partial-verification boundaries:** `src/rocaos_iblt.nim` (`rocaos_workspace_iblt_encode` / `rocaos_workspace_iblt_reconcile`) reconciles `10,000`-entry depth-8 workspaces in 1 RTT using pure-integer `SHAKE128` Rateless IBLT (`isqrt64`, `214`-byte self-identifying chunks for paths up to `65,535` bytes, `128`-bit bucket checksums: **`7,608 B`** wire sketch for `Delta = 5`, **`30,264 B`** for `Delta = 50`, verified against `LtHash1024`). Because an unconstrained flat sum has no short single-leaf opening (`root - H(p, x)` is computable for any `x`), untrusted partial fetches either verify at sub-handle mount boundaries (`verifyMountedSubhandleEntries`), pin boundary Merkle/op-14 spliced checkpoints (`rocaos_checkpoint_tree` / `rocaos_workspace_checkpoint_tree`), or request an on-demand transparent Module-SIS binary-preimage opening (*LaBRADOR* / *Greyhound* over `Z_65537[X]/(X^64 + 1)`, `~40–50 KiB`, zero trusted setup or pairings) off the hot write path.

### `P = 83` Rotary `64-Byte` Commit Cells (`#rotary`)

While designing the streaming commit log, we noticed that a `64-byte` ASCII hex digest occupies a full `64-byte` CPU cache line at only `4` bits/byte (`256` bits). Removing the `11` printable non-space ASCII characters unsafe in shells, paths, URLs, or JSON (`" ' \ ` $ / ? # & * %`) leaves **`P = 83`** characters—an odd prime with `2 * 42 = 84 == 1 (mod 83)` and `64 * log2(83) ≈ 408.2` bits (`~51 B`) of raw capacity per `64-byte` cell.

Grouping a 64-character ID into 32 pairs `(u_k, v_k) in F_83^2` diagonalizes each pair bijectively:
- `s_k = (u_k + v_k) mod 83` (content commitment, invariant under counter-rotation)
- `theta_k = (u_k - v_k) mod 83` (address coordinate; `(u_k + delta, v_k - delta) mod 83` shifts `theta_k` by `2*delta mod 83`)
- Inverse: `u_k = 42 * (s_k + theta_k) mod 83`, `v_k = 42 * (s_k - theta_k) mod 83`.

That representation makes `64-byte` commit cells (`64` cells per `4 KiB` `cells.slab` page; `19 x 64 B = 1,216 B` + `40 B IPv6 + 8 B UDP + 16 B auth = 1,280 B` IPv6 minimum MTU with zero dummy padding) double as self-routing packet headers:
- **`19.8 ns` subtree path currying** and **`272.1 ns` `fd00::/8` IPv6 sender stamping** without rehashing content or breaking content deduplication across moved paths.
- **Bodyless inline commits & 3-cell `REF_DELTA` patches:** Pair-0's dial selects inline payload modes (`Mode 2`: `<=32 B` raw; `Mode 50`: `<=28 B` + rotatable 5-level path + tag; `Mode 1`: `<=17 B` encrypted to a commit-chosen `ReaderACL`), while localized edits to `16–32 KiB` files fit in `3` cells (`192 B` `REF_DELTA`).
- **`83`-periodic Circular RoPE:** Decoding `(s_k, theta_k)` in a Transformer input stem and rotating Q/K sub-vectors by `alpha = 2*pi*m*theta_k / 83` (`m in {1, 2, 4, 8, 16}`) exposes exact relative `ArgTree` displacements `(theta_B - theta_A) mod 83` in attention dot products while preserving `100.0%` content deduplication.

### Toolchain, Algebraic Proofs & Fault-Injection Verification (`#verification`)

1. **Zero-glibc toolchain & pass-trace translation validation (`UCC & uccnim`):** Written in dependency-free Nim targeting static compilation via `uccnim -> unftlc`, where `UCC_NIM_PASS_TRACE` and `FTLC_PASS_TRACE` emit per-pass IR checkpoints certified via `Bit-BDD`, `WordRing64`, and `ARC-Ownership-BDD` down to UCC's 16-opcode `F_2^4` Stage-0 VM and immutable 180-axiom `ucc_nibble16_core.mm` kernel (`0` post-genesis axioms).
2. **Machine-checked algebraic & non-impersonation invariants (`M³ / M₄ & Forematics`):** `formal/rocaos_invariants.mm` proves `61` `$p` theorems (`23` core + `38` lemmas, `3,059` lines, `26,214` RPN tokens, `0` `?` placeholders: `F_83` sum/angle bijection, `F_83[i]` 84-element norm-1 circle, zero-bias division-free Fermat reduction `(2^16 - 1)(2^16 + 1) = 2^32 - 1` and `lo + 2^16*hi = lo - hi` mod `65537`, `LtHash1024` 3-way merge commutativity, telescopic `O(1)` mount re-prefix cancellation, Rateless IBLT symmetric-difference conservation, `65537`/`65521` two-gear telescoping, and cross-mode sum-prefix non-impersonation), lowered via `M³`/`M₄` (`Specify v0.2` / `Clavier`) and checked in **`9.7 ms`** by `Forematics` (`673`-LOC static zero-glibc Nim verifier compiled by `uccnim`, cross-checked in `41.7 ms` by an independent Python RPN verifier plus `209 ms` finite-ring sweeps covering all `2^32 - 1` non-`0xFFFFFFFF` words mod `65537`).
3. **Fault-injection & state-machine fuzzing:** `42/42` power-cut EOF tear recoveries, `22/22` mid-file & lazy-`pread` byte-corruption refusals returning `ROCAOS_ERR_CORRUPTION = -6` with zero disk mutations, active-segment post-corruption WAL-replay refusal, and deterministic multi-seed mixed handle/GC/compaction/reopen fuzzing (`tests/test_rocaos_mixed_fuzz.nim`).

### Measured Data (`#data`)

1. **Captured `caosd` `server-repo.git` Replay (`5,197` Real Production SHA-1 Objects on Linux `ext4` `0xef53`):**
   - Dataset (`d2fab2c1:.caos-data/server-repo.git`): `5,197` SHA-1 objects (`4,181` blobs + `1,016` `ArgTree` trees, `70.76 MiB` uncompressed, `74.1% <= 2 KiB`, binaries up to `4.52 MiB`), `16` `refs/caos/{req,res}/*` pins (`5,013` pinned live + `184` unpinned historical), replayed in `32`-object durable batches:
   - Physical `ext4` disk (`st_blocks * 512`): `47,603,712 B` (`45.40 MiB`) loose -> **`27,377,664 B` (`26.11 MiB`)** Layer-1 slabs (**`1.74x` smaller**, `-20.23 MiB`).
   - Inodes: `5,456` (`5,197` files) -> **`6` (`5` files, `909.3x` fewer)**.
   - Durable `32`-object batched writes: `141.6 obj/s` (`6,717` `fsync`s) -> **`174.5 obj/s` (`328` `fsync`s, `20.5x` fewer)**.
   - Pinned live `GET` `p50 / p95 / p99` (`5,014` reads): `26.7 / 433.6 / 2,281.8 us` -> **`17.5 / 556.0 / 3,042.4 us` (`1.53x` faster `p50`)**.
   - Historical unpinned `GET` `p50 / p95 / p99` (`5,000` reads): `8.9 / 11.8 / 24.3 us` -> **`2.8 / 5.1 / 12.4 us` (`2.0x–3.2x` faster)**.
   - All `5,197` objects read once (`p50 / p95 / p99`): `24.0 / 440.2 / 2,652.0 us` -> **`13.1 / 481.6 / 3,120.7 us` (`1.84x` faster `p50`)**; Pack v2 export passes `git index-pack --strict` & `git fsck --full`.
   - Two-stage GC & reopen: `184/184` unpinned reclaimed in `495.6 ms` (`547.5 ms` loose); `index.snap` reopen in **`13.57 ms`** (`4,665.4 ms` cold WAL replay).
2. **4-Way `142`-Step Depth-5 Multi-Edit Replay (`1,350` SHA-1 Objects, `5,000` Warm-Cache Random `GET`s):**
   - Arm A (Loose `ext4`): `6,606,848 B` (`6.30 MiB`), `1,608` inodes, `64.9 writes/s` (`2,907` `fsync`s), `GET` `p50/p99` `11.0 / 148.7 us` (hist `8.8 / 103.6 us`), `419.4 ms` GC.
   - Arm B (Layer-1 Ring-Free Slabs): **`999,424 B` (`976 KiB`, `6.61x` smaller)**, **`17` inodes (`94.6x` fewer)**, **`263.2 writes/s` (`293` `fsync`s, `4.05x`)**, `GET` `p50/p99` **`2.8 / 165.6 us`** (hist **`1.7 / 105.8 us`**), **`32.8 ms` GC (`12.8x`)**.
   - Arm C (Layer-1 Slabs + Two-Gear Ring Audit): `1,048,576 B` (`1.00 MiB`), `18` inodes, `201.0 writes/s` (`+0.28 ms` ring CPU/step), `GET` `p50/p99` `2.9 / 168.7 us`, `28.5 ms` GC.
   - Arm D (Layer-2 Ephemeral Rotary Stream, `8` boundary seals): `565,248 B` (`552 KiB`, `11.69x` smaller), `14` inodes, `514.1 writes/s`, `GET` `p50/p99` `3.0 / 170.4 us`, `0` interior Git trees (ephemeral workspace representation; durable historical tree hashes use `rocaos_checkpoint_tree`).
3. **`RIS1` `index.snap` Scaling (`5k -> 20k -> 50k` Compressed/Delta SHA-1 Objects):**
   - `12.39 ms` (`816 KiB` at `5k`) -> `52.85 ms` (`3.19 MiB` at `20k`) -> `176.76 ms` (`7.96 MiB` at `50k`), linear `3.65 ms / 1k` slope (`7.5x–9.2x` faster than byte-`0` WAL replay), flat `18.0–19.9 us` post-reopen `GET` `p50`.
4. **Circular `F_83` RoPE 5-Arm H100 Experiment (`3` seeds × `6,000` steps, `5.19M`-param 4L/8H Transformer):**
   - SHA-256 hex: `100.0%` content ID, `5.05%` ID / `4.88%` OOD relative tree (`1/20` chance).
   - `SHA-256(Path || Content)`: `4.74%` content ID (dedup destroyed), `5.05%` / `4.96%` tree.
   - Raw 64-ASCII token embedding without circular RoPE: `100.0%` content ID, `4.85%` / `5.35%` tree.
   - RoCAOS 64-ASCII + Circular `F_83` RoPE: **`100.0%` content ID, `85.58% ± 1.89%` ID / `31.93% ± 2.16%` OOD** (`6.4x` chance), matching the explicit separate-path tensor oracle (`87.30% ± 2.93%` ID / `31.95% ± 1.10%` OOD).

### FAQ & Failure Modes (`#faq`)

1. **How does startup distinguish an uncommitted power-cut EOF tear from mid-file or silent disk corruption?**
   - Truncation is permitted strictly for an incomplete final append at EOF beyond the last durable WAL watermark. Any interior header/magic/tag mismatch, valid WAL frames trailing a corrupt active-segment record (PR `#8`), or lazy-`pread` digest mismatch on pre-snapshot slab bytes returns `ROCAOS_ERR_CORRUPTION` (`-6`) with zero disk mutations.
2. **What happens if `caosd` adopts Layer 1 (`librocaos.a` slabs + GC) without Layer 2 rings or rotary packets?**
   - `caosd` keeps 100% standard `40-hex` SHA-1 (and/or `64-hex` SHA-256) Git objects, `ArgTree` semantics, and Pack v2 exports passing `git index-pack --strict` and `git fsck --full`. Zero ring accumulators or rotary cell encoders run on that path.
3. **Can the tree-free rotary path reconstruct arbitrary historical Git tree hashes?**
   - Published checkpoints (`rocaos_checkpoint_tree` / `checkpointHandleTree`) log step-delta directory recipes in `handles.wal` (op 14) and `RIS1` v4 so every published root and interior Git tree hash resolves to exact canonical bytes via `HEAD`/`GET` without writing interior slab tree records. Unpublished intermediate steps have no recorded Git hash, unpinned checkpoints expire normally through Stage-2 GC, and `handles.wal` itself is not compacted when recipes expire.
4. **What is the thread-safety contract for `caosd` Rust FFI today?**
   - Built with `--threads:on --mm:atomicArc -d:useMalloc`. Writer mutations on `rocaos_store_t*` serialize behind a single storage actor or `Mutex` (wrapped automatically in `rust/rocaos::Store`), while `rocaos_reader_open` (`Store::reader()`) pins an immutable snapshot index and duplicates segment descriptors (`F_DUPFD_CLOEXEC`) so any number of OS threads serve concurrent lock-free `HEAD`/`GET` reads via single `pread` alongside writes, two-stage GC, segment unlink, and sparse evacuation, with per-thread `rocaos_reader_last_error` diagnostics and `rocaos_reader_apply_touches` `P3` retention draining.

---

## Chapters 2, 3, and 4 — Reference Specs

- **Chapter 2 (`#engine`):** Full Option B storage & `RPK1`/`RIS1` v5 framing, `P1`–`P10` two-stage GC transitions, interactive 8-step segment/crash/GC state machine (`#walk`), `LtHash1024` + COW sub-handle mounts + Rateless IBLT + op-14 tree recipes, interactive 32-pair `F_83` cell inspector (`#inspector`), inline Modes `2`/`50`/`1` & `64 + 64*K <= 1,280 B` Deictic + `Fermat-65537` `Cornet` IPv6 packet plane (`rust/rocaos-packet`), `F_83[i]` 84-element norm-1 circle, 5-arm H100 Circular RoPE breakdown, all `50` `include/rocaos.h` C prototypes + `rust/rocaos` & `rust/rocaos-packet` wrapper crates, and JSON-hydrated Vulcan roadmap (`8/8` milestones done).
- **Chapter 3 (`#ucc`):** Stage-0 `src/ucc_vm.c` (`16` `F_2^4` opcodes, `425` LOC C11) & `kernel/ucc_nibble16_core.mm` (`180` genesis `$a`, SHA-256 `6b2ca5c6...`, `0` post-genesis axioms, structural Z-DAG `ProofDag`s); `uccnim` (`--cc:unftlc`) + `unftlc` whole-program C23/C++23 SSA compiler & static linker (`stage2 == stage3` 3-stage fixed point, zero `PT_INTERP`, 6 cross-targets, `{.uccArena.}` 32-bit TLS handles, `ucc_dlopen` sandboxed SysV ABI `.so` adapter with `0xDE00` deopt guards); `UCC_NIM_PASS_TRACE` / `FTLC_PASS_TRACE` translation validation (`Bit-BDD`, `WordRing64` overflow-trap preservation, `ARC-Ownership-BDD`, `sret` lowering, 1-step bisimulation, ROBDD minimal Nim counterexample synthesis); and `ucc wasm2wasm` post-init specialization.
- **Chapter 4 (`#metamath`):** TCB & version-stability comparison against `17,102`-file Lean 4 ring builds; `M₂` & `Forematics` (`673`-LOC zero-glibc Nim verifier checking `61` theorems / `26,214` RPN tokens of `formal/rocaos_invariants.mm` in `9.7 ms` median, `TheoremCard` SHA-256 interfaces incl. `8,292`-token Brahmagupta–Fibonacci norm composition, `1,310`-token Fermat-65537 limb reduction, `246`-token `LtHash1024` 3-way merge commutativity, `125`-token mount move cancellation, and `111`-token Rateless IBLT conservation); `M₄` (`Specify v0.2` `.spf` + `Clavier` `3,075`-macro stdlib across `104` modules, `<0.5 ms` `fuse`/`settle` `[COUNTEREXAMPLE_ALARM]`, zero-trust `@witness_ring`/`@witness_field`/`@witness_bv_decide`/`@witness_linarith`/`@witness_omega`/`@witness_positivity` lowering to depth-0 `M₂` RPN); and `M³` (`mm_m3.py` 5-atom `?probe`/`!rw`/`!step`/`!bridge`/`!cut` grammar, Stage-1 `ProbeResMLP` Beam-8 + Stage-2 `12.59M` Zero-BPE neural policy + `@certify_macro` promotion).
