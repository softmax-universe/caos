# Agent harness: sessions as commit chains — design note

> **Historical context only.** The authoritative chat design is
> [`chat.md`](chat.md) (v3). The schemas and ref layouts described below
> document the superseded prototype; the current design does not read or
> migrate them. Current chat is isolated below `refs/caos/v4/` (and
> `refs/caos/v3/`, read for sessions recorded before the rename); the old
> refs may remain in place and are invisible to current clients.

**Status:** historical for session storage and turn lifecycle. The
run-then, tool, and model-loop background remains useful, but the commit shapes,
multi-ref protocol, progress/status refs, and client ownership described below
were superseded by the session spine in `chat.md`. Treat that
document and the current code as normative; this note is retained as the
implementation history that led to them. The implemented background includes
run-then and first-class commits, the bounded bash tool
(`crates/worker-bash-tool`), the stateless llm-call worker
(`crates/worker-llm-call`), and the llm-step driver
(`crates/worker-llm-step`).

## Idea

Each turn of a session (a human update, or an agent response) is a git
commit: message = the turn's text, tree = the source tree after the turn,
parent = the previous turn (or the base commit the session started from).
The commit DAG *is* the session store: branching a session is a
commit with the same parent, retrying is a new commit with a new timestamp,
and `git log` / `git diff` are the transcript and review UI.

Why it fits caos:

- map-then is already an agent loop: a worker either computes a value or
  describes the remaining work and exits. An LLM step is exactly that — call
  the API, and either the turn is done or there are tool calls to run.
- Tool calls become sandboxed caos sub-runs on the source tree.
- No cache hits are expected on LLM steps (prompt + tree are effectively
  unique), so commits' timestamp nondeterminism costs nothing. Tool runs on
  identical trees do cache.

## Commit structure

Two kinds of commits, one session spine:

- **Human turn** — created client-side, no run needed. Parent = session
  head; tree = source tree (with any human edits); message = the human's text.
- **Step commit** (internal) — one LLM API round. The chain of steps hangs
  off the human turn (step 1's parent is the human commit; each next step's
  parent the previous step). Tree = source tree **plus a reserved top-level
  `.caos/step.json`** (format below) holding that round's verbatim response
  blocks — the API requires replaying assistant blocks, including
  thinking-block signatures, unmodified — plus the `tool_result` blocks the
  round's *request* carried.
- **Turn commit (agent)** — a **merge**: first parent = the human turn,
  second parent = the last step commit — or, for a turn that used no tools at
  all, a plain single-parent commit (no steps exist). Tree = final source tree
  with `.caos/` dropped (pure). Message = the response text.

Step and turn commits are authored **`caos-agent <caos@caos>`** with real
wall-clock timestamps (so a retried turn is a distinct commit); that author
name is also how the transcript walk recognizes an agent turn — walking the
first-parent spine down from a human turn, a `caos-agent` parent is the
previous turn's merge and anything else is the session's base commit.

**`.caos/step.json`** (defined here; the tests pin it):

```json
{
  "content": [ ...this round's response content blocks, verbatim... ],
  "results": [ ...the tool_result blocks this round's REQUEST carried... ],
  "v": 1
}
```

`results` answers the *previous* step's tool calls (`[]` for a turn's first
round) — a step commit is minted the moment its API round returns, before its
own calls have run, so their results land in the *next* step. To keep the
last round's results and final response blocks tree-reachable, the end_turn
round of a turn that used tools **also mints a (final) step commit**; the
turn merge's second parent is that step. (A delta from the first draft, which
minted steps only for tool-call rounds and would have dropped the last
tool_results from the tree.)

So `git log --first-parent` is the clean session; following second
parents gives the full transcript with stock git tooling. All step data is
tree-reachable, so a plain fetch of the session head transfers every
source tree state and every API exchange (a blob oid named only in a commit
message would be unreachable — messages are text, not references).

Diff shapes: step↔step = real edits + one modified `.caos/step.json`;
turn↔step = real edits + one deletion; turn↔turn = pure. `.caos` is a
reserved name — the harness errors at session start if the base tree
already contains one.

## The step loop

