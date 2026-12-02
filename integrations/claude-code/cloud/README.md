# Running a caos session in a cloud container

## Maintaining standalone helpers

The public entrypoints (`bootstrap.go`, `install.go`, `session.go`) must remain
single-file `go run` programs: setup downloads only bootstrap.go, and release
payloads carry the other two. `helpers.go` is the canonical implementation of
lock parsing/pin-directory selection and shell wrapper quoting. `go generate`
embeds the relevant helpers into those standalone files; do not edit generated
blocks. This avoids requiring a local module, additional downloads, or a second
Go compilation at session startup.

Run `go generate` after editing helpers, then `go test ./...` and `go vet ./...`
from this directory (Go plus Python 3; the CLI fixture also uses jq and bash).
Tests reject generated drift and compile all three standalone entrypoints.


A cloud session (claude.ai/code) needs two things: the **client** (`caos mcp
hook` records the session, `caos mcp serve` is the tool server — one
downloaded binary), and a **caos server** to point it at. Neither requires the
repository to carry anything.

The caos server is named by a **ticket**, once, on the setup line —
`--server=caos://<ticket>` — and the client speaks that transport itself
(`design/iroh-transport.md`). The container only ever connects OUT; nothing
listens for an inbound shell, which is what the sandbox refuses.

There is no tunnel process and no local port. This used to be a `dumbpipe`
connector the session hook started on `127.0.0.1:19090`, with a liveness poll, a
`pkill` for a stale one holding the port, and `setsid` to survive Claude Code's
teardown of the hook's process group; all of that is gone. What replaced it is
smaller AND faster: dumbpipe dials the far endpoint once per accepted socket, so
every request paid a fresh connection — the reason `/eval` exists — while
the client now holds ONE connection and opens a stream per request.

## Three programs, run by `go run`

All three run in the container. [`design/cloud-setup.md`](../../../design/cloud-setup.md)
has the measurements behind their shape: the setup script runs on EVERY session,
not once before a snapshot, so there is no cheap phase to defer work to.

| | |
|---|---|
| `bootstrap.go` | stage 1: read the repo's pin, fetch the payload, run stage 2, leave the session ready |
| `install.go` | stage 2: put the package in place and write Claude Code's configuration |
| `session.go` | the `SessionStart` hook: check the install against the checkout's pin, say which caos this is |

**Two stages, because the installer is part of the payload.** Stage 1 is the only
thing fetched from `--base`; it then runs the `install.go` it finds in the
release (or, in dev mode, in the `--dev-commit`), so an edit to the installer
reaches the next session with no push. Stage 1 re-execs the dev tree's own copy
of itself for the same reason.

**Stdlib only, and `curl`/`git` rather than `net/http`.** A module fetch would
have to reach `proxy.golang.org`, and the setup phase is the phase that answers
503 for every n0 relay; importing `net/http` also doubles the cold compile (5.7s
against 2.8s) for something `curl` already does. A warm `go run` is 63ms, and by
the time the hook runs, two Go programs have already primed the container's build
cache.

`tests/cloud-setup` covers both stages against fixture trees — a checkout that
pins caos, a release-shaped package, a dev-shaped tree — with no network and no
server. Before it, nothing tested any of this but a four-minute cloud round trip.

## The session starts from a CLIENT repo, not from the code

The repository a session opens is a **caos client repo** — a handful of text
files that pin a caos and mount its `std/`. `softmax-universe/caos-session` is the one
to fork; its shape is spelled out under *Configuring the environment* below,
so this does not depend on being able to open it. The code to work on is
**imported into the session** by the agent's `caos-std/import-source` tool — the
server fetches it from GitHub directly, so nothing is cloned into the container
and nothing is pushed out of it.

That is what makes starting a session cheap on a large repository, and the
mechanism is the whole of the reason. The old arrangement checked the TARGET
repo out shallow, then had to unshallow it in the session hook — `caos` pushes
the workspace commit and a push packs its whole reachable graph, so the history
had to be present — and then pushed that graph to the server. All of it scaled
with the repository, and all of it landed before the first turn. Now the
server fetches the repository itself, once, and the container's checkout is the
client repo.

The unshallow is kept rather than deleted — a fork that accumulates history
still needs it — but it runs in the setup phase now rather than in the hook,
where it was measured at +3s on a client repo. Nothing a session does has to wait
for it there.
What a large TARGET repository costs was not measured before the change and is
not claimed here; what changed is that it is no longer on this path at all.

