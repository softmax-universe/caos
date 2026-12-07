# Metrics

The caos server answers `GET /metrics` with its counts in Prometheus text
format. This page is the reference for each series: what it counts, when it
moves, and what it does not tell you.

Source: `rust/crates/server/src/runner.rs`, `git.rs` and `compute.rs` (each has
a `metrics` function that writes its own series) and `main.rs` (`handle`), which
joins them. The production scrape is in `prod/caosd/configuration.nix`.

The endpoint takes no parameters and needs no credentials. It says how much
there is of something, never what: no hashes, names or paths appear in it.

## Series

| series | type | labels | Datadog name |
|---|---|---|---|
| `caos_runner_jobs` | gauge | `phase` | `caos.runner.jobs` |
| `caos_runner_parked_polls` | gauge | none | `caos.runner.parked_polls` |
| `caos_git_reads_total` | counter | none | `caos.git.reads.count` |
| `caos_git_writes_total` | counter | none | `caos.git.writes.count` |
| `caos_work_requests_total` | counter | `level` | `caos.work.requests.count` |

A gauge is the state at the moment of the scrape. A counter is a total since
the server process started, so it returns to zero on a restart; read it as a
rate, not as a value.

### `caos_runner_jobs{phase}`

Jobs the server has dispatched to runners and not yet had answered, by phase:

- `pending`: no runner has claimed it yet.
- `queued`: it is waiting for a runner that owns its key and is busy.
- `inflight`: a runner holds it.

A work request served from the cache, or one that joins an identical run already
in flight, never becomes a job, so this is smaller than the work arriving. The
server does not count workers (`design/runner-protocol.md`); `pending` staying
above zero is the sign that there are too few.

### `caos_runner_parked_polls`

Runner polls waiting on the server for a job: the idle capacity. Zero while
`pending` is above zero means every runner is busy.

### `caos_git_reads_total` and `caos_git_writes_total`

Git commands that clients ran against this server's store over smart-HTTP:

- a read is one `git fetch`, `git clone` or `git ls-remote`.
- a write is one `git push`.

A command is counted at its ref advertisement (`GET /info/refs`), because every
command opens with exactly one. The POSTs that follow vary from none (a fetch
that is already up to date) to several (negotiation rounds), so counting them
would not count commands.

What follows from that:

- A command counts whether or not it goes on to move any objects, and whether
  or not it then succeeds. A push the server refuses is counted.
- Every caller is counted alike. A client, a worker and the production
  watchdog's `ls-remote` probe all add to the same series.
- Git reached through `caos://` is counted: that transport carries the same
  HTTP requests.
- Only Git commands run against this store are counted. What the server itself
  fetches from or pushes to another repository (`POST /git/import`,
  `POST /git/push`, a `:@@=` locator) is not, and neither is `/object`.

### `caos_work_requests_total{level}`

Work requests the server has been asked to answer, one per ArgTree per arrival:

- `level="top"`: the request has an empty run stack, so a client asked for it.
  This is a `GET /run`, a started or evaluated expression, or a node an
  evaluation walks.
- `level="sub"`: a running job left it behind. This is a promise the server
  resolves (`run-then`, `map-then` and the like, one per child) or a
  `POST /sub-run`.

Every arrival counts, before the cache is consulted. A cache hit, a waiter on an
identical run in flight, and a request that then fails (an ArgTree with no
`base`, say) are all counted; so the rate here is demand, and the jobs gauge
above is the part of it that reached a runner. A request rejected before it
names an ArgTree (a malformed query) is not counted.

## In Datadog

The production host's agent scrapes the endpoint with its openmetrics check
under the namespace `caos`, which gives the names in the table above. The check
names a counter without its `_total` and appends `.count`; the value it submits
is the increase since the previous scrape, so a restart's return to zero is not
reported as a negative step. Labels arrive as tags: `phase:pending`,
`level:top`.

Adding a series means adding it to the check's `metrics` list as well. One that
is served but not listed there is not collected.
