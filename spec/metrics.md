# Metrics

The caos server answers `GET /metrics` with its counts in Prometheus text
format. This page is the reference for each series: what it counts, when it
moves, and what it does not tell you.

Source: `rust/crates/server/src/runner.rs`, `git.rs` and `compute.rs` (each has
a `metrics` function that writes its own series) and `main.rs` (`handle`), which
joins them. The production scrape is in `prod/caosd/configuration.nix`.

The endpoint takes no parameters and needs no credentials. It says how much
there is of something, never what: no hashes, names or paths appear in it.

## Probe traffic

The production watchdog asks the server to do real work every two minutes
(`prod/README.md`, "The watchdog"): an `ls-remote` and a run of `std/hello`. On
a quiet day that is most of what the server does, so it is counted apart.

A caller that sends the header `X-Caos-Probe` is a probe. The series that have a
`probe` label put its traffic under `probe="true"` and everything else under
`probe="false"`; add `probe:false` to a Datadog query to read real use alone.

- The mark follows the request: the work requests a probe's run leaves behind,
  the jobs that serve it and the evaluations it needs are all `probe="true"`.
- It is a claim the caller makes, checked by nothing, and it changes only
  which series is counted. `caos-cli` sends it when `CAOS_PROBE` is set, and
  git sends it given `http.extraHeader`; the watchdog sets both.
- A probe request answered from the cache, or one that joins an identical run
  already in flight, is counted as a probe work request, but the job belongs
  to whoever started the run.

## Series

| series | type | labels | Datadog name |
|---|---|---|---|
| `caos_runner_jobs` | gauge | `phase`, `priority` | `caos.runner.jobs` |
| `caos_runner_parked_polls` | gauge | none | `caos.runner.parked_polls` |
| `caos_runner_generic_slots` | gauge | `state` | `caos.runner.generic_slots` |
| `caos_git_reads_total` | counter | `probe` | `caos.git.reads.count` |
| `caos_git_writes_total` | counter | `probe` | `caos.git.writes.count` |
| `caos_work_requests_total` | counter | `from`, `probe` | `caos.work.requests.count` |
| `caos_job_queue_seconds` | histogram | `probe` | `caos.job.queue.seconds` |
| `caos_job_run_seconds` | histogram | `probe` | `caos.job.run.seconds` |
| `caos_eval_seconds` | histogram | `probe` | `caos.eval.seconds` |
| `caos_secret_reader_keys_active` | gauge | none | `caos.secret_reader_keys.active` |

A gauge is the state at the moment of the scrape. A counter is a total since
the server process started, so it returns to zero on a restart; read it as a
rate, not as a value.

A histogram records one duration per event, as counters: a `_bucket` series per
upper bound (`le`, in seconds, cumulative), a `_sum` of the durations and a
`_count` of the events. The bounds run in 1-2-5 steps from 0.1 to 10000
seconds, so a percentile read from them is right to within one such step. The
mean over any period is exact: the change in `_sum` over the change in `_count`.

### `caos_runner_jobs{phase, priority}`

Jobs the server has dispatched to runners and not yet had answered, by phase:

- `pending`: no runner has claimed it yet.
- `queued`: it is waiting for a runner that owns its key and is busy.
- `inflight`: a runner holds it.

and by the band of the job's requested priority (design/runner-protocol.md,
"Priority"; aging does not move a job between bands):

- `high`: above 0.
- `normal`: 0, the default.
- `low`: below 0.