The client repo is also the **version knob**. Stage 1 reads its `flake.lock`
before installing anything, so the client binary, the tools and the tree the
session evaluates all come from the commit the repo pins. **But a re-pin does not
re-run setup.** An environment caches its setup and re-runs it only when the
setup text changes, while it fetches the repo before every session — so moving
the pin moves the checkout and leaves the install behind. The session hook reads
the lock again and compares it with the `pin=` setup stamped; on a mismatch it
prints `STALE INSTALL` naming both and blocks every call the way a stale dev
install is blocked (below). Change the setup line (its first-line date will do)
and start a new session. The hook cannot install the new pin itself: Claude Code
has already started on the old files by the time it runs.

The step is named by locator, pinned to the commit the client was built from:
`--llm-step:@@=github:<repo>?rev=<sha>&dir=std/llm-step`. `caos mcp` reads no
checkout, so a path in one (`caos-std/llm-step`) names nothing. That locator is
also what a `reader:@@=` grant on caos's `std/llm-step` matches (SPEC.md,
"Secrets"). The server, the content a new session starts from, and the
secret readers are arguments of their own (`--server`, before `mcp` because
it is the client's global flag; `--base:@@=` and `--secret-readers` after it); setup computes the content locator from the checkout's
`origin` and `HEAD` when it is on GitHub, so what is not committed and pushed is
not in the session.

Claude Code's own configuration is still user-level in the container, so one
environment serves every repo. Three routes were possible; only one works:

| source | |
|---|---|
| repo `.claude/settings.json` | works, but is a file in every repository |
| managed settings | ruled out — an Anthropic-hosted session "doesn't read a device's MDM profile or file" |
| **user-level settings written by the setup script** | **what this uses** |

Measured: a setup script that wrote `settings.json` into every candidate home
found the hooks firing from `/root`. The CLI runs as root, even though the repo
sits at `/home/user/repo` and Claude's own state under `/home/claude/.claude`.
All three are written anyway; it costs nothing.

Nothing has to be committed to a session repo for it to reach a server, either:
stage 1 writes the server into the configuration as the client's global
`--server=<url>`, ahead of `mcp` on every `caos mcp` command
(`caos --server=<url> mcp hook ...`), and adds nothing to the checkout. That is the only place a
server is named.

**The checkout is there before the setup script runs**, which is what lets the
pin be read that early — and reading it early matters, because work done after
the snapshot is paid by every session. Measured from a session's
`env_manager_log`: `Cloned from seed bundle` precedes `Running setup script`.

A repo that pins no caos is a misconfigured environment and setup **fails**,
naming what is missing. It does not fall back to the `--base` in the settings
form: that names a branch, and a client installed from a moving head would be a
client from a different tree than the tools it drives.

See [`../drive`](../drive) for starting one.

## Configuring the environment

**Repository**: a caos client repo — fork `softmax-universe/caos-session` and point the
environment at your fork. It is four things, and nothing else:

```
caos-std/flake.nix       a `caos` input pinned by revision — the version knob
caos-std/flake.lock      (the flake and its lock live beside the expression)
caos-std/.caos-expr      one line, mounting that input's std/ here (--output-path=.)
AGENTS.md (+ CLAUDE.md)  what the agent is told at the start of every session
```

The expression is the `std/flake-input-loader` line from
[`design/flake-inputs.md`](../../../design/flake-inputs.md) ("Consumer root"),
on **one** line — `eval` splits on lines, so a trailing `\` is a token rather
than a continuation.

**Where the pin lives.** Setup reads the pin from `caos-std/` when that
directory has a `flake.lock`, and from the repository root otherwise, so both
layouts work. The `caos-std/` layout is the one to prefer for a session: the
loader is then run over a directory that does not change as the session does,
so it is answered from cache instead of re-run before every tool call. A repo
that builds with a flake of its own keeps the older layout — `flake.nix`,
`flake.lock` and `.caos-expr` at the root with `--output-path=caos-std`, and a
`.gitignore` for the mount point, which must not exist as a real directory.
A `.` at the root is refused: it would replace the whole session with std.

**Setup script**: paste these two lines into the environment's "Setup script"
field (swap `main` for a branch or commit to test a change to the *bootstrap
scripts* — everything else is read back out of it):

```
B=https://raw.githubusercontent.com/softmax-universe/caos/main
curl -fsSL "$B/integrations/claude-code/cloud/bootstrap.go" -o /tmp/caos-bootstrap.go
go run /tmp/caos-bootstrap.go --base="$B" --server=caos://<ticket> \
  --secret-readers=<key>
```

`go1.24.7` is on the box at `/usr/local/go/bin/go`, and a single stdlib-only file
with no `go.mod` runs and leaves no artifacts.

This `--base` says where `bootstrap.go` comes from, and **only** that. It does
not choose the caos that gets installed — the repository's `flake.lock` does, and
stage 1 accepts nothing but a full
commit sha, so the branch here can never become the client. A repository that
pins no caos does not fall back to this branch; setup fails, naming what is
missing. The line above then never needs editing
again.

**The server**: `--server=` on the line above, **required**, holding either —
- `caos://<ticket>` — what `caosd ticket` prints on the machine running the
  server (brought up with `caosd up --iroh`). Reachable from anywhere.
- a plain `http://…` URL, when the server is reachable without one.

**No environment variable.** `CAOS_SERVER_URL` is not read. The setup phase
cannot see the environment's variables, and one ticket in one place cannot fall
out of step with itself. A setup line with no `--server` fails immediately.

It is a **credential** when it is a ticket: whoever holds it can drive
that server, which runs containers and holds every secret. The status tool
redacts it rather than printing it for a model to quote, and the stamps stage 1
writes carry the revision but never the ticket.

**Secrets** — the model key, a GitHub token for private repositories — live
in your own secret store on the server (SPEC.md, "Secrets"), pushed from your
machine with `caos-cli secrets-push`. The setup line names it:

- `--secret-readers=<key>` — the SecretReaderKey `caos-cli secrets-init`
  printed. It is a credential: whoever holds it can run with your secrets.

A secret, or a grant, pushed later needs no change here.

**Network access**: the environment's normal egress is enough. GitHub (the
client), `api.anthropic.com`, and iroh's relays are reachable from a SESSION;
the setup phase is a different path and refuses the n0 relays (see *Dev mode*
below, which is the only thing that needs them that early).

