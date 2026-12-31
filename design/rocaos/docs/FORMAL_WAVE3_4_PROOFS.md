# Wave 3 and 4 formal proofs (P15-P17)

`formal/rocaos_invariants.mm` has 16 more `$p` statements for the cold tier, snapshot reads and
replication (104 in total, no `?`): 14 theorems and 2 propositional lemmas.

```sh
python3 -B formal/build_and_verify_rocaos_mm.py                # regenerate
python3 -B formal/build_and_verify_rocaos_mm.py --verify-only  # check the committed files
```

## What these proofs do and do not show

As for [P11-P14](FORMAL_WAVE2_PROOFS.md), each theorem's `$e` hypotheses are its **model**: guards
written by hand from the Nim and Rust code. The proof shows that the property follows from those
guards and the axioms. **Nothing checks that the engine implements the guards.** Several theorems
are a few steps from their guards; the content is in which guards are needed.

The Python models in `verify_wave34_finite_models` encode the same guards. They run no engine
code, and their state spaces are small.

Theorems speak about one arbitrary key, byte, object or ref. Induction over operations is at the
meta level: the database has steps, not an induction axiom.

New symbols: `rec ( x , y )` is an uninterpreted binary function on `nat`, with the one axiom
`ax-neq-rec-cong` (equal arguments give equal values). `nat` values stand for positions, records,
bytes and lifecycle results.

## P15: hot / cold `.ridx` tiers

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-tier-evict-lookup` | Eviction leaves a lookup in `Hot ∪ Cold_ridx` equal | a key is evicted only if `rec(entry, class)` equals its hot record (`coldCandidate`); other keys are untouched |
| `thm-tier-evict-liveness` | A key has lifecycle result `s` after eviction iff before | the same |
| `thm-tier-cold-reopen` | A reopened cold record equals the evicted one | the `.ridx` is accepted only if it is the image named by the snapshot's checksum; the class section round trips |
| `thm-tier-preunlink-no-dangling` | No crash cut has an unlinked segment whose keys `index.snap` omits, or whose index recovery needs | unlink after the WAL frame; the frame after re-promotion and after a durable snapshot superseding one that omitted keys; that snapshot lists them hot; recovery needs the index only if the snapshot omits keys or no unlink frame exists |

Limits:

- The checksum is 64 bits. That it identifies the image is assumed.
- That tree and commit edges parsed from a cold record equal the hot ones is part of
  `rec(entry, class)`, not proved.
- A segment sealed by rollover is only a state change here; rollover is covered by the model.

Finite model: all states reachable in 7 steps of put, tombstone, revive, reclaim, rollover,
snapshot (with eviction), compaction and reopen (4 keys, 2 records per segment), plus 50 seeded
40-step runs. Every disk step is a crash cut that is recovered. Without the pre-unlink snapshot
the model finds a dangling cold reference.

## P16: snapshot watermarks, scrub and hot backup

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-snap-pinned-byte-stable` | An append, unlink or compaction changes no byte below the watermark | appends write at or past it; unlink and compaction never write the old inode |
| `thm-snap-watermark-step` | `watermark <= length` survives each event | the file keeps or extends its length |
| `thm-snap-scrub-verdict-stable` | A check of a byte below the watermark has the same verdict afterwards | as the first |
| `thm-snap-backup-clone-stable` | A cloned byte keeps its value | a clone is a hard link to a file never written again, or a copy with its own inode |
| `thm-snap-scrub-detects` | An altered, covered byte gives a finding, and the scrub writes nothing | a covering check fails on the alteration, a failed check is reported, the scrub writes nothing |

`thm-snap-scrub-detects` is close to its guards. It is **not** a proof that every interior
mutation is found, and the engine does not find every one.

