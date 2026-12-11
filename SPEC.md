# Work -- request and response

A WorkRequest is:
- an ArgTree: a git tree containing named args:
    - image: See below
    - other args, by agreement between the caller and the worker, all as git files/trees/commits
    - salt (optional): a string that is used to invalidate the cache
- stack

A WorkResult is a git object, containing whatever the worker chose to return

WorkRequest contains ArgTree, stack, etc #todo
- The ArgTree is the cache key

We generally talk about ArgTrees, not images. An image is just one arg (see
below), so one simple ArgTree is one that only contains an image; richer
ArgTrees carry other args alongside it. Passing around ArgTrees rather than
images is what makes currying (below) a uniform operation.

Also note in calling that rebinding existing args is an error #todo

## Submitting work

A client puts what a request needs into caos git, then makes one call: run
this request (a base and args) against this tree. An arg is a literal, an
object, a locator, or a path in the tree. The server does the rest: every
evaluation, forming the ArgTree, and running it. A client never walks a tree
itself — a walk costs a round trip per node, and evaluation is where the server
grants secrets.

# Forming an ArgTree

The simplest ArgTree is one that only specifies an image

## Docker digest

image = "docker://<docker url>" (a string), using an `@sha256:<digest>`, not a
tag. The server rejects tag-based refs before pulling or running them. The same
rule applies to the Docker base embedded in a git-tree image.

## A flake

image = git tree, containing a flake.nix and flake.lock, which are used to build the image

## Git-tree image

image = git tree with the following structure:
- base: an image ref
- overlay (optional): a git tree that will sit on top of the base
    - non-standard ownership or perms can be represented with a sidecar foo.caosmeta file for a given file foo
- env: #todo

## Currying

Currying takes an ArgTree and args and returns a new ArgTree, binding the existing args and the new args

Curry shall fail if passed an arg that is already defined in the WorkRequest

# Workers

When caos gets a WorkRequest, it builds the image specified by the ArgTree. When doing this, it adds a few pieces to the image:
- /bin/caos: the binary used by the worker to communicate with caos
- a worker user, distinct from root, so that caos can prevent the worker from tampering with content-addressable files

Add more about the contract with the worker #todo
- get/put, unreadable files, +x preservation
- /cas/out
- run-then, map-then

## Resident workers

A worker normally ends with its job. A worker in an image that declares
`CAOS_RESIDENT=1` may instead call `caos next` when it finishes one: the runner
posts the result, polls for the next job of the same instance and hands it back
at `/cas/args`, and the same process handles it. The image declares residency, a
lifetime cap (`CAOS_RESIDENT_MAX_SECS`) and a grace period between SIGTERM and
SIGKILL (`CAOS_RESIDENT_GRACE_SECS`); a caller cannot ask for any of them.

An INSTANCE is named by the reserved `affinity` arg. The server gives each
`(base, affinity)` at most one owner runner and queues every job for the key
behind it, in arrival order, so one instance is never run twice at once and no
caller has to guess whether it is busy or gone. The owner renews a lease from a
thread of its own; if the lease lapses, the job in flight fails (uncached) and
the queue is re-dispatched. Eviction, the lifetime cap or an exit ends an
instance, and the next message for it wakes a new one. There is no start
operation: a message for an instance with no owner runs on any runner, whose
worker brings the daemon up. See `design/daemons.md` and, for the wire
protocol, `design/runner-protocol.md`.

Between jobs a resident worker keeps the rest of `/cas`, `/tmp` and its
processes, and loses `/cas/args` (and its `salt`), `/cas/out`, `/cas/out-trace`,
`/cas/nonce` and `/secret`. A worker's environment carries neither `CAOS_SALT` nor
`CAOS_JOB_NONCE`: `caos` reads the nonce from `/cas/nonce` and the salt from
`/cas/args/salt`, and a script that needs the salt for a client reads that arg. A
result must still depend only on the ArgTree and the instance's declared state;
hidden in-memory state breaks
the cache silently, and that is the daemon author's responsibility.

`request-id` is the name for an ordinary arg that makes otherwise identical
requests distinct ArgTrees; it is the caller's answer to memoization, and the
server gives it no meaning. It is unrelated to the job NONCE, the server's
rendezvous id for one claimed job, which is not in the ArgTree.

# Principles of reliability

Caos is reliable because:
- It dies when unexpected things happen, rather than trying to recover from errors that we didn't anticipate or don't understand
- It checks for and fixes expected issues
    - If we expect a directory, create it if necessary each time we start
    - If we expect settings on a git repo, set them each time we start
- Work is deterministic
    - The results are cached, so they need to be at least deterministic enough to satisfy the caller. For example, tests include timing info and llm results are random, but both are sufficiently deterministic for their callers

# Principles of performance

Caos is fast because:
- It caches work based on the ArgTree. The same work is never run a second time
- It takes pains to narrow trees before using them as keys, to avoid cache misses
    - For example, std/caos-build narrows the tree to just what the flake needs to build the stackbuilder image. Then it passes just the source files when running the stack-builder to build a stack
    - Compare with calculating custom keys based on a subset of the data: this causes stale values when it goes wrong
    - Compare with
- It calculates keys quickly:
    - Calculating nix paths on a cold worker took 10+ seconds. We no longer do that
    - We make git's hash code fast -- even in debug builds (the default at the moment), we are careful to keep our dependencies optimized so that hashing is fast
- It sips from git. Instead of materializing a whole tree or subtree, each step only loads what it needs
- It pushes to git only what's new

Two things need to be fast:
- Primary: Rebuild and retest everything: `time result/bin/caos-cli run-tool caos-test --test-salt=$(date --iso=s)`
    - This doesn't rebuild the stack-builder image from the flake, because that's just a function of the flake and is cached in docker
- Secondary: Build and restart on the host: `time nix build && time result/bin/caosd up`. Not part of the normal dev loop

We have various kinds of salt to control what work gets redone:
- `CAOS_SALT=$(date --iso=s)` to rerun all caos workers (but not rebuild flakes, which do not include this in their key)
- `run-tool caos-test --test-salt=$(date --iso=s)` to rerun all tests

If these become slow:
- Sample `ps` during a run

# CaosTools

**Status:** built, in the minimal form below. The "Not built" list at the end of
this section is the rest, and none of it is assumed anywhere.

A CaosTool is an ArgTree designed to be run by an agent, distinguished from any
other ArgTree by carrying a `help` argument that describes the arguments it
accepts. A tool is therefore any directory in the session whose
`.caos-expr` binds a `--help`. There is no registry, no reserved directory name,
and nothing enumerates them.

Two built-in tools address one by PATH:

- `tool_help --path=<session path>` returns that tool's description and
  parameters. It evaluates the path, including the target expression, and reads
  the resulting ArgTree's `help` binding. This can build the tool; it does not
  invoke it. Missing paths and invalid tools are recoverable tool errors.
  Missing paths also name sibling directories.
