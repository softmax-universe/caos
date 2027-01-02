# Python SDK (`python/rocaos`)

A Python 3.12+ package over `librocaos.so` (the C ABI in [`include/rocaos.h`](../include/rocaos.h)),
using only the standard library.

```sh
export PYTHONPATH=$PWD/python      # or: pip install ./python
```

## The native library

It is loaded on first use, from the first of:

1. `$ROCAOS_LIB_PATH` (a file path);
2. `librocaos.so` inside the `rocaos` package directory (`pip install` includes one that was
   copied there beforehand; the resulting wheel is then specific to that platform, although its tag
   does not say so);
3. a build of the surrounding repository checkout, cached under
   `${XDG_CACHE_HOME:-~/.cache}/rocaos/<source hash>/`. This needs Nim 2.2 (`nim` on `PATH`, or
   `$NIM`) and runs:

```sh
nim c --app:lib --mm:atomicArc --threads:on -d:useMalloc -d:release --parallelBuild:2 \
  -o:<cache>/librocaos.so src/rocaos_c_api.nim
```

An install outside the checkout has no sources to build from, so it needs option 1 or 2.

## Use

```python
import rocaos

with rocaos.Store.open("/srv/demo.rocaos") as store:
    blob = store.post_blob(b"hello\n")                     # SHA-1; algo="sha256" for SHA-256
    tree = store.checkpoint_tree([("hello.txt", "100644", blob)])
    store.cas_ref("refs/keep/demo", tree, "")              # "" means create only
    assert store.get_object(blob).data == b"hello\n"
```

`Store.open(path, *, max_segment_bytes=0, max_wal_segment_bytes=0, grace_epochs=2,
sync_every_commit=True)`; a size of 0 is the library default.

| Area | `Store` methods |
| --- | --- |
| Objects | `post_object` (framed `<type> <size>\0<body>`), `post_blob`, `head_object`, `get_object` |
| Refs | `cas_ref`, `get_ref`, `delete_ref` |
| Batches | `write_batch` |
| Trees and packs | `checkpoint_tree`, `export_pack_v2`, `ingest_pack`, `ingest_pack_sha1`, `ingest_pack_sha256` |
| Maintenance | `sync`, `write_index_snapshot`, `advance_epoch`, `gc_stage1`, `gc_stage2`, `compact_segments`, `set_commit_horizon`, `get_commit_horizon`, `hot_backup`, `recovery_info` |
| Scrubbing | `Reader.scrub()` (lock-free snapshot scrub) and `rocaos.scrub_dir(path)` (zero-open directory scrub returning `ScrubReport`) |
| Git | `import_git_repo`, `export_git_repo`, `git_refs`, `set_git_ref`, `subtree` |
| Handles | `reader`, `workspace`, `close` |

An object id selects its hash by length (40 or 64 hex characters). Where there is no id to look at
(`post_object`, `get_ref`, `delete_ref`, `workspace`), pass `algo="sha1"` (default) or `"sha256"`.

## Write batches and packs

```python
with store.write_batch():                    # all or nothing
    ids = [store.post_blob(data) for data in chunks]
for oid in ids:                              # only now readable and nameable
    ...

info = store.ingest_pack(pack_bytes, algo="sha1")   # PackIngestInfo(object_count, tag_count)
```

- Inside the block `post_object` and `post_blob` stage in memory. Objects may come in any order;
  references are checked at commit. Staged objects cannot be read, and a ref, workspace leaf or
  `checkpoint_tree` that names one is refused. All other writes are immediate, not part of the batch.
- A clean exit commits, durably also with `sync_every_commit=False`: one atomic WAL commit
  (`walPostGitBatch`) with amortized durability costs, an `fsync` for each slab segment the batch
  touches (usually one), the directory on rollover and the write-ahead log. An exception,
  `KeyboardInterrupt` included, aborts and propagates.
- `RocaosPostCommitError` and `RocaosPoisonedError` from the commit (or `ingest_pack`) mean that
  the batch **is** stored; after the latter, close the store and open it again.
- A refused post rolls the whole batch back at once; if the block goes on and exits cleanly, the
  commit raises. Batches do not nest, and `ingest_pack` and `import_git_repo` are refused inside.
- The block holds the store lock: other threads' `Store` calls wait, so do not wait for them in it.
  `Reader` reads go on.
