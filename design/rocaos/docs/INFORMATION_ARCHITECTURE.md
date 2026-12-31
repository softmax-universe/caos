# Information Architecture: `RoCAOS` (`https://softmax.com/rocaos/`)

## 1. Audience, Voice, and Peer-to-Peer Systems Register

- **Audience:** Senior systems, compiler, and formal-methods engineers at **Softmax** (Malcolm Handley, David, Alpha, and colleagues working on `caosd`, `UCC`/`uccnim`, and `Forematics`/`Metamath`) plus their coding agents connected via `https://softmax.com/rocaos/mcp` or `https://softmax.com/rocaos/llms.txt`.
- **Peer-to-peer engineering voice (non-negotiable):**
  - Write as one systems engineer explaining concrete technical work to an equal. You are **not** pitching or trying to convince the reader—you are explaining what we noticed, what we built, how we verified it, what we measured, and where its boundaries are.
  - **Zero beginner definitions:** Never explain what a slab, Merkle tree, write-ahead log, ring, prime field, compare-and-swap, `pread`, MTU, truth table, reference count, binary decision diagram, or reverse Polish stack is. Only explain the parts of our construction that are novel and specific to `RoCAOS`, `UCC`/`uccnim`, and `M³`/`M₄`/`Forematics`.
  - **Zero gimmickry or numbered clutter:**
    - Title is **`RoCAOS`** — *Rolling Slab Store, Algebraic Commitments & 64-Byte Rotary Packets for CAOS*.
    - **No** `"ROCAOS(7)"` man-page gimmick, **no** `"Documentation desk"`, **no** `"Manned by ..."`, **no** `"Route to manager"` / `"Routed to ..."` badges, and **no** `"Textbook cutout"` boxes. (Architectural cross-links between chapters are clean, understated peer cross-reference cards.)
    - **No** numbers on tabs (`01`, `02`, ...) and **no** section numbers (`1.1`, `1.2`, `2.1`, ...) anywhere in tabs, left-rail TOC links, or `<h2>`/`<h3>` headings. Give every tab and section a direct, substantive unnumbered title.
  - **Anti-brochure posture:** No hero marketing splash, no `<canvas>`, no `slabs.svg`, no KPI stat-card billboards, and **do not** hide explanations inside `<details>` accordions (`<= 5` `<details>` total across the entire site, ideally `0–2` only for optional diff attachments inside margin comment cards).

---

## 2. Four Unnumbered Top-Level Chapters (ARIA Tabs)

Keep four URL-hash-addressable top-level ARIA tabs (`role="tab"`):
1. **`Overview`** (`#overview`, with `#man` supported as a legacy hash alias in `app.js`)
2. **`Storage & Rotary Protocol`** (`#engine`)
3. **`UCC & uccnim`** (`#ucc`)
4. **`M³ / M₄ & Forematics`** (`#metamath`)

### Chapter 1 — `Overview` (`#overview`)
Follow this strict causal progression—**explain the insight and what we built before presenting benchmark tables, and put the FAQ at the end**:

