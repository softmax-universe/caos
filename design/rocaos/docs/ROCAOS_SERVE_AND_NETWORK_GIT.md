# `rocaos serve`: network Git and workspace server

One process serves one SHA-1 store over Git Smart-HTTP, a few `caosd`-style object and ref
endpoints and, optionally, a reliable UDP workspace push. The server runs no `git` and no other
subprocess.

```sh
rocaos init /srv/demo.rocaos
rocaos serve /srv/demo.rocaos --http 127.0.0.1:8080 \
    [--bearer-token-file token] [--udp '[::1]:9090' --lease-file leases.json]

git clone http://127.0.0.1:8080/ work
git clone rocaos://127.0.0.1:8080/ work2     # needs git-remote-rocaos on PATH
git -C work push origin main
```

The bound addresses are printed on stderr, so port `0` works.

## Git

- Smart HTTP protocol version 0: clone, fetch, pull, push, branches, tags, deletion, gzip and
  chunked request bodies. `multi_ack_detailed`, `side-band-64k`, `ofs-delta`, `report-status`,
  `delete-refs`. Only SHA-1 is served; `rocaos://` store paths still serve SHA-256 locally.
- Any path prefix is accepted (`http://host:port/team/repo`): all name the one store.
- Only `refs/heads/*` and `refs/tags/*` are advertised and can be pushed. `HEAD` is chosen as for
  the CLI: the recorded branch, else `main`, `master` or the first branch.
- A push is rejected per ref if the old id is stale, a branch would not point to a commit, or two
  names clash as file and directory. Every object of the pack is validated and stored with its
  closure, else `unpack` reports the error and no ref moves. Objects stored by a failed push stay
  as ordinary garbage. **Non-fast-forward updates are refused by the git client, not the server**
  (as with `receive.denyNonFastForwards=false`); the old id is always compared and swapped.
- `rocaos://host:port[/prefix]` makes `git-remote-rocaos` replace itself with Git's own
  `git remote-http`, so authentication and negotiation are exactly those of `http://`.

## HTTP endpoints

| Request | Answer |
| --- | --- |
| `GET /healthz` | `{"ok":true}`, never needs a token |
| `GET /stats` | JSON: ref count, recovery information, UDP counters |
| `POST /object/` (body `<type> <size>\0<content>`; `?format=sha256`) | the object id |
| `HEAD`, `GET /object/<oid>` | `200` live (GET: the framed object), `410` tombstoned, `404` missing |
| `GET /ref?name=<ref>` | the id, or `404` |
| `POST /ref` | compare and swap; `409` on conflict |

`POST /ref` takes `{"name":..,"new":..,"old":..}` or the same as a form. `old` omitted: update
unconditionally. `old` null, empty or zeros: the ref must not exist. `new` null, empty or zeros:
delete. Branches and tags only.

## Authentication

With `--bearer-token-file` (one line) every request but `/healthz` needs
`Authorization: Bearer <token>` or HTTP Basic with the token as password (any user name), so git
credential helpers work: `git clone http://u:<token>@host:port/`. Without it the server is open.
There is no TLS: bind to loopback or put a TLS proxy in front. The token does not apply to UDP,
which is authenticated by lease secrets.

## UDP workspace push

`--udp` needs `--lease-file`, which is read again when its content changes:

```json
{"leases":[{"grant_id":7,"epoch":1,"workspace_id":"job","secret_hex":"<64 hex digits>"}]}
```

```sh
rocaos workspace push-udp local.rocaos job '[::1]:9090' --grant 7 --epoch 1 --secret-hex <64 hex>
```

The client checkpoints its local SHA-1 workspace, sends what changed since its last successful
push (inline, or Git deltas against the files sent then) as `<= 1,280 B` SACK-protected datagrams,
checks that both sides have the same `LtHash1024` step id and seals. It prints the root tree id.
The server commits each sealed tree on `refs/heads/workspaces/<workspace_id>`, so it is
immediately readable with `GET /object/<root>` and `git clone`.

- **One push per epoch.** Raise `epoch` in the lease file for the next one. Older epochs are
  fenced. Sealed epochs are recorded in `<store>/rocaos-serve.spent` and never issued again.
- The client knows the server applied everything up to the seal. If publishing the branch fails,
  the server logs it and ignores that grant until a newer lease, and the client times out.
- Gitlinks and non-UTF-8 paths are not sent.
- Secrets given with `--secret-hex` are visible in the process list of the client host.

## Operation and limits

- A write is synced before it is acknowledged. An `index.snap` is written every 256 writes.
- The server holds the store's writer lock: other `rocaos` commands on the directory exit `7`.
  Stop the server to run `rocaos gc`, `compact` or `fsck`.
- Reads use one shared lock-free snapshot, replaced after each write. Replacing it costs time
  linear in the object count. Writes are serialized.
- Packs are built in memory and without deltas. An incremental fetch may resend a few old blobs.
  Shallow and partial clone are not supported.
- At most 64 connections (more get `503`), 512 MiB per request body, 60 s idle timeout.

## Tests

`rust/rocaos-cli/tests/serve_smart_http_and_udp.rs` runs `/usr/bin/git` against a real server.
`bash rust/rocaos-cli/tests/run_serve_tests.sh` first fetches a SHA-256-verified Nim 2.2.6 if
`nim` is not installed.