- `ingest_pack` stores a Pack v2 stream (also thin) as one batch of its own and moves no ref. It
  stores annotated tags as blobs, without tag catalog entries. As with any `-6`, after a damaged
  pack `close` writes no `index.snap`. Engine limits are in
  [BATCH_COMMIT_AND_PACK_INGEST.md](BATCH_COMMIT_AND_PACK_INGEST.md).

## Threads

The engine has one writer. `Store` and `Workspace` calls are serialized by a lock inside the
`Store`, so they may be made from any thread. `Reader` calls take no lock, and `ctypes` releases the
GIL while native code runs, so reads (`pread`, inflate, digest check) run in parallel:

```python
from concurrent.futures import ThreadPoolExecutor

with store.reader() as reader, ThreadPoolExecutor(max_workers=2) as pool:
    objects = list(pool.map(reader.get_object, ids))
    reader.apply_touches()      # optional: let these reads count towards GC retention
```

A reader is a snapshot: it does not see later writes, keeps working while the writer runs GC and
compaction (and after the store is closed), and keeps unlinked segments on disk until closed. Its
`close` waits for reads in flight. A forked child can use neither the parent's `Store` nor its
`Reader`.

## Workspaces

```python
data = store.workspace("dataset").create()
data.put_bytes("train/000", b"...")

branch = store.workspace("experiment").create().mount("inputs", data)  # O(1) in the dataset size
branch.put_bytes("train.py", b"...", mode="100755")
root = branch.checkpoint()                                             # a real Git tree id
store.cas_ref("refs/keep/experiment", root)
```

- `create`, `put_bytes`, `put_oid`, `delete`, `step_id` (the `LtHash1024` commitment), `checkpoint`.
- `mount(prefix, child)` takes a snapshot of `child`; `unmount`, `move_mount`.
- `clone_from(source)` replaces the content with a copy of `source`. Unlike `mount`, it costs time
  linear in the number of direct entries.
- `dst.merge_3way(base, ours, theirs)` writes the merge into `dst` and raises
  `RocaosCasConflictError` if both sides changed a path differently.
- Sync with a peer in one round trip: it sends `theirs.iblt_encode(buckets)`, and
  `mine.iblt_reconcile(sketch)` applies the difference (`apply=False` only counts it).
  `RocaosCasConflictError` means the sketch needs more buckets. The blobs named by added entries
  have to be in the local store already, or `RocaosMissingDepError` is raised.

## Working directories

```python
ws = store.workspace("trial").create()
ws.sync_from_dir("work")                              # directory -> workspace
ws.materialize_to_dir("work", delete_extra=False)     # workspace -> directory
```

- `.git` is never read, written or deleted. With `ignore_git=True` (default), untracked files that
  a `.gitignore` matches are left out; a file the workspace already has is synced anyway. With
  `ignore_git=False` ignored files are taken too (`.git` still is not: a tree cannot contain it).
  `.git/info/exclude` and global excludes are not read.
- Executables are `100755`, symlinks `120000`, checked out as `0755`/`0644` whatever the umask.
  Empty directories are not synced. A `160000` gitlink becomes a directory that is not looked into.
- `materialize_to_dir` overwrites local changes to the workspace's files, each by temp-file rename;
  the directory as a whole is not atomic. It never writes through a symlink, and refuses trees
  with `..`, `.git` or similar names.
- With `delete_extra=False` nothing is removed, except an unchanged file of an earlier checkout
  where a directory is now needed; anything else in the way raises `RocaosError`. With
  `delete_extra=True` other files are removed, but ignored files (unless an earlier sync tracked
  them) and nested repositories stay.
- `<dir>/.rocaos-sync/python-index.json` remembers size, times and inode of each file, so that
  unchanged files are neither read nor rewritten. The results (`SyncResult`, `MaterializeResult`)
  count what was done, `hashed` included.
- A change under a mount first replaces that mount by the same files as direct entries, once, in
  time linear in the mount's size. Other mounts and the mounted workspace are not touched.
- With `Store.open(..., sync_every_commit=True)` (the default) every changed entry is made durable
  on its own. For bulk work open with `False` and call `store.sync()`.

`ws.leaves()` lists `{path: (mode, oid)}`, `ws.load_tree(oid)` fills a workspace from a tree, commit
or tag, and `store.subtree(oid, path)` returns the id of a directory inside one.

## Git repositories

`git` has to be on `PATH`.