- `run_tool --path=<session path> --arguments=<object>` evaluates the same
  path, validates arguments against the evaluated help, and invokes the tool.
  An undeclared argument, a missing required one, or a non-string value is
  answered as an error tool_result before invocation.

Additionally a human runs a tool with `caos-cli run-tool <path> [--k=v ...]`.

**Agents discover tools from documentation** — a repository's own `AGENTS.md`,
README or design docs — not from a listing. That is the whole point of the
change: enumerating them meant injecting every source tree's tools into the
system prompt, so a session that gained a source tree mid-run re-keyed the
prompt and grew it per tree. Naming a path instead makes the tool list
TREE-INDEPENDENT, which is also what lets `caos mcp` offer a FIXED list of five tools and
makes a client that ignores `tools/list_changed` correct rather than stale. The
price is real and deliberate: an undocumented tool is invisible. Prose may drift
from the tool; `tool_help` is the authority.

**WHAT IS REGISTERED IS WHAT HAS NO PATH.** A tool that lives in caos' `std/` is
reachable as `caos-std/<name>` from any session whose tree mounts caos
through `std/flake-input-loader` (`design/flake-inputs.md`), so `tool_help`
describes it and `run_tool` runs it. Registering it as well would be a second way
to call one thing, and the two can disagree about which version runs — the
harness's copy against the tree's. So the registry holds only what implements no
entry and therefore has no path: the file tools, `grep`, the git readers, the
subagent and async tools, and `tool_help`/`run_tool` themselves. `std/README.md`
is the index for the rest. Importing and publishing are std entries
(`caos-std/import-source`, `caos-std/publish-source` and the stack tools), so
nothing registers them.

## Resolution

A path names a tree and a tool within it: the session-path prefix selects
the source tree, and the remainder is evaluated against THAT TREE'S ROOT. Both
halves matter. Evaluating against the session root instead would skip a
repository's root `.caos-expr`, so `--base:@=DEEP-DEPS/<x>` inside the tool
would resolve to nothing. And it is why a human's `run-tool` lands on the same
ArgTree: the human has one source tree — the worktree — so the prefix is empty
and the remainder is the whole path.

Both tools use ordinary CAOS evaluation, including its dependency-resolution
semantics. Thus a root expression may generate a `tools/check` directory absent
from the stored tree: both tools can reach and evaluate it.

Resolution uses the current session snapshot on every call. The
definition's evaluated tree is separate from the input: where a tool sits
decides which definition runs, never what it runs over. A tool that declared
`@root` is given the object at its `root` path and nothing else of the session;
one that did not is given only its arguments.

Resolution is the SERVER's. `caos mcp` records the call and hands it to the
step, which asks for the tool's path exactly as `eval_path` does — an
evaluation continuation the server walks. Nothing about a tool is worked out on
the client, which is what lets a session run entirely from the commit it was
started from: a client repo mounts caos through a `:@@=` pin, and caosd
resolves that pin (design/flake-inputs.md). The client used to pre-resolve tool
paths against its own checkout, because the server could not follow a locator;
that was a second resolver, and two resolvers can disagree about which version
of a tool runs.

## Help text

The `help` string is a JAVADOC comment, and it is authored as a HERE-STRING in
the expression itself (design/caos-expr.md):

```
HELP=<<END
Print one test's complete record from a `test` run.
@param hash The hash the `test` report prints beside a test's name.
END
curry --base:@=DEEP-DEPS/bash --worker1:@=worker.sh --help=$HELP
```

Authoring it there rather than in the script is what SPLITS the two identities:
a `.caos-expr` is stripped from the tree its own expression is evaluated
against, so editing the docs re-keys the tool's ArgTree — the thing a caller
runs — and re-keys NOTHING the tool builds from.

The free text before the first block tag is the tool's description (a tool
with none gets a placeholder); `@param` tags declare the parameters:
- `@param <name> <description>` — a REQUIRED parameter
- `@param [<name>] <description>` — an OPTIONAL parameter

The bracketed name is the one extension over stock javadoc, which has no
notion of an optional parameter.

These bare tags are flags:
- `@writer` — this tool PROPOSES A CHANGE to the tree it is run on, rather
  than returning a value. Absent means READ-ONLY, which is the default because
  it is the safe reading of a tool that forgot to say
- `@root` — the tool takes a REQUIRED `root` parameter, a path relative to the
  session, and is given the object there as `/cas/args/root`: a blob for a
  file, a tree for a directory, a commit for a gitlink (which is how a reader
  walks history), and nothing when nothing is there. No other part of the
  session reaches it; another tree it needs is a `{tree}` or `{commit}`
  parameter (design/tool-contract.md, "`root`"). Absent means the tool reads
  nothing of the session: see "Receiving args"
- `@request-id` — the tool reads or changes something outside caos, so a
  result must never be reused by a later call that merely has the same
  arguments. It gets an optional `request-id` parameter, which the harness
  fills with the tool call's id when the caller leaves it out. A caller may
  pass its own value to share one result between calls on purpose
  (design/tool-contract.md, "`@request-id`")
- `@op <name>` — the tool is an OPERATION OF THE STEP, run in process because
  it writes the session's own records: the subagent and async entries
  (`agent-spawn`, `agent-wait`, `agent-harvest`, `run-async`)

`@in`, `@git`, `@scope` and `@call` were removed (design/tool-contract.md,
"Tags"): `@root` replaced the first three and `@request-id` the last. A help
that still declares one is reported with what replaced it, and the tag is
ignored.

The tags live in the help rather than as their own args so that `tool_help` can
report it WITHOUT EVALUATING: "will this change my tree?" is the second most
important fact about a tool, so the description has to carry it, and an arg
would be readable only by building the tool. It also costs no reserved name.

**A tag this parser cannot act on is reported, never absorbed.** A misspelled
`@writer` would otherwise leave a writer read-only — and a read-only tool's
proposal is discarded as a value, so the edit simply does not happen, with no
error anywhere. `@params x` is likewise not `@param` with `s x` after it; it
once minted an arg named `s` and lost the real one.

Arg names are `[a-z][a-z0-9-]*`. `worker1`, `base`, `salt` and `help` are
refused: the interpreter, or the tool's own expression, binds
those itself and currying SHALL fail on a rebind. A malformed `@param` tag is
skipped with a message, never silently turned into an arg the model cannot use.

A parameter is a STRING unless it says otherwise, because every arg reaches the
script as a blob whatever JSON type it left the model as. `@param {<type>}
<name>` declares another: `{string}` is the default said out loud, and
`{array}` is a list of strings, which the model sends as a JSON array and which
is CURRIED AS ONE NEWLINE-SEPARATED BLOB — all an arg can be by the time a
script reads it. `{tree}` and `{commit}` bind the OBJECT rather than
bytes naming it, so the script finds a real tree or commit at
`/cas/args/<name>`. An UNKNOWN type fails the whole tag rather than falling back
to a string, because silently narrowing an array parameter takes a capability
away with nothing to notice.

