# caos

Caos is a Content-Addressable Operating System. It's functional programming with git as the values and docker as the
functions, cached by redis

# How to use

- In the instructions below, `$FOO` can be used literally if you have set an env var. `<FOO>` needs to be expanded by you when entering the text
- `CAOS_SERVER` is a secret ticket that grants access to your caos server. If you work at softmax, get it with:
  ```
    AWS_PROFILE=softmax aws secretsmanager get-secret-value \
      --region us-east-1 --secret-id caos/prod-iroh-ticket \
      --query SecretString --output text
  ```
- `CAOS_SECRETS_DIR` is the directory on your computer where you keep caos secrets
- On your computer, make some secrets:
  - `mkdir $CAOS_SECRETS_DIR` and then cd there
  - `nix run github:softmax-universe/caos#caos-cli -- secrets-init --dir=$CAOS_SECRETS_DIR`
  - Github:
    - If you need to make a github token
        - Go to https://github.com/settings/personal-access-tokens
        - Make a new fine-grained token
        - Give it access to content, PRs
        - Set to read+write
    - Put this into `$CAOS_SECRETS_DIR/github-token`, using your real github token as the value:
      ```
      value=<token>
      reader:@@=git+https://github.com/softmax-universe/caos?ref=refs/heads/main&dir=std/github
      ```
      The first reader lets `llm-step` fetch a session's content from a private
      repository; the second lets `caos-std/github` use the token, and through
      it `import-source`, `publish-source`, `ci-status` and the stack tools.
      Without the second, those answer `401` ("No github-token secret is
      granted to std/github").
  - If you have a softmax token, do the same as above but:
    - Name the file `softmax-token`
    - Set the reader to `reader:@@=git+https://github.com/softmax-universe/caos-softmax?ref=refs/heads/main&dir=tools/gota`
  - `nix run github:softmax-universe/caos#caos-cli -- secrets-push --dir=. --server=$CAOS_SERVER`. This prints your `SECRET_READERS_KEY`
- For Claude Code:
  - Go go https://claude.ai/code. Click New
  - At the bottom, click Default > Cloud > Add Cloud env... and fill in the form:
    - Name: Caos
    - Network: Full
    - Setup script:
      ```
        echo last modified on 2026-10-01T1455PT
        B=https://raw.githubusercontent.com/softmax-universe/caos/main
        curl -fsSL "$B/integrations/claude-code/cloud/bootstrap.go" -o /tmp/caos-bootstrap.go
        go run /tmp/caos-bootstrap.go --base="$B" \
          --server=<CAOS_SERVER> --secret-readers=<SECRET_READERS_KEY>
      ```
  - From the repo picker (next to the env picker), choose `softmax-universe/caos-session`
- For Hermes:
  - Run the hermes/caos gateway (`--help` lists its flags):
    ```
    nix run .#hermes-gateway -- --server=$CAOS_SERVER \
      --secret-readers=<SECRET_READERS_KEY>
    ```
  - Settings (gear icon in the top right of the window, or control/command-comma) > Gateways > Saved connections
    - Add Connection
    - Name: Caos
    - Url: Enter the url from `nix run .#hermes-gateway` above (iroh or direct)
    - Session token: `caos`
    - Save connection
    - Click 'Test' and check that your connection is ok
  - Start a new session
    - Pick Caos > Default from the gateway picker at the bottom of the window
    - Pick a model. It defaults to no model and then gives errors
    - Enter a prompt (below)
- Type a prompt
  - `Import <name of repo>`
  - `Add a joke to the top of <repo's README.md>`
  - `Make a PR for this`

# Why?

## Security

Every package in your supply chain, and your agent, runs with full access to your computer (by default) and the auth tokens that allow you to interact with github and many other services

Caos runs all of these pieces in separate containers, with just the permissions that they need

## Performance

Today, when you or an agent make a change, you clone the repo or make a new worktree, then edit a file. You build and test everything. Unless you use bazel, it doesn't matter that the CI server has built and tested most of this already. You do it again, unless (maybe) you have a cache from a different worktree. When you push your code, the CI server checks it all out and builds and tests it all again. Or it copies a large cache file, that often isn't quite the right version, and still builds and tests more than you needed

Caos breaks building and testing into small pieces and caches the results. When you build and test, we never materialize the whole tree

## Location independence

Today, most people run most of their agent workloads on their local machine for convenience. When the work no longer fits, they buy a desktop and try to interact with it over tmux. If the work grows further, they have to split it up between cloud instances. If an agent wants to spin up subagents on other computers, it gets even more annoying

Caos runs well-defined binaries with well-defined inputs and well-defined environments. The work can move seamlessly between computers

# What

* Your code is already in git. You already know docker
* Caos provides the glue to use git as a distributed file system and docker containers as functions. We cache the results in redis
* Workers (containers) receive their inputs as git objects, and lazily load only as much as they need. They stage their results into git. None of this is committed or clogs your main git repo
* Workers can call other workers. They can also define other workers in their git return values (similar to functional programming)
* Once we've run a worker with an input, we cache the mapping to the output value and reuse it for future requests


| Crate | Binaries / image | What it is |
|---|---|---|
| `caos` | `caos` | Generic object, ArgTree, transport, and worker-side client machinery. The binary is baked setuid into worker images at `/bin/caos`. |
| `caos-cli` | `caos-cli` | User-facing generic commands plus the session protocol, line client, and TUI. Also installed as plain `caos` on the host. See [clients](#the-two-clients). |
| `caos-world` | — | The build's world tag, shared by the three crates that speak the server protocol (`caos`, `server`, `runnerd`) so they cannot disagree about their world. |
| `server` | `caos-server` | One daemon: object storage, compute, and a git smart-HTTP transport, over its own repo. See [server](#server). |
| `runnerd` | `caos-runnerd` | The generic host agent: long-polls the server for jobs and runs worker containers. The server itself runs nothing. See `design/runner-protocol.md`. |
| `worker-common` | — | Shared library for the Rust workers. |
| `worker-runner` | — (`caos-core/runner`'s `/worker`) | The in-image runner trampoline: receives a compiled worker binary as its `worker1` arg and execs it, so every compiled worker rides one shared image as `curry(caos-core/runner, worker1=<binary>)`. |
| `worker-rustc` | — (run as `curry(runner, worker1)`) | Builds a worker from Rust source. See [workers](#workers). |
| `worker-bash-tool`, `worker-llm-call`, `worker-llm-step`, `worker-rgrep` | — (run as `curry(runner, worker1)`) | The agent harness: bounded bash, stateless LLM calls, durable LLM turns, and recursive grep. See `design/chat.md` for the current chat protocol and `design/agent-harness.md` for its historical rationale. |
| `worker-cargo` | — (`std/cargo`'s `/worker`) | Whole-workspace `cargo check/build/test` as `std/cargo` (pinned toolchain + pre-compiled deps + this binary as `/worker`; its image is host-built and streamed like the runner, `caos-worker-cargo-docker` — see `std/cargo/` and `design/cargo-workers.md`) — the agent's `caos-build`/`caos-test` tools. |
| `llm-stub` | — | Scripted `POST /v1/messages` stand-in for the LLM worker tests. |

## Prerequisites

- [Nix](https://nixos.org/download) with flakes enabled.
- Docker, to load and run the images.

No Rust toolchain is needed system-wide; the flake pins it.

## Layout

| Path | Purpose |
|---|---|
| `flake.nix` | Dev shell, binary packages, and Docker images — all from one pinned toolchain |
| `rust/rust-toolchain.toml` | Pins the compiler (`stable` + clippy/rustfmt/rust-src) and the static `musl` target |
| `rust/Cargo.toml` | Workspace root (members + shared release profile) |
| `rust/crates/caos/` | Generic CAOS client library and worker-side `caos` binary |
| `rust/crates/caos-cli/` | Session protocol plus the user-facing `caos-cli` line client and TUI |
| `rust/crates/server/` | The `server` crate → `caos-server` |
| `rust/crates/worker-*/` | The worker crates |
| `stack/` | The one bring-up: `bootstrap` (store + `nix build`), `serve` (daemons, the nix primitive's image), `build-builtins.sh` (streams that image) |
| `tests/` | The integration suites (the `caos-build`/`caos-test`/`caos-test-result` tools now live under `std/`, offered by the agent harness) |

## Development

Enter a shell with the pinned `rustc`, `cargo`, `clippy`, `rustfmt`, plus
`rust-analyzer` and `cargo-watch`:

```bash
nix develop
```

Inside it, use Cargo as normal from `rust/` — everything cargo compiles lives
under that one directory, which is what lets a package DECLARE the workspace as
a dependency (`../../rust rust` in a `DEPS`) rather than be handed the repo.
`nix flake check` runs clippy, rustfmt and the doc build.

**Tests run through caos, not through nix**: `caos-cli run-tool caos-test` (see
[local testing](#local-testing)) runs the unit tests and every integration
suite. That is the only place the unit tests can pass — several spawn `git`,
which the cargo worker's PATH carries and a nix builder's does not — so it is
the signal to trust before committing.

Consider adding a fresh full-suite run as a personal pre-push hook, excluding
caos's own internal pushes:

```bash
if [ "${1:-}" != caos ]; then
  time result/bin/caos-cli run-tool caos-test --test-salt=$(date +%s)
fi
```

Check the elapsed time too: a passing suite can still reveal a test timing
regression. Use the same `--test-salt` command on main and your branch, on the
same machine, and compare runs with similar cache warmth.

> Nix flakes only see files **tracked by git** (uncommitted edits to tracked
> files are included, but new files are not). After adding a new source file,
> `git add` it before building.

## Building

```bash
nix build .#caos              # generic client library + worker-side binary
nix build .#caos-cli            # user-facing caos-cli binary
nix build .#server            # ./result/bin/server
```

Binaries are statically linked against `musl` — no shared-library dependencies.

Docker images (crates are unprefixed; images carry a `caos-` prefix):

```bash
nix build .#caos-worker-flake-builder-docker   # image tarball at ./result

docker load < result
```

**The stack itself is one image** (`design/one-stack-image.md`): redis, the
registry, the server and runnerd run as a process group inside a single
container, started by `caosd serve`. `caosd up` runs that image; the test suite
runs the same image in the `test` world, so the suite exercises the stack the
host actually runs rather than an approximation of it.

Only a few images are nix-built here: the `flake-builder`
(`caos-worker-flake-builder-docker`), the shared `runner`
(`caos-worker-runner-docker`) and the `cargo` worker
(`caos-worker-cargo-docker`) — each host-built and streamed. Every other std
worker is a flake-built worker image (`std/bash` — a complete flake
in `std/`, imaged on demand by the flake-builder), a compiled worker baked onto a flake image (`std/merge` on `std/git-runtime`, by `std/image-with-worker`) or a
`curry(caos-core/runner, worker1=<binary>)` over the runner —
see `design/flake-images.md`.

> On macOS, see [Building on macOS](BUILDING_ON_MACOS.md).

## The big picture

- A **server** holds the canonical CAS and runs compute. It exposes three faces
  over one URL: an HTTP object API (`/object`), an HTTP compute trigger
  (`/run`), and a **git smart-HTTP transport** over its own repo.
- A **worker** is a container run by a **runner** (`caos-runnerd`, the generic
  host agent — the server itself runs nothing; see
  `design/runner-protocol.md`). It reaches the server over HTTP, reading inputs
  from and writing results to a per-job `/cas` directory through the setuid
  `caos` binary, and may stay warm to take further jobs for its image.
- A **user** drives it all with `caos-cli` from inside a git working tree that
  has the server configured as a remote named `caos`. Objects are built locally
  and exchanged with the server by **negotiated git push/fetch**, so passing a
  large, mostly-unchanged tree only transfers the delta.

Everything — an input file, a worker image, a result — is a git object named by
its hash, so identical work is deduplicated and memoized.

## server

One daemon (`crates/server`), image `caos-server`, serving everything over a
single URL. It backs onto a git repository it **owns** (mounted at `/git`); in
dev, `caosd up` creates a dedicated bare repo for it under `CAOS_DATA` (see
[local testing](#local-testing)).

It serves requests **concurrently — one thread per request** — so a worker can
fetch objects while its own `/run` is in flight, and several top-level runs can
proceed at once. Ordinary dependent sub-computations use a **map-then
continuation**: the worker records the continuation as its result and finishes
its job before the server resolves it (see [compute](#compute)). `sub-run` is
the deliberate exception: it starts detached work from a worker and returns the
request hash immediately. The server recovers the launching job's run stack and
secret store from its job nonce; neither is sent back into the worker.
Capacity lives runner-side: the set of hanging `/runner/poll`s *is* the pool.

| Request | Behavior |
|---|---|
| `GET /object/<hash>` | Return the serialized object (`<type> <size>\0<content>`, the bytes git hashes). `400` if malformed, `404` if absent. |
| `POST /object/` | Store the serialized object in the body, return its git hash. Content-addressed, so idempotent. |
| `GET /run?req=<argTreeHash>` | Run the ArgTree `<argTreeHash>` (`req` is the query param's historical name; its value is the ArgTree hash) and return `"<type> <hash>"` (the fully-resolved result). See [compute](#compute). |
| `POST /sub-run` | Start one exact request without waiting, inheriting the in-flight launching job's server-side run context. |
| `GET /status/<argTreeHash>[?all=1]` | The work currently running under an ArgTree, as a JSON tree — or, with `all=1`, what happened. `null` when there is nothing to show. See [tracing](#tracing). |
| `POST /runner/poll` | A runner's hanging request for work, carrying its required args (name → oid). Answered with a job, `idle` (TTL expired), or `exit` (eviction). See `design/runner-protocol.md`. |
| `POST /runner/result` | A runner posting a job's outcome, keyed by (req, nonce) — first post per nonce wins. |
| `GET /info/refs?service=…`, `POST /git-upload-pack`, `POST /git-receive-pack` | Git smart-HTTP, delegated to `git http-backend` — this is the `caos` remote clients push to and fetch from. |

The git transport is what makes the server a `caos` remote: `git http-backend`
runs `upload-pack`/`receive-pack` over the same `/git` repo. CAOS installs no
ref-policy hooks: clients own any naming, ancestry, and update discipline above
ordinary Git's atomic ref operations. The dedicated repo is created with
`http.receivepack=true` (to accept pushes) and
`uploadpack.allowAnySHA1InWant=true` (so a client can `git fetch` a result by
its bare hash; `/object` itself never needs that flag).

Environment overrides: `SERVER_ADDR` (`0.0.0.0:80`), `CAOS_GIT_DIR` (`/git`),
`CAOS_REGISTRY_PUSH_URL` (`http://caos-registry:5000`),
`CAOS_REGISTRY_PULL_HOST` (`localhost:5000`), `CAOS_REDIS_ADDR`
(`caos-redis:6379`), `CAOS_RUNNER_TOKEN` (unset = runner auth disabled).
Worker-running knobs (network, docker binary, slots) live on `caos-runnerd`.

A plain `caos-runnerd` (no `CAOS_RUNNER_REQUIRE`) runs whatever it is asked
to that does not name a runner, and mounts none of its host's persistent
volumes into any worker, so it can run on any machine that reaches the server.
Jobs that need a warm nix store carry `--required-nix=true`: dev/test-stack
(persistent volumes, plus the server's redis and registry) and every
flake-builder build (the registry, by name; std/flake-builder curries the arg
onto its image). Only a nix runner — a runnerd started with
`CAOS_RUNNER_REQUIRE=required-nix=true` — runs them, and it is the only kind of
runner that grants volumes. A dev stack's `stack/serve` starts both kinds and
splits `CAOS_RUNNER_SLOTS` between them, half each by default
(`CAOS_STACK_NIX_SLOTS` sets the nix runner's share; give it all of them
and there is no plain runner). Production runs the nix runner on a machine of
its own, `nix-prod` (prod/README.md).

### Compute

A run **request** is a **WorkRequest**: an **ArgTree** to run, plus runtime
context (an ancestor stack for cycle detection) that is
NOT part of the cache key. The ArgTree is itself a content-addressed git object,
whose hash, `argTreeHash`, *is* the cache key and the rendezvous id — with
nothing keyed alongside it. The worker image rides *inside* the ArgTree, under a
reserved `base` entry — as do the standard library `std` (a reserved `std`
entry naming the std tree) and the cache-busting `salt` (a reserved `salt`
entry) — so a computation is identified entirely by its args (an executor can
match on the worker alongside the rest, and a worker, seeing its args at
`/cas/args`, can read its own image to call itself). `GET /run?req=<argTreeHash>`
(`req` is the query param's historical name; its value is the ArgTree hash):

1. **read** the ArgTree, whose `base` entry is the worker ref, `std` names the
   standard library, and `salt` is the cache-buster;
2. **cache** lookup in Redis keyed on `argTreeHash` — a hit returns the cached
   `"<type> <hash>"` and skips everything below;
3. **cycle check** — the server threads the chain of in-progress `argTreeHash`es
   through its promise sub-runs (below); re-entering one on the stack has no
   fixpoint, so the run fails listing the cycle;
4. **join an in-flight request** — the first cold miss for an `argTreeHash` is
   the owner; concurrent arrivals wait for its exact outcome. An arrival runs
   independently only when waiting would close a cross-thread dependency cycle,
   allowing the ordinary stack check to report that cycle instead of deadlocking;
5. **resolve the image** — a digest-pinned `docker://<name>@sha256:<digest>` is
   used directly; one of our git images is converted to a real image, pushed to
   the registry, and run by digest (see [git images](#git-images));
6. **dispatch to a runner** — the job is matched against the hanging
   `/runner/poll`s (a runner's required args are name → oid pairs the
   ArgTree's top level must equal; most specific match wins, so a warm runner
   already running this image beats the generic `caos-runnerd`, which starts a
   fresh container `/bin/caos runner --job=-` with the job's JSON on stdin);
7. the runner posts back either the result, `"<type> <hash>"`, or a
   **promise**, `"promise <hash>"`: a map-then continuation the worker recorded
   instead of a value (see
   [map-then](#map-then-sub-computations-without-blocking)). The worker has
   already moved on; the server **resolves** the promise — running `map` over
   the children in parallel, then `then` — through this same pipeline, so
   sub-runs are cached, cycle-checked, and may themselves promise;
8. **cache** the resolved result, and for an **external** run (one that arrived
   over HTTP) pin `refs/caos/res/<argTreeHash>` at it as a durability and Git
   negotiation anchor. Result refs are hidden from upload-pack/fetch
   advertisements but remain visible to receive-pack negotiation. They are not
   a result-query API; callers already receive the result hash. Sub-runs set no
   ref.

Results stay on the server. The caller gets back the hash and a type; it does
**not** receive the bytes unless it asks (see [result handling](#requests-and-results)).

### Map-then: sub-computations without blocking

A worker never blocks on another worker. Its `caos map-then` is a **tail call**: it
records a continuation `{in, map?, run?, then?}` — `in` a tree entry for the data
node, `map`/`run`/`then` blobs naming images (`map` and `run` mutually
exclusive) — as the worker's own result at
`/cas/out`, and the worker's job is done. The server then:

1. if `map` is given and `in` is a tree: runs `map --in=<child>` for **each
   child of `in`, in parallel** (a blob `in` is a leaf — no children), and
   assembles the results into a `children` tree under the original names; if
   `run` is given (`caos run-then`, the single-valued form): runs
   `run(--in=<in>)` once, yielding R;
2. produces the request's result: `then(--in=<in>[, --children=<children> |
   --result=<R>])` if `then` is given (the extra arg only when a `map`/`run`
   ran), else the `children` tree / R itself. With neither, `then(--in)` is a
   plain tail call.

Recursion ties the knot through `map`: a worker curries *its own image* — read
straight from `/cas/args/base`, the request's reserved entry — as the mapper,
so each child gets the same treatment, with no std lookup and for any git
image (a rustc-built worker as much as a builtin) — and each child may itself
promise. Because a worker either computes a value or *describes* the remaining
work, only server threads ever wait; a bounded runner pool always drains. See
`design/map-then.md` for the full argument.

### Caching

Results, converted images, and built layers are cached in Redis
(`caos:result:<argTreeHash>`, `caos:image:<git-hash>`, `caos:layer:<tree-hash>`).
A hit on the result key skips the container entirely (logged `cache hit …` vs
`cache miss …`). Redis is best-effort: if it's unreachable the server logs and
runs uncached. Cold misses are single-flighted in the server: identical
requests join one live owner, and image conversion and layer publication use
the same per-key pattern. A request runs independently only when the waits-for
graph proves that joining would form a cycle. Losing an owner fails and wakes
its waiters so a later arrival can become the new owner.

#### Run receipts

`GET /run` says, in response headers, what THIS invocation did. The body is
unchanged (`"<type> <hash>"`), so existing clients are unaffected.

| Header | Value |
|---|---|
| `X-Caos-Cache` | `miss` — this invocation executed the worker. `hit` — it did not: the result came from the cache, or it waited on an identical in-flight invocation that executed. |
| `X-Caos-Image` | The resolved worker image reference the result was produced on, e.g. `registry:5000/caos/<name>@sha256:…`. |

- **Per invocation, not per result.** The headers describe the call they are
  on. A result executed once and read ten times is `miss` once and `hit` nine
  times.
- **Single-flight.** When identical calls overlap, exactly one owns the run and
  reports `miss`; every call that parks on it reports `hit`, and receives the
  same result (and image reference when available). A call that re-reads the cache after
  claiming the flight and finds the result there also reports `hit`.
  The one exception is the cycle-breaking duplicate (design/map-then.md), which
  really does run the worker again and so reports `miss`.
- **Not cacheable / no-cache.** CAOS has no per-call "skip cache" switch: a call
  is re-run by changing its ArgTree (a new `salt`), and a result that must not
  be memoized (a `catch` that folded in a sub-run failure) is never stored.
  Both execute on every call, so both report `miss`. `hit` always means the
  worker did not run for this call.
- **Image.** The reference is the one the server resolves for the ArgTree's
  `base`: a git image is converted and pushed, giving a digest reference; a
  `docker://` base must already be digest-pinned (`name@sha256:…`; the server
  refuses a mutable tag with a 400) and is reported as given. CAOS does no
  tag-to-digest resolution; that is the caller's job. The internal `seeded*`
  rendezvous sentinels have no digest and are reported as written. The image is
  part of the cache key, so a `hit` reports the image that produced the cached
  result. Receipt reporting only reads the image conversion memo; it never
  converts an image or pushes to a registry. If that independently evictable
  memo is absent (or Redis is unavailable), `X-Caos-Image` is omitted, even
  though the result is still returned. Git images passed through by
  `CAOS_IMAGE_RESOLVE=none` likewise omit it: their raw git hash is not a
  resolved container digest. Pinned `docker://` bases need no memo.
  `X-Caos-Cache` is always present on success.
- **Errors** carry neither header. Promise sub-runs and `/eval/*` / `/wait`
  tickets report nothing; only a top-level `GET /run` does.

### Native Unforged identity

An `unforged@sha256:…` base (also accepted with a `docker://` prefix) is
**only a rendezvous sentinel**, never the hash of an executable. A native runner
advertises `worker_image: "native@sha256:<64 lowercase hex digits>"` on
`POST /runner/poll` and repeats that exact value on `/runner/result`. Unforged
computes it by hashing its running executable. Like other runner claims, this is
trusted runner-supplied provenance, not remote attestation; configure
`CAOS_RUNNER_TOKEN` outside a trusted single-tenant stack.

Before **any result-cache lookup or single-flight join**, CAOS selects a matching
known native identity and forms a new ArgTree with the digest in the reserved
`required-native-worker-image` blob. Caller-supplied values of this reserved arg
are replaced by discovery. This bound tree is the cache key and dispatch `req`;
the original base remains available in its `base` entry. The selected digest is
also the job's `image_ref`. Poll matching adds this capability from `worker_image`
server-side; a generic runner or a different binary cannot claim it. Native
affinity ownership is digest-scoped. A result missing or disagreeing with the
bound digest fails the flight and is not cached (HTTP 409 to the producer).

Advertisements are retained per required-argument set and digest. Selection is
most-specific required set first, then most recently advertised. Multiple
binaries may coexist; the latest matching advertisement wins, so deployments
wanting one stable identity should keep only that binary polling. Each poll
renews its identity for `max(ttl_ms, 30000)` milliseconds, and a matching in-flight
job keeps its capability scope live while busy. Its result renews that scope for
at least 30 seconds. An unknown poll does not erase another worker's identity.
Expired advertisements are not eligible. With **no known matching identity**,
`/run` and `/resolve-image?image=<sentinel>` return 503, even if an old sentinel
cache entry exists: there is no sentinel fallback. Resolve-image checks base-only
requirements; `/run` uses the complete request for capability selection.

Cold and warm `X-Caos-Image` headers always report the **bound native executable
digest**, not the sentinel or a later advertisement. A binary change makes a
different bound tree and cannot reuse the former binary's result. Identical
concurrent calls binding the same digest share the existing server single-flight:
one executed `miss`, the others `hit`. Flights and caches are separate for
different digests. Promise handlers bind their own identity; the parent's native
identity is not inherited by a Docker/Git handler. Docker/Git receipts are
unchanged. Native identity discovery is in-process; after a server restart workers
must advertise again before native requests can be served.

A native runner that takes a job with an `affinity` holds a **lease** on that key,
as a container's runner does, and has to renew it with `POST /runner/lease` from
the moment it gets the job. There is no longer first lease for it, since the
process that polled is already running: without a renewal within
`CAOS_LEASE_SECS` (15 s) the job in flight fails and the key goes to another
runner. The failure is not cached, so the caller can retry
(`design/runner-protocol.md`).

### Git images

A non-`docker://` image is the git hash of an image in **git-docker form** — a
tree of `config.json` plus one `layer<NN>` subtree per layer (the layer's
extracted filesystem). The server converts it to a real image:

- each `layer<NN>` tree is materialized and tarred (uncompressed, GNU format,
  zeroed owners/mtimes, sorted) — `digest = sha256(tar)`;
- `config.json`'s `rootfs.diff_ids` are **generated** from those layer hashes
  (uncompressed ⇒ a layer's digest *is* its diff_id), so the producer needn't
  supply diff_ids and per-entry perms/ownership ride in `.caosmeta` sidecars;
- an OCI manifest is pushed by digest.

Deterministic, so it's Redis-cached by git hash. The registry is reached two
ways for one instance: the server pushes by name on the docker network
(`CAOS_REGISTRY_PUSH_URL`), the host daemon (which runs the worker) pulls via the
published port (`CAOS_REGISTRY_PULL_HOST`, insecure, no TLS).

### Tracing

Every ArgTree the server actually runs leaves a **trace record** in Redis
(`caos:trace:<argTreeHash>`): an append-only list of typed JSON events —
`requested`, `started`, `ended` (with a success/failure verdict), one `child`
per dispatched sub-run, a `continuation` naming the promise type and its
handler's ArgTree, and any `out-trace` the worker left. SPEC.md "Tracing" is
normative; the shape follows from three constraints:

- **Only a run that really happens records.** A cache hit and a single-flight
  waiter write nothing, so a child whose record ended before its parent started
  was *reused*, not re-run. That inference is how the record stays this small.
- **`ended` covers continuation resolution**, not the container exit. A
  promise's children start after the worker is gone, so an `ended` that stopped
  at the container would place every map child after its parent's end.
- **Appends, never rewrites.** A map fans out across threads, so a
  read-modify-write would be check-then-act; and a `started` with no `ended` is
  the hung-or-killed record, which a write-once-at-completion blob could not
  express. One key per node also makes eviction atomic under `allkeys-lru`.

`GET /status/<argTreeHash>` renders the **live** view over those records: work
that is wholly finished is skipped, a promise resolves to the handler it moved
to, and anything with children renders as a parent with its children beneath it.
Each node's `requested`/`started` are reported in **milliseconds relative to the
root request's `requested`** — the root reads 0, a child reads how long into the
run it was admitted, and reused work (from an earlier run) reads negative — so
the numbers are readable at a glance rather than sixteen digits of absolute
unix-µs.
`?all=1` asks the other question — what *happened* — and answers it differently:
nothing is skipped, a handler hangs off the node that promised it rather than
replacing it, so the shape is the run's actual structure, and a node whose work
this run REUSED rather than performed is marked `reused` and not descended into
(its children belong to the run that performed it). That mark is the first
inference rule above, applied: a record that ended before its parent started
belongs to an earlier run.

Node names are for display and may be truncated; the arg trees are what
forensics reads. A node is named by the first of: the name its parent gave it
(a map entry's name; an eval's expression path, its count and the `run` line it
dispatched, as in `std#1 run --base:nix=v1 …`; a phase's name), the name it was
started under (a ticket's verb and arguments), the first line of its `help`,
its `stage` or (a message to a resident worker) its `op`, the name of the node
that ran it as its `run` or `request` step, a short form of its image — with a
qualifier carried down a promise chain, since `help` lives only on a tool's own
ArgTree and is dropped at the first curry.

`caos-cli run` and `run-tool` poll the live view while they wait and draw it, on
a terminal only. `caos-cli status [--all] <argTreeHash>` is either view on
demand — `tests/cargo-self` uses `--all` to count the jobs a one-crate edit
reused, which is how it asserts that per-crate caching works without a
stopwatch.

Workers may leave perf data (ccache statistics, phase timings) at
`/cas/out-trace`. It rides *alongside* the result, never inside it: a result is
content-addressed and keys everything downstream, so numbers that move every
run would make every consumer miss. It is stored as an ordinary git object, so
it is bounded, deduplicated and scrubbed for secrets like any other `caos put`.

## The two clients

The generic `caos` crate and the higher-level `caos-cli` crate share
the object machinery through a one-way dependency. Their difference is the
**transport**, privilege model, and whether session policy is present.

- **`caos`** (worker-side) talks to the server over **HTTP** (`/object`), and
  provides the container `runner`. It's installed **setuid-root** in
  worker images so an unprivileged worker can reach the root-owned `/cas` only
  through it. Subcommands: `get-hash`, `get`, `put`, `put-commit`, `hash`,
  `map-then`, `run-then`,
  `curry`, `runner`. Its `map-then`/`run-then` are *tail calls* — they record a
  continuation
  as the worker's result (see [map-then](#map-then-sub-computations-without-blocking));
  it never triggers compute itself.
- **`caos-cli`** (also installed as plain `caos`)
  uses the server
  as a **`caos` git remote**: it builds objects in the local working repo and
  exchanges them by negotiated push/fetch. It has no `/cas` and no
  object-level commands:
  - `run` — compute (blocking, as before), with the result checked out to any
    host path;
  - `curry` — bind args to an image, printing the curried ref;
  - `import-image` — get a docker image into caos, printing its hash;
  - `tui` — interactive sessions, with a bundled harness independent of
    target repositories. **Probably broken at the moment:** it predates the
    server-held secret store, and its first-run key prompt is reduced to a
    check (rust/crates/caos-cli/TUI.md).
    It starts without code; `caos tui --import imports/repo/base`
    imports the launching checkout's clean HEAD at that session path.
    Add a source and revision to select another repository or commit; Git URLs
    require a full commit hash. Ctrl+O browses code entries; the agent
    organizes them through ordinary file operations. `/import` adds local or
    remote repository commits, and `/checkout <gitlink> [directory]` exports code
    for local editing; the agent opens PRs itself;
  - `talk` / `chat` — agent sessions over the current protocol
    (`design/chat.md`);
    `caos talk "<prompt>"` is the everyday form. A session NAMES the two
    workers it runs, as ordinary image args — `--llm-step:@=std/llm-step`,
    `--llm-call:@=std/llm-call` here, `--llm-step:@=caos-std/llm-step` in a repo
    that mounted caos, or `:@@=<git ref>` in one that only pinned it. There is
    no default and no path this client goes looking in;
  - `secrets-init --dir=<d>` / `secrets-push --dir=<d> [--server=<url>]` —
    your secret store (SPEC.md, "Secrets"). Runs anywhere, no caos tree needed.

Secrets live in a directory you choose — it is the only copy you keep, so put
it somewhere you back up — and the server holds a copy you replace with each
push. `caos-cli secrets-init --dir=<d>` creates the directory and a key pair,
and prints the SecretReaderKey: the key a client presents to use the secrets
(run it again to print the key of a directory that has one). A checkout
presents it once you run `git config caos.secret-readers <key>` there; a cloud
session is given it on its setup line (integrations/claude-code/cloud). Each
file in the directory is one secret:

```text
# <d>/anthropic-api-key
value=<the key>
reader:@@=git+https://github.com/softmax-universe/caos?ref=refs/heads/main&dir=std/model-http
reader:@@=git+https://github.com/softmax-universe/caos?ref=refs/heads/main&dir=std/llm-call
```

`std/model-http` is the worker that calls the model for a session: `llm-step`
runs it for every round and holds no key itself, so a store that grants the key
to `std/llm-step` only (as this example used to) needs the `std/model-http`
reader added and another push.

A reader names the image a secret is granted to: a path in a repository, at a
commit (`rev=<sha>`) or a branch (`ref=`), back to an optional `since=<sha>`;
or `reader:@=<path> session=<id>` for a path in one session. Without
`since=` a reader covers the newest 20 commits. A copy
of a granted tree — a `DEEP-DEPS` mount, a repository that pins caos — is
granted too, so a client repo mounting caos' std needs nothing more.

The push is what approves the code: it asks the server to evaluate each tool
a reader names, at each commit, and stores the result. A grant does not
follow a branch afterwards, so **push again after moving to a newer caos**
(or after `caosd up`, for a `ref=refs/caos/dev` reader). It asks 8 of those
questions at a time, or `--max-parallel=<n>` of them. Then:

```text
caos-cli secrets-push --dir=<d> --server=http://localhost:9090
```

Neither needs caos installed, or a caos tree to run in. With nix:

```bash
nix run github:softmax-universe/caos#caos-cli -- secrets-init --dir=<d>
nix run github:softmax-universe/caos#caos-cli -- \
  secrets-push --dir=<d> --server=caos://<ticket>
```

`--server` takes a ticket as well as a URL.

`secrets-push` adds a random `entropy=` to any secret without one (it is the
secret's cache-isolation identity; rotate it with the value when a result
depends on which account the value belongs to). `value:@=<file>` reads the
value from a file instead. The value file must hold the key verbatim — no
trailing newline, since the value goes into the `x-api-key` header untouched.
Values never enter an ArgTree: the server injects them at `/secret/<name>`.
A grant, or a secret, pushed later takes effect on the next request.

`caos-cli` must run inside a git working tree with the server as its `caos`
remote — the remote's URL is also where compute is triggered and results are
fetched, so there is nothing else to configure:

```bash
git remote add caos http://localhost:9090
```

A server on another machine can be named by TICKET instead of by address, with
no DNS, VPN or open port anywhere (design/iroh-transport.md). Bring it up with
`caosd up --iroh`, ask it for the string, and paste that in as the remote:

```bash
caosd ticket                        # on the server's machine
git remote add caos caos://<ticket> # in any worktree, on any machine
```

Everything then works as above — `git fetch`/`push` through the
`git-remote-caos` helper, and the object and compute API over the same
connection. The ticket is a bearer capability: anyone holding it can drive that
server, and it stays valid across restarts.

`--iroh` publishes UDP 11204. A ticket carries a direct address only if you name
one: `CAOS_IROH_ADVERTISE=<ip>:11204` puts exactly that address in, and nothing
else goes in. With none set the ticket carries only the relay, and every client
is relayed — the difference between ~100 ms and ~4.6 s for a cached run, since
every request is a round trip.

Nothing is guessed, and that is deliberate. This used to publish every address
the kernel said the host answered to, which is right on a LAN and wrong behind
NAT: on an EC2 box it named the VPC address, both docker bridge gateways and
loopback, against one address that worked. A bridge gateway moves when the
bridge is recreated, so the ticket for an unchanged server changed; loopback
points a client at its own machine; and the set disclosed the internal
addressing to whoever held the ticket. So name the address that reaches this
host, or accept the relay.

### The CAS and `/cas`

`/cas` is a **worker** thing — there's no CAS on the host. Inside a worker the
`caos` binary materializes objects under `/cas`, and every materialized path is
tagged with the git hash it came from in the `user.caos.hash` xattr — the
on-disk, per-path mapping from a path back to its hash. Writes are atomic (build
in a temp sibling, set the xattr, `rename` into place), so concurrent runs never
see a half-written path; startup probes that the filesystem supports `user.*`
xattrs.

A `/cas` path is **single-assignment**: `get-hash`/`put`/`map-then` refuse a
path that already exists, so a recorded result — in particular the promise
placeholder `map-then` seals at `/cas/out` — can never be silently replaced.

`get-hash <hash> <path>` materializes an object at `<path>` (a direct child of
the CAS): a **blob** becomes a file; a **tree** becomes a directory of one-level
**placeholders** (empty, hash-tagged — a dir for subtrees, a file otherwise).
`get [-r|--recursive[=<n>]] <path>` expands a placeholder in place: one level by
default, `<n>` levels, or the whole subtree with `-r`. So a worker drills down a
tree lazily, one level at a time, and `get -r` is idempotent/resumable.

`/cas` is genuinely protected (see [permissions](#permissions-load-before-read-and-no-tampering)):
everything is root-owned, and the unprivileged worker reaches it only through the
setuid `caos`.

### Requests and results

`caos-cli run [output] --base:<type>=<image> [--name=value | --name:@=path …]` (the
blocking, user-facing run):

1. assembles the args into a git **tree** — the **ArgTree** — including the
   `--base` image under the reserved `base` entry and (when set) the cache-busting
   salt under a reserved `salt` entry (see
   [arguments](#arguments-literals-paths-and-pinned-refs));
2. the ArgTree's hash *is* the content-addressed request id (`argTreeHash`) —
   nothing wraps it, so the ArgTree is the whole cache key;
3. gets the ArgTree onto the server — one negotiated `git push` to
   `refs/caos/req/<argTreeHash>`, whose reachable graph includes any embedded
   git-image tree, so the image needs no separate push;
4. calls `/run?req=<argTreeHash>`; the server resolves any promises before
   answering, so the reply is always a final value;
5. records the result at `<output>`: it **checks the result out in full** —
   fetching the object and (for a tree) every descendant as ordinary rw files
   (`0644`/`0755`, git's executable bit preserved), so it's readable and
   editable on the host directly. `<output>` is optional: with it omitted, a
   **file** result is streamed to **stdout** (handy for `| less` or `> file`);
   a **tree** result has no single stream, so it still needs an `<output>` path.

On a terminal, `run` and `run-tool` also draw the work tree while they wait,
polling `/status` on a second connection. Off a terminal they draw nothing and
start no poller — the suite runs 29 clients at once, and none of them need it.
`caos-cli status <argTreeHash>` prints the same view on demand, which is how
you watch a run happening in another terminal.

The worker-side `caos map-then <in> [--map:<type>=<image>] [--then:<type>=<image>]` is a
different thing entirely: a **tail call**. It records the continuation
`{in, map?, then?}` as the worker's own result at `/cas/out` (a `promise`
placeholder) and fetches and runs nothing; the worker exits and the server
takes over (see [map-then](#map-then-sub-computations-without-blocking)). So a
worker's sub-results never come back to it at all — child results are wired
into `then`'s `--children` tree by the server, by hash, and only at the top,
where `caos-cli` returns the final result to the user, is the whole tree pulled
down.

**Failures propagate.** If a worker exits non-zero, the runner posts a failure
result carrying the worker's log, and the server answers `/run` with that
error — and a failure anywhere in a promise tree (a `map` child, a `then`,
any depth) fails the requests above it the same way, up to the top-level
`caos-cli run`, which exits non-zero with the message. (The run-cycle error is
one such case.)

**An image is named by an operator, never by shape.** `--base` (and a
`--map`/`--run`/`--then` value) takes the same type tags as any other argument —
there is no positional image anywhere, and nothing sniffs a bare token:

- `:hash=<oid>` — an object the server holds: a git image, or a `caos curry` ref
  or `import-image` output;
- `:@=<path>` — on `caos-cli` a host DIRECTORY, which is INGESTED and then
  EVALUATED (a tree carrying a `.caos-expr` resolves to what that expression
  builds, one without it to itself); inside a worker any `/cas` path, resolved to
  the hash recorded on it;
- `:docker=<ref>` — a **digest-pinned docker image** (`<name>@sha256:<digest>`),
  stored as the blob `docker://<ref>`;
- `:@@=<git ref>` — a worker that lives in **another repo**, pinned by commit
  sha and fetched by caosd (see the arg types below). This is how a project
  depends on caos without vendoring it.

### Arguments: literals, paths and pinned refs

An argument's type is chosen by the *operator* — never by sniffing the value —
so a value is never misread and may contain anything (no escaping):

- `--name=value` → a literal string, stored as a blob;
- `--name:@=path` → a path (the `@` nods to curl/HTTPie). It's resolved doing as
  little work as possible:
  - a `/cas` path (worker) → reference the hash recorded on it (no read);
  - a host path (caos-cli) → ingest via git, reusing git's own objects. Only
    **git-tracked** paths are visible — like a nix flake, a build sees only what
    git knows about, so an untracked file is never shipped:
    - **clean + tracked** → reuse the committed hash from `git ls-tree HEAD` — no
      read at all, so a large unchanged directory is effectively free;
    - **tracked file, uncommitted edits** → `git hash-object -w` on the working
      tree bytes;
    - **tracked directory, uncommitted edits** → copy `.git/index` to a throwaway
      index and `git add -u` + `write-tree --prefix` there, so only the
      **changed** tracked files are re-read (the stat-cache covers the rest),
      untracked files are excluded, and your real index is untouched — the trick
      `git stash`/`commit` use;
    - **untracked, or outside the worktree** → an error;
  - a **missing** path is an error, not silently a literal.
- `--name:commit=value` → a **commit**, passed *unpeeled* as a gitlink entry
  (the default forms peel commits to trees, which image refs depend on). The
  value is a bare commit hash, a `/cas` path recorded as a commit (worker), or
  a revspec like `HEAD` resolved in the working repo (caos-cli). Inside a
  worker a commit is a file holding the raw commit object; `caos put-commit`
  mints one (at `/cas/out` it makes `commit <hash>` the run's result). See
  `design/commits.md`.
- `--name:hash=<oid>` → an object the server already holds — a tree or a blob,
  typically an earlier run's result — referenced by oid with no round-trip;
- `--name:docker=<ref>` → the blob `docker://<ref>` (when used as an image,
  `<ref>` must contain `@sha256:<digest>`);
- `--name:@@=<git ref>` → a tree in **another repo**, named by a nix-style
  flake-reference (`git+https://host/repo?rev=<40-hex>&dir=sub`, `git+http://…`,
  `git+git://…`, `git+ssh://…`, `git+file://…`, or `github:owner/repo`). **A URL
  is a name; a hash is content**, so `rev` is mandatory and must be a full commit
  sha — a `ref=` naming a branch is refused, because a mutable input has no
  business in a cache key. That pin is also why the unauthenticated transports
  are in the list: an object's name is the hash of its bytes and `index-pack`
  recomputes every name it receives, so no server can substitute content under a
  pinned rev, whatever it authenticated as. **caosd** resolves url+rev → oid at eval time (fetching the closure), and
  the arg entry is that oid, byte-for-byte what a local `:@=` of the same content
  would produce: the URL never enters an ArgTree, so two consumers pinning the
  same rev share the whole subgraph by hash. A client or a worker that meets a
  locator asks the server (`GET /eval?root:@@=`) rather than fetching, which
  is what lets an agent's server-side evaluation follow a pin at all. The one
  form with no answer is `path:<dir>`: it names a live directory on the machine
  that wrote the expression, and the server is not that machine. See
  `design/flake-inputs.md`.

The grammar is `--name[:type]=value` and extensible: a new type is a variant, a
parse arm and a case in each resolver. The worker `caos` has no host filesystem
(only `/cas`), so a non-`/cas` path there is an error.

### Other subcommands

`curry` and `import-image` are the other `caos-cli` commands; the rest are
**worker** (`caos`) commands, operating on `/cas`.

- `import-image <docker-archive>` (`caos-cli`) — store a docker-archive image
  (`nix build .#caos-*-docker` output) as a git-docker tree on the server,
  printing its hash. Used to ingest images into caos so they can be `run`.
- `put <src-path> <cas-path>` (`caos`) — store an outside path into the CAS and
  record it at a `/cas` path. Files become blobs, directories trees; a symlink
  into the CAS reuses the recorded hash.
- `put (--over=<hash> | --over:@=<cas-path>) <cas-path> (<tree-path> <src-path> | <tree-path> --rm) …`
  (`caos`) — the tree `--over` names (a tree, or a commit's tree) with changes
  laid over it, recorded at a `/cas` path. Each change replaces one path inside
  the tree with a source (an outside path is stored; a `/cas` path is taken by
  its recorded hash, a commit as a gitlink; `--object=<kind>:<hash>` names a
  stored object by hash) or removes it with `--rm`. Only the trees on the
  changed paths are read, and only new objects are sent. Prints the tree's hash.
- `put-commit <cas-path> --tree… [--parent…]… --author=<ident> [--committer=<ident>]
  (--message=<text> | --message-file=<file>)` (`caos`) — mint a commit from its
  fields (a tree or parent as `=<hash>` or `:@=<cas-path>`; an ident is
  `Name <email> <unix-seconds> <+hhmm>`), with the checks of `put-commit
  <src-file> <cas-path>`, which takes the raw commit instead.
- `curry [--unbind=<name> …] --base:<type>=<image> [--name=value | --name:@=path …]`
  (both clients) — bind some
  args to an image, printing a ref to the curried image. It's a small
  content-addressed tree (`base`, `args`, a `.caos-curry` marker); `run`/`curry`
  expand it — the CLI for its own calls, the server when a curried `map`/`then`
  runs (call args win, and the base is folded into the args tree as its
  `base` entry) — so a request only ever carries a plain args tree. Currying
  flattens, so it's canonical. On `caos-cli`, path args are host paths to
  ingest.
- `runner --job=-` (`caos`) — the container runner, job JSON on stdin; see below.

### `runner`

`caos runner --job=-` runs jobs inside the container until an idle TTL
passes (see `design/runner-protocol.md`). It reads the first job's JSON from
stdin, never from an argument: the job carries its secrets and bearer token,
and a container's argv is visible to every user on the host through `ps`.
(`--job=<json>` is still accepted, from an older runnerd.) Per job:

1. **unpack** — fetch the request tree named by the job's `req` (it IS the
   ArgTree) and read its reserved `salt` entry (image and salt both ride inside
   it);
2. **set up** — wipe and recreate `/cas`, root-owned, and verify xattrs;
   materialize the args at `/cas/args`;
3. **run `/worker`** — dropped to the unprivileged `worker` user so it can't
   touch the root-owned `/cas` except through setuid `caos`; the runner stays
   root to tear down. The worker's output is relayed to the container log and
   rides along with a failure report;
4. **report** — POST `"<type> <hash>"` for `/cas/out` (a fast xattr read plus
   an `is_dir` check — no re-hashing) to `/runner/result`. `blob`/`tree`
   results go back to the caller as-is; a `promise` (a `caos map-then`
   continuation) is resolved by the server once posted;
5. **tear down** — delete `/cas`, then long-poll `/runner/poll` for another job
   for this image (`required: {image: <oid>}`). An `idle` or `exit` reply ends
   the container; a job goes back to step 1 — that's the warm-worker win: no
   container start between jobs.

So a `/worker` reads inputs from `/cas/args` and writes its result to
`/cas/out`.

### Permissions: load-before-read, and no tampering

In a worker, `/cas` is locked down (everything root-owned), two rules enforced by
file modes:

- **Nothing is readable until fetched.** Placeholders are owner-only
  (`r--------`/`r-x------`); `get` makes loaded content world-readable. So a
  worker reads only what it explicitly loaded.
- **The worker can't tamper with `/cas`.** It runs unprivileged and mutates
  `/cas` only through `caos`, which is **setuid-root** in the image (and static,
  so no dynamic-linker attack surface).

There's no `/cas` outside a container: `caos-cli` never materializes objects
locally — it pushes/fetches git objects and checks a `run` result out as ordinary
files.

## Workers

A worker image is an image whose definition includes `/worker` — the
executable `caos runner` execs. An *interpreter* image's `/worker` runs its
argument (the `worker1` arg — like `python:3` runs a script), which is how
the compiled workers below ride one shared image: each is
`curry(caos-core/runner, worker1=<binary>)`, and the binary reads `/cas/args` and
writes `/cas/out`. The Rust workers share `worker-common` (arg helpers,
`caos`/`map_then`/`caos curry` wrappers, result staging).

The example workers are TEST FIXTURES, not std entries: each test carries
its worker's source (`tests/<name>/worker.rs`, single-file, linking only
`worker-common`) and builds it with `caos-core/rustc` at test start — memoized,
one compile per source edit. `hello.rs` in `examples/consumer/` shows the
same flow for consumers. The fixtures worth reading:

- **file-count** (`tests/file-count/worker.rs`) — counts the leaf files
  under `--in`, recursing with itself through map-then: one image, three
  positions — the shape any structural fold takes here. Identical subtrees
  are memoized; siblings count in parallel.
- **dirs-only** (`tests/dirs-only/worker.rs`) — keeps only a node's
  directory children, dropping files.
- **deep-deps** (`tests/deep-deps/worker.rs`) — transitive dependencies by
  self-recursion; recompute is O(changed package + its dependents).
- **`worker-rustc`** — builds a runnable worker from a Rust source file, as
  pure orchestration over the cargo worker: it lays out a project (the source
  plus the curried-in `worker-common` tree), tail-calls the cargo worker to
  compile it static-musl, and curries the binary into the runner —
  `curry(runner, worker1=<binary>)`. So building a worker is itself a (memoized)
  worker, and no toolchain image is dedicated to it.

### The standard library (`std/`)

There is no ambient standard library: no `/cas/std`, no `refs/caos/std`, and no
`std` entry in a request. Every `std/<name>` is a checked-in source directory
whose `.caos-expr` says how it is built, and a caller reaches one by DESCENT — a
`DEPS` line naming a path, expanded by a root `.caos-expr` into a
`DEEP-DEPS/<name>` mount (`design/caos-expr.md`).

A directory declares what it reaches for in its own `DEPS`:

```
./std/bash bash
./std/llm-step llm-step
```

and a repo that mounted caos writes the same lines against
`./flake-inputs/caos/std/...`. Relative paths are stable under mounting, so the
declaration moves and the code does not.

**A `DEPS` is how one directory in a tree reaches another; it is not how a
CLIENT reaches a tool.** This repository has no root `DEPS`, and a client
command that needs a worker names it in the invocation instead —
`caos tui --llm-step:@=std/llm-step` — typed like any image arg, so `:@@=` a
git ref works as well as a path. A root `DEPS` would have meant every repo
driving `caos tui` had to declare caos' entry points under the names this
client happened to use, which is exactly the ambient library the rest of this
section removes.

The core — `flake-builder`, `cargo`, `runner`, `rustc` and `deep-deps` — is
the part that cannot be built by the machinery it IS, and it is no longer
seeded. The repo's root `.caos-expr` builds it from the tree's own flake with the
`nix=v1` primitive (`run --base:nix=v1 --in=<flake> --attr=<attr>`, which builds
a flake attribute with the stack's own nix and adds nothing), assembles the
rustc and deep-deps curries as expression lines, and grafts the result into the
evaluated tree at `caos-core/`. A `DEPS` line names a core item like any other
dependency (`../../caos-core/rustc rustc`). Nothing names a core item by a
commit hash, and whichever caos commit a tree is, it builds ITS core; see
[design/nix-bootstrap.md](design/nix-bootstrap.md).

The one image a stack still builds itself is the primitive's own, because it
cannot be built by the primitive. `stack/build-builtins.sh` streams it to the
registry and names it for the server. It is not run by hand: `stack/serve` is
its only caller, once the server and registry are up. Bringing a stack up IS
publishing; there is no separate command, and there is nothing to seed.

The first evaluation after an edit under `rust/`, `std/cargo`, `std/flake-builder`
or the flake builds the whole core inside the primitive, which takes 30 to 50
minutes on a cold cache. Edits to `tests/`, `dev/` and `design/` do not touch it.
See AGENTS.md.

## Local testing

- Build the stack with `nix build`
- Run the dev stack with `result/bin/caosd up`
- **Check `caosd version` before believing a bug report.** A devShell that fails
  to build leaves direnv on the *previous* environment, so the `caosd` on PATH
  can be far older than the `flake.lock` that names it — and the symptom is an
  error that reads like a caos bug. `caos-cli`'s usage banner carries the same
  revision.
- Use `caos-cli run-tool caos-test` for a cached run, or add a fresh
  `--test-salt` to rerun every test. The suite builds one shared dev stack from
  the source under test; no need to rebuild or restart the host stack.

```bash
caosd up      # bring the stack up + publish all of std, then return. Updates it if already running
caosd logs    # follow the running stack's logs (Ctrl-C returns; stack stays up)
caosd down    # stop it (Redis + registry volumes and the server repo are kept)
caosd reset   # stop and wipe those volumes + the server repo for a clean slate
caosd image-cleanup # report cache usage; after `down`, add --execute to clear it
caosd version # the caos revision this command was built from
```

**Is the installation working?** `std/hello` mirrors its arguments back, which
exercises the whole path — a client forms an ArgTree, the server schedules it, a
runner starts a container, a worker reads `/cas/args`, a result comes back — and
puts the answer on stdout in one command:

```bash
caos-cli run --base:@=std/hello --greeting=hi --who=world
# hello: 2 arguments
#   greeting = hi
#   who = world
```

A `:@=` image is a path in the EVALUATED workspace tree, so `std/hello` works
from this checkout with nothing declared. From elsewhere, reach it by locator —
`--base:@@=git+https://github.com/softmax-universe/caos?rev=<sha>&dir=std/hello` — or
mount it and name the mount.

```bash
caos-cli run-tool caos-build      # the worker images, from the deployed binaries
caos-cli run-tool caos-test       # images + the whole test suite
caos-cli run-tool caos-test --only="unit-test rgrep" # just these tests (cache shared
                                    # with full runs, both directions)
time result/bin/caos-cli run-tool caos-test --test-salt=$(date +%s) # rerun all tests
```

For routine test timing and retrying a flaky test, use `--test-salt`: it gives
the test jobs fresh cache keys while allowing build and stack-setup work to
reuse cached results. Combine it with `--only` to rerun selected tests.
`CAOS_SALT` is broader: it re-keys all worker jobs, though flake builds retain
their separate cache keys. Use it when intentionally exercising that wider
path, such as push-path validation, rather than for the normal test benchmark.
See [the performance section of SPEC.md](SPEC.md#principles-of-performance).

nix builds only the *host* stack — the server, the runner daemon, and the nix
primitive's image. Everything the suite tests, including the core, is compiled
from the tree under test, inside caos, by the `nix=v1` primitive, `caos-core/cargo`
and `caos-core/rustc`; no host binary is handed in. (After a Rust edit:
`nix build && caosd up`, then test.)

The test tool is `std/caos-test/` — a DIRECTORY whose `.caos-expr` names the
image it runs on and carries its `help` (SPEC, "Tools"), with `worker.sh` as
the suite worker, in six stages of one script: `suite` asks the server to
evaluate `std/caos-build` (a worker may not block on an evaluation's runs),
`suite-run` runs the ArgTree that yields — the same one `run-tool caos-build` and an
agent's `caos-build` call form — `deepener` and `deepen` expand every test's `DEPS`
into `DEEP-DEPS/` mounts, `fanout` runs one job per `tests/<name>/cli.sh`,
and `summarize` assembles the report. A test is a directory `tests/<name>/`
with a `cli.sh`, which runs inside a devbox worker, cwd'd into a client
repo with the test tree at `./test` and `$CAOS_CLI` set, driving
computations through `caos-cli` against a nested caos stack built from
your edited tree. New tests are picked up automatically. Results — every
test's verdict, full output, and the inner stack's logs — land as a git
tree pinned on the server. `run-tool` materializes none of it: it prints the
result hash, then reads just the report — two objects.

The report is an index, not an archive: a line per test with its time and the
hash of its record, then the last 20 lines of each failing test. Read a record
in full with the second tool, by hash — no checkout, one object at a time:

```bash
caos-cli run-tool caos-test-result --hash=<hash>            # the test's full output
caos-cli run-tool caos-test-result --hash=<hash> --log=server  # an inner-stack log
```

To get the whole tree on disk instead, `caos-cli get <hash> <path>`.

## Notes

- **Toolchain version** is whatever `stable` resolves to against the locked
  `rust-overlay` revision in `flake.lock`. Pin an exact version with `channel =
  "1.96.0"` in `rust-toolchain.toml`.
- **Architecture**: the static target is `x86_64-unknown-linux-musl`. On ARM,
  switch both `rust-toolchain.toml` and `muslTarget` in `flake.nix` to
  `aarch64-unknown-linux-musl`.
- **Native (C) dependencies**: a crate linking C libraries (e.g. `openssl`)
  needs a `musl` cross-toolchain to stay static — see the commented
  `buildInputs`/`nativeBuildInputs` in `flake.nix`.
- **Cleanup (dev)**: transient `refs/caos/req/*` are pruned after ten minutes.
  Durable `refs/caos/res/*` are hidden from upload-pack/fetch advertisements but
  remain visible to receive-pack negotiation; they still accumulate
  (content-addressed, so they dedup). A deployment that does not need indefinite
  result retention should define a policy and run `git gc`.

### Remote Git imports

Workers can call `caos import-git <https-url> <commit>` to import an exact commit
and its complete history directly into the server's object store. It prints
the commit hash. Use --github-token-file=PATH for private repositories.
Resolve branch names before calling; retry with the same hash.

The agent's `caos-std/import-source` tool also accepts branch names and
defaults to the remote's default branch. It imports the commit through
`std/github` and returns the snapshot and its provenance under an unused name
in its `root` directory. Use /import for local checkouts.

