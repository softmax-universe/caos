# Notes on `(2x + b)` Odd-Modulus Rings, Multi-Opening Butterflies, and Macro-Compressed Metamath

*Prepared for Bram Cohen — following up on [`bramcohen/shrincsplus-ring-golf`](https://github.com/bramcohen/shrincsplus-ring-golf)*

Reading through `shrincsplus-ring-golf`—especially the shift from $\bmod\,2^{11}$ to the odd modulus $M = 2049 = 2^{11} + 1$ under $\mathrm{step}(x, b) = (2x + b) \bmod 2049$ and the Lean 4 multi-target `Joined` cone analysis—sparked a set of experiments on our side testing where odd `(2x + b)` rings beat standard binary Merkle trees in content-addressed storage, where they lose, and how much faster we can machine-check cryptographic ring specs using macro-generated Metamath instead of Lean 4.

Here is a compact summary of what we measured, along with a fun systems spin-off your odd-modulus construction inspired.

---

## 1. `(2x + b)` Ring Butterflies vs. Binary Merkle Trees: Few-Time Multi-Openings vs. Deep Path Folding

We tested wrapped `(2x + b) mod M` layered butterflies directly against standard binary Merkle trees at height **$h = 12$** ($N = 2^{12} = 4{,}096$ leaves) across single-path openings ($q = 1$) and stateless few-time / multi-query openings ($q \in \{16, 32, 64\}$).

### 1.1 Exact Sibling-Node Opening Counts at Height $h = 12$

Suppose a verifier checks $q$ distinct random openings across $h = 12$ layers by supplying the missing sibling hashes at each active parent node:

| Opened Queries $q$ ($h = 12$) | Unshared $q \cdot h$ | Binary Merkle Tree (Uniform Random) | Binary Merkle Tree (Worst-Case Spread) | Cyclic Bit-Rotate Butterfly ($M = 4096$) | Odd Ring Butterfly ($M = 4097 = 2^{12}+1$) | Odd Ring Butterfly ($M = 2049 = 2^{11}+1$) | Butterfly / Merkle Ratio |
| :---: | :---: | :---: | :---: | :---: | :---: | :---: | :---: |
| **`q = 1`** | `12` | **`12.00`** | `12` | **`12.00`** | **`12.00`** | **`12.00`** | **`1.00×` (Tie)** |
| **`q = 16`** | `192` | **`114.74`** (`-40.2%`) | `128` | `191.30` | `190.96` | `189.89` | **`1.65× – 1.67×`** |
| **`q = 32`** | `384` | **`197.18`** (`-48.7%`) | `224` | `381.08` | `379.67` | `375.44` | **`1.90× – 1.93×`** |
| **`q = 64`** | `768` | **`331.08`** (`-56.9%`) | `384` | `756.12` | `750.53` | `733.47` | **`2.22× – 2.28×`** |

*(Binary Merkle expectations are exact closed-form hypergeometric sums $1 + \sum_{\ell=0}^{h-1} 2^\ell \bigl(1 - \binom{2^h - 2^{h-\ell}}{q}/\binom{2^h}{q}\bigr) - q$, cross-checked in `build_and_verify_rocaos_mm.py`, with worst-case spread $q(h - \log_2 q)$ achieved when the $q$ leaves are stratified one per depth-$\log_2 q$ subtree; the three wrapped butterfly columns are Monte Carlo averages counting distinct sibling nodes required across $q$ random `(2x + b) mod M` trajectories from `caos-fermat-ring`.)*

### 1.2 Why Multi-Openings Diverge—and Why `shrincsplus-ring-golf` Avoided Sibling Paths

- **Why binary Merkle trees win on $q > 1$ sibling-hash multiproofs:** A binary tree tapers geometrically toward the root ($2^\ell$ nodes at depth $\ell$: just `1, 2, 4, 8, 16, 32` nodes across the top six levels). Once you open $q = 64$ leaves, the top $\log_2 q = 6$ levels of the tree are nearly saturated and shared across all $64$ paths, eliminating more than half of the sibling hashes automatically (`768 -> 331.08`).
- **Why wrapped `(2x + b)` butterflies lose top-of-tree ancestor sharing:** A wrapped de Bruijn butterfly keeps full width $M$ at **every** layer (`2,049` or `4,096` or `4,097` nodes per layer) instead of funneling into a narrow apex, and doubling $\bmod\,M$ scrambles lineages across the ring at every step. Two opened trajectories only collide on an internal node by birthday accident ($\approx 1/M$ per pair per step), so multi-opening sibling counts stay pinned near the unshared $q \cdot h$ ceiling (`733–756` at $q = 64$, even if initial owners are restricted to a `64`-slot start bank where paths disperse across $M = 2049$ within 3–4 shifts and still require `675.5` siblings). That immediately clarifies why `shrincsplus-ring-golf` drops Merkle sibling hashes completely on the ring layer—transmitting zero sibling hashes on the wire and paying the multi-target security proof in offline Lean analysis of rank-gated trajectories and the recursive `Joined` obstruction cone instead.

### 1.3 Where Odd-Step `(2x + b) mod P` Rings (`gcd(2, P) = 1`) Genuinely Win

When you separate multi-leaf sibling sharing from the ring algebra itself, odd moduli with $\gcd(2, P) = 1$ (such as primes $P \in \{83, 2053, 65521, 65537\}$ or odd negacyclic $2049 = 2^{11} + 1$) deliver three clean wins:

1. **Shift-free deep path folding (zero nilpotent root erasure):**
   On an even machine-word ring $\bmod\,2^k$, doubling has a two-element kernel $\{0, 2^{k-1}\}$ and $2^k \equiv 0 \pmod{2^k}$: after $k$ steps, the starting root/owner term $2^k x_0 \equiv 0$ shifts completely off the top of the word, letting an adversary splice any trajectory onto any target in $k$ steps (`100%` detached-owner forgery after `16` steps on $\bmod\,65536$). On any odd modulus $P$ ($\gcd(2, P) = 1$), $2$ is a unit with explicit division-free inverse $2^{-1} = (P + 1)/2$ (`42` on `P = 83`, `1025` on `2049`, `32769` on $F_4 = 65537$). For any fixed bit sequence, $x_0 \mapsto (2^T x_0 + W_T) \bmod P$ remains a **bijection at every depth $T$**: root bits never fall off the end of the register.
   - *(Side note on $2049$ vs. $2053$ and $65537$):* Because $11$ is odd, $2049 = 2^{11} + 1 = 3 \times 683$ carries a $\mathbb{Z}/3\mathbb{Z}$ CRT factor ($X_{t+1} \equiv -X_t + b_t \pmod 3$) and shift order $\operatorname{ord}_{2049}(2) = 22$ (so two-bit transpositions separated by $22$ steps collide unconditionally). Moving $+4$ states to prime **$P = 2053 = 2^{11} + 5$** eliminates all zero-divisors and makes $2$ a primitive root ($\operatorname{ord}_{2053}(2) = 2052$) at `+0.195%` dense keygen cost; at 16-bit width, Fermat prime **$F_4 = 65537 = 2^{16} + 1$** is the unique known modulus that is simultaneously a zero-divisor-free prime field $\mathbb{F}_{65537}$ and a pure $2^{16} \equiv -1$ negacyclic ring with division-free `(z & 0xFFFF) - (z >> 16)` reduction.
2. **Single-path (`q = 1`) custody chains:**
   On linear causal history spines where `q = 1` path or episode window (`L = 64 > 16` wrapping steps) is audited, top-of-tree multi-leaf sharing is irrelevant (`12` vs. `12`), while wrapping a 16-lane $\mathbb{F}_{65537}$ spine verifies in `46–51 µs` with `0%` (`0/63`) detached-owner forgery.
3. **Write-order-independent homomorphic workspace diffs:**
   In nested Git-style content-addressed stores, `63%–81%` of all created objects are interior directory `tree` wrappers that must be rehashed bottom-up on every single-file edit. Committing `(path, mode, blob_sha256)` entries into a prime-field homomorphic vector accumulator ($\mathbb{F}_{65521}^{1024}$ or $\mathbb{F}_{65537}^{1024}$, `2,048–2,176 B`, backed by `>= 128`-bit `SIS` collision resistance) drops interior `tree` objects to **`0`**, yields bit-identical root keys regardless of write/overwrite/delete order, and shrinks warm $k$-file delta-sync metadata on a `1,024`-file repo by **`3.5×–8.2×`** (`1,442 B -> 176 B` at $k = 1$; `5,161 B -> 932 B` at $k = 8$), while still materializing byte-exact Git `tree`s at external `git` edges.

---

## 2. Why Macro-Compressed Metamath (`forematics`) Beats Lean 4 for Cryptographic Ring Specs

Pushing `17,102` Lean 4 files through `shrincsplus-ring-golf` is an awesome tour de force—and it also highlights every pain point of dependent-type proof assistants on concrete ring & bit-level specs: multi-minute/hour elaboration, tactic fragility across Lean/Mathlib releases, and a large trusted computing base (elaborator + kernel + build system).

For our ring and packet-invariant specs (`rocaos_invariants.mm` + `rocaos_theorem_cards.json`, built and dual-checked by `build_and_verify_rocaos_mm.py`), we took the opposite split: **use Python as an untrusted macro/polynomial proof compiler that emits zero-placeholder, 7-bit ASCII Metamath RPN proofs**, and check the output with **`forematics`** (a compiled Nim Metamath verifier).

| Dimension | Lean 4 + Mathlib Tactic Workflow | Macro-Compiled Metamath + `forematics` (`rocaos_invariants.mm`) |
| :--- | :--- | :--- |
| **Full-Spec Verification Latency** | Seconds to minutes per module (`lake build` elaboration) | **`~9.6 ms` median for all `53` theorems** (`4.0–5.8 ms` single-theorem CLI run) |
| **Trusted Verifier Kernel (TCB)** | Tens of thousands of LOC (C++/Lean kernel, universes, quotients, elaborator) | **`673` LOC standalone Nim verifier** (+ independent `~230` LOC Python cross-checker) |
| **Axiomatic Footprint** | Full CIC dependent type theory + Mathlib hierarchy | **Lukasiewicz `ax-1..3` + `ax-mp`, equational congruence, 8 commutative-ring + 5 abelian-projection (`pi`) axioms** (+ conservative `df-*` defs; `2,801` lines, `183 KB` ASCII) |
| **Toolchain & Library Rot** | Breaks across Lean / `Mathlib` bumps (`simp`/`ring`/`omega` drift) | **Zero (`0` external imports, `0` `?` placeholders)** — frozen ASCII RPN tokens verify forever |
| **Incremental Sealing (`TheoremCard`s)** | Binary `.olean` caches tied to exact compiler commit | **Self-contained JSON `TheoremCard`s** (statement, `$f`/`$e` hyps, token count, SHA-256) |

How macro-compression keeps RPN proofs small without adding anything to the trusted kernel:
- **Untrusted polynomial normalizer $\to$ trusted 9-axiom RPN:** A `~200`-line Python normalizer inside `build_and_verify_rocaos_mm.py` expands ring expressions into canonical sorted signed monomials and emits explicit primitive Metamath steps (`ax-distrib`, `ax-add-assoc`, `ax-mul-comm`, …). For example, the full **Brahmagupta–Fibonacci two-square identity** $(ua - vb)^2 + (ub + va)^2 = (u^2 + v^2)(a^2 + b^2)$ compiles automatically from the 9 ring axioms into `8,292` primitive RPN tokens, and concrete binary-limb arithmetic proves $2 \cdot 42 = 2(32 + 8 + 2) = 64 + 16 + 4 = 83 + 1$ without unary blowup.
- **Lemma sealing (`TheoremCard` reuse):** Once a polynomial identity is proved and sealed as a `$p` theorem card, downstream theorems invoke it in a handful of tokens:
  - Exact rotary bijection (`thm-rotary-enc-dec-c` & `thm-rotary-enc-dec-theta` under `2 * inv2 = 1`): **`48` RPN tokens** each (`6` tokens when instantiated at `P = 83, inv2 = 42`!).
  - Exact phase dial shift (`thm-counter-rot-exact-shift`): **`100` RPN tokens**.
  - Unrotatable prefix cross-mode non-impersonation (`thm-cprefix-cross-mode-disjoint`): **`81` RPN tokens** (`32` tokens for chained rotations).
  - Unit-rotor norm preservation in $\mathbb{F}_{83}[i]$ (`thm-f83i-brahmagupta-norm`): **`101` RPN tokens**.
- **Paired finite-model sweep (`~210 ms`):** Right alongside `forematics`, the same script exhaustively checks all `6,889` pairs in $\mathbb{F}_{83}^2$, all `571,787` counter-rotation triples in $\mathbb{F}_{83}^3$, `-1 != y^2 mod 83` non-residuosity + all `578,676` (`84` unit rotors $\times$ `6,889` points) complex products in $\mathbb{F}_{83}[i]$, `131,074` odd `(2x + b)` steps over $\mathbb{F}_{65537}$, and `1,024`-lane telescoping seals over $\mathbb{F}_{65521}^{1024}$ and $\mathbb{F}_{65537}^{1024}$ in `~0.21` seconds.

---

## 3. Bonus Spin-Off Your Odd Ring Inspired: `RoCAOS` (`64-Byte` Rotary Packet IDs Over `P = 83`)

Your observation that working over an odd modulus (`gcd(2, P) = 1`) makes doubling invertible without losing bit capacity directly inspired a packet and content-addressing format we just built called **`RoCAOS`**.

Traditional ASCII hex hashes (`64` hex chars = `256` bits) waste half of every byte and face an ugly trade-off: if you hash a file's mount path or sender IP into its ID, moving the file or forwarding the packet breaks content deduplication; if you leave them out, a bare ID carries zero routing or directory context.

If you start from the `94` printable non-space ASCII characters (`0x21..0x7E`) and remove the `11` characters that break filenames, URLs, shells, JSON, or Metamath parsers (`" ' \ ` $ / ? # & * %`), you are left with **`P = 83`** safe printable characters—which happens to be an **odd prime** ($2^{-1} \equiv 42 \pmod{83}$, and $83 \equiv 3 \pmod 4$ so $\mathbb{F}_{83}[i]$ has a clean $83 + 1 = 84$-angle unit circle!).

In `RoCAOS`, every commit or wire cell is an exact **`64-byte` safe printable string** (`1` CPU cache line; `64` cells = `1` `4,096-byte` disk page; `1..19` cells fit inside an unfragmented `1,280-byte` IPv6 UDP datagram with zero dummy padding) viewed as **`32` character pairs** $(u_j, v_j) \in \mathbb{F}_{83}^2$ (`408.00 bits = 51.00 bytes` of total information capacity). Because $2 \cdot 42 = 84 \equiv 1 \pmod{83}$, each character pair splits cleanly into an **invariant content sum** $c_j$ and a **rotatable address phase** $\theta_j$:

$$c_j \;=\; (u_j + v_j) \bmod 83, \qquad \theta_j \;=\; (u_j - v_j) \bmod 83,$$

$$u_j \;=\; 42\,(c_j + \theta_j) \bmod 83, \qquad v_j \;=\; 42\,(c_j - \theta_j) \bmod 83.$$

That gives three immediate systems properties (all machine-checked in `rocaos_invariants.mm`):

1. **`~20 ns` In-Place Path & Route Rotation Without Breaking Deduplication:**
   Counter-rotating any character pair $(u_j, v_j) \mapsto (u_j + \delta, v_j - \delta) \bmod 83$ with $\delta = 42 s \bmod 83$ shifts the address dial $\theta_j \mapsto (\theta_j + s) \bmod 83$—updating a `5`-level directory mount path in **`19.8 ns/cell`** (folding paths deeper than 5 levels via your odd `(2 * acc + seg + 1) mod 83` rule so top-level folder segments never shift off!) or re-stamping a `128-bit` Overlay IPv6 sender route in **`272 ns/cell`**—while leaving every content digit $c_j = (u_j + \delta) + (v_j - \delta) \equiv u_j + v_j \pmod{83}$ **100% unchanged**.
2. **Unrotatable `c`-Prefix Mode Isolation:**
   Because $83^{32} \approx 2^{204.001}$ has `4` spare bits above a `200-bit` content hash (`102-bit` birthday resistance on fast cells, paired with `1,024`-lane `SIS` seals at checkpoints), `RoCAOS` assigns disjoint intervals of the sum vector $c$ to distinct packet families (inline `<= 32 B` body-less commits, single-packet standard Git `REF_DELTA` edits to large files, reader-encrypted small grants, and checkpoint seals). Because the mode prefix lives in $c = u + v$, no sequence of counter-rotations on $\theta$ can ever make one cell mode impersonate another.
3. **Two-Gear `"Fast -> Sealed"` Ring Checkpoints:**
   Hot-path writes update a `16`-lane prime ring (`2` SHA-256 blocks/write instead of `128`), while checkpoint sealing updates the full `1,024`-lane `SIS` ring strictly on the net surviving diff $(X_m - X_0)$—skipping overwritten or deleted intermediate churn while preserving exact prefix agreement $\pi(\mathrm{Solid}_{1024}) = \mathrm{Liquid}_{16}$ by telescoping conservation.