An object parameter is still a STRING to the model — it NAMES one:

- `{tree}` takes a SESSION-RELATIVE PATH or a tree hash. The path resolves
  against the session tree, not the source tree the tool runs in; that is
  the vocabulary the model has, and the only one that can name a tree OTHER
  than the one the tool is running over
- `{commit}` takes a hash, and only a hash. A path cannot name a commit because
  `caos resolve` traverses a gitlink to the tree inside it, so a path is
  refused with that explanation rather than quietly yielding a tree
- `:@@=` is never offered to an agent. The server resolves locators, so it
  could be — what it cannot be is SAFE: a locator says fetch this URL, and an
  argument is the one part of a call the model writes freely

The naming rule rides in the parameter's DESCRIPTION, since that is all the
model sees. Resolution happens when the call is validated, and what is carried
onward is an OID: the curry happens in a later worker invocation than the
validation, and a `/cas` path from the earlier one means nothing in the later.
A commit then binds as `:@=` on a freshly materialized path, which preserves
its kind — the way `merge` binds `ours`, and the reason no new arg type is
needed for one. `tool_help` states each one's name,
whether it is required, and its documentation as prose rather than as a JSON
schema — the model reads it, and a schema dump is the registry that was just
removed. A tool with no `@param` tags takes no parameters, and one that
declares no `@root` either has no input beyond its own expression.

## Invocation

- The job is `curry(<tool arg tree>, <declared args>)`, where
  `<tool arg tree>` is what evaluating the tool's path yields, and the
  declared args include the object at `root` for a tool that declared `@root`
- Evaluation happens where blocking is legal. A worker may not block, so the
  agent's harness tail-calls `eval-path-then` and curries in the callback
  (design/map-then.md); `caos-cli run-tool` evaluates directly. Both land on
  the same ArgTree, so a hand-run and an agent call are one cache entry
- Args are part of the ArgTree, and the ArgTree is the cache key. The same
  tool called with different args is a different job; a repeat of either is a
  cache hit. Tools need no keying logic of their own

## Receiving args

- A bound arg lands at `/cas/args/<name>`, a lazy placeholder like any other
  arg — `caos get` it before reading. **`/cas/args/root`, not `/cas/root`**
- An omitted optional arg simply does not exist; test with `[ -e ]`
- Values are never shell-interpolated. They are argv elements to `caos curry`,
  then bytes in a file
- An `{array}` parameter arrives as one blob of NEWLINE-SEPARATED elements

**Only a `@root` tool receives anything of the session, and only the object
at its root.** A tree is the biggest thing that can enter an ArgTree, and the
ArgTree is the cache key, so binding one a tool never reads makes it re-key on
every edit to a tree it ignores: `caos-test-result`, whose entire input is a
hash, could not hit the memo twice in a row. For the same reason a `@root`
tool's key is its root object and its arguments, so `edit` re-keys only when
its own file changes. The registered `grep` binds only the scope it searches,
by its own dispatch.

## Returning a result

The result is a git object whose shape the tool chooses. Three conventions,
applied identically by `run-tool` and by the agent harness:

- a BLOB — printed verbatim. The shape for a tool whose answer is text
- a tree with a `report` file — the report is printed, and a `FAILED` banner
  in it marks the call a failure. Do NOT use this shape for a tool that
  returns arbitrary logs, which say `FAILED` all the time
- any other tree — its top-level listing is shown

Long results are truncated by keeping the TAIL, so a tool SHALL put its
summary and its diagnostics last.

A tool's printed answer SHALL be the same for both callers. A convention that
shows the human more than the agent — as an extra pass over the result tree
once did — makes the tool untestable through the surface an agent uses. If a
result needs more detail than its report carries, expose the detail as ANOTHER
TOOL taking a hash (`caos-test` and `caos-test-result`), not as richer printing.

## Writers

A tool that declares `@writer` PROPOSES A CHANGE instead of returning a value.
With `@root`, which every std writer declares, its result is a tree of
`stdout`, `failed`, `root` or `deleted`, and `commit-message`; the harness puts
the new object at the root path and rewrites everything above it
(design/tool-contract.md, "The result" and "Applying a writer's result"). A
writer without `@root` still returns the older `{prop, out, message?,
failed?}`, applied to the tree its path selected:

- `prop` — the proposal. A TREE, and the harness mints the commit, which is
  what lets almost every writer never handle a commit at all; or a COMMIT, for
  the one case a second parent justifies (`merge`). A returned commit MUST
  descend from the commit the tool was given: `reconcile` errors rather than
  conflicts otherwise, so the harness checks it first and answers with an
  error tool_result naming the tool and both commits
- `out` — the text the model reads. REQUIRED: substituting a generic line for
  a tool that forgot it would hide the tool's silence behind the harness's
  voice
- `message` — an optional commit message, used when the harness mints. Without
  it the mint falls back to the tool's path
- `failed` — present means the call failed. A marker entry rather than a banner
  in `out`, because `out` is arbitrary logs and a build that printed `FAILED`
  in passing would condemn a good proposal

**NO TOOL'S WRITER-NESS DEPENDS ON ITS NAME.** Every writer declares itself:
`std/bash-tool` and `std/merge` carry `@writer` in their own `.caos-expr`, and
the harness reads it there. What remains keyed by name in
`callback_result` is `grep`'s renderer for its sparse match tree and the
subagent join — presentation and plumbing, not the right to change a tree.

**SCOPE comes from the invocation, not the declaration.** A writer run on a
source tree returns a source commit; one run on the session returns a
session commit. The path the caller named already decides which, so the
declaration says only WHETHER a tool writes, never where.

A writer's `out` SHALL be its own. Composing it in the harness — as the merge
conflict report once was — makes the tool's answer depend on who ran it, which
is the same reason the `help` lives in the expression.

## Failure

- A caller's mistake — a path that is not a tool, a missing required arg, an
  undeclared one, a non-scalar value — is answered as an error tool_result the
  model can read and correct. The tool's own run never launches (the path
  evaluation may still have happened; it is not the tool)
- A tool's own EXPECTED failures SHALL be values too, not job errors: a tool
  is often called precisely because something already went wrong, and a job
  error there takes the agent's turn down with it
- Unexpected failures die, per the reliability principles above

## A session's history is trusted

**A writer checks what it adds; nobody re-checks what is already there.**
Everything in a session's history was written by caos, and every writer
mints its transition through `apply`, which checks it against the parent's
state before it is pushed. So a reader — `caos mcp`'s hooks and tool server,
the tui, `llm-step`, `run-and-update-ref` — opens the head it fetched and uses
it. `fetch_head` (`caos-cli`) says so where the head is read.

