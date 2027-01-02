# `rocaos` CLI and `git-remote-rocaos`

`rust/rocaos-cli` builds two binaries with no external crates:

- `rocaos`: a command-line interface to a RoCAOS store directory.
- `git-remote-rocaos`: a Git remote helper, so that unmodified `git` can clone, fetch and push
  `rocaos://` URLs.

## Build

Needs Rust 1.89 or newer and `nim` (to build `librocaos.a`).

```sh
cargo build --release --manifest-path rust/Cargo.toml -p rocaos-cli
export PATH="$PWD/rust/target/release:$PATH"   # git finds git-remote-rocaos here
```

## Use it as a Git remote

```sh
rocaos init /srv/demo.rocaos
git remote add origin rocaos:///srv/demo.rocaos
git push origin main --follow-tags
git clone rocaos:///srv/demo.rocaos work
git -C work pull
git push origin :feature              # delete a branch
git push --force-with-lease origin main
```

- URLs are `rocaos:///abs/path` or `rocaos://./rel/path`. A relative path is resolved against the
  directory `git` runs the helper in, so prefer absolute paths for configured remotes.
- The store has to exist: create it with `rocaos init`.
- SHA-1 and SHA-256 repositories both work. One store can hold both; the namespaces are separate.
- Non-fast-forward branch updates and moving an existing tag need `--force`.
- `HEAD` is `main` or `master`, else the branch checked out at the first push. Change it with
  `rocaos refs head <store> refs/heads/<name>`.
- Shallow (`--depth`) and partial clone are not supported. Cloning a store with a commit horizon
  gives a shallow repository ([HORIZON_COMMIT_GC.md](HORIZON_COMMIT_GC.md)).

## Commands

```sh
rocaos init store --grace-epochs 3 --segment-mb 64

echo hello | rocaos hash-object -w store -               # ce0136...
echo hello | rocaos hash-object -w --sha256 store -
rocaos cat-file -t store <oid>        # also -s, -p, --raw (the framed `<type> <size>\0<body>`)

rocaos refs list store --json
rocaos refs get store refs/heads/main
rocaos refs cas store refs/heads/new <oid> ""            # create only
rocaos refs cas store refs/heads/new <new_oid> <old_oid> # compare and swap
rocaos refs delete store refs/heads/new

rocaos gc store                                  # stage1 and stage2
rocaos gc store --advance-epoch                  # only what is named
rocaos gc store --stage2 --compact 0.5
rocaos gc store --horizon 8                      # bound branch history (0: unlimited)
rocaos compact store 0.5
rocaos stats store --json
rocaos fsck store                                # exit 3 if damaged

rocaos export-pack store out.pack <root_oid>...
rocaos import-pack store in.pack                 # full, OFS_DELTA and REF_DELTA entries
```

`hash-object -t` accepts `blob`, `tree`, `commit` and `tag`. Everything a new object references
has to be in the store. Imported objects that no ref reaches are ordinary garbage for `gc`.

### Workspaces

```sh
rocaos workspace create store child
rocaos workspace put store child lib.rs 100644 <blob_oid>
rocaos workspace create store app
rocaos workspace mount store app vendor child            # O(1) copy-on-write
rocaos workspace move-mount store app vendor third_party
rocaos workspace step-id store app
rocaos workspace merge-3way store base left right merged
rocaos workspace checkpoint store merged --ref refs/trees/merged
rocaos workspace iblt-encode store merged 64 sketch.bin
rocaos workspace iblt-reconcile store left sketch.bin --apply
```

Also `rm <ws> <path>` and `unmount <parent> <prefix>`. Workspaces are SHA-1 unless created with
`--sha256`.

## Exit codes

`0` ok, `1` not found, `2` usage, `3` corruption, `4` compare-and-swap conflict, `5` I/O,
`6` missing referenced object, `7` store locked by another writer. Diagnostics go to stderr.

## How it works, and limits

- **One process at a time.** Each command takes a blocking advisory lock on `<store>/rocaos-cli.lock`,
  so concurrent CLI invocations wait in turn, while writable `Store` handles also hold a non-blocking
  exclusive `flock` on `<store>/rocaos.lock` (`exit 7` if held by an active non-CLI writer).
  `cat-file` and fetch hold `rocaos-cli.lock` only while taking a lock-free snapshot reader.
- **Ref catalog.** The C ABI cannot list refs, so the CLI records ref names in a blob pinned by
  `refs/rocaos/catalog`. `refs list`, `fsck` and Git see only refs written by `rocaos` or `git`.
  `refs get` reads any ref, and a `refs cas` of a ref to its current id adds it to the catalog.
- **Annotated tags.** The engine stores blobs, trees and commits. A tag is kept as a blob holding
  the tag body, pinned together with its target under `refs/rocaos/`. Git and `rocaos cat-file`
  see the real tag object.
- **Object rules.** The engine validates objects. Historical oddities that Git tolerates, such as
  mode `100664` in a tree or a malformed timezone in a commit, are refused. Objects are limited
  to 128 MiB.
- **Cost.** Opening a snapshot is linear in the object count, a fetch builds its pack (without
  deltas) in memory, and each ref update rewrites the catalog.

## `scrub` and `backup`

`rocaos scrub <store> [--json]` checks a store read-only, also while it is being written;
`rocaos backup <src_store> <dst_dir> [--json]` makes a verified point-in-time clone. See
[ONLINE_SCRUB_AND_HOT_BACKUP.md](ONLINE_SCRUB_AND_HOT_BACKUP.md).
