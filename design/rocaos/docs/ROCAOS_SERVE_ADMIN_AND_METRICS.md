# `rocaos serve`: online administration and metrics

A live daemon is the store's only writer, so `rocaos backup` and `rocaos gc` cannot open the
store next to it (exit 7). These endpoints do that work inside the daemon.

```sh
rocaos serve /srv/demo.rocaos --http 127.0.0.1:8080 \
    --bearer-token-file token --backup-root /srv/backups

rocaos remote-admin http://127.0.0.1:8080 stats --bearer-token-file token
rocaos remote-admin http://127.0.0.1:8080 metrics --bearer-token-file token
rocaos remote-admin http://127.0.0.1:8080 scrub --bearer-token-file token
rocaos remote-admin http://127.0.0.1:8080 backup monday --bearer-token-file token
rocaos remote-admin http://127.0.0.1:8080 gc --advance-epoch --horizon 8 --compact 0.8 \
    --bearer-token-file token
```

## Access

All of them need the token of `--bearer-token-file` (`401` without it). A server started without
a token stays open for Git as before, but answers `403` here. There is no TLS: bind to loopback
or put a TLS proxy in front, as for the rest of `rocaos serve`. The one token grants Git,
object and admin access alike.

## Endpoints

| Request | Answer |
| --- | --- |
| `GET /metrics` | OpenMetrics text |
| `GET /admin/stats` | the same figures as one flat JSON object |
| `POST /admin/scrub` | `{"ok","segments","ridx","records","cells","findings"}` |
| `POST /admin/backup` `{"dst_dir":".."}` | `{"ok","dst_dir","files_linked",..,"records","cells","findings"}` |
| `POST /admin/gc` | `{"ok","advanced_epoch","horizon","tombstoned","reclaimed","compaction"}` |

`remote-admin` prints `key: value` lines, or the JSON with `--json` (`metrics` is always text;
use `stats --json`). It exits 0, 3 if a scrub or backup found damage, 2 for a refused request,
4 if a backup destination is in use, and 5 for other failures, `401` and `403` among them.

### Metrics

Gauges: `rocaos_segments`, `rocaos_ridx_files`, `rocaos_physical_bytes`,
`rocaos_apparent_bytes`, `rocaos_inodes`, `rocaos_refs{algo="sha1"|"sha256"}`,
`rocaos_commit_horizon` (depth, 0 is unlimited), `rocaos_last_scrub_timestamp_seconds`,
`rocaos_last_scrub_findings`, `rocaos_last_scrub_status{status="never"|"ok"|"corrupt"|"error"}`.

Counters (`_total`), all since the daemon started:

- `rocaos_http_requests`, `_request_bytes`, `_response_bytes` with
  `service="git"|"object"|"sync"`. Only authenticated requests count. Bytes are bodies:
  requests after gzip decompression, responses without headers, nothing for `HEAD`.
- `rocaos_udp_packets` (data datagrams of the reliable session), `_ops_applied`,
  `_retransmissions` (data frames that arrived again, whether resent or duplicated by the
  network; a server cannot tell which), `_out_of_order`, `_fenced_stale_epoch`, `_rejected`,
  `_sacks_sent`, `_sack_bytes`.

The last scrub is the last `POST /admin/scrub`; it is not kept across restarts, and the check
of a backup does not change it.

## Scrub

Verifies a snapshot of the live store, as `Store::scrub_online` does: the writer lock is held
only to pin the snapshot, so clones, pushes and UDP go on. It changes nothing.

## Backup

`dst_dir` is a path below `--backup-root` (relative, or absolute inside it) that is absent or
empty. `..`, paths elsewhere, symlinks on the way and names containing `.partial-` are refused
with `403` or `400`. Without `--backup-root` there are no backups. Anyone who can create
symlinks inside the root on the server can race this check, so do not share the directory.

The daemon runs `Store::hot_backup` ([ONLINE_SCRUB_AND_HOT_BACKUP.md](ONLINE_SCRUB_AND_HOT_BACKUP.md)):
writes wait for the clone, reads do not. It then scrubs the clone while writes go on again.
Sealed files are hard links where the filesystem allows, so for media faults put the root on
another filesystem.

## GC

The body is optional; its fields are `advance_epoch` (bool), `horizon` (parent commits, `0` is
unlimited, persisted) and `compact_max_live_ratio` (0 to 1). Every call runs stage 1 and stage 2
and writes an index snapshot; it compacts only when given a ratio. (Offline `rocaos gc` with
`--advance-epoch` alone runs no stage.) Writes wait while it runs; reads go on. Objects are
reclaimed only after the grace window, so call it regularly with `advance_epoch`.

### Git clients of a store with a horizon

Once a store has had a horizon, `rocaos serve` advertises the commits whose parents were pruned
as `shallow`:

- `git clone` makes a shallow clone, which can fetch, pull and push.
- A full clone that is no further behind than the horizon pulls as before and keeps its history.
- A clone whose own commits were all pruned on the server needs
  `git fetch --update-shallow`, or a new clone: the history that joins them is gone.

Deepening (`--depth`, `--unshallow`) is not served. Each ref advertisement of such a store walks
its kept commits, so its cost grows with the history the horizon and tags retain.