One thing the container needs that a laptop does not: the **OS trust store**.
Egress here is a TLS-intercepting proxy, so the relay presents the proxy's
certificate, which chains to a CA only the system knows about — a build using
iroh's compiled-in Mozilla roots reaches NO relay while curl and git on the same
host are fine. `caos_iroh::endpoint_builder` asks for the system store and
honors `HTTPS_PROXY`, and the release checks the built helper for the markers
that prove it.

## Dev mode: the whole install package from your own caosd

A third line on the setup command runs the session against the caos on your
machine, with no push and no CI:

```
B=https://raw.githubusercontent.com/softmax-universe/caos/main
curl -fsSL "$B/integrations/claude-code/cloud/bootstrap.go" -o /tmp/caos-bootstrap.go
go run /tmp/caos-bootstrap.go --base="$B" --server=caos://<ticket> \
  --dev-commit=<sha>
```

`caosd up --iroh` publishes the working checkout to `refs/caos/dev` on that
server: one commit carrying the tree and the x86_64 binaries built from it. It
prints `--dev-commit=<sha>` for that commit; **put it on the setup line after
every publish.** A cloud environment caches its setup and re-runs it only when
the setup text changes, so a line that did not name the commit kept serving the
install from whichever publish it last ran against. Stage 1 refuses to run
unless the server's `refs/caos/dev` is the named commit, so a line that is
behind the stack fails in setup, naming both commits, rather than running an
older tree. A CACHED setup is not asked again, so the session hook repeats the
comparison every session. When the stack has been republished since, it prints
`STALE DEV INSTALL` into the session and leaves a marker that makes the `caos`
wrapper exit 2 on every call, so each prompt and each caos tool call is blocked
with that message until a new session starts from an updated setup line.

Stage 1 fetches that commit and takes **everything** from it — the client,
`git-remote-caos`, `settings.json`, `mcp.json`, the installer, the session hook,
and stage 1 itself (re-exec'd once from the dev tree, handed the tree it already
fetched, so an edit to stage 1 is in the package like anything else). It then
mints a commit that is HEAD with `.caos-expr` and `flake.lock` pointed at
`git+caos://…?rev=<dev>`, pushes it to the server, and names it to the client as the
session's content (`--base:@@=git+caos://local?rev=<seed>`).

**Only that commit carries the dev pin; the checkout is left as cloned.** Blobs
go in with `hash-object`, the tree through a throwaway index, the commit through
`commit-tree`, so nothing on disk changes and Claude Code's stop hook has no diff
to report. What makes that sufficient is that `caos mcp` reads no checkout: it is
told the commit by locator, and the server fetches it. The files never had to be
rewritten in place, which would leave a dirty checkout holding a ticket.

