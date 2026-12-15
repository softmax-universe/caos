# Client-owned session refs

**Status:** implemented.

## Motivation

Session history is Git history. A session client or worker can read,
create, and compare-and-swap that history with ordinary Git operations, so the
CAOS server should not understand session ref names, event shapes, or
append-only policy. The server's job is to execute content-addressed work and
serve a Git repository; session coordination belongs to the clients that
define the protocol.

Before this cleanup, that boundary was blurred in three ways:

1. `llm-step`, `run-and-update-ref`, and the host chat client call CAOS-specific
   `/ref/read`, `/ref/append`, and `/ref/transaction` endpoints.
2. The server installs a session-aware pre-receive hook and repairs
   session heads with special append-only semantics.
3. Async session reconciliation discovers a task result indirectly through
   the server-owned `refs/caos/res/<request>` pin.

The cleanup moved all three responsibilities out of the server. We explicitly
accept that a buggy or malicious worker with repository access can rewrite
session refs; the server provides transport, not policy.

## Target boundary

The server retains only generic facilities:

- Git smart HTTP upload-pack and receive-pack.
- Object/CAS transport used by ordinary CAOS computation.
- Generic top-level request result pinning under `refs/caos/res/*`, which keeps
  successful results reachable and predates sessions.
- Generic repository repair based on recoverable Git reachability and reflogs.

Session clients and workers own:

- exact session-ref reads with `git fetch`;
- optimistic single-ref updates with `git push --force-with-lease`;
- multi-ref creation and membership changes with `git push --atomic` plus one
  lease per ref;
- event validation, append/retry policy, and conflict interpretation;
- carrying the completed result hash in terminal async events.

No session path queries `refs/caos/res/*`. Those refs remain an
implementation detail of generic request execution rather than a session
result API.

## Runtime shape

Git is opt-in. The existing shared, seeded `runner` image remains unchanged for
ordinary Rust workers. A separate literal-flake `git-runtime` contains
`gitMinimal` and no worker; the ordinary flake-builder builds it lazily, so it
does not widen the irreducible seeded core. A std entry that needs git asks
`rustc` for its binary alone (`--output=binary`) and bakes it onto that image
with `std/image-with-worker`:

- `llm-step`
- `run-and-update-ref`
- the history tools (`log`, `show`, `diff`)

(It was first `git-runner`, an interpreter image that ran the binary its caller
bound as `worker1`, selected with rustc's `--output-runner`; both are gone.)

The Rust binaries invoke `git` directly. Small process and repository helpers
may live in `worker-common`; they are library code and do not add Git to any
image. Selecting `git-runtime` is explicit in each consumer's `.caos-expr`, so it
is visible in the ArgTree and therefore in the computation key.

## Session Git protocol

Each worker creates a throwaway local repository and points its `origin` at
`CAOS_SERVER_URL`.

- Read one ref by fetching that exact source ref into `FETCH_HEAD`. Protocol v2
  communicates the exact prefix to upload-pack; shallow, tree-filtered fetches
  avoid downloading the session source tree or its history.
- Store event objects through the ordinary content-addressed object API, then
  fetch the candidate object into the scratch Git repository so it can serve as
  a push refspec source without downloading its source tree closure.
- Append with `git push --force-with-lease=<ref>:<observed> <new>:<ref>`.
- Create or modify several refs as one operation with `git push --atomic`, one
  explicit lease per ref, and one refspec per update.
- After an ambiguous push failure, fetch the ref again. Treat the operation as
  successful if the desired object is visible, as a lost race if the head
  changed, and as an infrastructure failure if the observed head is unchanged.

The server does not enforce first-parent ancestry, source-tree-tree continuity,
or session namespaces. The clients enforce those invariants when they
WRITE: each transition is checked by `apply` before it is pushed. A reader
trusts the history it fetches and does not re-validate it (SPEC, "A
session's history is trusted").

## Async result ownership

Before this cleanup, an async terminal event recorded only:

```json
{"async":{"task":"<request>","status":"complete"}}
```

and `llm-step` later queried the request's result ref. A terminal event now
records the result it announces:

```json
{"async":{"task":"<request>","status":"complete","result":"<object>"}}
```

`failed` events carry the hash of the small failure result tree produced by
`run-and-update-ref`. `pending` events carry no result. A terminal event is
published only after its result object exists, making the session log
self-contained for reconciliation. Compatibility with terminal events that lack
`result` is intentionally not retained.

Generic execution continues to pin the same result under
`refs/caos/res/<request>` for durability and Git negotiation. Sessions do
not read that ref and do not depend on its naming or timing.

## Delivery stack

1. **Opt-in Git runtime — landed.** The flake-built `git-runner` is bound only
   from `llm-step` and `run-and-update-ref`; shared Git command helpers do not
   add Git to the ordinary runner image.
2. **Client-owned session operations — landed.** Production session
   ref operations use Git fetch/push, and terminal async events carry result
   hashes.
3. **Remove server specialization — landed.** The specialized ref API,
   session pre-receive validator and installed hook, and append-only repair
   classification are gone. Generic Git transport, result pinning, and crash
   repair remain.

The server upgrade removes a hook previously installed by CAOS before the
validator disappears. That cleanup is narrowly scoped to the hook file owned by
CAOS; administrator-owned hooks are left untouched.

## Completion criteria

- No production client or worker calls `/ref/read`, `/ref/append`, or
  `/ref/transaction`.
- No session path reads `refs/caos/res/*`.
- Only `llm-step` and `run-and-update-ref` execute in `git-runner`; the ordinary
  shared runner does not contain Git.
- The server exposes no `/ref/*` routes and contains no session-aware hook,
  ref validation, or repair policy.
- Concurrent appends still resolve through explicit leases and retries, and
  multi-ref updates remain atomic.
- The source tree test suite, flake source lint, and relevant Nix builds pass for
  each layer.
