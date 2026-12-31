# Git migration and working-directory sync

## `rocaos import-git` and `rocaos export-git`

```sh
rocaos import-git <git_repo_dir> <rocaos_store_dir> [--verify] [--json]
rocaos export-git <rocaos_store_dir> <dest_git_bare_dir> [--verify] [--json]
```

`import-git` takes a bare repository, a working tree or a `.git` directory, SHA-1 or SHA-256. It
reads one `git pack-objects --all` stream, stores every object reachable from a ref (the store is
created if needed), sets each ref by compare-and-swap, records the branch `HEAD` names and writes
an index snapshot. `160000` gitlinks stay in their trees; the commits they name are not needed.
It reports object and ref counts, and `st_blocks * 512` bytes and inodes of the Git directory and
the store. `--verify` reads every ref's commit and tree back and runs the full `fsck`.

`export-git` writes a new bare repository (the destination must be empty or absent), checks the
pack with `git index-pack --strict`, installs the refs and `HEAD`, and writes `shallow` when a
commit horizon has pruned parents. `--verify` runs `git fsck --full` and compares the ref map.

Limits:

- Each ref is installed atomically, the set of refs is not. A second import updates and adds refs
  but does not delete refs that are gone from the source.
- Shallow sources are refused (also a shallow export). A detached `HEAD` is not preserved,
  symbolic refs other than `HEAD` become direct refs, and `refs/rocaos/*` is reserved.
- Repository configuration, hooks, reflogs and unreachable objects are not migrated.
- The pack is held in memory. The export has no deltas, so it is larger than a repacked
  repository until `git repack -adf`.
- A store with both SHA-1 and SHA-256 refs is exported one format at a time (`--sha1`/`--sha256`).

## `rocaos sync`

```sh
rocaos sync push   <work_dir> <target> [--handle <ws>] [--checkpoint-ref <ref>]
rocaos sync pull   <work_dir> <target> [--handle <ws>] [--checkpoint-ref <ref>] [--delete]
rocaos sync status <work_dir> <target> [--handle <ws>] [--checkpoint-ref <ref>]
```

`<target>` is `rocaos:///path/to/store`, `http://host:port` (with `--bearer-token-file` if the
server has a token) or `udp://host:port` (with `--lease-file`). The handle defaults to `default`.
Sync uses SHA-1 workspaces.

- **push** makes the workspace equal to the directory, sending only changed, added and deleted
  files. With `--checkpoint-ref` it then commits the workspace on that ref (no new commit if the
  tree is unchanged).
- **pull** makes the directory's files equal to the workspace, or to the ref or short branch or
  tag named by `--checkpoint-ref`. All content is fetched and checked first, then each file is
  replaced by temp-file rename with mode `0644` or `0755`. Local changes to synced files are
  overwritten. `--delete` removes paths of the last push or pull that the source no longer has;
  untracked files are never removed. Each file is atomic, the directory as a whole is not: rerun an
  interrupted pull.
- **status** prints `A` (only local), `M` (differs) and `D` (only in the target) lines and both
  `LtHash1024` digests. With `--checkpoint-ref` the target is that ref.

The walk skips `.git/` and `.rocaos-sync/` (which holds the list of tracked paths). Basic
`.gitignore` rules work: comments, `!`, `*`, `?`, `**`, leading `/` and trailing `/`, per
directory; no character classes, `.git/info/exclude` or global excludes. A file that is already
tracked or in the target is synced even if ignored. Executable files are `100755`, symlinks
`120000`; empty directories are not synced. Paths must be UTF-8. Gitlinks in the target are kept
as they are and their directories are not walked.

### Reconciliation

The client asks for the workspace's 128-bucket `RIB1` sketch, subtracts its own and peels the
difference, so one small round trip tells which paths differ and unchanged files are not read
from or sent to the server. The result is checked against the workspace's `LtHash1024` step id.
If the difference is too large for the sketch (some tens of files), for example on a first push,
or for a ref, the client fetches the path and id list instead. After a push the client reconciles
again and fails if the workspace differs from what it sent.

### Protocol and permissions

`rocaos serve` answers `POST /sync`, behind the same bearer token as every other endpoint. As
with `POST /ref`, checkpoints over HTTP may only name `refs/heads/*` and `refs/tags/*`.

Over UDP, writes use the reliable rotary session (`<= 1,280 B`, SACK) and end with a seal, which
also publishes `refs/heads/workspaces/<ws>`. Reads and the checkpoint use `RSQ1`/`RSP1` datagrams
authenticated with an HMAC-SHA-256 of the lease secret. A request is padded to 1,280 B, so the
server cannot amplify traffic, and unauthenticated requests get no answer. The lease file names
the workspace (`--handle`) and may list further refs:

```json
{"leases":[{"grant_id":7,"epoch":1,"workspace_id":"default",
  "secret_hex":"<64 hex>","refs":["refs/heads/synced"]}]}
```

A lease holder can read its workspace, its branch and the listed refs, read a blob whose id it
knows, and checkpoint to its branch and the listed refs. As with `push-udp`:

- Each push that changes something needs a new `epoch`. A push with no changes does not.
- After a restart the server ignores sealed epochs, for reads too.
- UDP is not encrypted. A captured checkpoint request could be replayed to a restarted server
  while its epoch is unsealed; it would commit the workspace's state at that time.

## Tests

`rust/rocaos-cli/tests/git_migration_and_sync.rs` covers both round trips and all three targets
with `/usr/bin/git`.
