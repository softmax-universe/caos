Read ./SPEC.md

# Running the tests

An agent session runs them with `caos-std/caos-test`, not `cargo test` (there is
no shell). It compiles the tree it is given inside workers and runs the unit
tests plus every `tests/<name>`:

```
run_tool(path="caos-std/caos-test",
         arguments={"root": "sources/caos/<layer>", "only": "git-import"})
```

- `root` is the source tree you edited. It is required: nothing is implied by
  where the tool sits.
- `only` takes bare `tests/` directory names, space-separated, no `tests/`
  prefix. Use it while iterating; run the whole suite before you finish.
- `test-salt=<fresh value>` re-runs cached tests. Use it for anything on a push
  path (see below).
- `caos-std/caos-test-result` with a hash from the report prints one test's
  full output or an inner stack log; `caos-std/read-trace` prints timings.
- `caos-std/caos-build` runs `nix build`, which the suite does not cover (see
  "Before committing").
- A test you add is an entry under `tests/<name>/`; see "Tests" below.

Run these, and read the pitfalls under "Before committing", before reporting a
change done. "I could not run the tests" means you did not read this section.

# Shell, under `set -euo pipefail`

Every script here runs with it, and two constructs quietly break under it.

- **`[ cond ] && action` exits the script when the condition is false**, if that
  list is the last command in its scope (a function, a loop body, a `{ }` block,
  the script). Write `if`. This is not hypothetical: it is the single largest
  source of bugs in this tree's shell. `stack/build-builtins.sh` shows the
  shape: the `printf` that emits an entry's own /worker is guarded by an `if`,
  because as the last command in a `$( { ... } | mktree )` block a false
  `[ ... ] &&` would fail the whole substitution for every entry that has no
  /worker of its own.
- **`pipefail` makes a pipeline fail on its LEFTMOST failure**, not its last
  command. `curl -f ... | awk` returns curl's 22 on a 404, so a lookup whose
  "absent" answer is a 404 dies instead of returning empty. Distinguish absent
  from broken explicitly — a swallowed error here silently hides an unreachable
  service.
