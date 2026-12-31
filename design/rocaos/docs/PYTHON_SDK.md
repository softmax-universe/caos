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
| Trees and packs | `checkpoint_tree`, `export_pack_v2` |
| Maintenance | `sync`, `write_index_snapshot`, `advance_epoch`, `gc_stage1`, `gc_stage2`, `compact_segments`, `set_commit_horizon`, `get_commit_horizon`, `hot_backup`, `recovery_info` |
| Scrubbing | `Reader.scrub()` (lock-free snapshot scrub) and `rocaos.scrub_dir(path)` (zero-open directory scrub returning `ScrubReport`) |
| Handles | `reader`, `workspace`, `close` |

An object id selects its hash by length (40 or 64 hex characters). Where there is no id to look at
(`post_object`, `get_ref`, `delete_ref`, `workspace`), pass `algo="sha1"` (default) or `"sha256"`.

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
