# Wave 2 formal proofs (P11-P14)

`formal/rocaos_invariants.mm` has 27 more `$p` statements for the four Wave 2 mechanisms
(88 in total, no `?`): 17 theorems and 10 supporting lemmas.

```sh
python3 -B formal/build_and_verify_rocaos_mm.py                # regenerate
python3 -B formal/build_and_verify_rocaos_mm.py --verify-only  # check the committed files
```

## What these proofs do and do not show

Each theorem's `$e` hypotheses are its **model**: the guards of a transition relation, written
by hand from the Nim and Rust code and the Wave 2 documents. The proof shows that the property
follows from those guards and the axioms. **Nothing checks that the engine implements the
guards.** Several theorems are short consequences of them; the content is in which guards are
needed.

Python models of the same guards are explored by `verify_wave2_finite_models`. They do not run
engine code either.

Inductions are over the meta level: the database has base cases and steps, not an induction
axiom.

## New axioms

| Axioms | Meaning |
| --- | --- |
| `ax-and-pr`, `ax-or-il`, `ax-or-ir`, `ax-or-e` | Conjunction introduction and disjunction |
| `ax-neq-*`, `ax-suc-cong` | Equality on the new sort `nat` of counters |
| `ax-lt-*` | Strict order and successor on `nat` |

Counters are kept out of `ring`, where a modulus such as `83 = 0` would contradict a strict
order. The intended model of `nat` is the natural numbers.

## P11: rolling WAL and segment unlink

Order modelled: `fsync(data)`, `fsync(wal)`, `fsync(snap.tmp)`, `rename`, `fsync(dir)`,
`unlink(j < watermark)`, `fsync(dir)`.

| Theorem | Statement | Guards assumed |
| --- | --- | --- |
| `thm-wal-crash-recoverable` | At every cut recovery succeeds, and an unlinked segment implies the new snapshot is installed | unlink after `fsync(dir)`; that fsync after the rename; replay of either base succeeds |
| `thm-wal-no-unlinked-ref` | No segment is both unlinked and read by recovery | unlink only `j < watermark`; replay from the new snapshot reads only `j >= watermark` |
| `thm-wal-interior-corrupt-zero-mutation` | A damaged frame followed by a valid one is refused with no write | such damage is neither a torn tail nor a committed unlink, the only two reasons to write |

That replay reconstructs the committed state is an assumption of the first theorem, not a
result. Data and WAL durability before the snapshot is part of it. The finite model checks 13
crash cut states (including every subset of persisted unlinks) and 510 frame damage patterns.

## P12: horizon commit GC

| Theorem | Statement |
| --- | --- |
| `thm-horizon-head-base` | With `H >= 1`, a live head's tip is marked at distance 0 |
| `thm-horizon-parent-step` | A parent of a commit marked at distance `d < H` is marked at `d + 1 < H + 1` |
| `thm-horizon-commit-closure` | A marked commit keeps its tree, tree and blob entries, gitlink targets and their trees |
| `thm-horizon-pin-exempt` | Tag and mount pins are kept, whatever their age or distance |
| `thm-horizon-delta-base-chain` | Retention follows delta-base edges, so no needed base is reclaimed |

The closure theorem covers one level of tree entries and the delta theorem two links; deeper
levels repeat the same step. The finite model compares level-by-level marking with a
path-distance definition on 300 seeded DAGs with tags, mounts, gitlinks and delta bases.

## P13: SACK window and Cornet epoch fence

| Theorem | Statement |
| --- | --- |
| `thm-sack-at-most-once` | Once `next >= s + 1`, frame `s` cannot be applied |
| `thm-sack-delivery-monotone` | Any datagram event keeps `next >= s + 1` true |
| `thm-cornet-stale-epoch-fenced` | A frame of an epoch below the active one neither commits nor stays held, also after a further preemption |
| `thm-sack-relay-content-invariant` | Counter-rotations keep `u + v`, the content sum the ticket MAC covers |

Limits:

- The 64-frame width and the bitmap are not in the Metamath theorems. The finite model checks
  them: every receiver state for 6 frames with window 4 and two epochs, and one seeded run of
  200 frames with window 64 (peak 63 held).
- Epochs are unbounded numbers here. The engine's epoch is a `u16` that wraps from 65535 to 1,
  so the fence result assumes fewer than 65,535 re-leases of one grant.
- "At most once" is per lease session. A preempted session's applied operations stay applied,
  and a new epoch starts again at sequence 0.
- Liveness (every frame is eventually delivered) is not proved.

## P14: incremental IBLT prefix cache

A `solid` value stands for the whole 128-bucket array. Signed counts, key XOR and hash sums mod
65537 form an abelian group, so their product satisfies the `ax-sadd-*` axioms already used for
`LtHash1024`.

| Theorem | Statement |
| --- | --- |
| `thm-iblt-insert-step` | A cache equal to the rebuild stays equal after an insert |
| `thm-iblt-erase-step` | Erasing an entry gives the rebuild of the rest |
| `thm-iblt-overwrite-step` | Erase then insert |
| `thm-iblt-trace-equals-rebuild` | Insert a, b, c, erase b equals the rebuild of `{a, c}` |
| `thm-iblt-cached-3way-merge` | `A + B - base` of cached disjoint branches equals the rebuild |

Not proved: that an entry hits the same buckets on insert and erase (the stream is a function of
the symbol), and that the code invalidates or updates the cache at every place that changes a
workspace.

## Checker time

The Metamath proof check in `--verify-only` takes about 41 ms in the Forge sandbox. The whole
command takes about 0.5 s, mostly the exhaustive finite-field sweeps. To keep the proof check
under 50 ms with the added proofs, the Python verifier now compares statements as joined token
strings.
