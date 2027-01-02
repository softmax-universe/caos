# Fast pack push, atomic push and `rocaos doctor` (Waves 7.1 and 8.2)

## Pushes and imports as one write batch

Incoming objects go into the engine as one write batch (`Store::ingest_pack_sha1` / `_sha256`,
or `WriteBatch`; see [`BATCH_COMMIT_AND_PACK_INGEST.md`](BATCH_COMMIT_AND_PACK_INGEST.md)).

| Path | How |
|---|---|
| `rocaos serve` `git-receive-pack` | the client's pack, thin or not, to `ingest_pack_sha1` |
| `POST /replicate`, `rocaos replicate` | every transferred pack to `ingest_pack_*` |
| `git-remote-rocaos` push | one `git pack-objects --revs` of all pushed tips, less the refs the store has, to `ingest_pack_*` |
| `rocaos import-git` | into an empty store, the pack of all refs to `ingest_pack_*`; else only the new objects, as one `WriteBatch` |

### What is atomic and durable

- The objects of a batch: one atomic WAL commit (`walPostGitBatch`) with amortized durability
  costs. Each slab segment it touches is `fsync`ed, and the directory on rollover, then the WAL. A damaged
  pack or a missing object stores nothing.
- Annotated tags: the engine stores their bodies as blobs; the CLI then records them in its ref
  catalog, with one flush for all of them.
- Refs of a push without `--atomic`: they follow the objects, share **one** more flush, and
  success is reported after it. Git lets each ref stand alone here: one may be refused while
  others move, and after a crash in between some may have moved.

So the `fsync`s of a push grow with the slab segments it touches, not with its objects or refs.

### All-or-nothing updates

`Repo::apply_atomic` puts the objects, the tag pins, the ref catalog and every ref update
(compare-and-swap or delete) into one engine `WriteBatch`: one atomic WAL commit with amortized
durability costs. Either all of it is stored or nothing, not even an object.

| Path | Atomic |
|---|---|
| `git push --atomic` over Smart-HTTP (`receive-pack` advertises `atomic`) | objects and refs |
| `git push --atomic` to `rocaos://` (the helper accepts `option atomic`) | objects and refs |
| `rocaos import-git` | objects, refs and `HEAD` |
| `POST /replicate`, `rocaos replicate` | all refs and `HEAD`s of the update; the objects were sent by earlier requests, each pack as its own batch |

A refused ref gives its reason; the others report `atomic push failed`. A branch of a push must
point to a commit, and no ref name may be a directory of another. Pins of tags that the update
stopped naming are removed after the commit, as separate writes; losing that only keeps them.

An `--atomic` push beyond the batch limits below is **refused**, never split. `import-git` and
replication then fall back to their non-atomic paths.

**Failures after the commit.** `PostCommit` and `Poisoned` mean that the batch, refs included,
is durable. The update is reported as done and a warning is logged; a failing flush or close
after it does not turn it into a refusal. After `Poisoned` the store has to be reopened (restart
`rocaos serve`); further writes are refused until then.

### Beyond the batch

A batch keeps every object in memory, inflated. Such input is stored object by object, flushed
every 32 MiB as before, and is then **not** atomic:

| Path | Limit |
|---|---|
| helper push (`--atomic`: refused), `import-git` | a pack over 256 MiB |
| an incremental `import-git` or per-ref helper push | over 256 MiB of new object bytes |
| `git-receive-pack`, `/replicate` | the engine's limits: 2 GiB of object bytes, 128 MiB WAL frame |

The helper also falls back to storing ref by ref if the combined batch fails, so that one ref
that cannot be stored does not fail the others.

## Throughput

Measured on one container (overlay filesystem, not `ext4`; release builds; three runs each),
5,052 objects, new store, compared with `main` at `1150322`:

| Operation | `main` | one batch |
|---|---|---|
| `git push rocaos://` | 2.02 - 2.22 s | 0.41 - 0.46 s |
| `import-git` | 1.50 - 1.81 s | 0.42 - 0.46 s |

`main` did not `fsync` every object on these paths (it flushed every 32 MiB and for each ref and
tag). Against an `fsync` per object the difference is much larger. The test
`bulk_push_and_import_throughput` (debug build, 2,028 objects) measured:

| Write | objects/s |
|---|---|
| `git push`, one batch | 6,997 |
| `git push` over HTTP, one batch | 6,018 |
| `import-git`, one batch | 3,827 |
| `Store::post` with `sync_every_commit` | 159 |

```sh
cargo test --release --manifest-path rust/Cargo.toml -p rocaos-cli \
  --test fast_pack_push_and_doctor throughput -- --nocapture   # ROCAOS_BENCH_FILES=20000
```

## `rocaos doctor`

```sh
rocaos doctor <store> [--json]                      # also while a server holds it
curl -H "Authorization: Bearer $TOKEN" http://host:port/admin/doctor
```

| Report | Meaning |
|---|---|
| `objects` | `live`, `tombstoned` and `reclaimed` objects with a pack record; `cold_tier`: live or tombstoned ones in a segment with a `.ridx` |
| `segments`, `segment_utilization`, `dead_bytes` | record bytes per segment: live, tombstoned and dead |
| `wal` | segments, bytes, `tail_frames` to replay after `index.snap`, torn tail (or an append in progress) |
| `cells` | `cells.slab` size and the dead space an index snapshot would reclaim |
| `commit_horizon`, `shallow` | the persisted history bound |
| `gc_preview` | what GC stages 1 and 2 and `compact 0.5` would do, computed from the snapshot |
| `scrub` | every checksum of the snapshot, with findings |
| `errors` | parts that could not be examined, for example a store that cannot be opened |

Exit code: `0` healthy, `3` damage or an incomplete report.

### Non-mutating diagnostics with sub-microsecond writer-lock contention

The report is `Reader::doctor` ([`READER_DOCTOR.md`](READER_DOCTOR.md)). No file is copied or
written, nothing goes to `TMPDIR`.

- `rocaos doctor` reads the directory through `Reader::open_dir`. It takes no writer lock, so it
  also works while `rocaos serve`, a CLI command or a program using the library writes the store
  (`8.13 ms` -> `8.45 ms` writer `WriteBatch` commit `p99` on `ext4` under continuous full-scrub
  `doctor`, with `0.5 µs` `p99` lock wait; see [`READER_DOCTOR.md`](READER_DOCTOR.md)).
  Memory grows with the number of objects.
- `GET /admin/doctor` holds the server's writer lock only to pin a snapshot (`0.4 µs` `p99` lock
  wait on `ext4`, `8.72 ms` writer commit `p99` during background scrub); the examination and the
  scrub run beside the writes.
- A store too damaged to be opened is reported with the open error and the findings of the
  scrub of its files.

Both scrub everything. The GC preview is computed, not run: `would_reclaim` counts tombstoned
objects that stage 2 reclaims once their grace is over, and `reclaimable_bytes` is the dead
bytes of the segments below half live (see the limits in `READER_DOCTOR.md`).

### Web UI

`/admin/doctor` needs `--bearer-token-file`, like every `/admin` route. With a token, the `/ui`
home page has a **Health** table: the doctor of the current view **without** a scrub, the last
scrub and the verdict of the last `/admin/doctor` since the server started. Its cost grows with
the number of objects and reachable trees.

## `grep` and the depth limit

`grep` caches trees without a match. The cache now keeps each tree's height, and a tree mounted so
deep that a walk would pass the 2,048-level limit is walked again and refused, as without the cache
(finding 2 of [`FORMAL_WAVE5_6_PROOFS.md`](FORMAL_WAVE5_6_PROOFS.md)).
