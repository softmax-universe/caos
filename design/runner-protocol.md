# Runner protocol — sequential jobs on warm workers

**Status:** implemented (`rust/crates/server/src/runner.rs`: `/runner/poll`,
`/runner/result`). Replaces the existing
backends outright: `dispatch_docker`/`dispatch_serve`/`dispatch_fly`, the
`Backend` enum, the worker-slot semaphore, `caos entrypoint`, and `caos serve`
are all deleted, and the dev stack gains `caos runnerd` as a required daemon.
Builds on the runner-pool decomposition (`runner-pool-and-cloud-builds.md`):
that doc removes the per-worker *image*; this one removes the per-job
*container start*. See also [actors](../std/actor/README.md) for state that outlives a job.

---

## Problem

Every job today pays a worker start: a fresh `--rm` container (Docker backend)
or a machine dispatch (fly). A burst of jobs for the same image — the normal
shape under `map-then` — restarts identical workers over and over. We want a
finished worker to stay warm and take the next matching job, without a
scheduler owning worker lifecycles.

## Shape

Pull, not push. Anything that can run work **long-polls the server**; the set
of parked polls *is* the available capacity, at its current warmth. The server
never starts, stops, or counts workers — it matches pending jobs against
hanging polls and answers them.

- A poll carries **required args**: key → git-oid pairs. It matches a job iff
  every required entry equals the job's args-tree top-level entry of that name
  (pure oid equality — a `docker://` image matches on the oid of its ref blob).
- A runner with `required: {}` is **generic**: it matches anything, and is how
  new capacity gets minted (a host agent that runs `docker run`). There is no
  server config file — generic runners are ordinary self-registered pollers,
  just ones that happen to be daemons.
- **Most required keys wins; ties go LIFO** (most recently parked), which
  concentrates work on a stable hot runner and lets the surplus tail idle out.
- **Nesting rule:** a process that starts an inner runner (host agent → its
  container; later, container → a resident worker daemon) does not poll again
  until the inner one dies. At any moment each physical slot has exactly one
  hanging poll somewhere in its lineage — capacity accounting is structural.

## Wire protocol

Two endpoints. Both take `Authorization: Bearer <CAOS_RUNNER_TOKEN>` (shared
secret from env; the job payload carries the token so children inherit it —
closes "anyone can poll jobs containing curried creds").

### `POST /runner/poll`

```json
{
  "required": { "base": "<oid>" },   // {} for a generic runner
  "lineage":  [ {} ],                 // ancestors' required sets, outermost first
  "ttl_ms": 2000
}
```

Hangs until one of three replies (all 200, JSON):

- `{"job": {...}}` — work (below).
- `{"idle": true}` — TTL expired, no match. The runner chooses: poll again or
  exit. **A runner's idle budget is its poll TTL** — one poll per idle window,
  exit on `idle`. Ski-rental: set TTL ≈ own restart cost.
- `{"exit": true}` — eviction: a pending job matches this runner's *lineage*
  but not the runner itself. Exit so the parent resumes polling; the parent
  matches or is kicked in turn. This cascade is the anti-starvation mechanism
  (an idle warm runner can't indefinitely hog a slot a generic job needs).

The job payload is the rendezvous ids plus only what the runner can't derive:

```json
{
  "req": "<reqHash>", "nonce": "<hex>",
  "image_ref": "<docker ref>",
  "deadline_ms": 0,
  "token": "<runner token>"
}
```

No `args`/`salt`: those are exactly the entries of the `req` tree, which
IS the ArgTree (`base` and `salt` are its reserved entries — there is no `std`
entry any more; a dependency rides inside the tree as a `DEEP-DEPS/<name>`
mount), which the runner unpacks itself in one tree fetch — `req`
has to travel anyway for the result post, and sending only it means the
payload can't disagree with the request. `image_ref` is genuinely
non-derivable: it's the docker-pullable ref produced by the server's git→OCI
convert + registry push (`resolve_image`). It's always sent (fixed-shape
payload); a warm runner that pinned `image` just ignores it, and conversions
are Redis-cached, so re-resolving a seen image is a lookup, not a push. No
other scheduling metadata:
a runner learns the oids for its next `required` set from its own
materialization of the job's args (see "container runner" below).

