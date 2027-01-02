# Store-to-store replication (`rocaos replicate`)

```sh
rocaos replicate <src> <dst> [--refs <prefix>] [--delete-missing-refs]
    [--workspaces] [--workspace <ws>]... [--poll-ms <N> [--max-cycles <K>]]
    [--verify] [--bearer-token-file <path>] [--json]
```

`<src>` and `<dst>` are each a local store (`rocaos:///path` or a path) or a live `rocaos serve`
(`http://host:port`). A missing local `<dst>` is created.

```sh
# Hot standby: follow a live primary, scrubbing the replica after every cycle.
rocaos replicate http://primary:8417 /var/lib/rocaos/standby --workspaces --verify \
    --delete-missing-refs --poll-ms 1000 --bearer-token-file token
# Failover: clone from the replica, or serve it.
git clone rocaos:///var/lib/rocaos/standby repo && git -C repo fsck --full
```

## One cycle

1. Both sides list their refs (SHA-1 and SHA-256, all `refs/*` except the internal
   `refs/rocaos/*`) and `HEAD`s.
2. For the refs that differ, the source is told what the destination wants and has, and lists
   the ids the destination may lack, dependencies first. History behind the haves and the trees
   where the new history meets it are left out.
3. The destination says which of those ids it lacks. Only these are sent, as Git pack version 2
   in batches of about 32 MiB. A new version of a file or tree goes as a delta against the one
   at the same path in the first parent (or in the replica's workspace), when that is less than
   half its size. An object the destination holds is never sent again, also when a
   file returns to old content.
4. With `--workspaces`, workspaces are mirrored (below).
5. All ref changes go in one request. The destination's writer first checks every old value,
   every new target's presence and directory/file conflicts, then applies them; a mismatch
   (exit code 4) changes no ref. This is atomic towards other writers and towards readers of a
   `rocaos serve`, but not across a crash in the middle: the next cycle completes it.

Objects are stored only with their whole closure, so an interrupted cycle leaves no broken ref
and the next one does not resend what arrived.

`--refs <prefix>` restricts which refs are copied and deleted. Without `--delete-missing-refs`
refs are only added and moved. Refs are mirrored: moves need not be fast-forwards, so do not
write to the same refs on the replica.

This is not Git Smart-HTTP (`git-upload-pack` there is SHA-1, heads and tags only, and may
resend old blobs). `rocaos serve` answers `POST /replicate` (refs, want/have plan, missing ids,
pack fetch and store, ref compare-and-swap, workspace changes) under the same bearer token as
every other endpoint. Both sides therefore need a build with this endpoint. A server destination
without `--bearer-token-file` accepts `refs/heads/*` and `refs/tags/*` only, as `POST /ref` does;
replicating other refs into it needs a token (or `--refs`).

## Workspaces

`--workspaces` compares each workspace's 128-bucket `RIB1` sketch on both sides. Equal
`LtHash1024` step ids cost the two sketches and nothing else. Otherwise the sketches are
subtracted and peeled, the missing blobs are sent and only the changed leaves are written; the
destination's step id is then checked. If the difference is larger than a sketch holds, both
file manifests are compared instead.

- The engine cannot list workspaces. Known are those created by `rocaos workspace create` and
  `merge-3way`, `sync push` (local or through `serve`), UDP leases and replication itself, since
  this feature, and every `refs/heads/workspaces/<ws>` branch. Name others (older ones, or made
  through the C ABI or Python SDK) with `--workspace <ws>`.
- A workspace with mounts is mirrored as the same files without the mounts, so its step id
  differs; each cycle compares the manifests.
- SHA-256 workspaces are not mirrored and are counted as `workspaces_skipped`.
- Workspaces are never deleted on the destination.

## Following

`--poll-ms <N>` repeats cycles, `N` ms apart, for ever or `--max-cycles <K>` times. A failed
cycle is reported and retried; the exit code is that of the last one. Corruption stops at once.

`--verify` scrubs the whole destination after each cycle: in process for a local store, through
`/admin/scrub` for a server, which needs its `--bearer-token-file`. It reads every byte, so
choose the poll interval accordingly. One `--bearer-token-file` is sent to whichever sides are
servers. Traffic is plain HTTP: cross untrusted networks through a tunnel.

A local store is locked only during each request, so other commands can use it between them. A
store that a `rocaos serve` holds has to be addressed by its URL.

`--json` prints one object per cycle: `cycle`, `refs_updated`, `refs_deleted`, `objects_sent`,
`pack_bytes`, `workspaces_updated`, `workspace_leaves`, `workspaces_skipped`.

## Commit horizons

A source with a [commit horizon](HORIZON_COMMIT_GC.md) no longer has the parents of its oldest
kept commits, and a store accepts a new commit only with its parents.

- A replica that already holds that history keeps following, as long as it does not fall further
  behind than the horizon. It keeps the older history until its own GC.
- A fresh or too-far-behind destination cannot be seeded this way: the cycle fails (exit code 6)
  and changes no ref. Start it from `rocaos backup` (or `remote-admin backup`), then replicate.
