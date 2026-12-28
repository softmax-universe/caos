# Proposal: RoCAOS — A `64-Byte` Quantum, Rotary-Addressed Packet Substrate for CAOS

**Status:** Reference Implementation & Benchmark Evaluation (`P = 83` Safe Printable Prime Alphabet, Zero-Padding `K × 64 B` Packets, Standard `gitformat-pack(5)` Rolling-Window Pack Deltas)  
**Target Stack:** `CAOS` (`M0` Content-Addressed Substrate, `ArgTree`s, `Cogora` / `iroh` worker transport, and `Meta-Mathematikos` / `Clavier` working memory)  
**Companion Study:** [`../caos-fermat-ring/`](../caos-fermat-ring/) (prime-field `Cunningham-65521` / `Fermat-65537` homomorphic ring accumulators, `Cornet` obligation frontiers, and two-stage `EpochBand` GC)

---

## Executive Summary

Content-addressed stores—including `CAOS`'s loose-object store (`design/loose-object-store.md`)—face three structural costs:

1. **The `63%`–`81%` Interior Merkle-Tree Tax:** In `caosd-prod`, `623,181` of `991,823` objects (`62.8%`) are Git `tree` wrappers (`81.2%` of all objects in nested edit traces), while `~90%` of the store is hash-addressed rather than ref-reachable. Every single-file edit mints and syncs an $O(\text{depth})$ spine of folder-wrapper trees without buying reachability-based garbage collection.
2. **Loose-Object Bloat Because Stock `git gc` Is Unusable:** Because `git repack` rewrites `.pack` files underneath live `gix` readers, proliferates thousands of `.idx` files, and deletes hash-addressed objects that are unreachable from `refs/`, `CAOS` disabled packing (`10.9 GiB` of loose files vs. `2.51 GiB` packed, plus `16×` higher CPU on large fetches).
3. **The CAS Identity-vs.-Context Paradox:** A bare `40`- or `64`-hex hash wastes half of every ASCII byte (`4 bits/char`) while remaining blind to *where* an object sits in an `ArgTree`, *which* peer sent it, and *who* is permitted to read it—yet hashing paths or IPs into the digest destroys content deduplication.

**RoCAOS** solves all three without reinventing Git's delta format:

- **Counter-Rotated $\mathbb{F}_{83}^{32}$ `64-Byte` Cells:** Every commit cell is a rigid `64-byte` safe printable-ASCII string (`array[64, char]` over prime alphabet **`P = 83`**, `408.00 bits = 51.00 bytes` total capacity) consisting of `32` character pairs $(u_j, v_j) \in \mathbb{F}_{83}^2$. Each pair splits `1`-to-`1` into a **`204.0-bit` Content / Integrity Sum** $c_j = (u_j + v_j) \bmod 83$ and a **`204.0-bit` Rotary Phase Difference** $\theta_j = (u_j - v_j) \bmod 83$. Stepping $(u_j + \delta, v_j - \delta) \bmod 83$ rotates `ArgTree` mount paths (`~19.9 ns`) or `fd00::/8` cryptographic Overlay IPv6 routes (`~272 ns`) while leaving $c$ **100% invariant**.
- **Body-less Inline Commits & Sane Zero-Padding `"If It Fits, It Sits"` Packets:** Small writes (`<= 32 B` wide-inline, `<= 28 B` rotatable `ArgTree`-inline, or `<= 17 B` reader-encrypted) live *entirely inside one `64-byte` commit cell* with zero external blob—and flush immediately on the wire as `1 × 64 B` (`0` dummy padding cells). Medium writes up to **`864 raw bytes`** sit atomically inside one unfragmented `1,280-byte` IPv6 packet (`1` Head + `1..18` `64-byte` Data Continuation cells at `1.333×` Base64-equivalent density).
- **Standard Git Pack-Deltas (`gitformat-pack(5)`) Under CAOS-Owned Slabs & GC:** Rather than rolling a custom chunking format, edits to existing blobs use **Git's battle-tested 16-byte rolling-window `COPY` + `INSERT` pack-delta bytecode (`OBJ_REF_DELTA` / `OBJ_OFS_DELTA`)**. A localized edit to a `24–50 KiB` file produces `~22–35 bytes` of standard Git delta bytecode—fitting inside **one single `RoCAOS` `uvDeltaPut` packet (`3 × 64 B` cells)**! Bulk base blobs (`> 864 B`) and oversized deltas append to CAOS's own immutable pack-delta slab (one `O(1)` index, bounded chain depth `<= 16`, two-stage grace-window GC, zero live-reader pack rewrites) and stream out verbatim as `git index-pack --strict`-valid `.pack` v2 files at Git edges.
- **Two-Gear `"Liquid → Sealed"` Prime Rings:** Everyday writes update a `16`-lane liquid ring ($\mathbb{F}_{65521}^{16}$ or $\mathbb{F}_{65537}^{16}$) and $\mathrm{SL}_2(\mathbb{F}_{2^{64}-59})$ AST accumulator (`~121 ns` division-free deep splice); `seal()` expands `1,024`-lane `SIS` checkpoints strictly over net surviving diffs.