### `POST /sub-run`

An in-flight worker may start one already-prepared request without waiting:

```json
{ "req": "<childArgTree>", "nonce": "<currentJobNonce>" }
```

The nonce selects only the server-side context of the currently claimed job.
The compute thread starts the child with `parent stack + parent request` and the
same secret store. Neither value enters this body or the runner payload. The
nonce stops authorizing sub-runs as soon as the parent job reports its result.

### `POST /runner/result`

```json
{ "req": "...", "nonce": "...", "ok": true,  "result": "tree <hash>" }
{ "req": "...", "nonce": "...", "ok": false, "error": "...", "log": "<stderr tail>" }
{ "req": "...", "nonce": "...", "requeue": true }
```

First post per nonce wins; unknown/consumed nonce → 410, dropped. `requeue`
returns the job to the pending table under a fresh nonce (for provision-style
runners, below). A `promise <hash>` result flows through unchanged —
`resolve_promise` runs in `run_req` after the rendezvous, as today.

**Reply responsibility follows the poll, but may be delegated**: the host
agent polls job 1 and hands it to the container it starts; the *container*
posts the result and then polls for itself. The delegator is the crash
backstop — container exited nonzero → the agent posts an error result with
captured stderr (harmlessly 410'd if the container already posted).

## Server internals

`run_req` is untouched before and after dispatch (cache, cycle detection,
promise resolution, caching). The runner backend replaces only the
`dispatch_*` call: enqueue `{req, nonce, payload, deadline}` → match/deliver →
block on a condvar until a result posts.

One mutex over two tables, matched in both directions on every arrival:

- `parked: Vec<Poll>` — required, lineage, expiry, delivery channel.
- `pending: Vec<Job>` — nonce, payload, deadline, waker.

Details:

- **TTL margin**: a poll stops matching in its last ~1s, so a job isn't handed
  to a connection the runner is abandoning.
- **No job deadline** (2026-07-22): a claimed job runs until its result
  arrives; `deadline_ms` is always 0 (kept for payload shape). The earlier
  deadline-plus-requeue presumed a slow worker dead and raced a fresh one
  against it — nothing killed the old container, so duplicate long jobs
  (20-core toolchain bakes) compounded until the machine thrashed.
  "Spurious re-runs are wasteful, never wrong" is only survivable when the
  waste is small. Dead-worker detection is future work, likely leases
  (liveness from the worker's own server traffic, never inferred from
  slowness). The *voluntary* requeue (`requeue: true` — the provisioning
  handoff) is unaffected.
- **Pending deadline**: a job no poll and no lineage can serve waits for new
  capacity, then fails 503 after a dispatch timeout (~60s; a stack sets 900s).
- **Seeded verdict** (2026-08-13, REMOVED): a `docker://seeded…` job used to
  defer generic runners for its whole pending window, and the server proved a
  seeder/caller disagreement after `CAOS_SEEDED_GRACE_SECS` and failed with the
  differing args. The core is built by the `nix=v1` primitive now
  (design/nix-bootstrap.md), there are no seeded sentinels and no seeder, and the
  grace period, the verdict and `required-pool=seeded` are gone. An unanswerable
  job fails at the pending deadline with `no runner for arg_tree …`, as any
  other does.
- **No worker-slot semaphore on this path**: capacity is runner-side.
  `CAOS_MAX_WORKERS` becomes the host agent's `CAOS_RUNNER_SLOTS`.

### Priority

A request may carry an integer priority: higher is dispatched sooner, the
default is 0, and the server clamps it to -100..100. It is *scheduling
metadata only*: it travels in the `X-Caos-Priority` header and is never an
ArgTree entry, so it cannot change the cache key, CAS identity or single-flight
dedupe. Like the probe header, it follows the request into every sub-run.
A client sets it with `caos-cli --priority=<n>` ahead of the command, which
covers every request that command sends, and the MCP `run` and `start` tools
with their optional `priority` argument. There is no environment variable:
the command that starts the work asks for its priority explicitly.

- **Selection.** Every choice among waiting jobs takes the highest *effective*
  priority, then the oldest (`enqueued`): a poll choosing among the pending
  jobs it matches, the owner-eviction scan, and an owner choosing from its own
  queue (design/daemons.md). The choice is made when the job is handed out, so
  it sees aging and raises up to that moment. Requeue keeps the job's priority
  and its original `enqueued`, so a handed-back job does not lose its place.
- **Aging.** `effective = priority + floor(wait / 60s)`, so a low-priority job
  is not starved forever by a stream of urgent ones: a job at -100 overtakes a
  fresh one at 100 after a little over three hours.
- **Joining.** When an identical request joins a job that is waiting or
  running, the job's priority becomes the max of the two, whichever side of 0
  they are on. A request that arrives before the first has dispatched its job
  (while that one is still resolving its image, say) raises nothing, and the
  job waits at the first request's priority.
- **No preemption.** A claimed job is never interrupted; priority only decides
  which waiting job gets the next free slot (consistent with *No job deadline*).
- **Trust.** Any caller may ask for any priority. It is a cooperative signal
  among the clients of one server, as the runner pools are, and not a quota: a
  server shared with callers that would all ask for 100 needs a limit tied to
  the caller's identity, which this does not have.
- **Observability.** The `caos_runner_jobs` metric has a `priority` label
  (`high` >0, `normal` 0, `low` <0) beside `phase` (spec/metrics.md).

## Runner roles

**Host agent** (`caos-runnerd` — the one new daemon; config via env: server
URL, token, `CAOS_RUNNER_SLOTS`, docker bin/network). N independent loops:
poll `{}` → `docker run --name caos-worker-<nonce> … --interactive --entrypoint
/bin/caos <image_ref> runner --job=-`, writing the job's JSON to its stdin →
wait for container exit → `docker rm -f` it → post error on nonzero exit.
Always polls again; generic runners never idle out. The job goes on stdin
because it carries the job's secrets and bearer token: as an argument it was
in the argv of both the `docker run` client and the container's PID 1, which
any user on the host reads with `ps`. (`caos runner` still takes
`--job=<json>` from an older runnerd.)
Not `--rm`: an attached `--rm` run waits on `condition=removed`, which podman
services by spinning a core until the container is actually gone (and it
sometimes never is). Containers carry a `caos.runnerd.owner` label so a
restarted runnerd reaps whatever a crash leaked.

**Container runner** (`caos runner`, successor to `serve`). Where `serve`
shells out to `caos entrypoint` per job (three processes: serve → entrypoint →
`/worker`), the runner loop **owns the CAS lifecycle itself**: `entrypoint`'s
bundled setup/run/teardown splits into library stages, and the long-lived
runner process calls them in-process (setup `/cas`, fork `/worker`
unprivileged, read `/cas/out`, teardown, `reset_after_job`) — two processes,
no middle layer. Doing the materialization itself means the runner has the
args tree's top-level name→oid listing in hand as a side effect — that's where
its next poll's `required: {image: <oid>}` comes from (`fetch_and_materialize`
already fetches the tree and stamps each child's oid; no extra round trip, no
protocol field).