The reason is cost, and it is not small. `validate_spine` replays every
transition back to the root, and most readers are fresh processes: each hook is
one, and each tool call is an `llm-step` container. A 446-commit session
took 2.3s to validate in a local release build, so every tool call and every
hook grew with the length of the session, until a long session's prompt hook
outlived its timeout and every tool call of that turn was refused.

`validate_spine` remains for checking what is NEW: a child session
`llm-step` has just minted, and tests that check what the client writes.

## Not built

Everything here was considered and deliberately deferred. Nothing above depends
on any of it, and each is written down because the reason is easy to lose.

- **Describing a tool evaluates it.** `tool_help` reads help from the evaluated
  ArgTree, so describing a compiled tool may build it. Skipping the target
  expression is a possible performance optimization when help is in its text.
- **`caos-std/README.md` cannot be READ.** It is the index a model is pointed at,
  and `caos-std/` exists only in the EVALUATED session tree, so the file
  tools — which do not evaluate — cannot open it. The system prompt names the std
  tools inline instead of naming the file.
- **`merge` is still reached by NAME**, for the reason under "What is registered
  is what has no path" above: it needs its source tree's commit, and `run_tool`
  binds a tree.
- **`caos-cli run-tool` and `caos-cli run` are still separate verbs**, and
  `run-tool` does not validate against the help, so "both callers build the same
  ArgTree" is a goal rather than an invariant.
- **A `path:` locator has no answer any more.** It names a live directory on
  the machine that wrote the expression, and the only resolver is the server,
  which is not that machine. Refused by name; `:@=` covers a path in the
  repository being evaluated, which is what it was almost always used for.

# Secrets

**Status:** built. The tui (rust/crates/caos-cli/TUI.md) predates it and is
probably broken.

## Problem

Some tools need secrets: the github-push tool needs an auth token, and there will be many like it. But:
- we don't want secrets in content-addressed stores, where they might leak
- we don't want secrets in keys, because we don't want to invalidate (most) keys if a secret is rotated
- we don't want secrets in one worker/arg tree to be able to be read from it by another worker
- a session must be able to use a secret, or a new grant, added after it started. A cloud session's environment is fixed when the session starts

## Store

- A user's secrets are a directory on their own machine, identified by a key
  pair: a private **SecretWriterKey** and its public **SecretReaderKey**. The
  directory is the only copy they keep: the server never returns a value.
- `caos-cli secrets-push` sends the directory as a git tree, signed with the
  SecretWriterKey over `(SecretReaderKey, tree oid, sequence)`. The server rejects a sequence
  not higher than the last it accepted for that key, so an old push cannot be
  replayed to undo a revocation. caos-cli fills in a missing `entropy=` before
  signing.
- A push replaces the key's previous tree. The server keeps these trees in
  `secrets.git`, under `refs/keys/<SecretReaderKey>`: a git store never linked to the
  main one (no alternates, no fetch endpoint, unreachable from a worker), with
  reflogs off and pruned after every push, so a replaced value is gone.
- `caos-cli secrets-push` needs no caos tree: `nix run <caos>#caos-cli -- secrets-push
  --dir=<d> --server=…`. It never takes a value in argv, and names its directory
  every time: there is no default, so the only copy is never somewhere a user
  did not choose.
- A checkout presents the keys in its `caos.secret-readers` git config.

Each file in the directory is one secret, as a repeated-key file:
```
# Optional. Defaults to the file name. The worker reads /secret/<name>
name=<name>
entropy=<filled in by push>
value=<secret>
# or read from a file, relative to this one
value:@=<file>
reader:@@=git+https://github.com/softmax-universe/caos?rev=<sha>&dir=std/llm-step since=<sha>
reader:@=imports/caos/std/llm-step session=<id>
```

## Readers

- **`reader:@@=<locator> [since=<sha>]`** grants the tool at `dir=` in the
  locator's `rev` and in each of its first-parent ancestors, back to and
  including `since`, or in the newest 20 commits without `since`.
  First-parent, so a branch forked
  before `since` and merged after it does not bring back the code `since`
  excluded. The range is content; the URL only says where to fetch it. A
  `ref=` in place of `rev=` names a branch, resolved when the secret is
  pushed (`git+caos://` is this server's own; any other URL is asked).
- **`reader:@=<path> session=<id>`** grants whatever is at `path` in that
  session's tree, and only in that session. The agent can edit that
  code, so this exposes the secret to the agent. Secret files written
  before caos called a conversation a session say `conversation=<id>`,
  which still reads the same.

**A `reader:@@=` is turned into trees when the secret is pushed**
(design/secrets.md has the reasoning). For each of its commits,
`secrets-push` asks the server for the directory a walk from the commit's
root has in hand at `dir=` when it is about to apply the tool's own
expression: every parent's `.caos-expr` applied, the tool's not yet. A parent
can reshape everything below it (caos's root expression mounts each tool's
`DEEP-DEPS`), so that tree, and not the directory as committed, is the whole
program. Each becomes a `tree=<oid>` line of the pushed secret, covered by
the push's signature. A `tree=` line may also be written by hand, naming a
tool's directory or the image it evaluates to.

Matching happens where evaluation applies a directory's `.caos-expr`, and it
is a lookup: the secret is granted when that directory's tree, or the image
it evaluated to, is one of the secret's trees. An expression reads only its
own tree, so equal trees are equal programs, by whatever path the run
reached them. A `:@@=` mount and a `DEEP-DEPS/<name>` copy are the same tree
as the tool at its own path, so they are granted; a directory anything was
changed in is a different tree, and is not. Nothing is written into a tree:
an ungranted tool evaluates exactly as it would with no secrets, and a
granted one differs only by `secret-hash`.

What follows from evaluating at push:
- **A grant does not follow a branch.** Code that lands after a push is
  approved by the next one. The approved tree includes the tool's mounted
  dependencies, so after moving a session to a newer caos, push again.
- **`secrets-push` says what it approved**: per reader, how many commits had
  the tool, a warning for a reader that approves nothing, and one for a
  commit that failed to evaluate. A commit without the path is skipped.
- A store pushed before trees existed holds none: its `reader:@@=` lines
  grant nothing until it is pushed again.

`reader:@=` is decided when asked, since a session's head moves with every
edit: it approves the directory at `path` in the tree of session `id`'s
current head, by the same rule, for a request of that session (named out of
band, like the keys).

A walk is memoized on its tree, its path and what a grant depends on (the
stores, which hold the trees, and the session and its head); grant records
are kept, so a memo hit needs nothing replayed.

## Using secrets

- A request names one or more SecretReaderKeys, out of band (a request
  header), never in anything content-addressed. Public in the cryptographic
  sense only: a SecretReaderKey is a credential, and clients redact it like a
  ticket. A cloud environment sets it once;
  secrets and grants pushed later need no change to it.
- At admission the server resolves each key to its current tree and merges
  them; a name defined under two keys is an error. Those tree oids are fixed
  for the run and passed to every sub-run. A sub-run whose tree has since been
  replaced fails, saying so.

## Isolation

- Each granted secret contributes its (worker-visible name, entropy) to a
  `secret-hash` entry folded into the granted image's arg tree (visible at
  `/cas/args/secret-hash`). Two users with different secrets therefore see
  different cache keys, but the value stays out, so rotating a value does not
  bust the cache. It stores the digest of the entropy, never the entropy: the
  entropy is a bearer capability for the cache, since knowing it reconstructs
  the key of any run that used it. The name is included because a different
  mount name would make the worker run differently.