---

## 1. Hardware & Protocol Alignment: Rigid `K × 64 B` Without Padding Bloat

Every wire datagram, memory buffer, and `mmap` cell slab satisfies **`(byteLen mod 64) == 0`**, with packet cell count $K \in \{1, \dots, 19\}$ scaling dynamically to live traffic:

```mermaid
flowchart LR
    Cell["1 RoCAOS Cell<br/>64 Safe Printable Bytes (F_83^32)<br/>= 1 CPU Cache Line / 1 AVX-512 Reg"] --> Packet["Universal IPv6 Packet (64 + K x 64 B <= 1,280 B)<br/>Wire Header: 64 B (40B IPv6 + 8B UDP + 16B Auth)<br/>Payload: K x 64 B Cells (1 <= K <= 19, Zero Padding)"]
    Packet --> Page["1 NVMe / ext4 Page (4,096 B)<br/>= Exactly 64 RoCAOS Cells<br/>(Zero Page-Crossing Torn Writes)"]
    Page --> Pack["CAOS Pack-Delta Slab & Git Edge<br/>Standard gitformat-pack(5) COPY/INSERT<br/>(Streams Verbatim to git index-pack)"]
```

| System Layer | Exact Size | Alignment with `64-Byte` RoCAOS Cells |
| :--- | :--- | :--- |
| **x86-64 / ARM64 L1–L3 Cache Line** | `64 B` | **1 cell = 1 cache line** |
| **NVMe / Linux Page (`4 KiB`)** | `4,096 B` | **64 cells = 1 disk page** (`0` page-straddling records in `mmap`) |
| **Interactive 1-Cell Ping (`K = 1`)** | `128 B` wire | `64 B` wire/auth header + **`1 × 64 B` cell** (`0` padding waste) |
| **Single-Packet Edit to `32 KiB` File (`uvDeltaPut`)** | `256 B` wire | `64 B` wire/auth header + **`3 × 64 B` cells** (`32 B` base OID + `~22 B` Git delta) |
| **Full Burst (`K = 19`, RFC 8200 Min MTU)** | `1,280 B` wire | `64 B` wire/auth header + **`19 × 64 B` cells (`1,216 B`)**, zero fragmentation globally |

---

## 2. Core Algebra: Pure-Symmetric $\mathbb{F}_{83}^{32}$ Discrete Rotary IDs

