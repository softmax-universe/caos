# Sessions and source trees

A session has one filesystem. It holds messages and protocol metadata under
`.caos/`, ordinary files such as notes and memories, and references to code.
The agent imports HTTPS repositories into this filesystem. The TUI imports
local checkouts, exports code for local editing, and publishes to remotes.

| Name | Meaning |
| --- | --- |
| `C` | A session commit in CAOS Git. Its tree is the session filesystem; its commit message records the operation that produced it. |
| `ST` | A source-tree commit: an ordinary Git commit with code, parents, and a commit message. |
| `P` | A branch in the destination Git repository pointing to a published `ST`. |

A source-tree reference is a Git tree entry with mode `160000`, called a gitlink.
Its value is a commit hash, not a tree hash or a text file containing a hash.
The agent sees it as a directory containing that commit's files.

For example, one session tree might contain:

```text
.caos/                         session metadata and transcript
memories/project.md            an ordinary session file
imports/repo/base              gitlink -> ST_0
imports/repo/base.source.json  optional repository provenance
feature/00-base                gitlink -> ST_0
feature/01-change              gitlink -> ST_4
feature/02-tests               gitlink -> ST_8
```

If the agent calls `write` or `edit` on
`feature/01-change/README.md` and changes its contents, saving the tool result
automatically creates a new source-tree commit. Its tree contains the edited
files and its parent is the previously referenced commit, here `ST_4`. The
harness then records a session commit whose `feature/01-change` gitlink
points to that new commit. The agent does not separately commit or update the
gitlink; bash edits use the same save path.

Other references, including `00-base` and `02-tests`, stay unchanged.
An unchanged source tree keeps its existing commit. Many session commits
can therefore reference the same `ST`: messages and tool activity need not
change code.

The filenames name review points, not individual editing steps. Here the
boundaries point to `ST_0`, `ST_4`, and `ST_8`: there may be several edits and
merges between them. Each commit records parent hashes, through which its
history is reachable.

```mermaid
flowchart TB
    subgraph caos["CAOS Git"]
        C["C: session snapshot"]
        C -.->|"feature/00-base"| ST0["ST_0"]
        C -.->|"feature/01-change"| ST4["ST_4"]
        C -.->|"feature/02-tests"| ST8["ST_8"]
        ST8 -->|"ancestor; intermediate commits omitted"| ST4
        ST4 -->|"ancestor; intermediate commits omitted"| ST0
    end
    subgraph remote["Destination Git"]
        P["P: refs/heads/feature/02-tests"] --> Published["ST_8 and its reachable history"]
    end
    ST8 -.->|publish the same commits| Published
```

This example's boundaries share ancestry. Source histories can also branch and
merge; folder order imposes no ancestry relationship. Naming a review point
neither combines its commits into one nor discards their history.

## Session commits

A session ref, `refs/caos/v4/sessions/<hex(id)>/head`, identifies its
current `C` in CAOS Git. A normal update creates a commit parented by the previous
`C`, then advances the ref only if it still points to the expected head.

### Sessions from before the rename

caos used to call a session a conversation, and its stored names said so. A
session recorded then is unchanged and stays readable, appendable and forkable:

- **Refs.** Its head is `refs/caos/v3/conversations/<hex(id)>/head` and each
  user's membership `refs/caos/v3/users/<hex(user)>/conversations/{active,archived}/<hex(id)>`
  (v4: `refs/caos/v4/users/<hex(user)>/sessions/...`). A reader that finds no
  v4 ref reads the v3 one (`refs::legacy_ref`), and the first write after that
  creates the v4 ref with the v3 head as its parent. Nothing writes or deletes
  v3 refs, so the old name keeps naming the old history.
- **Format.** Its `.caos/format` is `caos-conversation-v6`: v7 under the old
  names, with `conversation.root`/`conversation.fork` commit messages and a
  transcript entry's `conversation` key. Both formats are read; an append to a
  v6 session is written as v6, so its history validates as it was written.
  Forking a v6 session (`/fork-caos-session <hash>`, which still answers to
  `/fork-caos-conversation`) makes a v7 session: the fork commit rewrites the
  format marker and the transcript entries the v7 way.

Two stored names keep the old word for good, because they are hashed rather
than read: the genesis commit G3's message `caos-conversation-genesis-v3`
(changing it changes G3, the parent of every root), and the `conversation` key
that derived ids hash (`ids::child_id`, publication invocations), which a
session that is already running must keep deriving the same way.