- `secret-hash` in the arg tree also means that the cache key of a worker
  depends on the secrets exposed to things that it calls, which is required to
  avoid sharing data derived from secrets through the cache.
- When evaluation grants an image, the server records `(run's secret trees,
  image oid) → granted names`. At dispatch it injects a secret only if **both**
  (a) the worker's arg tree is a superset of a recorded image granted it, and
  (b) the arg tree carries the `secret-hash` the server computes for that set.
  (b) alone is no proof: `secret-hash` is visible to anyone who has seen a
  granted run. A missing record refuses; the next evaluation writes it again.
  A push invalidates every record, because the key includes the trees.

## Worker experience

- If a secret is granted to a worker, it is injected at `/secret/<name>`
- We attempt to scrub secret values from the logs of workers
- We attempt to check files that are added to git with `caos put` for secret values. Any new file (hash not in git) that contains the value of a secret that is visible to this worker is rejected

Correctness requirements: a run's *identity* (name + entropy of each granted
secret) is in the cache key via `secret-hash`, but the secret's **value** is
not. So:
- A worker must fail if the secret is missing or invalid.
- A result may depend on *which* secret it was granted (name + entropy) — that
  is isolated per-user by `secret-hash` — but must not depend on the value's
  *bytes* beyond what rotating the **entropy** would refresh. Rotate the entropy
  when you rotate a value the result genuinely depends on; a plain value
  rotation (e.g. a token for the same account fetching the same content) keeps
  the cache, which is the point.
- Concretely: a worker may fail on an invalid secret, but must not return, say,
  a listing filtered to what one value's account can see, unless that value's
  identity is pinned by the entropy.

The server holds every pushed value. We can revisit if this becomes a problem.

## Remaining work

- **Binary `value:@=`.** Read but kept UTF-8 (binary/multiline later).

# Agent/harness integration

When a user uses caos with an agent harness, caos creates a session commit based on the repo that it's started from. This repo should be some version of a caos-client repo, not a normal repo that contains the files that the user wants to work on. The repo:
- Must contain flake.nix and flake.lock with a caos input, and a matching .caos-expr that loads the caos flake
- Possibly contains a some readmes and agents.md
- Possibly contains some caos expressions that load in other repos, that
contain helpful tools, and the readmes describe those tools 

When starting a session:
- The claude cloud env's setup field runs `go run <url>/integrations/claude-code/cloud/bootstrap.go --base=... --server=...`. That reads the flake/expression's caos pin, fetches the payload that pin names, and runs the `install.go` from it — which installs everything. Two stages because the installer is part of the payload, so dev mode can replace it
- We start the session commit from this repo's default branch, or whatever branch the user chooses. The repo's TREE becomes the session's content, at the root — its readmes and its agents.md are session files, not a source tree. A fresh session therefore carries the client repo and nothing else; there are no source trees until something is imported.

The user will then say something like "import <repo name>" and the agent will find the repo in github, import it as a source tree in the session commit and then start working on it 

# Codebase

## Before committing

Run `time result/bin/caos-cli run-tool caos-test`

## General
- A root-level flake.nix and flake.lock SHALL install all of the dependencies needed to build the code
- For now, the code is written in Rust. This was probably a mistake:
    - Rust can fetch dependencies just based on a cargo file, but it won't compile them without top-level sources. This is the difference between roughly 3 seconds and 12 seconds to compile cold. Go doesn't have this problem
    - Rust compiles somewhat slowly compared to Go
    - Rust's toolchain is much larger than Go's, and includes less, so we need to fetch even more
- For now, we write scripts in Bash. This was probably a mistake:
    - Humans (Malcolm) definitely have trouble reading and writing bash
    - But the bots do too! They've started keeping notes on sharp edges with Bash in AGENTS.md
    - Go supports `go run`, which compiles and runs a .go file in one shot
- In the future, The code will be written in go, including scripts, which SHALL be run by `go run`
- Comments should focus on decisions that a naive reader might undo instead of narrating the journey that a bot took to arrive at a solution

## Worker scripts

- Workers shall be written in a single file that covers all the stages of the worker. That is, when a worker calls map-then or run-then, the next next stage should be in the same file. The worker shall use a `stage` argument to track which stage it is up to
- `stage` is the worker's own POSITION, set only by its own curries, and never a caller's choice of what to do. Keep the two apart even when one arg could carry both: the cargo worker takes a `mode` for that (`all` selects the per-crate decomposition), and `all` is not a stage anything is up to. Tracing names a node by its `stage`, so an arg that mixes the two names a node after a request rather than after what it is doing
- A worker shall not tell its stages apart by which args happen to be present. There is nothing to read, so the node cannot be named -- and a curry that forgets an arg silently runs the wrong stage instead of failing

# Server

- Has a local git repo
    - GC is disabled
    - Every stored commit has its full ancestor history and ordinary tree
      contents. Gitlinks name separate histories, which are imported separately.
      Object uploads require dependencies first; Git transfers are verified
      before their objects become visible. The publication check validates new
      objects and checks links into the existing store by type, without walking
      that stored history again. Startup rejects pre-existing incomplete history
      rather than silently accepting or deleting it.
- shall listen on port 80 and respond to requests:
    - Git push/pull requests are routed to git to handle against the repo
    - WorkRequests as described below. The input is the hash of the ArgTree as a git tree (the stack travels alongside it, not inside the hashed tree). The result is the hash of the WorkResult
    - Starting and waiting for work (`POST /start`, `POST /start/<verb>`, `GET /result/<ticket>`, `GET /wait/<ticket>`, `GET /eval/<verb>`) and the MCP tool server (`POST /mcp`), which drive caos over plain HTTP. See [HTTP API](spec/http-api.md)
    - `GET /metrics`, which reports counts of runner jobs, Git commands and WorkRequests, and how long jobs queue, jobs run and evaluations take. See [Metrics](spec/metrics.md)

# Tracing