Removing the `11` filename, URL, shell, JSON, and Metamath `M2` hazards (`" ' \ ` $ / ? # & * %`) from the `94` printable non-space ASCII characters (`0x21..0x7E`) leaves **`P = 83`** (prime, $2^{-1} = 42 \bmod 83$, and $83 \equiv 3 \pmod 4$ so $\mathbb{F}_{83}[i]$ forms an `84`-angle complex unit circle):

$$c_j \;=\; (u_j + v_j) \bmod 83, \qquad \theta_j \;=\; (u_j - v_j) \bmod 83,$$
$$u_j \;=\; 42\,(c_j + \theta_j) \bmod 83, \qquad v_j \;=\; 42\,(c_j - \theta_j) \bmod 83.$$

The `4.001` spare bits between $256^{25} = 2^{200}$ and $83^{32} \approx 2^{204.001}$ partition `c[0..31]` into strictly disjoint unrotatable mode-family intervals so counter-rotating `pair 0` ($\theta_0$) can never impersonate another cell mode.

---

## 3. Unified `64-Byte` Cell Taxonomy (`P = 83`)

| Cell Mode ($\theta_0$) | `c[0..31]` (`204.0 bits`) | Locked Phase $\theta_{\text{lock}}$ *(Hashed into `c`)* | Free / Payload Phase $\theta_{\text{free}}$ | External Body? |
| :--- | :--- | :--- | :--- | :---: |
| **`0..18: Single-Packet Head`** | `200-bit` SHA-256 + `c`-prefix `1` | $\theta_0 = m \in 0..18$ · $\theta_1$: Verb (`uvPut`, `uvDeltaPut`, …) · $\theta_{2..5}$: **Reader ACL** | $\theta_{6..26}$: **`128-bit` Overlay IPv6** + `5b` flags · $\theta_{27..31}$: **`5`-Level `ArgTree` Path** | `m` Data Cells (`<= 864 B` raw or Git `REF_DELTA`) |
| **`19: Pack-Slab External Ref`** | `200-bit` SHA-256 + `c`-prefix `5` | $\theta_0 = 19$ · $\theta_1$: Verb · $\theta_{2..5}$: **Reader ACL** | $\theta_{6..26}$: **`128-bit` Overlay IPv6** · $\theta_{27..31}$: **`5`-Level `ArgTree` Path** | CAOS Git Pack-Delta Slab (`> 864 B`) |
| **`20: Protected Inline`** | `168-bit` public lock + `32-bit` key tag + prefix `2` | $\theta_0 = 20$ · $\theta_1$: Verb · $\theta_{2..5}$: **Reader ACL** · $\theta_{6..8}$: Nonce | $\theta_{9..31}$: **`<= 17 B` Reader-Encrypted Commit Body** | **None (`0 B`)** |
| **`21: Wide Inline`** | `96-bit` MAC + prefix `16` + first body half | $\theta_0 = 21$ · $\theta_1$: Verb · $\theta_{2..5}$: **Reader ACL** | **`<= 32 Raw Bytes`** + `1 B` length inline | **None (`0 B`)** |
| **`22..39: Data Continuation`** | `63` digits (`401.6 b`) + prefix `2` | — *(bound by parent Head Cell)* | $\theta_0 - 22 \in 0..17$: cell slot + **`48 Raw Bytes`** + **`16-bit` ring link** | **Self (`1.333×` density)** |
| **`40, 42: SIS Seal / Conflict`** | `200-bit` SHA-256 + `c`-prefix `3` | $\theta_0 \in \{40,42\}$ · $\theta_1$: Reducer ID · $\theta_{2..5}$: Reader ACL | $\theta_{6..26}$: `128-bit` Liquid Ring / Parent check · $\theta_{27..31}$: Epoch / Syndrome | **None (`0 B`)** |
| **`50: ArgTree Inline Leaf`** | `96-bit` MAC + prefix `24` + inline body | $\theta_0 = 50$ · $\theta_1$: Verb · $\theta_{2..5}$: **Reader ACL** | **`<= 28 Raw Bytes`** inline + rotatable **`5`-Level `ArgTree` Path** ($\theta_{27..31}$) | **None (`0 B`)** |

---

## 4. Standard Git Pack-Deltas (`gitformat-pack(5)`) Without `git gc`

- **Single-Packet Edits to Large Files (`uvDeltaPut`):** When updating an existing file (`> 32 B`), `createGitDelta(base, target)` runs Git's 16-byte sliding-window `COPY`/`INSERT` matcher. Whenever `32 B base OID + delta <= 864 B`, the edit ships as **one atomic single-packet `RoCAOS` commit** (typically `3` cells = `192 B`) and lives directly in the `4 KiB` cell pages with zero duplicate base storage.
- **CAOS-Owned Immutable Pack-Delta Slab (`> 864 B`):** Fresh bulk base blobs (`OBJ_BLOB`) and large deltas (`OBJ_REF_DELTA` / `OBJ_OFS_DELTA`) append to CAOS's own immutable slab with a single `O(1)` lookup table, bounded chain depth (`<= 16`), and cascading base-reference pins inside CAOS's two-stage grace-window collector (`Live -> Tombstoned -> Reclaimed`). At Git edges, `exportHandleAsGitPackV2` streams stored base blobs and precomputed `OBJ_OFS_DELTA` bytecodes directly into a `git index-pack --strict`-accepted `.pack` v2 stream without recomputing deltas.

---

## 5. Security Surface-Area Guardrails

> [!WARNING]
> 1. **Collision Bit-Width (`102.0-bit` Birthday / `200-bit` Digest):** `c` holds `200 bits` of SHA-256 + `4` unrotatable mode-family prefix bits (`2^{22}×` stronger than Git's `40`-char SHA-1 `80-bit` birthday). `Mode 4` Seal Cells restore full `1,024`-lane `SIS` lattice collision resistance at checkpoints.
> 2. **Phase Malleability:** Deduplication and GC index strictly by canonical `c = (u + v) mod 83` (and canonical Git blob SHA-256 in `packBlobs`), never raw 64-char strings, while `Mode`, `Verb`, and `ReaderACL` stay locked inside `c`.
> 3. **Confidential Small Commits:** Low-entropy secrets (`grants`, `tokens`) use `Mode 1` (`θ[0] = 20`, nonce + reader keystream + `32-bit` key tag), never unencrypted `Mode 2`.