Each `C`'s tree is a complete snapshot of the session filesystem.
`.caos/transcript` holds its ordered messages; `.caos/title` holds its title.
Notes, memories, source-tree references, and other agent-owned content live
outside `.caos/`. Git shares unchanged objects between successive snapshots.
Agents can read session protocol files, but cannot edit them.

Execution events in commit messages record which computation ran, its input,
tool calls and results, and subagent activity. The TUI reads these events in
first-parent order to determine what is running or finished.

The events are the history. A v8 session (`.caos/format` is `caos-session-v8`)
also keeps the LATEST record of every call, task, subagent and publication in
its tree, under `.caos/records/`, written by the same transition that records
the event:

- `tools/<x>/<y>/<call id>.json`, in two levels of sixteen directories chosen
  by a hash of the id, so that adding a call rewrites a short listing and not
  one that grows with the session;
- `tasks/<task hash>.json`, `children/<child id>.json` and
  `publications/<sequence>-<id>.json`;
- `inherited-children/` for the subagents of the session a fork came from, and
  `fork-source`, the commit it was forked from.

This is an index, not a second source of truth: validation re-applies each
commit's transition and requires the same tree, so a record that disagrees with
its event is a malformed commit. It exists because every step asks what a call
last was, and without it the answer is a read of every commit of the session,
which made a tool call slower the longer its session had run. A call's payloads
(its arguments, its observation) stay in the events; they are read back from
the head, and the ones a step wants are a commit or two behind it.

A v7 session has no index. It is read and appended to as v7, its records found
by reading its history (newest first, stopping at the answer), and forking it
makes a v9 session whose fork commit writes the index once.

A v9 session (`caos-session-v9`, what this build writes) is v8 with its
transcript in buckets of a hundred:
`.caos/transcript/<ordinal / 100, in ten digits>/<ordinal>-<id>.json`, with each
entry's payloads beside it, under its name without `.json`. In v8 every entry is
directly under `.caos/transcript`, so each message rewrote a listing that grew
with the session: a thousand entries are some 90 KB, sent and stored again on
every append. A v8 session is read and appended to as v8. Forking one makes a v9
session whose inherited entries stay where they are and whose new ones go into
buckets, so a v9 reader takes both layouts; an entry's ordinal is in its file
name either way.

For a user message and an agent turn:

1. Append the message and create `C_0`.
2. Form a computation request whose input is `C_0`. Computing the request hash
   creates no session commit.
3. Create `C_1` recording that request's hash and settings. This must follow
   `C_0`: putting the request hash in its own input would make the hashes depend
   on each other.
4. The worker records that it has started, creating another `C`.
5. Model responses, tool operations, and turn completion create further `C`
   commits. Dispatched tools such as bash record start and completion separately;
   inline tools such as read, edit, log, show, and diff record completion without
   a start commit. History tools use Git against the named source commit; revision
   names resolve only from the supplied ref snapshot.

Session parent edges connect session commits; source-tree ancestry
is carried by the `ST` commits referenced in their trees. Imports and saves
transfer source commits through CAOS's internal content-addressed refs, so each
source-tree reference does not need its own named branch.

## Starting a session

```sh
result/bin/caos tui \
  --llm-step:@=std/llm-step \
  --llm-call:@=std/llm-call \
  --server http://127.0.0.1:9090
```

The worker paths resolve in the client harness, independently of target code.
A fresh session can start empty and import code afterward. The optional
`--import <session-path> [<source> [<revision>]]` flag starts a new session using the same
commit-only rules as `/import`. Omitting the source imports the launching
checkout; `--base <revision>` selects a revision for that shorthand.
For example, `--import imports/repo/base /path/to/repo main` imports a local
branch, and `--import imports/repo/base https://github.com/owner/repo.git <full-commit-hash>`
imports a pinned remote commit. An explicit source also works when launching
outside a Git checkout.

Credentials, server configuration, caches, and checkout destinations stay on the
client machine. The agent's host-side requests are communicated as concrete TUI
commands for the user to run.

## Reusing sent prompts

Up and Down move within a multiline or wrapped prompt. At the first line, Up
recalls your earlier messages in the selected session; at the last line,
Down moves toward newer messages and restores your unfinished draft. Drafts
retain their cursor and pasted content while browsing. History comes from the
saved session, so it remains available after reopening the TUI. Messages
from other participants, the agent, and CAOS are excluded.