For any run, the server records the following in redis, in a single entry that is keyed off the hash of the ArgTree and is an append-only array of typed json fields:
- requested: with a time
- started: with a time
- ended: with a time and result (not the value, just success or failure)
- child: a named child arg tree that was requested (one for a run-then, 0 or more for map-then, etc)
- continuation: the continuation promise type (run, map, eval, etc) the arg tree of the continuation handler
- out-trace: any perf data that the worker chooses to leave behind in /cas/out-trace
- name: what the node is called, for one whose content does not say (a ticket is a hash of its request)

A worker can mark what it is doing itself, between the jobs it dispatches: `caos trace-phase <name>` (`POST /trace/phase`) starts a phase and ends the one before it, and with no name ends the last. A phase is a child of the job with a record of its own (requested, started, ended) and no ArgTree behind it, so a build or a stack bring-up inside a worker shows in the trace with its own time. The test stack marks its build, its bring-up, the mock key grant and the suite this way.

These fields are enough to fully express what happened:
- If a parent arg tree depends on something that ended before its work started, then it was a cache hit
- If it depends on something that started before and finished after, then it requested something that someone else had already started
- If the child starts after the parent, it probably started because the parent requested it -- but the parent definitely waited for it
- If the child started after the parent finished (including its continuation), then the child was evicted and later rerun

To determine how two runs differed, we can diff their traces and see where the keys differ and how long each work took

The server supports pulling current trace data for a run: `GET /status/<arg tree hash>` returns a json tree. For any arg tree:
- If the work is done and there's no completion arg tree, the entry is skipped. Not "no promise": a continuation with no `then` has a promise and nothing left to point at
- If there's a completion arg tree, use it. Not gated on the work being done -- `ended` covers the continuation, so a node whose `then` is still running is not done, and gating would hide the `then` for exactly as long as it ran
- If there are child arg trees, render the parent, with an array of rendered children. (The finished ones will be ignored)
- Otherwise, render this node

Rendering a node. A node's name is the first of these that it has:
- The first line of its help argument. Base args are searched recursively until one is found
- Its `stage` argument -- the arg a multi-stage worker already uses to say which stage it is up to (see "Worker scripts") is also the name of what it is doing. `help` cannot reach these: a stage curries from `base` and forwards a chosen few args, so the tool's `help` is a sibling that is dropped at the first hop
- A short form of the image the base names. The full docker ref is the same sixty characters for every node of a fan-out, so it only displaces the part that differs

A name is qualified by a prefix, `<prefix>: <name>`:
- Following a completion, the prefix is the name of the node we came from -- a continuation handler is the same work one stage on. Set once and carried, not accumulated, so a long promise chain reads `<the tool>: fanout` rather than every stage concatenated
- Descending into a map-then or eval child, the child's own name from the parent replaces the prefix: it is separate work, not a later stage. A run-then or exact-request child takes no prefix, because the name there is the child's position in the continuation rather than a description of it, and such a child usually names itself

Names are for display and may be truncated to fit; the arg trees are what forensics reads

Each rendered node reports its `requested` and `started` times in milliseconds relative to the root request's `requested` time -- the root reads 0, every other node reads how long after the run began it reached that state, and work reused from an earlier run reads negative. The stored record keeps absolute times (they are compared across runs and processes); the relative ms are a rendering of them, for a human reading one run's tree

`GET /status/<arg tree hash>?all=1` asks what HAPPENED rather than what is happening:
- Nothing is skipped for being finished, and a completion arg tree is rendered as a CHILD of the node that promised it rather than replacing it. The shape is then the run's actual structure, which is what one run is diffed against another
- A node whose record ended before its parent started was REUSED by this run rather than performed by it. It is marked and not descended into: its children belong to the run that did the work, and following them would splice another invocation's tree into this one

While the cli is running something with `run` or `run-tool`, it uses `/status` to show the status of the work. Both start the request and print its ticket to stderr before they block, whether or not there is a terminal, and `caos-cli watch <ticket>` shows the same live view for a run you are not attached to (an agent's or a CI job's), until the run has no current work. A run is a start whose caller waits: `POST /start` (a bundled request) and `POST /start/<verb>` (a `.caos-expr` line) return a ticket at once, the server forms the request and runs it on the ticket's own thread, and `GET /wait/<ticket>` blocks for the answer (`GET /eval/<verb>` is the two together). Forming a request evaluates things, and those evaluations are recorded under the ticket like the run itself, so `watch` and `status` show them. The ticket is a node of its own whose children are the evaluations and the request that ran; `GET /result/<ticket>` says how it stands. Off a terminal it appends a snapshot every few seconds instead of redrawing. Because `/status` reports times relative to the root request and has no clock of its own, a late `watch` can under-report a node's elapsed time, never over-report it

# Building and testing caos, including inside caos

Caos can be built and tested on a host with just what's defined in flake.nix with ordinary commands like:
- `nix build`
- `result/bin/caosd up`
- `result/bin/caos-cli run dev/run-tests` (`dev/run-tests` is a caos expr that depends on /tests and runs them all on the current stack. If you run this on the host, you use the host stack. The normal usage inside the test container.)

The build and test tools (`std/caos-build`, `std/caos-test`, `dev/caos-stack`) drive `dev/test-stack`, a worker script that builds, tests and runs a stack from a tree. The goal is isolation from the host stack, with enough caching to make this fast. It runs on the `dev/devbox` image, a container with nix, podman and git that:
- Mounts a persistent volume at /mounted-nix, copies anything missing in /mounted-nix/store from /nix/store and then mounts /mounted-nix at /nix
- Mounts volumes for git (a single directory on the host, shared between all test stacks) and for the podman image store (to cache images), and runs its own podman for the stack's workers. It uses the host's redis since we want to share the caches between stacks but can't have multiple redis processes using the same files
- Declares itself resident (`CAOS_RESIDENT=1`), so a worker on it may stay up between jobs

We use one resident test worker per tree, with persistent data. This weakens test isolation, but we already expect tests to tolerate other tests' data (because it was too slow to start a fresh stack per test)

`dev/test-stack` is a resident worker keyed by the oid of the tree under test, so every message about one tree reaches one container that keeps the tree's dev stack up between messages. Its ops are `start` (bring the stack up, publish an iroh listener, return the `caos://` ticket a cloud session connects by; needs a `relay`), `run-tests` (bring the stack up if needed, run the suite, return its result), `status`, `logs`, `harvest` (copy the stack's sessions to this server under `refs/stacks/<tree>/`) and `stop`. The last four never start a stack. The build and tools are:
- `std/caos-build <tree-oid>`: sends `build` (a `nix build` of the tree). Starts no stack and leaves none
- `std/caos-test <tree-oid>`: sends `run-tests` to the tree's daemon. The first call per tree builds and brings the stack up; later calls, with any `--only` or `--test-salt`, skip both
- `dev/caos-stack <tree-oid> --op=<op> --request-id=<fresh>`: sends one of the other ops. `request-id` must be fresh per call or the answer comes from the cache. `start` also publishes a client for the stack as `refs/caos/dev` on it and returns that `dev_commit`; with `--cloud-env=1` it then creates a new cloud environment, `z Caos Dev <commit>`, whose setup points at the stack