1. **`#origin` — From `SHRINCS+` to `caosd`:**
   - Start directly with the insight: Bram Cohen asked us to look at `SHRINCS+` ([`bramcohen/shrincsplus-ring-golf`](https://github.com/bramcohen/shrincsplus-ring-golf)), his post-quantum hash-based signature scheme. Looking into its ring construction, we saw that its state-commitment goal is closely related to Merkle trees and provides many of the same integrity benefits—**except where a Merkle tree commits to hierarchical state through nested parent hashes so mutating a single leaf forces rehashing and allocating every ancestor node up to the root, an odd-modulus ring (`mod 2^k + 1`, where `2` has a multiplicative inverse) commits to path-weighted leaves additively so updating a leaf or re-prefixing a subtree updates the root accumulator in `O(1)` by subtracting the old weighted term and adding the new one, with zero interior tree nodes.**
   - That immediately connected to `caosd`, where `61%–73%` of written Git objects are ephemeral interior `tree` objects and storage was caught between `gix`'s linear scan across `8,583` `.pack` indexes (plus live `git repack -d` unlinking active packs under readers) and `caos#414`'s `1-file-per-object` `ext4` loose store (`4 KiB` block slack and temp-file `fsync` + directory-rename amplification). Digging in opened three connected pieces of engineering.
2. **`#architecture` — Dual-Hash Rolling Slab Store, Two-Stage `160000`-Gitlink GC & Two-Gear Rings:**
   - Explain concretely what `librocaos.a` (`include/rocaos.h`, 24 C entrypoints) implements across two separable layers:
     - **Layer 1 (drop-in behind `caosd` `/object` and `/pin`, zero protocol or hash changes):** Coexisting `40-hex` SHA-1 and `64-hex` SHA-256 namespaces; automatic per-`/object` selection among raw/RFC-1950 `zlib` full bodies and depth-`<=16` `gitformat-pack(5)` `COPY`/`INSERT` deltas via size-bucket rings and rolling 16-byte window sketches (pure Nim codec, single-`pread` reads + 64-slot delta-base cache); `RIS1` v4 `index.snap` chained to the covered WAL frame hash; and two-stage epoch-grace GC that traverses local `160000` gitlinks, enforces canonical Git tree sorting (`040000` as `name/` vs. regular files and `160000` gitlinks as `name`) on write, transitions unreferenced objects through `410 Gone` tombstones with transitive revival (delta bases + gitlinks) for bottom-up `eval` workers, and reclaims sealed `256 MiB` segments via zero-move `unlink` or `<=25%` live copy-forward evacuation.
     - **Layer 2 (opt-in tree-free streaming via two-gear rings + WAL op-14 tree recipes):** Multiplicative path weights `G(prefix/leaf) = G(prefix) * G(leaf)` across `LiquidRing16` (`F_65537 x F_65521`, fast non-cryptographic internal step accumulator) and `SolidSisRing1024` (Module-SIS over `Z_65537[X]/(X^64 + 1)` paired with SHA-256 and canonical Git Pack v2 export at trust boundaries), plus `rocaos_checkpoint_tree` logging step-delta *tree recipes* in `handles.wal` (op 14) and `RIS1` v4 when published steps require historical lookup by Git tree hash without writing interior slab tree records.
3. **`#rotary` — `P = 83` Rotary `64-Byte` Commit Cells:**
   - Explain the second realization: a `64-byte` ASCII hex digest spends 64 printable bytes at 4 bits/char (`256` bits). Using an 83-character shell/URL/JSON-safe printable ASCII prime alphabet (`F_83`, `2 * 42 == 1 mod 83`) yields `~408.2` bits across 32 character pairs `(u_k, v_k)` and diagonalizes each pair bijectively into `s_k = (u_k + v_k) mod 83` (content commitment) and `theta_k = (u_k - v_k) mod 83` (counter-rotatable address coordinate: `(u_k + delta, v_k - delta)` shifts `theta_k` by `2*delta` while leaving `s_k` invariant).
   - State what that enables on `64-byte` cache-line-aligned commit cells (`64` cells per `4 KiB` page; `19 x 64 B + 64 B IPv6/UDP/auth = 1,280 B` minimum IPv6 MTU with zero dummy padding): `19.8 ns` subtree path currying without breaking content dedup, `272.1 ns` `fd00::/8` sender stamping, bodyless inline commits (`Mode 2` `<=32 B`, `Mode 50` `<=28 B` + 5-level path, `Mode 1` `<=17 B` `ReaderACL`-encrypted), 3-cell (`192 B`) `REF_DELTA` patches on `16–32 KiB` files, and `83`-periodic circular RoPE in Transformer attention.
4. **`#verification` — Toolchain, Algebraic Proofs & Fault-Injection Verification:**
   - Explain how we built and verified the stack across three layers (with clean peer cross-links to `#ucc` and `#metamath`):
     - **Static compilation & pass-trace translation validation (`#ucc`):** Zero-dependency Nim targeting `uccnim -> unftlc` static zero-glibc builds, where `UCC_NIM_PASS_TRACE` / `FTLC_PASS_TRACE` checkpoints verify across `Bit-BDD`, `WordRing64`, and `ARC-Ownership-BDD` down to UCC's 16-opcode `F_2^4` Stage-0 VM and immutable 180-axiom `ucc_nibble16_core.mm` kernel (`0` post-genesis axioms).
     - **Zero-placeholder algebraic & non-impersonation proofs (`#metamath`):** `formal/rocaos_invariants.mm` proves `53` theorems (`24,129` RPN tokens, `0` `?` placeholders: `F_83` sum/angle bijection, `F_83[i]` 84-element norm-1 circle, `65537`/`65521` homomorphic updates, `X^64 = -1` cyclotomic ring laws, cross-mode sum-prefix non-impersonation), lowered via `M³`/`M₄` (`Specify v0.2` / `Clavier`) and checked in `9.8 ms` by `Forematics` (`673`-LOC zero-glibc Nim verifier compiled by `uccnim`).
     - **Power-cut, corruption & state-machine fuzzing:** `42/42` power-cut EOF tear recoveries, `22/22` mid-file & lazy-`pread` byte-corruption zero-mutation refusals (`ROCAOS_ERR_CORRUPTION = -6`), post-corruption WAL-replay refusal, and multi-seed mixed handle/GC/compaction/reopen fuzzing.
5. **`#data` — Measured Data:**
   - Present the measured `ext4` (`0xef53`) data clearly now that the system is defined:
     - **Captured `caosd` `server-repo.git` Replay (`5,197` real production SHA-1 objects, `70.76 MiB` raw, `16` `refs/caos/{req,res}/*` pins):** `45.40 MiB` (`5,456` inodes, `6,717` `fsync`s) loose -> `26.11 MiB` (`6` inodes, `328` `fsync`s) on Layer-1 ring-free slabs (`1.74x` smaller physical disk, `-20.23 MiB`, `909.3x` fewer inodes, `20.5x` fewer `fsync`s, `13.57 ms` `index.snap` reopen, pinned live `GET` `p50` `17.5 us` vs `26.7 us`, historical unpinned `GET` `p50/p95/p99` `2.8 / 5.1 / 12.4 us` vs `8.9 / 11.8 / 24.3 us`, `184/184` unpinned objects reclaimed).
     - **4-Way `142`-Step Depth-5 Multi-Edit Replay (`1,350` SHA-1 objects, `5,000` random warm-cache `GET` reads)** isolating packing vs. two-gear ring audit vs. ephemeral tree-free rotary streaming (`#replay` JSON-hydrated table).
     - **`RIS1` `index.snap` Scaling (`5k -> 20k -> 50k` objects: `12.39 ms -> 52.85 ms -> 176.76 ms`)** + 5-arm H100 Circular `F_83` RoPE summary (`100.0%` content dedup, `85.58%` ID / `31.93%` OOD relative tree accuracy matching explicit path oracle `87.30%` / `31.95%`).
6. **`#faq` — FAQ & Failure Modes:**
   - Direct answers covering: (a) EOF power-cut tear vs. mid-file/lazy-`pread` corruption refusal (`ROCAOS_ERR_CORRUPTION = -6`, zero disk mutations); (b) adopting Layer 1 without Layer 2 (`git index-pack --strict` & `git fsck --full` compatibility); (c) historical Git tree-hash lookup via `rocaos_checkpoint_tree` WAL op-14 recipes and its exact limits (unpublished steps have no hash, unpinned checkpoints expire via Stage-2 GC, `handles.wal` is uncompacted); and (d) current single-writer/mutex Rust FFI thread-safety contract vs. active lock-free sealed-segment `pread` milestone.

### Chapter 2 — `Storage & Rotary Protocol` (`#engine`)
Deep technical specification without introductory hand-holding:
- `#engine-layout` — On-disk layout (`pack_delta.000001.slab`, `cells.slab`, `handles.wal`, `RIS1` v3/v4 `index.snap`), `RPK1` `0x20`/`0x40` delta/zlib framing, 6-set × 32-bucket rolling-sketch candidate selection, pure-Nim RFC 1950/1951 codec, single-`pread` + 64-slot delta-base cache.
- `#engine-recovery` — `index.snap` `5k -> 20k -> 50k` scaling table (`#snap`), WAL-hash chaining, clean EOF watermark truncation vs. `ROCAOS_ERR_CORRUPTION = -6` zero-mutation refusal on interior/active-segment/lazy-`pread` corruption.
- `#engine-gc` — Two-stage `160000`-gitlink GC (`P1`, `P2` `040000` `name/` vs `160000` `name` canonical tree sort barrier, `P3`/`P4` touch-epoch retention & `410 Gone`, `P5` transitive delta-base + gitlink revival, `P8` CAS refs, `P10` zero-move `unlink` + `<=25%` crash-ordered copy-forward compaction).
- `#lifecycle` — Interactive 8-step segment, crash & GC state machine (`#walk`).
- `#rings` — Multiplicative path weights, `LiquidRing16` (`F_65537 x F_65521`) vs. `SolidSisRing1024` (`Z_65537[X]/(X^64 + 1)`), and `rocaos_checkpoint_tree` (`handles.wal` op 14 / `RIS1` v4 step-delta tree recipes).
- `#engine-rotary` — `F_83` `(s, theta)` bijection (`u = 42*(s + theta) mod 83`, `v = 42*(s - theta) mod 83`) & interactive 32-pair cell inspector (`#inspector`).
- `#packets` — Inline payload modes (`Mode 2` `<=32 B`, `Mode 50` `<=28 B` + 5-level path, `Mode 1` `<=17 B` `ReaderACL`), 3-cell (`192 B`) `REF_DELTA`, and `19 x 64 B + 64 B = 1,280 B` IPv6 MTU frame budget.
- `#proofs` — `rocaos_invariants.mm` coverage & `F_83[i]` 84-element norm-1 orthogonal rotation circle vs. 83-step dial shifts.
- `#rope` & `#results` — `83`-periodic Circular RoPE (`m in {1, 2, 4, 8, 16}`) and 5-arm H100 table (`#arms`) with OOD (`55..82`) generalization boundaries.
- `#engine-ffi` & `#roadmap` — Dual-hash C/Rust FFI contract, all `24` `include/rocaos.h` declarations, and JSON-hydrated Vulcan milestones (`#milestones`).

### Chapter 3 — `UCC & uccnim` (`#ucc`)
Peer-level compiler architecture (zero truth-table or refcount primers):
- `#ucc-core` — Stage-0 `src/ucc_vm.c` (`16` Boolean 4-cube `F_2^4` combinator opcodes, `425` LOC C11) + immutable `kernel/ucc_nibble16_core.mm` (`180` genesis `$a` declarations, SHA-256 `6b2ca5c6...`, `0` post-genesis axioms; all rewrites, `X`-adapter layout bijections, and specializations reduce to `$p` theorems over structural Z-DAGs / `ProofDag`s).
- `#ucc-nim` — `uccnim` (Nim 2.2 fork, `--cc:unftlc`) + `unftlc` single-TU C23/C++23 whole-program SSA optimizer & static ELF/Mach-O/PE/Wasm linker: byte-identical 3-stage self-hosting (`stage2 == stage3`, no ELF `PT_INTERP`, zero GCC/Clang/LLVM/`ld`/`glibc`), single-binary cross-compilation across `x64-linux`, `a64-linux`, `a64-macos`, `x64-windows`, `wasm32-wasi`, `wasm64-wasi`, `{.uccArena.}` 32-bit thread-local handles, and `ucc_dlopen` sandboxed SysV ABI `.so` bridge (`0xDE00` deopt guards) for vendor drivers such as `libcuda.so`.
- `#ucc-cert` — Pass-trace translation validation (`UCC_NIM_PASS_TRACE` + `FTLC_PASS_TRACE` across `sem_typed -> transf -> arc_raw -> arc_opt -> cgen -> unftlc -O0..-O3`): `ucc-nim-certifier` and `ucc-ftlc-certifier` prove equivalence across `Bit-BDD` (ROBDD), `WordRing64` (including overflow-panic trap preservation), `ARC-Ownership-BDD` (retain/release elision & `{.uccArena.}` bounds safety), aggregate `sret` ABI lowering, and 1-step loop/FFI bisimulation, emitting `M₂` certificates—or walking the ROBDD difference path to synthesize a minimal standalone Nim counterexample naming the first diverging pass.
- `#ucc-wasm` — Post-init Wasm specialization (`ucc wasm2wasm`) on `rustc`/`clang -O2`/`unftlc` Wasm 2.0 modules sharing `WebAssembly.Memory` with `M₂` equivalence proofs, and how `Forematics` + `librocaos.a` sit on the zero-glibc `uccnim` pipeline.

### Chapter 4 — `M³ / M₄ & Forematics` (`#metamath`)
Peer-level formal-verification engineering (zero index-card or workbook analogies):
- `#mm-why` — TCB and maintenance asymmetry on concrete ring/bitvector specs: `shrincsplus-ring-golf`'s `17,102` Lean 4 files, dependent-type kernel + elaborator footprint, opaque `.olean` compiler-hash coupling, and `simp`/`omega` Mathlib drift vs. decoupling untrusted proof synthesis and macro compilation from a frozen 7-bit ASCII RPN substitution kernel.
- `#mm-forematics` — `M₂` & `Forematics`: `673`-LOC standalone Nim RPN stack verifier compiled via `uccnim` to a static zero-glibc binary; verifies `formal/rocaos_invariants.mm` (`53` `$p` theorems: `19` core + `34` lemmas, `2,801` lines, `24,129` RPN tokens, `0` `?` placeholders, `0` external imports) in `9.8 ms` median (`41.6 ms` independent Python verifier; `199–208 ms` exhaustive finite-ring checks across `F_83`, `F_83[i]`, `F_65521`, `F_65537`), plus content-addressed JSON `TheoremCard` interfaces (`8,292`-token Brahmagupta–Fibonacci norm composition from 9 ring axioms; `48`-token general invertible-2 rotary bijection; `81`-token cross-mode sum-prefix non-impersonation).
- `#mm-m4` — `M₄` (`Specify v0.2` `.spf` + `Clavier` `3,075`-macro stdlib across `104` modules): scoped `let` DAGs, `@chain`/`@cong`/`@rw`/`@taut`, `<0.5 ms` `fuse`/`settle` random-point falsification (`[COUNTEREXAMPLE_ALARM]` prior to proof search), and zero-trust witness compilers (`@witness_ring`, `@witness_field`, `@witness_bv_decide`, `@witness_linarith`, `@witness_omega`, `@witness_positivity`) lowering algebra and bitvectors to depth-0 `M₂` RPN with `0` added kernel axioms.
- `#mm-m3` — `M³` (`mm_m3.py` behind `@auto`): 5-atom action grammar (`?probe`, `!rw`, `!step`, `!bridge`, `!cut`) over compiled `.m4.clv` macros, combining Stage-1 `ProbeResMLP` Beam-8 ranking with a Stage-2 `12.59M`-parameter symbol-tokenized (`Zero-BPE`) policy (`Pass@K` over `m3_rollouts.jsonl`), `@ucc_tactic` `.uccb` bytecodes, and `ucc-macro-search promote` (`@certify_macro`), where every accepted rollout lowers through `M₄` to `Forematics`-checked `M₂` RPN.

---

## 3. Google-Docs-Style Right-Margin Comment Rail & Auto-Routed Micro-MCP UX

1. **Zero comment modal (`<dialog id="notes">` is deleted completely):**
   - Never cover `<article>` with a drawer or modal when reading or writing comments.
   - Desktop (`>= 1180px`) uses a 3-column grid per `[role="tabpanel"]`:
     `[Sticky Left TOC Rail (~196px)] | [Article Column (~68ch)] | [Right Margin Comment Rail (.comment-rail, ~310px)]`
   - Narrow viewports (`< 1180px`) stack `.comment-rail` cleanly below `<article>` with smooth scroll-to-card navigation.
2. **Google-Docs interaction flow:**
   - **Text selection -> floating `+ Comment` pill:** Selecting any text inside `<article>` positions a compact `+ Comment` button near the selection; clicking it highlights the quoted span (`<mark class="doc-quote">`) and opens a compact inline composer card in `.comment-rail` vertically aligned to that selection (`quoted_text`, `quote_prefix`, `quote_suffix`).
   - **Section `+` trigger:** Clicking the discreet comment trigger beside any `<section id="...">` heading (or `Add comment` at the top of a chapter) opens an inline composer card in `.comment-rail` aligned directly beside that section.
   - **Vertical collision avoidance:** `.comment-rail` computes each card's target `top` from its `<mark class="doc-quote">` (or `<section>` heading) and enforces a `>= 12px` minimum vertical gap so multiple cards stack cleanly without overlapping. Clicking a highlight or card focuses both.
   - **Zero routing picker:** Neither the web composer nor MCP prompts ask the author to pick a manager. Backend hooks (`resolveTargetManager` in `worker/src/mcp_and_mail.js` and `classify_target_manager` in `scripts/rocaos_mail_bridge.py`) route automatically based on keywords, quoted text, and section ID.
3. **`Connect agent` dialog (`<dialog id="agent">`):**
   - Retained solely for the compact `Connect agent` button (copyable MCP prompt using `leave_note` / `ask_question`, `claude mcp add`, `codex mcp add`, and 1-click `Mint 30-day agent token`).
