# Incremental IBLT prefix cache and 4-way Keccak batching

## Prefix cache

A Rateless IBLT bucket is a signed count plus two XORs, and bucket `i` does not depend on how many
buckets are produced. So the first 128 buckets of a workspace's sketch can be kept on the
workspace and changed entry by entry: adding an entry adds its symbols to the buckets their streams
hit, removing it subtracts them.

`LtWorkspaceState.cachedPrefix128` / `prefixCacheValid` hold that prefix.

| Event | Effect on the cache |
|---|---|
| First `encodeWorkspaceRatelessIblt` after create or load | Built from all entries (`O(n)`, once) |
| Leaf put / overwrite / delete, mount, unmount, move | Updated for the changed entries only |
| `applyWorkspaceBatchDelta` (IBLT apply, durable 3-way merge) | Updated for the delta, after the step commitment matched |
| `mergeWorkspaces3Way`, disjoint, all three operands cached | `A + B - base`, `O(128)` |
| `cloneWorkspaceState` (copy-on-write) | Copied |

A request with `bucketCount <= 128` is served from the cache. A larger one runs the full `O(n)`
encoder. The `RIB1` bytes are the same either way, and nothing about the cache is written to disk
(`RIS1` is unchanged).

Rules and costs:

- Any new code that changes `leaves` or `mounts` must update the cache or clear
  `prefixCacheValid`.
- Each workspace state, pinned snapshots included, is 30,208 bytes larger (`128 * 236`).
- `encodeWorkspaceRatelessIblt` can now write to the workspace state. This is covered by the
  existing contract that calls on one store are synchronized by the caller.

## 4-way Keccak

`keccakF1600x4Interleaved` runs four permutations over a word-interleaved state
(`array[25, array[4, uint64]]`) in plain Nim; the C compiler vectorizes it. There are no
intrinsics, inline assembly or compiler flags. `keccakF1600x4` offers the same on
`array[4, array[25, uint64]]`. Interleaving matters: a loop over four separate states did not get
faster.

`ltHash1024Batch4` hashes four leaf or mount entries. Each lane keeps its own output position, so a
rejected `0xFFFFFFFF` word only delays its own lane. `ltHashAccumulateSyncEntries` uses it for
batches of four or more, in `applyWorkspaceBatchDelta`, `verifyMountedSubhandleEntries` and the
check of peeled entries during reconciliation. Loading a snapshot or replaying the WAL in
`src/rocaos_disk.nim` is not batched by this change.

## Measurements

Intel Xeon Platinum 8488C, one thread, Nim 2.2.6, GCC 16.2.0, `-d:release --assertions:on`, a
sandbox on overlayfs (all of these are in-memory CPU times). Printed by
`tests/test_rocaos_lthash_mounts.nim`; the encode times are the best of several runs.

Sender encode on the 10,000-entry depth-8 workspace:

| Case | Full sketch | From the prefix cache |
|---|---|---|
| Delta = 5, 32 buckets | 30 ms | 0.039 ms |
| Delta = 50, 128 buckets | 31 ms | 0.13 ms |

The one-time cache build took 28 to 32 ms. Keeping it current costs 2 to 5 microseconds per added
or removed entry (an overwrite is one of each).

`LtHash1024` per leaf, 8,000 leaves:

| C flags | Scalar | `ltHash1024Batch4` | Ratio |
|---|---|---|---|
| default (x86-64 SSE2) | 9.3 us | 7.2 us | 1.3x |
| `-mavx2` | 9.5 us | 5.5 us | 1.7x |
| `-march=native` (AVX-512) | 7.7 us | 3.0 us | 2.6x |

NEON and `uccnim -> unftlc` builds were not measured.

## What is still `O(n)`

This change speeds up the **sender's encode**. The receiver's `reconcile` still sketches and indexes
all of its local entries and clones its workspace tables, so encode plus reconcile for the cases
above remains about 35 to 40 ms. Serving the receiver's local buckets from the same cache, and
looking entries up in the workspace tables instead of building a key set, would be the next step.