Wave 5.2 found one gap here: `scrubCells` took any all-zero cell for padding and skipped a
multi-cell group with a zero member, so zeroing a live cell went unreported. Wave 5.3 closed it.
A zero cell is now accepted only where nothing points; a cell of a live span is reported as
`cell_invalid` at its own offset. The guard of the theorem ("a covering check fails on the
alteration") holds for those cells, which the finite model checks and
`tests/test_rocaos_scrub_backup.nim` checks on the engine for a 1-cell span and each cell of a
7-cell span. Remaining gaps:

- A zeroed seal or conflict marker is reported only by `scrub_dir`, and only while a WAL frame
  after the last `index.snap` names it. Nothing else points at these cells, and compaction may
  drop them.
- Seal and conflict markers and external-reference heads cannot prove themselves
  ([`ONLINE_SCRUB_AND_HOT_BACKUP.md`](ONLINE_SCRUB_AND_HOT_BACKUP.md)).
- That a digest changes when its input changes is assumed.

Further limits:

- A reader scrub reads slabs, `.ridx` files and cells through descriptors pinned when the reader
  was opened, so compaction cannot take a file from it.
- `scrub_dir` pins no descriptors when it takes its watermarks: a segment reclaimed before it is
  opened is skipped. The first theorem is about bytes read through a pinned descriptor.
- A hard link shares the inode, so media damage to a sealed file damages source and backup.

Finite model: all sequences of up to 4 writer operations (1,555) after a fixed prefix, comparing
pinned and cloned bytes; then three XOR masks on every byte below the watermarks, each found,
and every cell zeroed in turn: found when referenced, accepted when not.
The model's writer operations follow the guards by construction, so the comparison checks only
the model's consistency.

## P17: want / have replication and ref compare-and-swap

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-repl-transfer-closes-wants` | D ends up holding every object of `Closure_S(Wants)` | D is closed on Haves; an object outside `Closure_S(Haves)` is sent unless D holds it |
| `thm-repl-no-resend` | No object of `Closure_S(Haves)` is sent | the same closure; only objects D lacks are fetched |
| `thm-repl-prefix-closed` | After any prefix of the send order D is closed under every edge | D was closed; a sent object's children are held or sent earlier |
| `thm-repl-cas-all-or-nothing` | Every new ref value or none; one misfit changes nothing | all checks precede any write; no crash and no other writer |
| `thm-repl-cas-crash-cut-closed` | At a crash cut each ref names a closed object | each ref is at its old or new target, both closed |

The engine does not send `Closure_S(Wants) \ Closure_S(Haves)` computed exactly. The plan leaves
out the history of the haves and the trees of their tips, which can still list older objects; the
destination's "missing" answer then removes what it holds. Both theorems above allow this.

Limits:

- **The multi-ref update is not atomic across a crash.** `update` checks every change first, then
  writes refs one at a time, so a crash can leave a mix of old and new values. The next cycle
  completes it ([`STORE_REPLICATION.md`](STORE_REPLICATION.md)).
  `thm-repl-cas-all-or-nothing` excludes that case. It names two refs of the vector; the same
  argument holds for any two.
- The source and destination must agree on an id's edges (content addressing, no collisions) and
  the source must hold the whole closure. A source with a commit horizon does not: a fresh
  destination then fails to store and changes no ref.
- The destination's closure invariant is assumed. `update` itself checks only that each new
  target is present.

Finite model: every DAG of 4 objects with every closed destination, choice of haves and wants,
plus 300 seeded DAGs of 5 to 14 objects, checking every send prefix; ref updates over three refs,
including refused ones and a crash after each write. It reaches partial ref vectors.

## Checker time

Forematics (`673`-line zero-glibc Nim verifier) verifies all 104 `$p` statements in
`formal/rocaos_invariants.mm` (`35,230` RPN proof tokens, `0` `?`) in `13.2 ms` median, and the
independent Python RPN checker verifies the database in `44.2 ms`. The whole `--verify-only`
command takes under `0.4 s` including the finite-field sweeps and the P11-P17 finite models.
