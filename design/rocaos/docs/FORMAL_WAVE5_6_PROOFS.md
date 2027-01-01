# Wave 6.4 formal proofs (P18-P20)

`formal/rocaos_invariants.mm` has 12 more `$p` statements (116 in total, no `?`) for code search,
delta-base pinning and path history.

```sh
python3 -B formal/build_and_verify_rocaos_mm.py                # regenerate
python3 -B formal/build_and_verify_rocaos_mm.py --verify-only  # check the committed files
```

**The formalization found a defect: sparse compaction could leave a store that no longer opened.**
It is fixed in Wave 7.3. See
[finding 1](#finding-1-compaction-could-strand-a-delta-base-closed-in-wave-73).

## What these proofs do and do not show

As for [P11-P14](FORMAL_WAVE2_PROOFS.md) and [P15-P17](FORMAL_WAVE3_4_PROOFS.md), each theorem's
`$e` hypotheses are its **model**, written by hand. The proof shows that the property follows from
those guards and the axioms. Nothing checks that the engine implements the guards: finding 1 was
a guard it did not implement. Most theorems are a few steps from their guards. Induction over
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

## P19: delta-base segment pinning (`noteSnapshotSegments`, `noteRecordMoved`)

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-pin-delta-step` | An object is reconstructed unchanged | its base reads the same and its delta record was copied verbatim |
| `thm-pin-move-closed` | The recorded segment set still covers ancestors after a step | a record that leaves a recorded segment has its destination recorded, and nothing recorded is dropped |
| `thm-pin-replay-readable` | Replay can read an ancestor | its segment is recorded, and a recorded segment is unlinked only after a durable superseding snapshot |

Lifecycle occurs in no hypothesis, so live and Stage-1 tombstoned records are treated alike.

The invariant of the engine: **every segment that replay over the `index.snap` on disk may read
is in `snapColdSegs`.** It is kept by:

- `noteSnapshotSegments`, when a snapshot is written and when one is opened: the segments of the
  keys the snapshot omits and of the delta ancestors of omitted trees and commits;
- `noteRecordMoved`, when a record leaves a recorded segment: in `compactSparseSegments`, when a
  reclaimed delta base is posted again (`attachPackRecord`), and in WAL replay of both, so a
  process that reopens the store knows what its predecessor knew;
- `releaseColdSegment`, which writes a new snapshot before a recorded segment is unlinked.

## Finding 1: compaction could strand a delta base (closed in Wave 7.3)

Before the fix, `snapColdSegs` named the ancestors of omitted trees and commits only at their
locations when the snapshot was written:

1. `index.snap` omits tree `T1`, a delta against tree `T0` in segment `s`.
2. Compaction of `s` sees `s` recorded, writes a new snapshot (naming `T0` in `s`), logs the
   move `s -> d` and unlinks `s`.
3. A GC writes a `walGcStage1` or `walGcStage2` frame.
4. Compaction of `d` found `d` not recorded: no snapshot. It logged `d -> e` and unlinked `d`.
5. At the next open, replay applies `s -> d`, then the GC frame, which parses `T1`'s entries and
   reads `T0` in `d`. `d` was gone: `RoCaosCorruptionError: Unreadable sealed tree ...`.

No power cut was needed. Now step 2 records `d`, at run time and in replay, so step 4 writes a
snapshot first. Posting a reclaimed `T0` again moved it the same way without a first compaction
and is covered by the same rule. The regressions are `twiceMovedBase` and `repostedGhostBase` in
`tests/test_rocaos_soak_regressions.nim`, each also with a reopen between the move and the
compaction, and with crash-cut copies that must reopen and scrub clean.

A store that an older build left exposed but still openable is protected from its next open on.
The fix does not repair a store that already fails to open. Its records are still on disk:
removing `index.snap` from a copy recovers it by byte-0 replay if no older WAL segment has been
pruned.

Finite model: `_p19_model` explores all sequences of up to 6 `gc`, `snapshot`, `compact`,
`repost` and `reopen` steps on one ancestor, and finds no failure. Without `noteRecordMoved` it
fails in 3 steps (`compact, gc, compact`); with it at run time but not in replay, in 4 (with a
`reopen`).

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

`Forematics` (`673`-LOC Nim verifier) checks all 116 statements (`4,657` lines, `36,670` RPN
tokens, `0` `?` placeholders) in `14.7 ms` median (`< 30 ms` target); the independent Python RPN
checker verifies them in `49.3 ms`, and `--verify-only` with all finite models takes about
`0.27 s`.
