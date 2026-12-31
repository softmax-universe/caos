# History, tree listings and diffs without a checkout

`rocaos log`, `rocaos ls-tree` and `rocaos diff` inspect a store directly. No working tree is
made. `rocaos serve` answers the same questions over HTTP, without running a subprocess.

## Commands

```sh
rocaos log <store> [<ref_or_oid>] [-n <limit>] [--json]
rocaos ls-tree <store> <ref_or_oid|--workspace <ws>> [<subpath>] [-r] [--json]
rocaos diff <store> <base|--base-workspace <ws>> <head|--head-workspace <ws>>
            [--stat] [--json] [<path_prefix>]
```

A `<ref_or_oid>` is a full object id, `HEAD`, a ref, a tag or a branch. SHA-1 and SHA-256 both
work; `--sha1` / `--sha256` choose a namespace for names. The two sides of a diff have to be in
the same one.

### `log`

Starts at `HEAD` by default and lists commits newest committer time first, as `git log` does.
Each has its id, tree, parents, author, committer, committer time and message.

In a store with a [commit horizon](HORIZON_COMMIT_GC.md) history ends where parents were
pruned. A commit with a pruned parent is marked `"shallow": true` (text: `shallow: true`). In a
store that never had a horizon a missing parent is corruption (exit code 3).

### `ls-tree`

The text output is that of `git ls-tree --long`: mode, kind, id, size and path. `160000`
gitlinks are of kind `commit` and have no size; `120000` symlinks are blobs. A `<subpath>` lists
a directory's content, or the one file named. `-r` lists files instead of directories. Paths are
whole, from the root.

### `diff`

Subtrees with equal ids are skipped without being read, so the cost follows the changed
directories, not the size of the tree. A `<path_prefix>` limits the diff to a file or directory.

The output is a unified patch that `git apply` takes, with `diff --git` headers, mode lines,
`/dev/null` for added and deleted files, and `Binary files ... differ` when a NUL byte is in the
first 8,000 bytes (as Git decides). Gitlinks show as `Subproject commit <id>`. A file that
becomes a symlink or gitlink is shown as deleted and added.

Differences from `git diff`: no rename detection, no function names after `@@` and no indent
heuristic. A region needing more than about 8,000 line edits is shown as replaced as a whole.

`--stat` prints per-file counts and a total. `--json` prints

```json
{"base_tree": "...", "head_tree": "...", "insertions": 1, "deletions": 0,
 "files": [{"path": "a", "status": "modified", "old_mode": "100644", "new_mode": "100644",
            "old_oid": "...", "new_oid": "...", "binary": false,
            "insertions": 1, "deletions": 0, "patch": "diff --git ..."}]}
```

with `status` one of `added`, `modified`, `deleted`, `mode_changed`. `--stat --json` leaves out
`patch`. JSON replaces bytes that are not UTF-8; the plain patch keeps them.

## Workspaces

A live workspace is read from the writer and its trees are built in memory, with the same ids a
checkpoint would give them. Nothing is written.

One case differs. A mount pins a snapshot of the child. It is expanded in memory while some
workspace of the CLI's catalog is still at that step. If none is (the child changed after the
mount), only the engine can expand it: the command then stores the workspace's tree objects, as
`rocaos archive --workspace` does. No ref is made and GC reclaims them. The same applies to a
workspace too large to read through one IBLT sketch (about a million entries).

## HTTP

All three need the bearer token when `rocaos serve` has `--bearer-token-file`. `HEAD` works too.

| Endpoint | Parameters | Answer |
| --- | --- | --- |
| `GET /log` | `ref` (`HEAD`), `limit` (`100`) | JSON array of commits |
| `GET /tree` | `ref` (`HEAD`) or `workspace`, `path`, `recursive=0\|1` | JSON array of entries |
| `GET /diff` | `base` or `base_workspace`, `head` or `head_workspace`, `path`, `stat=0\|1`, `format=patch\|json` | patch, stat text or JSON |

Refs and objects come from the snapshot published after the last write, read without the writer
lock, so reads do not hold up writes. A workspace parameter takes the lock briefly to read the
workspace. Unknown parameters are refused (`400`).

```sh
curl -H "Authorization: Bearer $TOKEN" 'http://127.0.0.1:8080/diff?base=v1&head=main&stat=1'
```

## Limits

A CLI command opens the store, so it fails with "store locked" while `rocaos serve` runs on it:
use the endpoints then. Listings read every listed blob for its size, and a diff is built in
memory before it is sent.
