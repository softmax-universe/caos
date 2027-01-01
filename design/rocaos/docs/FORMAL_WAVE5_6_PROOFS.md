# Wave 6.4 formal proofs (P18-P20)

`formal/rocaos_invariants.mm` has 12 more `$p` statements (116 in total, no `?`) for code search,
delta-base pinning and path history.

```sh
python3 -B formal/build_and_verify_rocaos_mm.py                # regenerate
python3 -B formal/build_and_verify_rocaos_mm.py --verify-only  # check the committed files
```

**The formalization found a defect: sparse compaction can leave a store that no longer opens.**
See [finding 1](#finding-1-compaction-can-strand-a-delta-base-fix-in-wave-7).

## What these proofs do and do not show

As for [P11-P14](FORMAL_WAVE2_PROOFS.md) and [P15-P17](FORMAL_WAVE3_4_PROOFS.md), each theorem's
`$e` hypotheses are its **model**, written by hand. The proof shows that the property follows from
those guards and the axioms. Nothing checks that the engine implements the guards, and finding 1
is a guard it does not implement. Most theorems are a few steps from their guards. Induction over
entries, delta chains and commits is at the meta level: the database proves the step.

One axiom is new, `ax-nplus-mono` (addition of naturals is monotone), with the symbol
`( x plus y )`.

## P18: deduplicated, barren-cached NFA search (`rust/rocaos-cli/src/grep.rs`, `regex.rs`)

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-grep-blob-memo` | A cached blob result equals a fresh scan | the matcher is a function of bytes and options; equal ids name equal bytes; the cache holds the result of its key |
| `thm-grep-barren-prune` | A pruned subtree has no match | same tree id and prefix class as when it was searched as a whole without a match |
| `thm-grep-walk-step` | Equal outputs stay equal after each entry, in the same order | both walks take entries in one order; a pruned entry is empty in both |
| `thm-grep-nfa-work-step` | NFA work stays at most positions × program size | each instruction is admitted once per position |

The engine keys `barren` by tree id alone and inserts and consults it only for directories wholly
inside the prefix. That is the `(tree, prefix class)` key, for one search. The model shows that
within one search even the insert test is redundant (a directory above the prefix is finished
after everything inside it), and that it is needed if the set were kept across searches.

Finite model: 400 random roots with shared subtrees under four prefixes, cached against uncached,
and all 511 lines over `{a,b}` up to length 8 through one Pike VM program.

## P19: delta-base segment pinning (`noteSnapshotSegments`, `compactSparseSegments`)

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-pin-delta-step` | An object is reconstructed unchanged | its base reads the same and its delta record was copied verbatim |
| `thm-pin-move-closed` | The recorded segment set still covers ancestors after a compaction step | **a moved ancestor's destination is recorded** (not in the engine), and nothing recorded is dropped |
| `thm-pin-replay-readable` | Replay can read an ancestor | its segment is recorded, and a recorded segment is unlinked only after a durable superseding snapshot |

Lifecycle occurs in no hypothesis, so live and Stage-1 tombstoned records are treated alike.

**The property asked for, "reconstructible across crash-reopen", does not hold for the engine.**

## Finding 1: compaction can strand a delta base (fix in Wave 7)

`noteSnapshotSegments` (`src/rocaos_disk.nim`) records in `snapColdSegs` the segments that hold
keys `index.snap` omits, and those holding the delta ancestors of omitted trees and commits, at
their locations **when the snapshot is written**. `compactSparseSegments`
(`src/rocaos_disk_gc.nim`) moves an ancestor and does not add the destination. The set then misses
it:

1. `index.snap` omits tree `T1`, a delta against tree `T0` in segment `s`.
2. Compaction of `s` sees `s` recorded, writes a new snapshot (naming `T0` in `s`), logs the
   move `s -> d` and unlinks `s`.
3. A GC writes a `walGcStage1` or `walGcStage2` frame.
4. Compaction of `d` finds `d` not recorded: no snapshot. It logs `d -> e` and unlinks `d`.
5. At the next open, replay applies `s -> d`, then the GC frame, which parses `T1`'s entries and
   reads `T0` in `d`. `d` is gone:
   `RoCaosCorruptionError: Unreadable sealed tree ...`.

No power cut is needed: `close()` without a snapshot gives the same failure, and so does killing
the process. The running process reads `T1` correctly until then, so nothing warns. Every later
open fails in the same way. The records are still on disk. Removing `index.snap` from a copy
recovers this small store by byte-0 replay; a store whose older WAL segments were already pruned
refuses that. Who is exposed: any compacting process that ends before it writes another
`index.snap`, for example `rocaos serve` after an admin GC, or an embedder that closes with
`write_snapshot = 0`. `rocaos gc` and `rocaos compact` write one on a normal exit.

Until it is fixed, call `rocaos_write_snapshot` after compacting (this avoided the failure here).
A crash before that call leaves the store openable but still exposed, so call it after reopening
too.

**Suggested fix (not made here):** when compaction moves a record that a snapshot-omitted tree or
commit depends on, add the destination to `snapColdSegs` before the source can be compacted
again, or write `index.snap` after the move is durable. A regression test is the program below.

Reproduction, run against `src/` at the commit of this document (Nim 2.2.12):
`nim c -r --threads:off -d:release --assertions:on --path:src repro.nim`, ending in
`REOPEN FAILED: RoCaosCorruptionError: Unreadable sealed tree d14b2da7...`.

```nim
import std/[os, random]
import rocaos_disk, rocaos_store, rocaos_crypto

let dir = getTempDir() / "p19_repro"
let cut = dir & "_cut"
removeDir(dir); removeDir(cut)
var rng = initRand(7)

proc noise(n: int): seq[byte] =
  for _ in 0 ..< n: result.add(byte(rng.rand(255)))

proc bytesOf(s: string): seq[byte] =
  for c in s: result.add(byte(c))

var ds = openRoCaosDiskStore(dir, graceEpochs = 1, maxSegmentBytes = 4'i64 shl 20,
                             syncEveryCommit = false)

proc post(kind: GitObjectKind, body: seq[byte]): auto =
  let r = ds.postGitObject256(kind, body)
  doAssert r.ok, r.err
  r

proc tree(oids: seq[Digest256]): seq[byte] =
  for i, o in oids:
    result.add(bytesOf("100644 f" & $(1000 + i) & "\0"))
    result.add(@o)

proc reclaim() =
  discard ds.sweepGcStage1Tombstone()
  for _ in 0 .. 2: ds.advanceEpoch()
  discard ds.sweepGcStage2Reclaim()

# segment 1: the blobs
var kids: seq[Digest256]
for i in 0 ..< 60: kids.add(post(gokBlob, bytesOf("blob " & $i)).oid256)
ds.rollPackSegment()
# segment 2: the base tree T0 and garbage
let t0 = post(gokTree, tree(kids)).oid256
doAssert ds.pinGitRef256("refs/heads/base", t0)
discard post(gokBlob, noise(60_000))
ds.rollPackSegment()
# segment 3: T1, stored as a delta against T0
var kids1 = kids
kids1[5] = kids[6]
let t1 = post(gokTree, tree(kids1)).oid256
doAssert ds.pinGitRef256("refs/heads/main", t1)
ds.rollPackSegment()

reclaim()
ds.writeIndexSnapshot()
echo "hot/cold after snapshot: ", ds.hotIndexEntries()
echo "compaction 1: ", ds.compactSparseSegments(0.25)          # moves T0 from segment 2
discard ds.sweepGcStage1Tombstone()                            # WAL frame whose replay parses T1
discard post(gokBlob, noise(60_000))
ds.rollPackSegment()
reclaim()
echo "compaction 2: ", ds.compactSparseSegments(0.25)          # moves T0 again, no new snapshot
echo "live read of T1: ", ds.getGitObject256(t1).ok
for f in walkDir(dir): echo "  ", extractFilename(f.path)

# power cut: what is on disk now, with every frame synced
createDir(cut)
for f in walkDir(dir):
  if extractFilename(f.path) != "writer.lock": copyFile(f.path, cut / extractFilename(f.path))
try:
  let again = openRoCaosDiskStore(cut, graceEpochs = 1, maxSegmentBytes = 4'i64 shl 20)
  echo "reopen OK, T1 read: ", again.getGitObject256(t1).ok
except CatchableError as e:
  echo "REOPEN FAILED: ", e.name, ": ", e.msg
```

With `ds.writeIndexSnapshot()` added before `createDir(cut)`, the copy opens. A variant with a
blob delta chain opened correctly: replay does not parse blobs.

Finite model: `_p19_model` explores all sequences of up to 6 `gc`, `snapshot` and `compact` steps
on one ancestor. As the engine is, it finds the failure in 3 steps (`compact, gc, compact`); with
the destination recorded, it finds none.

## P20: path-spine log and horizon-floor blame

`rocaos blame` and `rocaos log -- <path>` (Wave 6.1) are not in the code this was written
against. **P20 is a specification for them, not an audit.**

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-spine-subtree-equal` | Equal subtree ids on the spine give equal entries at the path | the lookup is a function of tree id and remaining path |
| `thm-spine-modifies-iff` | A commit is listed iff the entry differs from the first parent's, in the fully expanded trees | the spine lookup equals the full lookup |
| `thm-spine-walk-descends` | Each step goes strictly lower, and none leaves a root or floor | acyclic history; a step needs a present parent |
| `thm-blame-line-carried` | A line passed to a parent equals the blamed line | the line diff maps only equal lines |
| `thm-blame-floor-attributes` | At a root or floor the line is attributed there, and a floor is marked | a line is carried only to a present parent |

Points the implementation has to get right:

- **Compare `(mode, id)`, not the id alone.** `oid_at_path` alone misses a `chmod`, which
  `git log -- <path>` lists.
- A path may be absent, a file or a directory on either side; absent to present is a change.
- At a horizon floor the parent is unreadable, not empty. Mark the result as a boundary (as `log`
  marks `shallow`); do not report that the commit introduced the path or line.
- The floor is where a parent is first **absent**. A commit beyond the horizon that GC has not
  reclaimed yet is still readable, so answers can change after a GC.
- First-parent filtering does not list changes that only a side branch's commits show, unlike
  `rocaos log`, which follows all parents.

Finite model: 300 random linear histories with every horizon floor, comparing spine lookup with
full expansion, mode-only changes included. It models no engine code.

## Finding 2: the barren cache can skip the depth limit (minor)

By reading `grep.rs` and in `_p18_model`, not run on the engine: `search` tests `barren` before
`stack.len() > MAX_DEPTH`. A directory searched without a match at a shallow path and mounted
again so deep that it would exceed `MAX_DEPTH` (2048) is skipped, where an uncached walk answers
"tree is nested too deeply". No match is lost or added. It needs no fix unless the refusal is
meant to be exact.

## Checker time

The independent Python RPN checker verifies the 116 statements (36,776 RPN tokens) in about
`52 ms`, and `--verify-only` with all finite models takes about `1.2 s`. Forematics was not
installed where this was generated, so **the 30 ms bound was not measured** and the card file has
`null` Forematics timings. With 104 statements it was `13.2 ms`.