## Agent remote imports

Ask the agent to import an HTTPS repository. `import_source` accepts its URL,
an optional branch/ref or full commit hash, and an unused destination. It is
available in an empty session. An omitted revision selects the remote's
default branch. The result is an unchanged gitlink plus `.source.json` with
repository, requested revision, commit, observation time and default branch
when known. Reading or merging that snapshot needs no new remote fetch.

The inline handler resolves the remote revision and saves its hash and
provenance in the session's tool.start payload before transfer.
It then calls caos import-git with that exact hash. POST /git/import accepts
only the repository URL and commit; it fetches directly into the server's
bare object store. Retries reuse the session's saved hash. The server's
completion markers certify full history and allow object reuse.

The handler atomically records its result and attaches the gitlink/provenance
only if both paths remain free. Replays do not add another result. Imports do
not merge into existing code. Local paths still use `/import` below.
See [agent-github.md](agent-github.md#importing) for credential and retry details.

## Importing code with `/import`

The user enters this in the TUI:

```text
/import imports/repo/base /absolute/path/to/repo
```

The client then:

1. Resolves the supplied local revision (a commit hash or ref) to a commit.
   Without a revision, uses the checkout's current `HEAD` and rejects staged
   edits, unstaged edits, untracked files, and dirty submodules. Ignored files
   do not make the checkout dirty.
2. Uses that exact existing commit as `ST_0`. Imports never snapshot disk
   changes or create synthetic code commits. An explicit revision can be
   imported from a dirty checkout; its uncommitted changes are excluded.
3. Imports the required Git objects and history into CAOS. The source checkout's
   files, index, and branches stay unchanged.
4. Creates a `C` adding a gitlink at `imports/repo/base` pointing to `ST_0`.
   When available, it also records repository provenance beside the gitlink.
5. Appends a message recording the import in another `C`, then pushes both
   session commits with one update of the session ref, conditional on
   its previous head. The TUI adopts the new head and displays the message as
   `CAOS`.

The activity box shows `Importing…` while this runs. After it finishes, the user
sends a message to continue the agent. For local paths, asking the agent in prose does not execute the TUI command;
it responds with the exact command to enter. HTTPS imports use its inline tool.

To select a local commit explicitly, supply a hash or ref. A Git URI requires a
full commit hash; branch names, short hashes, and an omitted revision are
rejected. Pinned locators such as `git+https://…?rev=<full-commit-hash>` also work:

```text
/import imports/repo/base /absolute/path/to/repo main
/import imports/repo/base https://github.com/owner/repo.git <full-commit-hash>
```

Local imports require a Git checkout root with an existing HEAD; linked worktrees
work too. Plain directories, individual files, and checkout subdirectories are
not supported. Paths are relative to the TUI's launch directory or absolute.
Quote spaces; `~` and environment variables are not expanded. The session
destination must be unused.

### Repository provenance

`imports/repo/base.source.json` can record the repository URL and default branch.
For a local checkout, discovery reads `origin` and `origin/HEAD`; for a URL, it
reads the advertised default branch. Local paths and credential-bearing URLs
are omitted. This metadata stays beside the gitlink, outside the imported code.

Provenance can supply the repository when publishing later. Importing and
working require no publishing destination. Imports conventionally remain
unchanged under `imports/`, separate from feature work.

## Ordinary agent work

Every command starts from the session root. File tools and grep use paths
such as `memories/project.md` or `feature/01-change/README.md`; grep can descend
through gitlinks. Bash can choose a relative `cwd` for one call, but its declared
`paths` are always session-relative. Declared directories include their
descendants; undeclared content stays lazy until requested.

To start work, the agent uses ordinary operations:

```sh
mkdir -p feature
cp -a imports/repo/base feature/00-base
cp -a imports/repo/base feature/01-change
```

The copies initially reference the same `ST_0`. Suppose the agent then writes
`feature/01-change/MYFILE.txt`:

1. The harness exposes the requested source-tree files as a writable directory.
2. The tool writes the file.
3. Saving the result creates `ST_1` with the edited tree and `ST_0` as parent.
4. The session update changes `feature/01-change` to point to `ST_1`.
   `imports/repo/base` and `feature/00-base` keep their original references.

Writing `memories/project.md` changes the session tree directly and creates
no source-tree commit. One tool call can edit ordinary files and several source
trees together. Several shell commands inside that call are saved together.

The harness tracks the original commit in a directory extended attribute.
`cp -a` and `mv` preserve it. An unchanged directory retains its exact commit,
including signatures; an edited one becomes a child commit. Copying without
preserving this attribute produces ordinary files and loses the gitlink boundary.

The harness prepares requested files before each tool call and stores the
result through `caos put`. To reference a commit
already stored in CAOS, an agent can use `caos get-hash <commit> /cas/source` and
link that CAS object into the session tree; the next tool call exposes it
as a directory.

Repository tools are called with `run_tool` at a session-relative path,
such as `feature/01-change/caos-tools/test`, and described by `tool_help` at
that same path. The harness resolves the tool from the captured snapshot. Its
input is the outermost source tree containing that path; a tool outside source
trees receives the session tree.

Nothing lists the available tools. A tool is any directory whose `.caos-expr`
binds a `help`, each repository documents its own, and `tool_help` is the
authoritative description of what one takes (SPEC, "CaosTools"). The tool list
is therefore the same whatever source trees a session gains.

### Stacks

A sequence of PRs lives here as sibling gitlinks, one per layer: see
[stacks.md](stacks.md).

## Subagents and merging their work

`spawn_agent` creates a separate session with its own ref and transcript.
It starts with a snapshot of the parent's ordinary content and source-tree
references, or only the paths selected by the parent. Selected paths keep their
names. Source trees are selected as whole gitlinks.

The child receives the task prompt supplied to `spawn_agent` and the harness
instructions, but
not the parent's transcript. Its copies initially reference the same immutable
`ST` commits. Editing a child reference creates new source commits and advances
only the child's session; the parent's files and references stay unchanged.

After the child finishes, `harvest_agent` compares its final content with its
starting content and applies that difference to the parent. It can restrict the
application to selected paths. The child's transcript and protocol metadata are
not copied into the parent. Harvest applies changes at their existing paths and
creates no stack layers; the parent decides the stack's shape
([stacks.md](stacks.md)).

Harvesting preserves unrelated parent edits and reconciles concurrent source-tree
changes. The operation is atomic: if reconciliation conflicts, CAOS retains the
proposal for resolution without partially installing it. The parent then
inspects the result, resolves conflicts, and runs checks.

### Resolving source-tree conflicts

A source-tree merge tool names the target gitlink and the other commit explicitly.
A merge preserves both parents. If it conflicts, the source tree contains inline
markers where applicable and a `.caos/conflicts` ledger listing unresolved paths,
including conflicts without text markers.

The agent fixes each path and removes its ledger rows. Saving the resolution
removes an empty ledger and prunes its `.caos` directory if empty. Other metadata
and unresolved entries remain. This source-tree ledger is separate from the
protected `.caos` at the session root.

Fetching or importing a newer branch only makes that commit available. Integrating
it into a feature requires an explicit merge or rebase.

## Viewing files and working locally

`Ctrl+O` opens a read-only browser of the session filesystem, including
protocol files. Ordinary files show contents. A directory containing sibling
gitlinks previews its newest two boundaries in descending filename order.
Selecting a boundary compares it with the next older sibling; the oldest shows
content. Inside a comparison, files show diffs, including deletions, with the
compared paths and hashes identified.

The browser pins the session head when opened; refresh reads the latest
head. Its comparisons are between named snapshots, not against a remote PR base.

To work in a host checkout, the user enters:

```text
/checkout feature/01-change /absolute/path/to/checkout
```

This is a TUI command. It imports the needed objects into the local checkout and
checks out the named source commit with detached HEAD. The destination must be
a clean Git checkout or an empty/new directory.

The client remembers that destination locally, keyed by server, session,
and gitlink path. A later `/checkout feature/01-change` can reuse it.
`/update-tree feature/01-change <message>` commits edits in that path's remembered
checkout, submits them back to that source, and continues the session with
the user's message. The source path is explicit in both commands.

Browser selection does not choose checkout targets, and does not change the
agent's execution context.

## Publishing

The agent publishes; the client has no publish command. The agent pushes a
source tree's commit with `publish_source`, which the server sends from its own
store, and opens or updates the PR with `caos-std/github`. Neither checks
anything out, on the client or anywhere else. A stack is squashed first, one
commit per layer ([stacks.md](stacks.md), "Publishing"). See
[agent-github.md](agent-github.md#prs) for both tools.