Some tests need to remain running/block while their child workers run. (Examples: anything that calls `caos-cli run`, and anything that needs to start a daemon that a worker talks to.) `--max-parallel` on the suite's `map-then` bounds how many tests are in flight (default 8), so the general pool has room for both tests and their children.

There should be exactly one copy of the code that starts a stack and builds the built-ins

# Misc

- `run-tool` does not fetch the output of the tool that it runs. It just prints the hash and the stdout part
- `caos put` checks whether the server has each object while descending the tree, to avoid putting things that are already there
- `refs/caos/bins` does NOT exist. Nothing creates it and nothing reads it: a
  tool gets the tree under test and builds from source, so there is no ref of
  prebuilt host binaries to resolve. Do not reintroduce one.


# From agents

Agents, add more notes here

# Merging and conflict resolution

An agent merges into a selected source tree using
`merge --theirs=<ref|hash>`, then resolves conflicts by producing ordinary
source tree commits. There is no index or staging step in the worker.

[Chat v3](design/chat.md) defines the session and source tree histories,
their refs, reconciliation, and publication. Session commits hold
protocol state; source tree commits hold code. They are connected by hashes
in session records, never by parent edges.

File tools, grep, and a shell reached at a session-root path start at the
session root and traverse commit-valued source-tree entries. Such a shell
can edit ordinary session files and several source trees together; one
reached inside a source tree sees only that tree. Source-tree directories preserve
commit identity through `mv` and `cp -a`; changes produce child code commits.
Repository tools are addressed with `run_tool` and one session-relative
path. Git operations such as merge still name their target source tree.

The TUI uses a separate harness checkout and explicit worker image arguments.
Attached repositories provide code, instructions, and tool schemas.
See [Chat](design/chat.md) for storage, reconciliation, and publication.

## Tools thread a commit, not a tree

Code mutations retain their input commit as a parent; merge retains both
inputs. Filesystem tools pin a session snapshot and preserve each
contained source tree's commit boundary.

- **Read-only tools** (`read`, `ls`, `grep`) return the input
  commit UNCHANGED — no new object, no no-op commit.
- **Mutations** (`write`, `edit`, a shell) create a single-parent
  code commit for each changed source tree. Ordinary session-file
  changes stay in the session tree.
- **`merge`** returns a two-parent commit `commit(merged tree, parents =
  [input commit, theirs])` — the only tool that fills a second parent, but
  otherwise an ordinary tool with the ordinary signature.

A tool's proposal is reconciled against the selected source tree pointer using
the rules in [Chat v3](design/chat.md). Accepted source tree commits
preserve the mutation and merge ancestry. Equal trees do not make that
ancestry redundant. Read-only proposals leave the source tree unchanged.

Publication preserves the selected source tree's code history. Session
records (prompts, tool calls, and results) stay on the session branch;
publishing them is deferred.

The worker command `caos import-git <https-url> <commit>` posts that exact
commit to /git/import and prints its hash. It optionally reads a token file
specified by --github-token-file=PATH and forwards it in a sensitive header.
Ref resolution, provenance, and session attachment belong to callers.

`caos-std/import-source` (`root`, `source`, `revision?`, `into`) is an
ordinary writer (design/tool-contract.md). It resolves the revision and
imports the commit through `std/github`'s `import` operation, the one image
the GitHub token is granted to, and returns its root directory holding the new
gitlink and its sibling `.source.json` provenance; the harness applies that as
one change. Nothing is recorded before the import, and every call observes the
remote again. It rejects occupied destinations, works in an empty session, and
takes HTTPS repositories only; local paths use /import. Only github.com on the
default HTTPS port receives the GitHub token.

## Remote Git imports

POST /git/import accepts only source (an HTTPS repository URL) and commit
(a full commit hash), with an optional X-Caos-Git-Token header. It imports that
exact commit, trees, blobs, and complete ancestor history directly into the
server's bare object store and returns {"commit": H}. Branch names, local
paths, and shallow imports are rejected. Callers resolve refs and persist
their chosen commit before invoking the endpoint.

Completed imports supply negotiation tips. A completion marker for the
repository and commit avoids fetching or checking history again. This is an
object-availability operation: a cache hit does not recheck remote access,
just as reading an available hash through the object API does not.
Token values never enter Git objects or completion markers.

The endpoint does not edit sessions or create import refs. Automatic GC
remains disabled; future GC must retain imported commits because gitlinks
and completion markers do not root them.

See [Git import endpoint](design/git-import.md) for the request flow and
limits of commit-based fetch negotiation.

## The server's revision: GET /version

`GET /version` answers the caos revision the server was started from, as plain
text: the commit `caosd up` was built at, handed to the server as `CAOS_REV`, or
`unknown` when its starter did not say (a dev or test stack; a build with no
clean revision reports its dirty rev, which is not a commit). It is a fact
about the deploy and resolves nothing: `caos-cli get-version` prints it.

Its one caller is CI, which needs "the std that matches the prod stack": it
builds an ordinary pinned `:@@=` locator from the answer
(`git+https://github.com/<repo>?rev=<version>&dir=std/caos-test`) and runs that.
The pin is a normal immutable locator, so every cache key downstream is
unchanged. There is deliberately no argument type that means "the server's
std": its meaning would change with the server, which a committed expression
must not.

## Evaluating a path: GET /eval

GET /eval walks `.caos-expr` from a root down to a path and returns what falls
out as `"<type> <hash>"`. The ROOT is a typed argument, named by the caller in
the same vocabulary as every other typed value, because the root is the only
thing the two forms differ in:

- `root:hash=<oid>&path=<p>` starts from an object the store already holds.
- `root:@@=<locator>` starts from a pin. A locator carries its own `dir=`, so it
  already says which path and `&path=` alongside it is refused.

`&for=<name>` says whose walk it is, for the trace: a walk made with
`for=secrets-push` is labelled `secrets-push: eval <path>`, which is how the
walks `GET /secrets/tool-tree` makes are labelled. It changes nothing about the
answer or its cache key.

The locator form is the ONLY thing that resolves a `:@@=`: a client and a
worker both ask here. The server answers from
`refs/caos/locator-trees/<rev>`, then from the pinned commit if its store
already holds it — which is how a `git+caos://` locator, naming the server
itself, is answered — and otherwise by a `--depth=1` fetch of which only the
TREE closure is published, so no shallow boundary or incomplete commit enters
the store. `dir=` descends through evaluation, not a raw tree walk. It takes
the same optional X-Caos-Git-Token header /git/import does, scoped by git's
credential helper to one HTTPS URL. A `path:` locator names a directory on the
machine that wrote the expression and is refused.

