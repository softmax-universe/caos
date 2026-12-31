# Horizon-bounded commit GC

A loop that commits every step (`commit -> parent`) keeps every step reachable from its ref, so
ordinary GC never frees any of it. A commit horizon bounds how much of that history is kept.

```c
rocaos_set_commit_horizon(store, 8);   /* <= 0: unlimited (default) */
```

```rust
store.set_commit_horizon(8)?;          // 0: unlimited
```

```sh
rocaos gc <store> --horizon 8          # persisted; later `gc` runs keep using it
```

It takes effect at the next GC. It is logged in the WAL (opcode 23) and kept in `index.snap`.

## What is kept

| Root | Kept |
| --- | --- |
| `refs/heads/*`, `refs/cogora/*` | The tip and every commit at most `N` parent edges from it, with their trees |
| `refs/tags/*`, `refs/rocaos/*` | The target commit and its tree (or the target tree or blob), no parents |
| Any other ref (`refs/notes/*`, ...) | The whole history |
| `160000` gitlinks in a kept tree or workspace | The target commit and its tree, no parents |
| Workspaces, COW mounts, handle entries | Every blob they name |
| Physical delta bases | The records that kept objects are deltas against |

The distance is the shortest one over all bounded refs, so merges count each side from the tip.
Everything else is ordinary garbage: tombstoned by stage 1, reclaimed by stage 2 after the grace
window. A ref update or a new commit revives a tombstoned parent only within the horizon.

## Shallow boundaries

The oldest kept commit still names its parent; commit ids never change. In a store that has ever
had a horizon:

- `GET` of kept objects works, and a missing parent is not corruption on open or in `rocaos fsck`
  (which reports the number of boundary commits). A missing tree or blob still is.
- A commit already stored may be posted again. A **new** commit still needs all its parents.
- Pack v2 export stops at a parent that is reclaimed or tombstoned. As with any shallow Git
  repository, `git index-pack --strict` and `git fsck` need the boundary ids in `.git/shallow`.
  `rocaos export-pack` writes them to `<out.pack>.shallow`, and `git-remote-rocaos` adds them to
  `.git/shallow` on fetch and clone.
- `import-pack` of a shallow pack into an empty store is refused: the parents are missing there.

Raising the horizon, or returning to unlimited, revives history that is still recoverable.
Reclaimed history does not come back.

## Running it

GC still needs epochs: `advance_epoch`, stage 1, stage 2, and from time to time
`compact_segments` and `write_snapshot`. Disk is bounded only if all of them run.

With a horizon, stage 2 also forgets the ids of reclaimed Git objects, so `index.snap` and the
in-memory index follow the kept objects, not the number of steps.

## Measured

`tests/test_rocaos_horizon_gc.nim`: 500 commits on `refs/cogora/paths/agent/@head`, three changed
blobs and four trees per step, one tag, one `refs/rocaos/` pin, one gitlink and one mounted
workspace; GC every step, compaction and snapshot every 20 steps, 16 KiB segments. One run on an
overlay filesystem (bytes are `st_blocks * 512`):

| Steps | Horizon 8: disk | `index.snap` | Git objects | Unlimited: disk | `index.snap` | Git objects |
| ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| 50 | 69,632 | 25,022 | 84 | 180,224 | 74,501 | 404 |
| 250 | 106,496 | 34,938 | 100 | 851,968 | 408,127 | 2,004 |
| 500 | 102,400 | 34,003 | 100 | 1,720,320 | 841,702 | 4,004 |

## Limits and compatibility

- `index.snap` still keeps 25 bytes per pack segment ever rolled (at the default 256 MiB cap,
  25 bytes per 256 MiB written).
- Cell-path (`putBulkOrGitDelta`) records are not affected by the horizon.
- A store without a horizon is written as before (`RIS1` v6). Once a horizon is set the store
  writes `RIS1` v7 and a new WAL opcode, which earlier builds cannot read: there is no downgrade.
  `RIS1` v1..v6 are still read.