It is an **argument, not an environment variable**: the setup phase does not get
the environment's variables at all.

Two things are less obvious and both cost a session to find:

- **The committed GitHub pin is still required**, as a bootstrap. Fetching over
  `caos://` needs `git-remote-caos`, and the release install is what puts it on
  PATH; the dev package then replaces everything it laid down.
- **`--base:@@=` goes on the hook, and on the tool server too.** The hook — not
  `mcp serve` — is what creates a session, and without it the session
  would start without code. Dev mode also names the step as
  `git+caos://local?rev=<dev>&dir=std/llm-step`: the pinned commit's step has no
  record mode. Any one missing runs your client against the *committed* tools,
  the half-update the whole arrangement exists to prevent. Nothing points at the
  seed commit in a checkout, so a `git push` cannot carry the ticket it contains.

`/usr/local/share/caos/dev-stamp` is written last, once every step has
succeeded; `help` and the session hook both report from it, and each
step is fatal, so the file existing is the claim.

**The relay has to be one of yours.** The setup phase reaches the network
through a TLS-terminating gateway that answers **503** for all seven n0 relays
(measured; controls on the same network pass), while the session hook, which
egresses through a local `CONNECT` proxy, reaches them fine. A dev stack's
ticket carries only private addresses, so the relay is the only path — run
`iroh-relay --dev` on a host of your own and point `CAOS_IROH_RELAY` at it
(`prod/caosd/configuration.nix` has a unit for it). **Port 80 or 443 only**:
both phases carry standard ports and time out on anything else.

## The ticket keeps working; a re-keyed server does not

A ticket carries the server's endpoint id and its token, both persisted under
`$CAOS_DATA/stack/iroh/`. Restart, reboot, sleep — the same ticket keeps
working, which is why one lives in the environment indefinitely.

What invalidates it is `caosd reset`, which wipes that directory and mints a new
identity. The env's ticket then names an endpoint nobody answers for, and iroh's
relay swallows the connection rather than refusing it — so it presents as
`help: server: cannot reach the CAOS server … timeout` and a hanging
`git ls-remote caos`, indistinguishable from a network fault, which it is not.
`caosd ticket` on the server prints the current one; its prefix must match the
environment's.

## What is proven

Measured end to end, a fresh session on a correctly-ticketed environment:

- **hooks fire** — `SessionStart` reports which caos this is;
  `UserPromptSubmit`/`Stop`/`PreToolUse` record the session.
- **the MCP tool server is picked up** — the declaration in `/root/.claude.json`
  is honored, `caos mcp serve` is spawned, and the model can call it.
- **the five fixed tools answer** — `help`, `run`, `start`, `result` and
  `eval-path` (`../../rust/crates/caos-cli/MCP.md`); `caos-std/read` runs by path.

The remaining latency is Anthropic's ~2 minutes of provisioning and init, which
is fixed on their side; the first session against a step-tree the server has
never built also waits out one rustc compile, and only that first one.

Moving the pin does NOT by itself force a rebuild — `std/llm-step`'s tree is
content-addressed, so a caos commit that does not touch it resolves to the same
oid and stays a memo hit.

**A session whose prompt is recorded but never takes a turn has a step that will
not resolve.** `UserPromptSubmit` cannot form a request without the server
resolving `--llm-step`, so a broken locator shows as a hook error, not a model
error. `help` with no path in the session says whether the server is reachable
and prints the diagnostics; the hook log (`CAOS_CC_HOOK_LOG`) has the reason.

## The setup-time budget

The setup script is asked to finish in roughly five minutes, and a cold
`nix build` of this tree will not fit. Measured, the whole of stage 1 and stage 2
is **~15s**: a release download, and on the dev path a `refs/caos/dev` fetch.
Nothing compiles in the container but the two Go programs themselves.

Deferring work to a hook buys nothing, and that is the correction this
arrangement is built on: the setup script runs on **every** session, so there is
no cheap phase and no expensive one. What is left in the hook is there because
only a session can do it: compare the install with the checkout's pin, and ask
the server what it serves as `refs/caos/dev`.

## A separate, untested direction: the stack in the container

Everything above points the session at an EXTERNAL caos server by ticket.
Running the caos stack INSIDE the cloud container is a different thing and is not
done here — the VM has `docker`/`dockerd`, but caos runs containers that run
containers, and whether nested/privileged workloads are permitted is unmeasured.
Only pursue it if the external-server model proves insufficient.