Resolution happening here, rather than on a client, is what lets a SERVER-SIDE
evaluation follow a pin — an agent's, which is every session's. The
content-addressing rule it used to be justified by is unchanged: the locator
becomes an oid before the ArgTree carrying it is assembled, so a URL never
enters a cache key. See [flake inputs](design/flake-inputs.md).

## `merge --theirs=<commit>`

- Takes exactly one commit arg (`theirs`). The other side (`ours`) is the
  selected source tree commit at dispatch, including earlier accepted edits.
- The merge is index-free and worktree-free: `git merge-tree --write-tree
  <ours> <theirs>` is a pure `(commit, commit) -> (tree, conflict report)`,
  which memoizes like any other job and needs no materialized working copy
  (the harness forbids one). The merge base is `merge-base(ours, theirs)`,
  which `merge-tree` derives from the commit graph.
- It runs the real `git` binary in its own worker. `.caos/conflicts`
  and the inline markers are straight from git's own output (below), so we want
  `merge-tree`'s exact notation, not a reimplementation. gix is a dependency
  but carries no merge (`gix-merge` is not pulled in), and its output would not
  match git's notation anyway. So `merge` is a decomposed compute tool like
  `bash`/`build`/`test`; the file tools (`read`/`ls`/`write`/`edit`) are in-process.
- Its image is a small git worker — a `std/merge` flake
  (`nixpkgs.gitMinimal`) run as `curry(caos-core/runner, worker1=<merge script>)`,
  the same flake-image pattern as `std/bash`. Not `std/cargo` (which has git
  but is a heavy image and the wrong home) and not folded into the bash-tool
  image (whose surface stays minimal). The script reconstructs a git odb from
  the `ours`/`theirs` commit closures in `/cas` (a merge is inherently a
  both-whole-trees op — the one place laziness can't help), runs `merge-tree`,
  writes `.caos/conflicts`, and `put-commit`s the two-parent commit as its
  result.
- Clean merge → `M`'s tree is the merged source tree and the merge is done.
- Conflicts → `M`'s tree carries inline conflict markers in the text files
  (what the agent edits), plus a reserved `.caos/conflicts` file (below). The
  agent resolves over subsequent turns; each resolution is an ordinary
  mutation commit on top of `M`.

## Resolving `--theirs`

The normal client does not publish a map of local branch names to workers.
Import the desired Git revision explicitly, then pass its full commit hash to
`merge`. The selected source-tree path identifies `ours`; `theirs` identifies
an immutable commit already available in CAOS. Importing a newer branch tip
does not merge it automatically.

A custom harness may supply a `merge-refs` map for named targets. Those names
resolve to the supplied snapshot, not live remote refs. Without that map,
names such as `main` and `origin/main` are unavailable; commit hashes still work.

## `.caos/conflicts`

The authoritative set of unresolved conflicts, produced by the merge itself —
not re-derived by grepping for markers. Grepping is rejected as the store: it
false-negatives on the conflicts that have no textual marker at all
(modify/delete, binary, type/mode change), which it would silently report as
resolved.

It holds git's own unmerged notation verbatim — `git ls-files -u` rows,
`<mode> <oid> <stage> <path>` (stage 1 = base, 2 = ours, 3 = theirs) — plus
git's informational-messages block as human hints. That notation is strictly
richer than text markers:

- content conflict → the stage rows' oids differ (and markers are also
  written into the file, for editing);
- perm/type conflict → the stage rows' MODES differ (regular ↔ symlink ↔
  gitlink); nothing lives in the bytes, so there is no marker — resolving
  means choosing the entry's mode;
- modify/delete → a stage is simply ABSENT.

The agent resolves a path by editing the file (removing markers) or fixing
the entry, then DELETING that path's rows from `.caos/conflicts`. That
deletion IS the per-path `git add` — an explicit "this one's done"
assertion, trusted exactly as git trusts `add` (no re-scan). An empty
`.caos/conflicts` means resolution is done. Recording an edited source tree
removes its empty ledger and prunes the `.caos` directory if empty. Bash and
inline edits share this rule. Unchanged commits, unresolved entries, other
metadata, and ordinary session files are preserved.

`.caos/conflicts` lives in the source tree, alongside the code. Inline
file tools can edit it; compute tools receive it with the rest of the
source tree. Session protocol files live in a separate tree, so no
step metadata needs to be injected or preserved in the source tree.

Publication rejects any `.caos` content in the final source tree, including
an empty `.caos/conflicts` or empty `.caos` directory. The check
distinguishes unresolved conflicts from completed cleanup and does not rewrite
the published commit. Earlier commits retain their conflict scaffolding.

Both `.caos/conflicts` and the inline markers sit in the diff the whole time,
so a mid-merge head is fully reviewable.

## Reading by hash (`read`/`ls` with `root`)

Both file readers default to the session root but accept a `root` — a
commit, tree, or blob hash — to read/list as of another revision. A commit or
tree `root` navigates its tree by path; a bare blob `root` (no path) reads that
object directly. This is load-bearing, not a convenience: the stage oids in
`.caos/conflicts` name content that is NOT reachable through any source tree path
— the base (stage 1), and either side of a modify/delete, binary, or type
conflict, none of which appear at the path. Without a by-hash read the agent
cannot see what it is choosing between. It began as a standalone `read-oid`
blob reader; folding it into `read`'s `root` generalized the same fetch to any
revision (and made the history tools' hashes readable the same way).

## Guards and workflow

- NO empty-`.caos/conflicts` guard on turn completion. Asking the user how to
  resolve a conflict IS ending a turn mid-merge; a turn-completion guard would
  make that impossible.
- Correctness of a resolution is checked by BUILD/TEST at the end of the
  resolution turn (a leftover marker does not compile) — not by a marker
  re-scan, which cannot tell a real marker from a bad resolution.
- Nothing refuses a non-empty `.caos/conflicts` at publish. Resolving a
  conflict clears its entry and saving removes the emptied ledger, so a ledger
  in a published commit is a conflict left unresolved: the same mistake as
  publishing code that does not build (design/agent-github.md, "Removing
  `/pr`").

## Publication

The agent publishes (design/agent-github.md, "PRs"); the client has no publish
command. `caos-std/stack-publish` pushes every layer of a stack and opens or
updates its PRs; `caos-std/publish-source` pushes one gitlink's exact commit to
an explicit repository and branch, sent by the server from its own store, and
`caos-std/github` opens or updates the PR. A stack is squashed to one commit
per layer and published bottom to top, each layer's PR based on the branch
below ([Stacks](design/stacks.md)). No snapshot has a special working or
sealed state.

Published without squashing, per-mutation commits remain in the branch's
history, and intermediate commits may contain conflict markers or fail to
build.