`llm-step` worker arguments (as implemented; the worker itself ships as
`curry(runner, bin=worker-llm-step)` in the shared runner pool, not as its
own image):

- `head:commit=` — the human-turn commit to answer (the session head);
- no secret of its own for the model: the step calls no API. Each round is a
  request to a model worker (below), and the `anthropic-api-key` secret is
  granted to that worker, `std/model-http`, at `/secret/anthropic-api-key`;
- curried config: `system` (the system prompt), `bash-image` (the
  tool registry — just bash for now, an image ref), `model-request` (the
  model: a model worker with the model's name bound on it as `model`, which
  the step reads from there, and for `std/model-http` the API's address as
  `base-url`, which tests point at a stub), `session`
  (names the progress ref);
- continuation state, curried by the worker itself between tool calls:
  `step:commit=` (the newest step commit), `pending` / `results` (JSON arrays
  of the remaining `tool_use` blocks and the collected `tool_result` blocks),
  `current_id` (the in-flight call's id) — plus the `in`/`result` args the
  run-then resolution itself supplies.

It fetches the chain lazily, rebuilds the API request from the step
transcripts (each prior agent turn replays as its steps' `results`/`content`
messages; a toolless turn as its message text), POSTs `/v1/messages`, then:

- **No tool calls** (`stop_reason: end_turn`) → mint the final step commit
  (only if the turn used tools — see "Commit structure"), then the turn
  commit; `commit <hash>` is the run's result.
- **Tool calls** → mint a step commit, then execute the calls **serially
  without re-calling the LLM** via run-then: emit
  `{in: {tree, cmd, paths}, run: <bash image>, then: curry(self,
  {step: <step commit>, pending: [calls 2..N], results: [...], …config})}`
  and exit. Each continuation pops the next pending call; when the queue is
  empty, all `tool_result` blocks go back in a single user message (required
  by the API) and the next LLM round fires. A non-zero exit marks its
  tool_result `is_error`. No dispatcher worker — the step worker knows each
  tool's image. Parallel map-then execution of read-only tools is a later
  optimization.
- `stop_reason: max_tokens` (the response was truncated at the per-round
  output cap) → the round is **continued**: the partial assistant content is
  appended as a prefill and the model is asked to resume, its blocks
  accumulating into the one round. Continuations are bounded; only if the
  response never converges within the budget does the turn fail.
- Any other `stop_reason` (refusal, …) → the run errors with a
  clear message; the turn fails (prototype behavior).

Tool classes:

- **Inline tools** (implemented — `read`, `ls`, `write`, `edit`;
  `worker-llm-step/src/tools.rs`): hash-level source tree operations the step
  worker executes in-process — no sub-run, no container. Reads materialize
  only the path they touch (bounded: 100KB / offset+limit; `ls` reads one
  tree level); writes/edits rebuild the tree by symlinking every untouched
  entry and `caos put`ting the result (mkdir is implicit). One call queue
  drives both classes serially (`drive`): inline calls advance the source tree
  in-process, a bash call tail-exits into its sub-run, and an
  inline-tools-only round costs zero containers. Failures (missing file,
  non-unique `old_string`) are `is_error` tool_results, not errors. Parameter
  shapes mirror Claude Code's file tools, which models know well.
- **Evaluation tools** (implemented — `tool_help`, `run_tool`'s first leg,
  `eval_path`): no container of their own. The step records an
  `eval-path-then` continuation and exits, the server walks `.caos-expr` from a
  root down to the path on a request thread, and the callback receives the
  object it produced. `eval_path` is the one that HANDS THAT OBJECT TO THE
  MODEL: `<kind> <hash>` for a path (session-relative, so a source-tree
  prefix scopes it exactly as `run_tool`'s does) within a root that defaults to
  the session tree. That closes a real gap — a build product exists at no
  path in any tree, so before this a model could ask a tool to build something
  and then had no way to look at what came out. The hash it returns is a `root`
  for `read`, `ls`, `grep` and `eval_path` itself, and every one of those
  accepts ANY object the server holds, not only a revision of the session
  (`tests/llm-eval-path`). `--catch` makes a path that cannot be evaluated an
  `is_error` tool_result, which matters more here than for a tool: the model
  asked what a path evaluates to, and "it doesn't" is an answer.
  The walk is the SERVER's, and the server RESOLVES a `:@@=` locator
  (`server::locator`), so `eval_path ./caos-std` in a client repo evaluates the
  repository's root expression, follows its pin, and hands the model the mounted
  tree. That was the gap this closed: the server used to refuse a locator, so
  `run_tool`/`tool_help` needed a client handoff
  (`--client-tool-root`/`-path`/`-tree` in `mcp::dispatch_call`) that resolved
  the path against the session's own checkout — a second resolver, which
  `eval_path` could not use anyway because its answer may legitimately be a
  blob. The handoff is gone; all three tools take the same route.
- **Compute tools** (bash, build, test, search): run-then sub-runs. Input
  includes the source tree **with `.caos/` stripped** — tools never see
  transcripts, and tool cache keys stay identical to real source trees.
  Tool images have the network, as every worker does: a container is launched
  on the compute network, reaches the server over HTTP, and nothing fences
  egress per image. (An earlier draft of this bullet said "no network in tool
  images; only llm-step has egress" and called the fence future work. The
  fence was never built, but the sentence kept being quoted as a fact about
  workers. Where a worker is offline, as `std/cargo` is, that is the build's
  own choice: `AGENTS.md`, "Workers".)

**The whole tree is never materialized — by any tool, ever.** No FUSE, no
"fetch everything" escape hatch. Every tool is either *bounded* or
*decomposed*:

- **bash** (bounded, `crates/worker-bash-tool`): input `{tree, cmd, paths}`
  (one `in` tree from run-then, or direct `--tree`/`--cmd`/`--paths` args;
  `paths` newline-separated) → a result tree
  `{exit, stdout, stderr, denied?, tree}`: the exit code (decimal;
  128+signal), 100KB tails of both streams, and the staged source tree. The
  worker fetches each declared path's ancestors one level and the leaf
  recursively, then runs `cmd` via `/bin/sh -c` in a *mirror* of the
  source tree: loaded content as writable copies, every undeclared entry a
  symlink to its owner-only `/cas` placeholder (worker unprivileged) → loud
  EACCES; permission-denied paths found in stderr that resolve through a
  placeholder come back in `denied`, one per line — the structured "retry
  with them in `paths`" hint. Staging resolves the placeholder symlinks back
  to their recorded hashes, so untouched subtrees round-trip without a read.
  (No hard materialization budget for now; enforcement can come later if
  models abuse `paths`. The CAS carries git's exec bit on blobs — it rides on
  the materialized node's own mode — so declared files round-trip with their
  mode preserved, executables included.)
- **grep** (decomposed; implemented — `crates/worker-rgrep`, the `grep`
  tool): an rgrep worker on the file-count model, one job per directory. It
  greps the files at its own level, map-thens over a synthetic tree of just
  the subdirectories (map = curry(self, pattern) — the pattern re-curried
  because curry layers unwrap into args), and the then-combiner links the
  local match files and each non-empty child result tree into one **sparse
  result tree**: only matching files appear, each holding `linenum:line`
  matches, children embedded *by hash* — nothing is copied as results ride
  up, results are git-diffable, and identical subtrees share one cached job.
  Cached per (subtree hash, pattern): after a one-file edit, re-grepping
  costs only the spine above the edit, and a scoped grep of `src/` IS the
  cached `src/` node of the full grep. Flattening to `path:linenum:line` is
  the caller's presentation choice — llm-step renders it at the transcript
  boundary (100KB budget, then matching-file counts + a narrow-the-scope
  hint); the pattern is validated in llm-step BEFORE the sub-run launches,
  so a bad regex is an is_error tool_result, never a failed turn. A grep
  result is not a source tree: the pre-grep source tree rides the continuation
  curry, and only bash results advance the tree. `tests/rgrep` drives the
  fold directly (sparse shape, binary skipping, file scope, empty tree,
  cache hit); the LLM integration is covered in the `tests/chat-tools*`
  suites.
- **ls/listing**: tree objects are names+oids — no content fetch at all.
- **build/test**: the existing caos-native decompositions (rustc,
  deep-deps), not bash.

The model is steered by tool descriptions (a separate grep tool matches the
tool surface models are trained on), the EACCES hint, and the budget error —
all failure modes redirect loudly to the right tool.

**Tool failures are values, not errors.** A failing command (`exit 1`,
compile error) is a normal result — the same `{exit, stdout, stderr, tree}`
shape — returned to the model as a tool result (marked `is_error`) so it can
react.

This now holds for the sub-run *itself* failing, too — object fetch failed,
container died, the tool worker exited non-zero. Every tool launch uses
`run-then --catch` (`map-then.md`, "Catch"), so the failure comes back as
`--error` and the callback turns it into an `is_error` tool_result over the
UNCHANGED source tree: the call is dead, the turn is not. `ws` rides the
continuation for bash and merge purely for this path — their success paths
rebuild the source tree from the result.

It did not hold before, and the gap was expensive rather than theoretical. One
aborting `tests/<name>/cli.sh` inside the `test` tool errored that tool's
sub-run, which killed the turn, discarded every other test's result, and
orphaned the model's in-turn work — twice in two days, both times on a bug the
model had just written and could have fixed had it been allowed to read the
failure. The other half of that fix is in `dev/cli-test/run-test.sh`, which no
longer classifies an unguarded `set -e` abort as infrastructure.

Infrastructure failures are still uncached, and a request whose resolution
caught one is not memoized either, so a retry really retries.

### Running the tools without the model

Two arguments cut the model out of the step, for a harness that owns the model
itself. `caos mcp` is that harness: Claude Code chooses the calls and reads the
results, and caos keeps the durable record.

- `--list-tools` describes the tools as JSON and stops. Nothing about a
  session is read, and NO TREE IS NAMED: a tool server is asked for its
  tools before there is a session to run them in, and a repository's own
  tools are reached by path through `tool_help`/`run_tool` rather than
  enumerated (SPEC, "CaosTools"). The answer is therefore the same whatever
  source trees a session gains. It used to accept
  `--workspace:hash=<tree>`, which pushed the caller's whole working tree to
  the server for an argument the step never read.
- `--tools-only=<call id>` drains the request's declared calls and stops,
  leaving the request RUNNING for the next one, with the session as it
  now stands as its result. The named call must have completed by the time the
  queue empties, which is what makes a dispatch prove it did its own work.

Neither reaches the model, so neither requires `--system`, `--model` or the
API key — a Claude Code session may have no Anthropic key at all.

The caller declares the call itself (one `model.complete` naming it, which is
what `validate_current_call` demands of any tool), then runs the step once per
call. Each dispatch is a FRESH ArgTree naming the admitted request through
`--run`: the request is itself an ArgTree, so a second call that reused it
would be answered from the first's memo. `--tools-only`'s value carries the
call id for that reason as much as for the check.

Or the step declares it: given `--tool` and `--arguments` beside
`--tools-only`, it appends that message itself and then runs the call, which
is what `caos mcp` does. The declaration's message id is `declared-call-<call
id>`, and a transcript entry's file name carries its message id, so the step
learns whether the call is already declared (a retry), which entry declares
it, and which entries are not the prompt, from the NAMES in the transcript
directory. It reads back only as far as the newest prompt, skipping the
declarations by name, so a call costs the same however
many came before it. (`tests/llm-tools-only` counts the commands.) A harness
that declares for itself is free to use the same id.

The point is that there is exactly one implementation of `edit`. A harness
that reimplemented the tools client-side would give a model a second
description and a second behavior for every one of them, and `caos mcp` used
to. `tests/llm-tools-only` covers the mode, with an EMPTY stub fixture so a
run that reaches the model fails rather than passing.

## LLM API

Raw `POST /v1/messages` (no SDK — none exists for Rust, and the Agent SDK's
job is owning the loop, which caos owns here). `minreq` with `https-rustls`
(matches the source tree's pure-Rust static-musl constraints) + `serde_json`.
One blocking POST per step; no streaming (progress granularity is the step
commit). Hand-rolled retry on 429/5xx honoring `retry-after`. Top-level
`cache_control: {"type": "ephemeral"}` on every request — each step replays
an identical prefix, so steps after the first read the prompt cache.

Secrets: a turn's requests present the user's SecretReaderKeys and the
session (SPEC.md, "Secrets"). `std/model-http`, the model worker `llm-step`
runs, reads `anthropic-api-key` from `/secret/anthropic-api-key`; the value
never enters its args or CAS, and the step never holds it. The server
grants it where evaluation reaches a granted image, marks that image with
`secret-hash` for its per-secret cache identity, and injects it into tool
sub-runs built from granted images.

## Progress

The step chain grows in real time. The step worker pushes
`refs/caos/conversations/<name>/from-agent` (next to the session head, so a session's refs sit together) to the server's existing smart-HTTP
transport after each step (when a `session` arg names one); the client
watches a turn by polling `git fetch` on that ref. No new progress API, no
enabling change: the server sets `http.receivepack=true` on its repo at
startup (`main.rs`), so push over smart-HTTP already works. (A stale comment
in `git.rs` says otherwise.) The worker image carries no `git`, so llm-step
speaks the minimal receive-pack dialect itself (`progress.rs`): read the old
value from the ref advertisement, send one update command plus the constant
*empty* packfile — every object the ref needs already reached the server via
`/object` as the worker built it. The push is best-effort: a failure warns
and the turn continues (observability, not correctness).

The ref is also what makes step commits *discoverable at all*: until the
turn completes, steps are unreferenced objects known only by hash. And it
doubles as crash insurance — if a turn run fails past retries (e.g. API
errors), the minted steps are orphaned but still reachable via the progress
ref; a retry restarts from the human commit today, but the ref head is a
valid session state a future resume could start from.

**In-round status** (finer than the step): the API call is the one slow,
silent part of a turn — a toolless turn mints no step until it's over, and a
rate-limited round sleeps invisibly. So the worker also force-updates
`refs/caos/conversations/<name>/status` around each API attempt with a blob
`"<human hash>\n<text>"` — `calling <model>…`, `<why> — retrying in Ns
(attempt M/4)`, `<model> answered in X.Xs` — over the same hand-rolled push
(the blob goes up via `/object` first). The first line scopes the status to
its turn, so a client can ignore a previous turn's leftover. The client polls
it in the same 2s loop and prints changes to *stderr* (transient meta, not
session content). Same best-effort contract as the progress ref.

## Client

### Current surface inventory

Two verbs and a full-screen client over one turn engine (implemented —
`crates/caos-cli/src/lib.rs`, tested end-to-end against the stub in
`tests/chat-offline` for `chat` and `talk`, and the `tests/chat-tools*`
suites for the tool set).

All three name the workers they run — `--llm-step:@=<path>` and, where titles
are generated, `--llm-call:@=<path>` — as ordinary image args, resolved by
`eval_cli_image_arg`. There is no default: which path holds caos' entry
points is the caller's tree's business, not this client's (`design/chat.md`,
"Host and launcher inputs").

- **`caos talk [<prompt>]`** — the everyday surface. The positional argument
  is the prompt; the session is the repo's most recently advanced one
  (`refs/caos/v2/conversations/*` by committer date), `-c <name>` picks one, and
  `--new` mints a fresh auto-named `talk-<n>`. The chosen session is
  announced on stderr. With no prompt on a terminal it loops — one turn per
  line, ctrl-d ends, a failed turn is reported and the loop continues (the
  ref didn't advance, so the next line retries from the same head); with
  piped stdin the whole of it is one prompt.
- **`caos-cli chat <name> [-m <message>]`** — the explicit, scriptable
  one-turn form (message from `-m` or stdin).
- **`caos tui [--new | --from <turn>]`** — a Ratatui/Crossterm client in its
  own crate. It consumes structured `TurnEvent`s from the same engine,
  reconstructs durable history from server-indexed session refs, and
  presents independent virtual sessions in a left sidebar. A stable
  session ID addresses `refs/caos/v2/conversations/<id>/head`; its mutable
  title lives at the sibling `title` ref. Per-user active and archived membership
  lives under `refs/caos/v2/users/<user-key>/conversations/{active,archived}/`,
  where `<user-key>` is `u-` plus lowercase hex of the normalized username's
  UTF-8 bytes and each final `<session-key>` is `c-` plus lowercase hex of
  the session ID's UTF-8 bytes. Usernames are limited to 126 UTF-8 bytes;
  session IDs are limited to 124, leaving room for the encoded terminal
  component's Git `.lock` suffix. Keeping the ID in one reversible component
  avoids Git ref file/directory collisions for IDs containing `/`.
  `--username` defaults to `$USER`; shared container accounts such as `root`
  must pass a personal value until persisted identity is implemented.
  `Ctrl+W` atomically archives for that user
  without changing HEAD or another user's state; `--list-archived` and
  `--unarchive` recover old sessions. Every session retains its own
  transcript, prompt, activity, diff, and running worker thread, so turns can
  advance concurrently while the user switches between them. Live status and
  tool activity sit in a collapsible strip above the multiline prompt; each
  activity carries its durable step hash, while completed transcript turns show
  the clean hashes accepted by `--from` and the in-session `/from <turn>`
  command. Chat and diff scrolling count wrapped visual rows and accept both
  page keys and the mouse wheel. `Ctrl+Y` temporarily releases mouse capture
  and freezes redraws for native terminal text selection. `/checkout <gitlink>
  [directory]` checks out the named code commit as a detached HEAD in a clean
  local checkout. `Ctrl+H` opens the keyboard and slash-command reference.
  The agent publishes PRs itself (agent-github.md, "PRs"); the client has no
  publish command. Merely opening, running, switching, or publishing
  sessions never mutates the checkout. `/load` imports a
  `remote/caos/<session>` branch or
  GitHub PR back into the canonical server-side session. Imports preserve
  the ID and event spine, allow only first-parent advancement, and reject
  divergent ID collisions. Progress remains one completed API round at a time,
  and a running turn is not cancelable until the server/runner protocol grows
  cancellation.

### Superseded protocol detail

The remainder of this section describes the historical protocol named in the
document banner, not the current chat implementation.

A turn creates the human commit → requests the run → hangs, printing progress
from the ref → on completion advances `refs/caos/conversations/<name>/from-user` (in
the *local* repo) and prints the response text and short hash. Session
identity is that ref — the only mutable thing, owned by the client. Shared
flags: `--base <revspec>` (a new session's base commit, default `HEAD` —
refused if its tree carries a top-level `.caos`), `--system <text>` /
`--system-file <path>` (default: a short coding-agent prompt), `--model`,
`--base-url`, and `--log` (print the session so far — the first-parent
walk — and run nothing). The API key comes only from `$ANTHROPIC_API_KEY`
(checked before anything is minted).

The workers are resolved from the SOURCE_TREE, which declares them in its own
`DEPS` (`./std/llm-step llm-step`); the root `.caos-expr` expands that into a
`DEEP-DEPS/` mount and the client descends it (design/caos-expr.md). Each
resolves to a `curry(runner, bin=<static binary>)` node, so the per-turn state
(key, system, model…) is curried onto the llm-step curry and layers flatten.

The tools a turn drives — bash-tool, rgrep, bash, merge — are NOT named by the
caller. They are llm-step's dependencies, so `std/llm-step/DEPS` declares them
and its `.caos-expr` binds them: resolving llm-step yields a step that already
knows its tools. A caller says what the TURN is.

`llm-call` is the smaller sibling of `llm-step`: it accepts a system prompt
and messages array and returns response text as a blob, with no tools, commits,
or refs. It links the HTTP/retry library (`std/llm-client`) directly.

**The model is a worker.** `llm-step` does not call the API: for every round
it runs a request that takes the request body as `message` (and a `request-id`,
the head the reply will be appended to) and returns the API's response JSON,
with itself as the callback. That request is the `model-request` its caller
binds: `std/model-http` with a model curried on (`std/model-api-anthropic-*`
are ready ones, and the client makes one from `--model` and `--base-url`),
`std/model-anthropic` or `std/model-openai` for a subscription, or in a test
`std/model-scripted`. The step binds no model of its own and takes no `--model`
or `--base-url`. A `model-request` carries the model's name as its own `model`
argument, whether a caller curried it on or the worker's expression binds it,
and the step reads it there for the request body and the transcript. The step
adds its session as the request's `affinity`. `std/model-http`
links the same library, owns the retry and the `max_tokens` continuation, and
is the only image of a session granted the model key. A round therefore costs
a dispatch and a second leg of the step, which is why both are resident
(design/daemons.md): the step and its model worker are each one process per
session, keyed by the session's id as `affinity`, so a round starts no
container after the first.

Implementation notes (what the workers assume): the human commit is an
ordinary git commit (any author *except* `caos-agent` — enforced) whose
message is the user's text, first parent the previous turn (or the base),
tree the parent's tree (human turns are text-only for now); the run is
`llm-step` with `--head:commit=<that commit>` plus the curried config above
(the `:commit=` machinery pushes the commit's closure). While the run blocks
— on its own thread; `/run` returns `commit <hash>` directly — the client
polls the progress ref every 2s (`ls-remote` for the tip, the `/object` API
for the step commits, so nothing mid-turn lands in the local repo) and prints
each new step's text blocks and `$ <cmd>` tool-call lines; a chain that roots
at some other human commit is a stale ref and prints nothing. On success the
turn commit is fetched (bringing the whole step chain — it's tree-reachable;
negotiated with the human commit as the sole tip, so the pack is this turn's
new objects — a no-negotiation fetch re-downloads the base's entire history
every turn, ~10s of index-pack CPU on a large repo, while a full multi-ref
negotiation can go multi-round, which the smart-HTTP delegate has been seen
to break on) and the ref advances; on failure the error prints and the ref
is untouched —
the human commit is harmlessly orphaned. `tests/chat-online` runs one tiny real-API
turn as part of the regular suite (self-skipped unless `ANTHROPIC_API_KEY` is
set — the only check the scripted stub can't make).

## Caching / retry semantics

LLM steps are nondeterministic and effectively never cache-hit (unique
prompt+tree, plus commit timestamps). This is accepted: retry = new commit
with a new timestamp, no salt machinery needed. Determinism-based requeue
(deadline_ms) can double-call the API; first-post-wins keeps it correct and
the cost is accepted for the prototype. A step is one API round, so per-job
deadlines are comfortable; the top-level pending timeout
(`CAOS_PENDING_TIMEOUT_SECS`) must be generous for whole-turn runs.

## Build order

1. **run-then** — single-valued map-then: continuation `{in, map?, run?,
   then?}` (map/run mutually exclusive); `run(--in)` → R; `then(--in,
   --result=R)`; no then → R. **Done** (`tests/run-then`).
2. **First-class commits** — `commit` storage kind, `commit <hash>` result
   kind (gitlink tree entries), opt-in unpeeled commit args, worker helpers
   to read/write commits. **Done** (`tests/commit`).
3. bash tool worker. **Done** (`crates/worker-bash-tool`,
   `tests/bash-tool`).
4. llm-step worker (API call, step commits, run-then chaining, turn merge,
   progress ref push). **Done** (`crates/worker-llm-step`,
   `tests/llm-step` and the focused `tests/llm-{async,subagent,interrupt}`
   suites — end-to-end against a scripted stub API).
5. `caos-cli chat` (human commits, session ref, progress printing).
   **Done** (`crates/caos-cli/src/lib.rs`, `tests/chat-offline` and its
   `tests/chat-tools*` siblings; real-API turn: `tests/chat-online`).
6. `caos talk` + std-published worker curries — prompt-first surface, sticky
   session, interactive loop; `std/bash-tool` and `std/llm-step`
   published by build-builtins.sh so a turn needs nothing built or committed
   locally. **Done** (same files; `tests/chat-online` is the UX spec).
7. Structured client events + `caos tui` — presentation-independent turn
   events, durable history/diff readers, multiline composer, task switching,
   live activity, source tree review, and confirmed clean-checkout apply. **Done**
   (`crates/caos-cli/src/bin/tui`; unit tests plus the existing chat integration suite).
8. **Talk while thinking** — interjections as a second commit branch that the
   turn merge reconciles: steer a running turn at round boundaries via a
   client→worker `-inject` ref, mirror of the progress ref. **Design**
   (historical `talk-while-thinking.md`, since removed).