Every phase reports all three bands, zeros included, so a phase is nine series
from three. A query or a graph that wants the total for a phase sums over
`priority` (`sum by (phase)`, or Datadog's `sum by {phase}`).

A work request served from the cache, or one that joins an identical run already
in flight, never becomes a job, so this is smaller than the work arriving. The
server does not count workers (`design/runner-protocol.md`); `pending` staying
above zero is the sign that there are too few.

### `caos_runner_parked_polls`

Runner polls waiting on the server for a job: the idle capacity. Zero while
`pending` is above zero means every runner is busy.

### `caos_runner_generic_slots{state}`

The slots of the generic pool, the runners that require no `required-*` arg:

- `busy`: running a job that names no pool.
- `idle`: parked on a poll whose outermost runner names no pool. That is a
  runnerd slot waiting for work, or a warm or resident container between jobs,
  which a waiting job can evict.

A slot is one or the other except for the moment between a job's result and
the next poll, so `busy / (busy + idle)` is the pool's utilization wherever its
slots run. The runner-prod hosts scale on it (prod/README.md, "Autoscaling").
Pool-pinned work, such as the nix runner's, is in neither count: adding generic
hosts cannot serve it.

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
- A client and a worker are counted alike; only a probe is told apart (see
  "Probe traffic").
- Git reached through `caos://` is counted: that transport carries the same
  HTTP requests.
- Only Git commands run against this store are counted. What the server itself
  fetches from or pushes to another repository (`POST /git/import`,
  `POST /git/push`, a `:@@=` locator) is not, and neither is `/object`.

### `caos_work_requests_total{from}`

Work requests the server has been asked to answer, one per ArgTree per
arrival, by what asked:

- `from="client"`: a caller over HTTP asked for exactly this run. This is a
  `GET /run`, a started bundle (what `caos-cli run` sends), or a `run` in an
  expression a client started.
- `from="eval"`: an evaluation had to run it to walk a tree down to a path:
  a `run` in a `.caos-expr` it met, such as a tool's image being built. Nobody
  asked for this run by name.
- `from="job"`: a running job left it behind. This is a promise the server
  resolves (`run-then`, `map-then` and the like, one per child) or a
  `POST /sub-run`. It includes what the jobs of an evaluation leave behind.

Every arrival counts, before the cache is consulted. A cache hit, a waiter on an
identical run in flight, and a request that then fails (an ArgTree with no
`base`, say) are all counted; so the rate here is demand, and the jobs gauge
above is the part of it that reached a runner. A request rejected before it
names an ArgTree (a malformed query) is not counted.

### `caos_job_queue_seconds`

How long a job waited for a runner: from when the server dispatched it until a
runner took it. One observation each time a runner takes a job.

- Only work that reaches a runner is a job. A work request answered from the
  cache, or one that joins an identical run in flight, waits for nothing here
  and is not observed.
- A keyed job waiting for its busy owner is waiting, and that time is included.
- A job a runner hands back waits again and is observed again when it is next
  taken, measured from the hand-back.
- A job that no runner ever takes (it fails with `no runner` when the pending
  timeout passes) is never observed, so the longest waits of all are missing.
  Those show as failures, not as long queue times.

### `caos_job_run_seconds`

How long a runner held a job: from taking it until posting its result or its
failure. One observation per posted result, whichever it was.

- This is the runner's time for that one job: pulling the image, starting the
  container, and the worker itself. It ends when the worker's own result is
  posted, so the children a promise leaves behind are not in it; each of those
  that reaches a runner is a job with its own observation.
- A job that gets no result is not observed: one handed back, or one whose
  owner's lease lapsed.

### `caos_eval_seconds`

How long an evaluation took: walking a tree down to a path under `.caos-expr`
(SPEC "Evaluating a path"). One observation per evaluation that was not
answered from its memo, whether it succeeded or failed.

- It includes whatever the walk had to build or run on the way, and the time
  those jobs spent queued. Evaluating a tool whose image must be built takes as
  long as the build.
- An evaluation started by another is observed too, and its time is also inside
  the outer one's.

### `caos_secret_reader_keys_active`

Distinct SecretReaderKeys used in the last 24 hours: the daily active keys, as
a sliding window that ends at the scrape.

- A key is used when a request names it (`X-Caos-Secret-Readers`, on an HTTP
  request or an MCP call) and it holds secrets. A well-formed key that holds
  none is not counted, and neither is `secrets-push`, which names the key it
  replaces and reads nothing.
- Naming a key is enough: the request need not go on to be granted a secret.
- The record is in redis (a sorted set of key digests scored by last use), so a
  server restart does not empty it. It is lost with redis itself, after which
  the count climbs back over a day.
- The series is absent from a scrape that cannot reach redis: no value, since
  zero would be a claim.

## In Datadog

The production host's agent scrapes the endpoint with its openmetrics check
under the namespace `caos`, which gives the names in the table above. The check
names a counter without its `_total` and appends `.count`; the value it submits
is the increase since the previous scrape, so a restart's return to zero is not
reported as a negative step. Labels arrive as tags: `phase:pending`,
`from:client`, `probe:false`.

The check sends each histogram as a Datadog distribution under its name, built
from the buckets, with the `_sum` and `_count` as the counters `.sum` and
`.count` beside it. The distribution answers percentile and maximum queries to
the precision of the buckets.

Adding a series means adding it to the check's `metrics` list as well. One that
is served but not listed there is not collected.
