# Fast pack push and `rocaos doctor` (Wave 7.1)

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
- Refs: a write batch holds objects only (`rocaos.h`), so ref updates come after it. All refs of
  one push, import or replication update share **one** more flush, and success is reported after
  it. They are not one atomic step: after a crash in between, some of the refs may have moved.

So the `fsync`s of a push grow with the slab segments it touches, not with its objects or refs.

### Beyond the batch

A batch keeps every object in memory, inflated. Such input is stored object by object, flushed
every 32 MiB as before, and is then **not** atomic:

| Path | Limit |
|---|---|
| helper push, `import-git` | a pack over 256 MiB |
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
rocaos doctor <store> [--json]                      # a store no server holds
curl -H "Authorization: Bearer $TOKEN" http://host:port/admin/doctor
```

| Report | Meaning |
|---|---|
| `objects` | `live`, `tombstoned` and `reclaimed` objects with a pack record; `cold_tier`: live or tombstoned ones in a segment with a `.ridx` |
| `segments`, `segment_utilization`, `dead_bytes` | record bytes per segment: live, tombstoned and dead |
| `wal` | segments, bytes, `tail_frames` to replay after `index.snap`, torn tail |
| `cells` | `cells.slab` size and the dead space an index snapshot would reclaim |
| `commit_horizon`, `shallow` | the persisted history bound |
| `gc_preview` | what GC stages 1 and 2 and `compact 0.5` would do now, without advancing the epoch |
| `scrub` | every checksum of the store (`scrub_dir`), with findings |
| `errors` | parts that could not be examined, for example a store that cannot be opened |

Exit code: `0` healthy, `3` damage or an incomplete report, `7` a server holds the store.

### It changes nothing, and what that costs

Opening a store recovers it, and a GC preview has to run GC. Both happen on a **scratch copy** of
the store directory under `TMPDIR` (mode `0700`, holes kept, removed afterwards). The store is only
read. Therefore:

- `TMPDIR` needs room for the store's data, and the run takes time linear in its size.
- CLI writers wait while the files are copied; so do the writes of a server during
  `/admin/doctor`. Neither waits while the copy is examined.
- A process that uses the library directly, without the CLI lock, is refused (`7`) if it holds the
  engine lock; one started during the copy gets `ROCAOS_ERR_LOCKED`.

### Web UI

`/admin/doctor` needs `--bearer-token-file`, like every `/admin` route. With a token, the `/ui`
home page has a **Health** table: last scrub, commit horizon and the figures of the last
`/admin/doctor` since the server started. A page load does not run the doctor.

## `grep` and the depth limit

`grep` caches trees without a match. The cache now keeps each tree's height, and a tree mounted so
deep that a walk would pass the 2,048-level limit is walked again and refused, as without the cache
(finding 2 of [`FORMAL_WAVE5_6_PROOFS.md`](FORMAL_WAVE5_6_PROOFS.md)).
