# Historical `ArgTree` reconstruction by Git tree hash (caos#686 item #4b)

## The answer

Streaming writes to a rotary `ArgTree` handle store no Git `tree` objects. A step becomes
addressable by hash when it is **published**:

- Nim: `checkpointHandleTree(ds, handleId, sha1 = false, extraLeaves)` for a handle's current
  state, or `publishTreeCheckpoint(ds, leaves, sha1)` for a list of leaves.
- C: `rocaos_checkpoint_tree(store, sha1, leaves, leaf_count, out_hex)`. The C ABI has no
  handle operations, so it takes `(path, mode, object id)` leaves.

After that, the root id and every interior directory id answer the ordinary `probe` / `head` /
`get` calls of their hash namespace with the canonical `tree <size>\0<entries>` bytes, checked
against the id on every read. Later steps do not replace earlier ones.

A step that was never published has no recorded hash and cannot be looked up. RoCAOS does not
replay the handle log to guess which state a hash once named.

## What is stored

No interior `tree` record goes to `pack_delta.*.slab`. A *tree recipe* is the sorted entry
list of one directory, stored as a step delta:

```
oid(32) || baseOid(32) || nRemoved || names || nChanged || (mode, name, childOid)*
```

`baseOid` is the recipe of the previous step of the same directory, or zero for a full list.
Unchanged directories are not written again (same content, same id).

| File | Content |
|---|---|
| `handles.wal` | One frame (`walPublishTreeRecipes`, op 14) per publication: root id and the new recipes, children first. |
| `index.snap` | `RIS1` version 4: recipes as deltas, every base before its dependents. Written only when the store holds a recipe. |

The delta base is only an encoding hint. It pins nothing: a snapshot writes a full list when a
base has been reclaimed, and WAL replay meets every base while it was still retained. The
hint is kept in memory, so the first publication of a directory after reopen is a full list.

## Retention

A recipe is an ordinary tree in the object graph (`P1`, `P2`, `P3`, `P5`, `P8`). A checkpoint
does **not** pin itself and the handle does not root it. Pin the steps to keep with a CAS ref on
the tree or on a commit that names it. An unpinned step is tombstoned by Stage-1 GC and
reclaimed by Stage-2 after the grace window, with blobs that nothing else holds.

## Failures

- A torn publication at the end of `handles.wal` is truncated as a whole.
- A damaged frame before valid frames, or a complete frame whose recipes do not hash to their
  ids or name unavailable children, refuses the open with `ROCAOS_ERR_CORRUPTION` and no disk
  mutation. So does any replayed state that fails the closure audit; the audit now runs before
  open repairs or unlinks anything.
- A refused publication (bad path or mode, wrong hash namespace, missing blob) changes nothing.

## Limits and costs

- One publication costs one WAL frame (and its `fsync`) proportional to the changed entries,
  plus the walk and hashing of the whole leaf set.
- The in-memory index holds the full entry list of every retained recipe, as it does for
  posted trees.
- Recipes are not compressed, and `handles.wal` is never compacted: reclaiming a step frees its
  index entry, not its WAL bytes. No size or speed comparison against posting the trees through
  `/object` has been measured. The #4a replay benchmark does not publish recipes.
- Paths have at most 256 components. A handle leaf is published as `100644`; `100755`,
  `120000` and `160000` entries are passed as leaves.
- A SHA-1 checkpoint of a handle stores its leaf blobs a second time under SHA-1 ids.
- Stores with a recipe cannot be opened by earlier builds. Do not downgrade. Stores without
  one, and `RIS1` v1-v3 snapshots, are read as before.

## Tests

`tests/test_rocaos_history.nim` (both namespaces, `git index-pack --strict` / `fsck`, GC,
snapshot and byte-0 reopen, every-byte tears, corruption), the historical part of
`tests/test_rocaos_c_ffi.c` (static and shared library), and
`tests/test_rocaos_mixed_fuzz.nim` (checkpoints mixed with handle writes, `/object` posts, GC,
compaction and reopen).