```python
with rocaos.Store.open("trials.rocaos", sync_every_commit=False) as store:
    imported = store.import_git_repo("project")            # bare, working tree or .git
    main = imported.refs["refs/heads/main"]

    base = store.workspace("base").create()
    base.load_tree(main)                                   # once, linear in the file count
    trial = store.workspace("trial").create().mount("repo", base)   # O(1) per trial
    trial.materialize_to_dir("work")
    ...                                                    # the agent edits work/repo
    trial.sync_from_dir("work")

    tree = store.subtree(trial.checkpoint(), "repo")
    body = (f"tree {tree}\nparent {main}\nauthor A <a@example.invalid> 0 +0000\n"
            "committer A <a@example.invalid> 0 +0000\n\ntrial\n").encode()
    commit = store.post_object(b"commit %d\0" % len(body) + body)
    store.set_git_ref("refs/heads/trial", commit, "")
    store.export_git_repo("result.git")                    # new bare repo, git fsck --full
```

- Import packs everything reachable from `refs/*` (`git pack-objects --revs --stdout`), checks it
  with `git index-pack --strict`, ingests what is new as one pack (`ingest_pack`, all or nothing)
  and sets the refs. If the new objects exceed 512 MiB uncompressed or an engine batch limit, they
  are stored one by one instead, which keeps memory bounded but is not atomic. Gitlinks are kept; the
  commits they name are not needed. Refs under `refs/rocaos/` are skipped. A second import updates refs
  but deletes none.
- **Shallow sources cannot be imported** (`RocaosMissingDepError`): the store requires all parents
  of a new commit, with or without a commit horizon.
- Export writes `shallow` when a commit horizon has pruned parents.
- The C ABI cannot list refs. Names are kept in the ref catalog of the `rocaos` CLI, so both read
  each other's stores. `store.git_refs()` lists it and `store.set_git_ref` adds to it; a ref made
  with `cas_ref` alone is not exported.
- A store with both SHA-1 and SHA-256 refs needs `export_git_repo(..., algo=...)`.
- Symbolic refs other than `HEAD`, a detached `HEAD`, configuration, hooks and reflogs are not
  migrated. The exported pack has no deltas.

## History, blame, search, diffs and archives

`Store`, `Reader` (also exported as `SnapshotReader`) and `RemoteClient` answer these without a
checkout or temporary files:

```python
store.log("HEAD", max_count=50, path=None)                  # list[CommitEntry]
store.blame("src/a.py", "main", start_line=1, end_line=None)  # Blame
store.ls_tree("main", path="src", recursive=True)           # list[TreeEntry]
store.diff("v1", "main", context_lines=3, path_prefix="")   # str, a unified patch
store.grep("TODO", "main", fixed=True, ignore_case=False)   # list[GrepMatch(path, line_number, line)]
store.write_archive("out.tar.gz", "main", prefix="project/")
data = store.archive_bytes("main", fmt="tar")
```

- A name is a full object id, `HEAD`, a ref, a tag or a branch; SHA-1 refs are tried before SHA-256
  ones. `ls_tree`, `grep` and archives take `workspace=` (a `Workspace` or its name) instead.
- `diff(a)` compares `a` with `HEAD`; `diff(a, workspace="ws")` compares it with a workspace.
  Identical subtrees are not read. The patch is the one `rocaos diff` writes (no rename
  detection). Bytes that are not UTF-8, in patches, paths and lines, become surrogates:
  `patch.encode("utf-8", "surrogateescape")` gives the bytes back.
- `log(path=...)` lists the commits whose file or directory differs from that of every parent.
  Where a commit horizon pruned parents, the commit has `shallow=True`. `max_count=None` is all.
- `blame` attributes lines as [`rocaos blame`](GIT_BLAME_AND_FILE_HISTORY.md) does (no rename
  detection). `Blame(commit, path, total_lines, hunks, commits)` is the shape of `GET /blame`:
  each `BlameHunk(start, end, original_start, commit, previous_line, lines)` names a
  `BlameCommit(author, committer, timestamp, summary, previous, boundary, shallow)` in `commits`.
  Line numbers count from 1 and `end_line` is included; bounds in the wrong order are swapped.
- `grep` takes a Python `re` pattern over bytes, or a literal with `fixed=True`; `ignore_case`
  folds ASCII only. It searches regular files, skips blobs with a NUL in the first 8 KiB, and
  scans each distinct blob once. `max_count` limits the matches per file, as
  `rocaos grep --max-count` does.
- Archives are reproducible. The `tar` bytes are those of `rocaos archive` and `GET /archive`. A
  local `tar.gz` holds the same tar, but Python's `zlib` compresses it, so the compressed bytes
  differ from the CLI's. `write_archive` takes a path (written aside, then renamed) or a binary file.