A one-off job is just the degenerate case: a runner whose linger TTL is zero.
So runner mode subsumes both `entrypoint` and `serve` — **both are deleted**,
along with the old dispatch arms, in the same change (no transitional
wrapper: once the arms go, nothing invokes them). Nothing calls `entrypoint`
as a subprocess anymore — the runner loop calls the stages in-process. If
hand-running a container without a server rendezvous matters for debugging, a
`--print` flag on runner mode covers it. Loop: run the handed-in job, post result, poll `{image}` with
TTL ≈ container start cost, until `idle`/`exit` → exit 0.

**Resident worker daemon** — implemented; see [Resident workers](#resident-workers)
below and `design/daemons.md`.

## Resident workers

A worker on an image that declares `CAOS_RESIDENT=1` may call `caos next`
instead of exiting (`design/daemons.md` has the model and the reasons). The wire
protocol grew only additions: a job with the reserved `affinity` arg is
KEYED, and the runner that holds a key's ownership names it on three calls.

- **Ownership.** The server keys a job by `(base, affinity)`. The first keyed job
  claimed by a poll makes that poll's runner the key's OWNER, in the same step
  under the same lock, so two first messages cannot both claim. Every later job
  for the key waits in the owner's queue (phase `Queued`: no pending deadline,
  since a live owner is merely busy) and is offered to nobody else — not to a warm
  runner, not to the generic pool, not into the eviction cascade. One job at a
  time per key, in arrival order.