- **A comment inside a backslash-continued command severs it.** An env prefix
  written one-assignment-per-line (`FOO=1 \` … `bash serve &`) breaks the
  moment a comment lands between two of those lines: the continuation joins
  INTO the comment and the command runs with none of the environment. It is
  not a parse error, so `bash -n` passes and the damage shows up far away —
  in `devbox/worker` it was a stack dying at bring-up with "serve needs
  CAOS_STACK_STATE", 28 clients polling for an address that never appeared,
  and a suite that read as SLOW rather than broken. Put the comment above the
  block.
- **`${VAR:?message}` is word-split unless you quote it.** An apostrophe in
  the message (`${X:?the socket's path}`) opens a single-quoted string that
  never closes and swallows the REST OF THE FILE; bash then reports an
  unterminated `if` hundreds of lines away, nowhere near the cause. Write
  `X="${VAR:?message}"` — inside double quotes the message is literal.
- **`cmd | grep -q x` is false under `pipefail` when `cmd` writes more than grep
  reads.** `grep -q` exits at the first match, `cmd` takes SIGPIPE, and the
  pipeline reports `cmd`'s 141, so a condition that was true reads as false. The
  stack daemon's `harvest` exported nothing for that reason, with no error.
  Capture instead: `[ -n "$(cmd)" ]`.
- **A new worker is Go, not bash.** Write it as a script on `std/go`
  (`curry --base:@=DEEP-DEPS/go --worker1:@=worker.go`), importing `caos/w`
  for the error policy and the worker CLI; a new test is `worker.go` on
  `DEEP-DEPS/go` the same way (`tests/create-squashed-stack`,
  `tests/flake-update`). The bash workers and tests in this tree predate
  `std/go` and are not the pattern to copy. Bash is left for the interpreters'
  own three-line `/worker` scripts (`std/bash`, `std/go`). When the image has to
  be something else because of what it carries (nix, in `std/flake-builder` and
  `std/flake-update`), the flake COMPILES the Go worker into it as a program of
  `std/go/prelude` (`std/flake-update/flake.nix`) rather than falling back to a
  shell script. When the image only has to be something else because the
  worker must be PART of it (a resident worker), or because of what it carries
  beside the worker, compile the worker with `std/go-build` and add it to the
  image with `std/image-with-worker` (`tests/go-build`): the flake then has no
  `/worker` and is not rebuilt when the worker changes.
- **A worker script only has what its image's flake lists.** `std/bash` is
  bash, coreutils, diffutils, gnugrep, findutils and jq — there is **no
  `sed`**, and no awk. `sed 's/^/  /'` in `std/caos-test/worker.sh` passed two
  green suites before it fired, because it only ran on the failing-test path:
  the report that exists to explain a failure was the thing that broke. Prefer
  a bash loop (`while IFS= read -r line`), and when reaching for a binary,
  check `std/<image>/flake.nix` first — an absent one is exit 127 at runtime,
  not a build error.

# Nix

- **Everything an image's `contents` puts on disk is a SYMLINK into
  `/nix/store`.** `dockerTools` lays contents down with `lndir`, which mirrors
  directories and symlinks files. So `cp -R` out of an image layout copies
  links, not content, and the copy is read-only and store-shaped. Use `cp -RL`
  — `build-builtins.sh` learned this for published flake trees, and `serve`
  learned it again for the seeded git dir, where a symlinked `HEAD` made git
  call a perfectly good repo "not a git repository" (`validate_headref` accepts
  a symlinked HEAD only if the target starts with `refs/`) while gix opened it
  and the server started anyway.
- **`runCommand name {} '' … '' + s` parses as `(runCommand name {} '' … '') + s`.**
  That concatenates the DERIVATION with the string, so you get a store path
  with your script text glued to the end — and it evaluates, builds, and fails
  much later with something like `<store-path># my comment: No such file or
  directory`. Parenthesize the whole script when appending to it.
- **`nix build` with TWO installables and TWO `-o` flags does not create both
  symlinks.** `nix build .#a -o result-a .#b -o result-b` leaves one pointing at
  a previous build, and the other can be missing entirely — so you read a stale
  binary and blame the code. Build one output per invocation. (`--refresh` is not
  needed: nix picks up dirty-tree edits fine.)
- **`nix build` sees only git-TRACKED files, so a new crate must be `git add`ed
  before it builds.** "nix picks up dirty-tree edits fine" is about edits to
  tracked files; an untracked one is simply not in the flake source. The failure
  lands nowhere near the cause: cargo dies inside `caos-workspace-deps` with
  `failed to load manifest for workspace member .../crates/<new>` … `No such
  file or directory`, naming a file that is right there in your checkout. Worse,
  adding a crate re-keys the deps bake, so you wait out a full dependency
  compile to be told this. `git add` the crate (staging is enough, no commit)
  the moment `Cargo.toml`'s `members` grows.

- **`fetch_and_materialize` is the WORKER's materialization, not the host's.**
  Its name reads like the obvious way to get a result onto disk, and host-side
  it is the wrong one: it writes hash-tagged PLACEHOLDERS for a later `caos get`
  to fill, and nothing on the host fills them. So every file arrives
  ZERO-LENGTH and whatever reads them concludes the result was empty — a grep
  over a correct result tree reported "no matches", which is a silent wrong
  answer rather than an error. The host form is `checkout`, public as
  `cli_get(t, hash, path)`: ordinary rw files, exec bit and symlinks preserved.
  It is what `caos-cli run <output>` uses, which is why running the same job by
  hand shows content and the in-process call does not.

# Workers

- **Workers are NOT network-free.** This gets asserted over and over and it is
  wrong. A worker container is launched with `--network caos-net`
  (`rust/crates/runnerd/src/main.rs`) and has to be — it reaches the server over
  HTTP. Beyond that, `std/model-http` and `std/llm-call` post to
  `https://api.anthropic.com` (through the `std/llm-client` crate), and
  `std/flake-builder`'s worker runs `nix build` (fetching flake inputs from the
  internet) and `skopeo copy` to the registry. A worker that wants the network
  has it.
- **`:@@=` RESOLUTION IS THE SERVER'S, and nobody else's.** It used to be the
  client's, and the reason given was that the KEY MUST BE CONTENT: the ArgTree
  *is* the cache key, so a locator has to become an oid before the request is
  formed, or the URL sits inside the key and two consumers pinning the same rev
  through different URLs (a fork, a mirror, ssh vs https) get different keys for
  identical content. That argument is intact and says nothing about WHO — the
  server resolves at the same point in the same walk. What broke the old
  arrangement is the agent: a session's tree is evaluated server-side, so a
  client repo that mounts caos through a pin had no client in the loop and
  `eval_path ./caos-std` died on its own root expression. `server::locator` is
  the one resolver now; `caos-cli` and a worker both ask it over
  `GET /eval?root:@@=`, and a worker can therefore `curry` a `:@@=` arg,
  which it never could before. The one casualty is `path:`, which names a live
  directory on the machine that WROTE the expression and is refused by name.
- **`resolve_` is a LOOKUP that cannot evaluate; `eval_` may build things.**
  Both senses were in this tree at once and it misleads. `gitlinks::resolve`
  (the worker's `caos resolve`) is a raw tree walk — but the function then
  called `resolve_remote_arg` fetched a repository and ran rustc, and reading
  the second name in the first sense is how you conclude that following a
  locator is a path lookup. That is a real report, not a hypothetical.
  Everything that evaluates now says so: `eval_remote_arg`, `eval_base`,
  `eval_cli_image*`, `eval_expr_*`, and `GET /eval`. Only two keep the word,
  because they earn it: `gitlinks::resolve`, and `locator::resolve_root`
  (rev → tree, nothing more). **Check the rule before adding a `resolve_`** —
  if it can dispatch a run, it is an `eval_`.
- **Where "no network" is true it is a BUILD-level choice.** `std/cargo` builds
  `--offline` against a vendored registry (`std/cargo/bake.nix`,
  `vendorCargoDeps`) — which is why a crates.io dep missing from the bake anchor
  fails instead of being fetched (`tests/lint/lint-bake-anchor.sh`). That is the build
  refusing to reach out, not the container being unable to.

- **A CURRIED image handed to a worker is `{base, args/…, .caos-curry}`, so its
  bindings are at `args/<name>`.** `caos_curry` builds that shape, and an
  argument bound by reference keeps it — so a worker reads
  `/cas/args/<x>-image/args/help`, never `/cas/args/<x>-image/help`.
  `llm-step`'s `std_tool` read the latter, and since `registry` SKIPPED any
  tool it could not describe, every std tool vanished from the registry: no
  error, no log line, and `caos-build`, `caos-test`, `caos-test-result`,
  `merge`, `log`, `show` and `diff` simply absent from every session the
  tui ran. **A registry must fail on something it was configured with and
  cannot describe** — the skip is what turned a wrong path into an invisible
  one. `caos-cli run --base:@=std/llm-step --list-tools=1` prints the registry,
  which is the cheapest way to see what a model is actually being offered.

# Git

- **A `git fetch` can fail over an object it never asked for.** The post-fetch
  connectivity check is `rev-list --not --all --alternate-refs`, so it walks the
  tips of every ALTERNATE object store too — and any fetch into such a repo can
  die with `missing blob object <x>` naming an object with nothing to do with
  the fetch, blaming the fetch. It cost a session on `tests/remote-ref` back when
  the harness gave each client repo an alternate: the identical `git fetch`
  succeeded in any ordinary repo and failed in that one, so the difference was
  the alternate, not the command. Add `-c core.alternateRefsCommand=true` when
  the fetched closure stands alone (`:@@=`'s `--depth 1` fetch does); do NOT add
  it where the alternate's tips are legitimately part of the history you are
  completing. **The test harness no longer creates one** (`dev/cli-test/worker`
  says so, and says to look there first if a push ever dies unable to read an
  object), which is what lets `tests/push-closure` reproduce at all — it used to
  have to delete the alternate itself.

- **An unsalted `run-tool caos-test` does not prove a push works.** `ensure_pushed`
  asks before pushing — a `HEAD /object/<argtree>`, and on a hit it returns
  without running git at all — so re-running with an unchanged tree does not
  push, pack or traverse anything, and any defect in forming or packing the
  request is invisible. (It was invisible before that probe too: the push was a
  no-op update of a ref already at that hash.) Only a NEW ArgTree builds a real
  pack, and a green unsalted suite once sat next to a hard-failing salted one for
  a whole session. Run a SALTED form before believing a push-path change.

- **Either salt now serves that, because `--test-salt` reaches a client test's
  own requests.** `dev/cli-test/worker` exports it as the inner client's
  `CAOS_SALT` (appending to any outer one), so every test that drives `caos-cli`
  forms novel ArgTrees and really pushes. It did not used to: `--test-salt` rode
  in the test's ArgTree under a name the dispatcher ignores, so the test's SCRIPT
  re-ran against requests it had already made and `tests/push-closure` — whose
  whole subject is that a client can push a request whose base it cannot read —
  passed on an unchanged tree without ever pushing. Measured before the fix: the
  inner run kept ArgTree `b3457ccc` across two different `--test-salt` values and
  answered `cache hit` both times.
  **The two salts are still not interchangeable, and the difference is that salt
  threads DOWN, never up.** `CAOS_SALT` at the top also re-keys the scaffolding
  above the tests — the dev stack's bring-up, the client compile, the std publish
  (47 cache misses against 8 for one test, 61s against 10s); `--test-salt`
  re-keys from each test downward and leaves all of that a hit. Reach for
  `CAOS_SALT` when the thing you changed lives in that scaffolding.
  **A worker test's sub-runs are still NOT re-keyed by either flag from below** —
  they go through the server, which supplies the salt from the parent job's
  ArgTree, and `run_image` merges that last so nothing a worker binds can win.
  A worker test whose subject is its computation rather than its assertions has
  to fold `--test-salt` into the payload itself; `tests/rust-worker` says why,
  and `tests/file-count` deliberately does not, because it wants its rustc build
  memoized.

- **A salted suite queues, so a test that waits on a job must bound a QUEUE, not
  a latency.** Making client tests genuinely cold pushed `chat-offline` from 20s
  to 58s and broke it: its 30s wait for a request to reach the stub was calibrated
  against a memo hit, and under 42 tests contending for runner slots a cold job
  does not get scheduled that fast. It read as a test failure
  (`request never reached the LLM`), not as a wait. Bound such a loop generously —
  it exits on success, so a large bound is free on a healthy run.

# Caches and defaults, when a suite fans out

Both of these presented as "the tests are slow", cost a long time to find, and
are the kind of thing that is invisible until 29 clients arrive at once.

- **A redis cache read followed by a redis cache write is CHECK-THEN-ACT.** The
  server answers on a thread pool, so a fan-out means every client misses the
  same key in the same instant and every client does the whole job. Measured:
  29 tests produced 29 identical `converted image` lines, each materializing a
  ~200 MB tree to a temp dir, tarring it, hashing it and pushing it — 24 seconds
  in which the suite started no containers. Single-flight anything expensive
  behind a per-key lock and RE-READ the cache after acquiring it. There is one
  server process per stack, so an in-process lock is enough to stop duplicate
  WORK. It is not enough for anything that judges state another process may
  have written: every dev stack of one build on a host shares the host redis
  under one `CAOS_CACHE_NAMESPACE`, so a key one server reads may have been
  written by a peer's. Tickets were read that way — `pending` and not in this
  process meant "the server restarted" — and failed healthy calls whenever two
  suites of one commit shared a host (never on a laptop). A ticket's `pending`
  now names its owner, and owners hold a lease in redis.
  (`crates/server/src/compute.rs`, `live_tickets`).

- **A default is dead if every caller passes the variable.** `devbox/worker`
  read `CAOS_TEST_STACK_IDLE_SECS` with a 900s default, and the `docker run`
  three hundred lines away that starts that role always passed the variable,
  defaulting it to 120. The 900 was decoration; every shared stack died two
  minutes after the suite that created it and every later run paid a cold start.
  When a value is read in one place and supplied in another, the SUPPLIER wins —
  grep for the variable, do not read the default and believe it.
- **A dead container address does not refuse connections, it swallows them.**
  Nothing listens on an IP whose container is gone, and the bridge drops the SYN
  rather than sending RST, so anything that dials it waits out a TCP retransmit
  — `git ls-remote` sat there for 2.1s, three retries made 11.3s, and the caller
  did that twice. Bound any probe of an address that might be stale
  (`timeout 1 bash -c "exec 3<>/dev/tcp/$host/$port"`), and do not re-probe an
  address already proven dead — wait for it to CHANGE.

- **An idle machine mid-run is usually a job waiting, and the longest wait is a
  COLD CORE.** The core (runner, flake-builder, cargo, rustc, deep-deps) is built
  by the `nix=v1` primitive when the root expression is first evaluated, from
  the tree's own flake, so the first evaluation after an edit that reaches the
  flake builds the Rust workspace and the 3.4 GB cargo image inside the
  primitive's container. Measured (root trace, time before the suite starts):
  about 39 minutes when every job started with an empty `/nix`, 11.6 minutes on
  the first run with the persistent store (`/mounted-nix`, granted to jobs that
  carry `--required-nix=true`, which the root expression's `nix=v1` lines do),
  and 4.3 minutes for a Rust edit on a warm store, because the dependency builds
  are store hits. The dispatches run one after another, and the build's output
  goes to the nix runner's log, not the plain runnerd's. That is not a hang.
  The store only grows; nothing collects it yet. What re-keys it: anything under `rust/`,
  `std/cargo`, `std/flake-builder`, the flake and its lock. What does NOT: edits
  to `tests/`, `dev/`, `design/`, `examples/`, `spec/`, `.github/` and the top-level
  docs (`README.md`, `AGENTS.md`, `CLAUDE.md`, `SPEC.md`), which the
  root expression blanks before the nix builds see the repo (`NIXIN` in
  `.caos-expr`). Once built, the core is cached by key, so the next stack or
  tree that reaches it is a hit.
- **A fresh dev stack's first run can lose its mock API key to a cold core.**
  `dev/test-stack/worker.sh` grants the mock key by evaluating the tools the
  tree lists in `tests/mock-key-readers` at the tree's commit, and records
  the grant as done even when that evaluation timed out behind the build above.
  Every test that needs the key then fails the same way (`the stub received no
  request at all`, or a turn that never finishes), and nothing retries. If a
  run shows that pattern after a Rust edit, run `--only=hello` first to warm the
  core, change something under `tests/` so the next run gets a new stack, and
  run the suite again.

# Several dev stacks at once

Several `dev/devbox` containers run against one host stack, each testing a
different tree, and they share three volumes (`/mounted-nix`, `/caos-dev`,
`/caos-images`) plus the host's redis and registry. The rule that makes that
work is **share what is keyed by CONTENT, and give everything else a name of
the container's own.** Where it was backwards, none of the failures looked like
concurrency.

- **A name between a publisher and an answerer is a place two stacks collide.**
  The core used to be answered from seed records keyed by NAME, so a second
  publisher replaced the first's and its seeder silently answered with the
  other build's binaries. There is no seeder now: the core is built by a
  primitive whose key is the flake it builds. If you ever reintroduce a shared
  name for something a stack publishes, this is what you are signing up for.
- **One fixed path under a shared volume is one stack's answer for all of
  them.** `/caos-dev/bin` was the symlink `std/caos-test` reads to find the
  client it just built, so the stack that started second repointed it and the
  first drove its own server with the OTHER build's `caos-cli`.
  `/caos-dev/publish-client-repo` was two publishers staging their binaries
  into one repo under one name — reproduced as `ln: failed to create symbolic
  link '/caos-dev/publish-client-repo/layer-additions/usr/bin/env': File
  exists`, which killed a whole bring-up. `/caos-dev/stack.ready` is `rm -f`'d
  before serve starts, so a second stack could delete the first's after serve
  wrote it and the first would wait out its 60s and die "never came up". All of
  these live under `/caos-dev/runs/<container id>` now, reached as `/caos-run`
  from inside the container — which is also where a dead stack's logs are.
- **`git config` is a LOCK, and the server treats it as required.** The settings
  a server asserts on EVERY boot are `git config` writes, so two servers coming
  up on one repo race for `config.lock` and the loser died with `fatal: …
  could not lock config file config: File exists` before it ever listened —
  surfacing a file away as `caosd serve: server never came up`.
  `run_required_git` waits a peer's lock out now (5s) instead of dying on it.
- **What IS safe to share is anything content-addressed**, and most of this is:
  the object database (`refs/caos/req|res/` are keyed by hash, and a test that
  writes a mutable ref uniquifies it — `tests/README.md`), the registry, the
  podman store, and redis under its `CAOS_CACHE_NAMESPACE`. The nix store too,
  with one exception: `dev/devbox/worker` seeds it with `cp`, which writes
  each file in place rather than temp-and-rename, so a concurrent nix can read a
  store path that is half there. That copy takes a flock in the volume.
- **A concurrency fix is not tested by one stack.** Run two, from two trees that
  really differ, at the same time — `git clone --local` two worktrees, put an
  `eprintln!` marker in `worker-deep-deps` in each, `caos-cli run-tool caos-test
  --only=hello` in both at once — and then check that each `runs/*/bin` points
  at its own `caos-test-stack-inputs` and that each stack's core was built from
  its own tree. A green suite from one of them proves nothing. Diverge `rust/`
  rather than `tests/`, which the core's build never sees.

# Before committing

- **Never read a gate's exit status through a pipe.** `cmd 2>&1 | tail`
  reports `tail`'s status, so a failed command looks like a pass — that happened,
  and the next step ran against a stack that was not up. Use
  `cmd 2>&1 | tail; echo "EXIT=${PIPESTATUS[0]}"`, or don't pipe.
- **`nix build` only sees GIT-TRACKED files.** A flake's source is the git
  tree, so a NEW file that cargo compiles happily is simply absent from the
  build — `mod cc;` failed with "to create the module `cc`, create file
  ...cc.rs" while that exact file sat in the working tree. The error names the
  file it is looking at, which reads as a typo rather than a missing `git add`.
  This is NOT the `src` filter below (a `.rs` file is kept); dirty EDITS to
  tracked files are picked up fine, which is what makes the exception easy to
  forget. `git add` the file before believing a `nix build` failure about it.

- **`run-tool caos-test` does not cover `nix build`.** The suite compiles the tree
  with cargo over the real `rust/crates/` directory; `nix build` compiles a copy
  filtered by the flake's `src`. Anything that filter drops is invisible to a
  green suite — four `include_str!("githist/*.sh")` calls merged under a
  passing run and broke `nix build` on arrival. `tests/lint` now runs
  `tests/lint/lint-flake-src.sh` for the embedded-file case; for anything else the
  filter touches, run `nix build` yourself before committing.
- **A rebuilt `caos` re-keys every worker image, and the one thing that makes
  that true is the RESULT CACHE'S NAMESPACE.** The binary is not in the key and
  cannot be: a worker image's `/bin/caos` is copied in by the flake-builder
  (`std/flake-builder/worker`: `cp /bin/caos "$l/usr/bin/caos"`), and the
  flake-builder is itself part of the core. The core used to be answered by a
  seeder under keys that named only a sentinel and checked-in text, with the
  binary appearing only in the answer, so a rebuilt `caos` left those keys
  unmoved and `run_work_request` (which reads redis BEFORE dispatching) handed
  back the previous deploy's delta. The core is built by the `nix=v1` primitive
  now, under a key that names the flake it is built from, so that particular
  hole is closed at its source; the namespace is kept until the stack has run
  without it, and dropping it is a later step. What it does today is
  `CAOS_CACHE_NAMESPACE`: the nix out path
  of the stack inputs, prefixed onto `caos:result:` keys only, set by
  `stack/bootstrap` for the host stack and by `dev/stack-up` for a dev one.
  A different build is a different namespace, so it cannot read the old answers.
  **If you find yourself reaching for `caosd reset` to make a binary change
  take, the namespace is not reaching the server** — check `serve`'s
  `CAOS_CACHE_NAMESPACE=` line in `logs/serve.log` and the shape of
  `caos:result:*` in redis (bare `caos:result:<hash>` means no prefix).
  This bites only when something calls a NEW VERB on the DEPLOYED (outer)
  stack — `caos-tools/*` do, the suite does not, because it compiles its own
  binaries inside the test stack. The symptom is a worker dying with a plain
  `caos: usage:` listing that is missing the verb you just added.
  Nothing expensive is namespaced: the registry's `flake-<H>`, `deps-<D>` and
  `clean-<name>-` tags, the nix store, and the `caos:image:`/`caos:layer:`
  conversion memos are all keyed by content and stay shared across builds.
- **A `rust/crates/worker-common` change does NOT reach the tools rustc
  compiles, and `nix build && caosd up` does not fix it.** `worker-common` is
  spliced into every source-built std tool by the rustc worker
  (`link(arg("worker-common"), proj.join("worker-common"))`), so adding to it and
  using that addition from, say, `std/llm-step` fails the compile INSIDE the
  stack — `no variant ... named X found for enum Arg` — while a plain
  `cargo build` over `rust/crates/` passes. Every command then fails, including
  `--only=hello`, because llm-step is built while resolving the suite.
  MEASURED, and these are the things it is NOT, each checked:
  - not the cache namespace. `caos-stack-inputs` does move with worker-common
    (`nix eval --raw .#caos-stack-inputs.outPath` differs across the edit) and
    the running server had the new one (`CAOS_CACHE_NAMESPACE` in
    `/proc/<serve>/environ`).
  - not the redis memo. `redis-cli --scan --pattern "caos:result:*"` was EMPTY,
    and `run_work_request` consults only that namespaced key.
  - not `refs/caos/res/`, which is written for clients to fetch and never read
    back as a cache.
  - not `git_ingest` reading `HEAD`: the client repo has NO commits, so
    `is_clean` is false and the content path is taken.
  What it points at instead is the CARGO IMAGE. `std/cargo`'s bake builds the
  root workspace `--offline` and keeps its precompiled `target/`, so the rustc
  worker puts each project at the bake's own baked build directory to keep those
  fingerprints valid — visible as a build path that is IDENTICAL across runs
  with different request hashes
  (`/nix/var/nix/builds/nix-48-107486502/source/worker-common`). That baked tree
  already contains a `worker-common/` from when the image was built, and the
  image is reused by content tag (`cargo: registry hit for clean-cargo-<h>` in
  `logs/publish.log`) — and registry tags are deliberately NOT namespaced. So the
  spliced crate can be the bake's copy rather than the one rustc linked.
  UNTIL THAT IS FIXED: do not put anything a std tool needs into
  `worker-common`. A commit argument, for instance, does not need an
  `Arg::Commit` — `:@=` on a materialized CAS path preserves the object's kind,
  which is how `prepare_merge` has always bound `ours`.
- If this doesn't catch everything, we need to add it to the above step


# Tests

- **A test is an ENTRY, not a script the harness interprets.** `tests/<name>/`
  carries a `.caos-expr`, a `DEPS` and a `worker.sh`, exactly like a std entry,
  and running a test is EVALUATING it (`dev/run-test` does nothing else, plus
  turning the outcome into a verdict). Two consequences worth internalizing:
  - **Naming a dependency resolves it.** `:@=` evaluates any tree carrying a
    `.caos-expr`, not just `--base` (caos-eval's `eval_if_evaluable`), so
    `--rustc:@=DEEP-DEPS/rustc` hands the worker the BUILT image. A worker
    cannot evaluate — its `caos` has `eval-path-then` and no `eval-path` — and
    with this it never needs to.
  - **A client test asks for its worktree.** `:@=` ingests git-tracked paths, so
    a test that drives `caos-cli` names `--base:@=DEEP-DEPS/cli-test` and DEPs on
    `../../dev/cli-test`, whose `/worker` stages the repo and then runs `worker1`.
    Grep `DEPS` for `cli-test` to see which tests are client tests. A worker test
    names `std/bash` and never pays for a repo.
- **`prepare-request` forms a run; `curry` builds an IMAGE.** Handing a curry
  node to `run-request-then` produces an ArgTree the runner does not unwrap, and
  it dies on `caos get /cas/args/worker1` — its own entrypoint arg, missing,
  because the chain below was never merged. Prefer `run-request-then` over
  `run-then` in a staged test: it runs a complete ArgTree unchanged, so no
  `--in` is invented for a callee that does not want one (worker-cargo and
  std/bash-tool both read `--in` in preference to their real argument, so an
  empty one silently shadows it).
- **`/cas/args/base` is the IMAGE, not this job's ArgTree.** A later stage must
  re-bind by name whatever it reads. `--salt` has to ride in EVERY stage for
  that reason: bound only at the top, a fresh `--test-salt` re-runs the first
  container and hits the memo for all the rest.

# Resident workers

- **`/etc/hostname` does not tell two worker containers apart.** Workers on a dev
  stack run `--network=host`, so every container reports the stack container's
  hostname. A resident-worker test that compared hostnames saw "the same
  container" for a daemon that had in fact been replaced. The runner is PID 1 of
  its container, so `/proc/1/stat`'s start time names it (`tests/resident`).
- **No worker has `CAOS_SALT` or `CAOS_JOB_NONCE` in its environment.** A daemon
  outlives its first job, so a copy there would be stale. `caos` reads the nonce
  from `/cas/nonce` and the salt from `/cas/args/salt`. A script that gives the
  salt to a client — `dev/cli-test/worker`, the inner `caos-cli` in
  `dev/test-stack` — read that arg and export `CAOS_SALT` themselves.
- **A message with effects needs a `request-id`, or it is answered from the
  cache.** The cache is checked before dispatch, so a repeated `caos-stack
  status` with the same arguments never reaches the daemon and returns the first
  reply — and a repeated `start` returns a ticket whose stack may be gone.
  `caos-stack` makes `request-id` a required param for that reason; `caos-test`
  does not, because a repeated suite run SHOULD be a hit.
- **A lapsed lease fails the job in flight, and the owner's own late poll gets a
  410.** A runner that sees 410 stops; it does not re-poll. If a daemon dies
  mysteriously after a long quiet stretch, look for `lease lapsed` in the server
  log before suspecting the daemon.
- **`drive`'s token is granted only to a tree `caosd up` has published.** The
  store's reader for it is `git+caos://local?ref=refs/caos/dev&dir=integrations/claude-code/drive`,
  and what a reader approves is fixed when the store is pushed: `drive` as each
  commit then on that ref evaluates it (design/secrets.md). A later `caosd up`
  publishes a commit the store has not seen, so run `caos-cli secrets-push`
  again after it; and an edit to `drive`, or to anything it depends on, makes a
  tree no published commit has. So `caos-stack --cloud-env` and `dev/remove-dev-envs` work straight after
  `nix build && caosd up`, and fail with "drive: no token at
  /secret/claude-oauth-token" once the tree has been edited since — with the same
  message as a missing secret, and nothing in the server log (no grant is recorded,
  so nothing says why).

# Apple / macOS / iOS identifiers

- **Use `com.softmax.caos.*` for every Apple reverse-DNS identifier — never
  `com.athena.*`.** Bundle identifiers (`CFBundleIdentifier` /
  `PRODUCT_BUNDLE_IDENTIFIER`), helper `codesign --identifier` values, `launchd`
  LaunchAgent labels and `.plist` filenames, Keychain `kSecAttrService` names,
  background-task identifiers, and `OSLog` subsystems in CAOS runners and tools
  live under `com.softmax.caos.<component>` (for example,
  `com.softmax.caos.runner.macos`, `com.softmax.caos.runner.ios`,
  `com.softmax.caos.runnerd`, `com.softmax.caos.tunnel`).