- A workspace query first stores the workspace's tree objects (no ref; GC reclaims them), as
  `rocaos archive --workspace` does.

A `Store` holds its lock for the whole query, so that no write or GC runs under it. A `Reader`
reads objects without that lock and resolves refs as they were when it was opened; it cannot query
a live workspace.

`RemoteClient` has the same methods against `rocaos serve` (`workspace=` is a name there):

- `ls_tree`, `diff`, `log`, `blame` and archives use `GET /tree`, `/diff`, `/log`, `/blame` and
  `/archive`; archives are streamed and are exactly the server's bytes. Names that are not UTF-8
  are replaced by the server in JSON answers; `blame` reads lines that are not UTF-8 again from
  the file's blob.
- `diff` with `context_lines` other than 3 gets the changed files from the server and the blobs
  from `/object`, and renders the patch locally.
- The server has no path filter for history: `log(path=...)` fetches the whole history, then the
  trees along the path.
- `grep(fixed=True)` uses `GET /grep`. A regular expression, or a search cut by the server's limits
  (2000 lines, 10 seconds), runs in the client, which downloads each distinct file of the tree once.

## Remote server

```python
client = rocaos.RemoteClient("http://127.0.0.1:8080", token=token)
client.health(); client.stats(); client.metrics()
oid = client.post_object(b"blob 5\0hello"); client.get_object(oid)
client.cas_ref("refs/heads/main", commit_oid, ""); client.get_ref("refs/heads/main")
client.scrub(); client.backup("monday"); client.gc(advance_epoch=True, horizon=8)
client.delete_ref("refs/heads/main")
```

It needs no native library. See [ROCAOS_SERVE_ADMIN_AND_METRICS.md](ROCAOS_SERVE_ADMIN_AND_METRICS.md)
for the server. `metrics`, `scrub`, `backup` and `gc` need a token; `backup` takes a path below the
server's `--backup-root`. Refs over HTTP are SHA-1 only. Redirects are not followed and environment
proxies are not used. There is no TLS in the server. HTTP errors raise the matching `Rocaos*Error`,
others `RocaosRemoteError` (with `.status`), and connection failures `RocaosIoError`.

## Errors

All derive from `RocaosError`; `.code` is the C value and the message is the library's
`rocaos_last_error` or `rocaos_reader_last_error` text.

| Exception | C code |
| --- | --- |
| `RocaosInvalidArgError` (also a `ValueError`) | -1 `ROCAOS_ERR_INVALID_ARG` |
| `RocaosNotFoundError` | -2 `ROCAOS_ERR_NOT_FOUND` |
| `RocaosMissingDepError` | -3 `ROCAOS_ERR_CLOSURE` |
| `RocaosCasConflictError` | -4 `ROCAOS_ERR_CAS_CONFLICT` |
| `RocaosIoError` | -5 `ROCAOS_ERR_IO` |
| `RocaosCorruptionError` | -6 `ROCAOS_ERR_CORRUPTION` |
| `RocaosLockedError` | -7 `ROCAOS_ERR_LOCKED` |

After a store or one of its readers has reported damaged stored data, `close` writes no
`index.snap`, so the SDK does not rewrite the store's index over the evidence.

The rotary cell and delta functions of the C ABI are not wrapped.

## Tests

```sh
OMP_NUM_THREADS=2 PYTHONPATH=python python3 -B -m unittest discover -s python/tests -v
```

Set `ROCAOS_BIN` to a built `rocaos` CLI to also test `RemoteClient` against `rocaos serve` and
to compare patches with the CLI's.

## Atomic ref updates, reader refs and the doctor

Inside `with store.write_batch() as batch:` (the batch is the store),
`batch.cas_ref_sha1` / `cas_ref_sha256`, `batch.delete_ref_sha1` / `delete_ref_sha256` and
`batch.ingest_pack_sha1` / `ingest_pack_sha256` stage into the same atomic WAL commit as the
posted objects. One stale expected value rejects everything. `cas_ref`, `delete_ref` and
`ingest_pack` keep their earlier meaning. `RocaosPostCommitError` and `RocaosPoisonedError` from
the commit mean that objects and refs **are** stored.

`store.reader()` has `get_ref` / `get_ref_sha1` / `get_ref_sha256`, `list_refs()` (engine refs
as of the open) and `doctor(full_scrub=True)`, a `DoctorReport` computed without a lock
([`READER_DOCTOR.md`](READER_DOCTOR.md)).