- **`tenure`.** The server mints an unguessable id for each ownership and returns
  it as `tenure` in the payload of every keyed job. It names one ownership, not
  one job, so it survives from job to job while the nonce does not.
- **`POST /runner/lease {tenure}`** renews the owner's lease; `{tenure, release:
  true}` gives the key up. A runner renews every `CAOS_LEASE_RENEW_MS` (5s) from a
  thread of its own. A lease lasts `CAOS_LEASE_SECS` (15s) after the last renewal
  — and `CAOS_LEASE_START_SECS` (600s) for a NEW owner, whose container may still
  be starting. A native runner (one that sends `worker_image`) starts nothing, so
  its first lease is an ordinary one. 410 means the tenure is not live. A lapse fails the job in flight
  (a failure is never cached, so the caller can retry), and the queue goes back to
  the pending table, unowned.
- **`POST /runner/result … "keep": true`** says the runner stays the owner and is
  about to poll for its queue. A result WITHOUT `keep` ends the ownership, and
  anything queued behind it is offered afresh. `caos next` posts with `keep`;
  every other result does not, so a worker that never calls `caos next` leaves
  nothing behind.
- **`POST /runner/poll … "tenure": <id>`** is the owner's poll. It is answered
  from the owner's queue only, and renews the lease. `idle` does NOT release the
  key: the owner polls again, and a job that arrived in between waited. `exit` is
  eviction and does release it. An owner is parked only while its queue is empty,
  so eviction never strands a queued job. 410 means the tenure lapsed.

The runner's side is `rust/crates/caos/src/runner.rs`. It keeps the worker
running across jobs, answers `caos next` over a root-owned unix socket
(`CAOS_NEXT_SOCKET`, default `/run/caos/next.sock`) that only the setuid `caos`
can reach, and between jobs does a NARROW reset: `/cas/args`, `/cas/out`,
`/cas/out-trace`, `/cas/nonce` and `/secret` go; the rest of `/cas`,
the scratch directories and every process stay. Its output is relayed line by
line as it is written, masked, with a bounded tail kept to explain a failure.
`caos next` exits 0 with the next job's args at `/cas/args`, or 10 to say leave.

## Fly (sequenced last)

The docker agent is exec-style — it hands the job to the container it starts.
A fly agent is provision-style: it can only ensure a machine for the image is
up (booting `caos runner` in pure-poll mode), so it **requeues** the job and
the machine's `{image}` poll claims it. Guard against ping-pong (the agent
re-claiming the job it just requeued before the machine warms): the requeue
carries `defer_generic_ms`, during which the job matches only polls with ≥1
required key. Fly support leaves the tree with the other backends (most of it
lives on `fly-serve-backend` anyway) and returns as this agent; the `requeue`
verb is specced now so the protocol is stable when it does.

## Out of scope

- Handling more than one job at a time per instance (see [Resident workers](#resident-workers)).
- Batch object fetch (a tree plus its children's contents in one hop) — a nice
  transport optimization someday; nothing here needs it. A plain `caos get` on
  a tree is already a one-hop "get children" at the names+oids level.
