# Publishing a stack in one call: `stack-publish`, `stack-sync`, `stack-merge-to-master`, `ci-status` and `move-sed`

A stack (stacks.md) is a folder of sibling gitlinks, `sources/<repo>/`, with
the upstream tip at `00-base` and one layer per `NN-<name>`. Getting it onto
GitHub used to be a recipe the agent followed by hand: push each layer,
earliest first; find or open a PR per layer, each based on the branch below;
link the PRs as a stack. Measured on a two-layer stack, that was nine ordered
tool calls for the first publish and five to seven for every republish, each
PR response around 20 KB of JSON, and three traps along the way: `force`
forgotten, a duplicate PR opened because the lookup was skipped, and GitHub's
refusal to retarget a PR that is already in a stack. `stack-publish` is that
recipe as one operation. `move-sed` is the renaming tool that keeps a layer
and its description together when the stack changes shape.

## No squashing

Branches are merged into the trunk by squashing, so the commits inside a
branch never reach it: only the branch's net diff does. `stack-publish`
therefore pushes each layer's gitlink exactly as it is, merge commits and
"Edit source tree" commits included. Two things follow:

- A republish is a fast-forward. After the base moves, the agent merges the
  new `00-base` into the first layer and each layer into the next
  (stacks.md, "Updating the base"); every new tip descends from the published
  one, so no push needs `force`. A non-fast-forward push means a layer was
  rebuilt (a force-pushed upstream) or someone else pushed to the branch, and
  the agent should decide which, so `force` is a parameter and is off by
  default.
- Nothing mints commits. `create-squashed-stack` and its plan file are not
  part of this flow, and the authorship drift it had (a squashed commit copied
  the author of whatever commit happened to be the layer's tip) does not
  arise.

## The stack directory is the specification

```text
sources/<repo>/
  00-base                 the upstream tip, exactly as imported; never published
  00-base.source.json     provenance: the repository and the branch imported
  01-parser               a layer: a gitlink
  01-parser.pr.md         its PR: title on the first line, body after it
  02-tests
  02-tests.pr.md
  99-dirty                scratch: no description, so not published
```

- **Layers** are the gitlinks named `NN-<name>` with two leading digits and a
  dash, in name order. Entries named `00-*` are never published: `00-base` is
  what the first layer builds on, and the first layer's PR targets the trunk.
- **Branch names** drop the number: layer `01-parser` goes to the branch
  `parser`, or `<branch-prefix>parser` when a prefix is given. The number
  orders the folder and nothing else, so renumbering a layer (stacks.md,
  "Splitting a layer in two") keeps its branch and its PR.
- **Descriptions** live beside the gitlink as `NN-<name>.pr.md`, the same
  shape as `00-base.source.json`: the first non-empty line is the PR title
  (a leading `# ` is dropped), everything after it is the body, and both are
  taken verbatim. The file is the description's home: when a PR's title or
  body differs from it, the operation updates the PR and says so in its
  report, so an edit made on GitHub is overwritten on the next publish. The
  rule used to be the other way round (leave PR text alone, a person may have
  edited it); with the agent owning the stack, the session is where the
  text is edited.
- **A layer without a description is not published.** That is how `99-dirty`
  is left out without a special case. A described layer ABOVE an undescribed
  one is refused, naming the layer that needs a description: publishing it
  would base its PR on a branch that does not exist.
- **Repository and trunk** default to `00-base.source.json`: `repository` as
  imported, and the trunk is the branch that was requested, or the remote's
  default branch when none was. Both can be given explicitly, which is also
  how a stack built on an imported commit hash names its trunk.

The description is NOT a file inside the layer's tree. That would put it in
the PR's diff and on the trunk, or require rewriting the commit to strip it,
which is the squashing this design does without.

## The operation

The [`stack-publish` worker](../std/stack-publish/worker.go) reads the stack
directory and uses `std/github` for remote operations. Only `std/github`
needs the GitHub token.

```text
run_tool(path="caos-std/stack-publish", arguments={
  "root": "sources/repo",
  "branch-prefix": "malcolm/",
  "draft": "true",
  "dry-run": "true"})
```

Check the planned branches and bases, then omit `dry-run` to publish.
The worker uses the repository and trunk from `00-base.source.json` and
links the PRs as a GitHub stack by default.

One call does, in order:

1. **Read the stack.** List the directory, pair gitlinks with descriptions,
   parse the descriptions, derive the branch names and check them
   (`checkBranch`).
2. **Check ancestry.** Each layer's commit must contain the one below it
   (`00-base` for the first). If it doesn't, the worker stops before pushing
   and names the `caos-std/merge` call to run.
3. **Observe the remote.** Read the branch heads and PRs. If a branch has a
   merged PR and no open PR, run `stack-sync` before publishing again.
4. **Push bottom to top.** Each push takes a lease on the observed branch
   head. A force push requires the heads you reviewed in the dry run as
   `expected`. A rejected or uncertain push stops the remaining pushes.
5. **Find or open each PR**, bottom to top, when the repository is on
   GitHub (`api.github.com`, the same `github-token` secret `std/github`
   uses). `GET /pulls?head=<owner>:<branch>&state=open`; none means `POST
   /pulls` with the chained base (the trunk, or the branch below), the
   description's title and body, and `draft` when asked. An existing PR
   whose title or body differs from the description is `PATCH`ed; one whose
   base branch differs is `PATCH`ed too, unless it is in a GitHub stack (see
   below).
6. **Link the PRs as a stack**, unless `link=false`. The PR objects already
   say which stack each is in and at what position (`stack.number`,
   `stack.position`). If every PR is in one stack, in this order, from the
   bottom, nothing is done. If the bottom PRs are that stack and the rest are
   in none, `POST /stacks/{n}/add` appends them. Anything else is a shape
   change: `POST /stacks/{n}/unstack` for every stack involved, then the
   deferred base `PATCH`es, then `POST /stacks` with the whole ordered list.
7. **Report**, one line per layer, then the stack:

   ```text
   repository https://github.com/owner/repo  trunk main
   01-parser  parser  3f9c2e1d  pushed (fast-forward)  PR #365 created, base main
   02-tests   tests   8b11d0aa  unchanged              PR #366 unchanged
   stack 367: unchanged
   ```

   A refusal or a failed push is an error result that says what was done and
   where it stopped, so the model knows which branches moved.

### Why GitHub stacks are linked on every publish

Chained bases alone give a reviewable diff per PR (a PR diffs against its
base branch). The link matters for the MERGE: the trunk squash-merges, so
once the bottom PR lands its commits are not in the next layer's ancestry,
and an unlinked PR retargeted to the trunk would show the lower layer's
changes again. Merging a stacked PR through GitHub's stack merges every PR up
to it, atomically. So the operation links by default.

The cost is that GitHub refuses to change the base BRANCH of a PR while it is
in a stack (`422 Cannot change the base branch because the pull request is
part of a stack`), which is why a shape change goes through `unstack` first.
The base COMMIT moves freely: after the agent merges a new trunk tip into the
layers and republishes, GitHub reads the new bases from the branches, with no
API call. The stack API also has no reorder and `add` only appends, so every
other change is unstack-and-recreate, which gives the stack a new number.
PRs queued for merge cannot be unstacked; the operation reports that rather
than failing the pushes, which already happened. The stacks API is in public
preview and may change; everything about it is in one place, the stack step.

### Resuming

An interrupted call may have pushed some branches. Check the remote heads
and PRs before retrying. A new call reads the remote again and reuses
existing PRs and stack membership where they match.

### What it does not do

- Merge a layer into the one above it. A missing merge is a refusal that
  names the call, because a merge can conflict and resolving one is the
  agent's work.
- Squash, rewrite or mint commits, or delete branches.
- Merge PRs. That is a reviewer's decision, and `stack-merge-to-master`
  (below) is the tool for it.
- Publish to a remote it cannot lease on. The pushes have the same guards as
  `publish-source`: fast-forward unless `force`, `.gitignore` check unless
  `allow-ignored`, a `.caos/conflicts` ledger is the agent's to clear first.

## `stack-sync`: bringing the stack up to date with the remote

Merging a stacked PR is not the end of the stack's life, it is the common
case: GitHub squash-merges the bottom PR onto the trunk and REWRITES every
branch above it, rebasing each onto the new trunk and retargeting the next PR.
The session's layers still hold the old history, so the next
`stack-publish` would be a non-fast-forward at every layer, and forcing it
would undo GitHub's rebase and show the merged layer's changes again in the PR
above. Run `caos-std/stack-sync` before publishing again. The
[worker](../std/stack-sync/worker.go) reads the remote, creates any merge
commits in the session's store and updates the stack's gitlinks in one
change. It pushes nothing. Use the same branch prefix as `stack-publish`.

```text
run_tool(path="caos-std/stack-sync", arguments={
  "root": "sources/repo",
  "branch-prefix": "malcolm/",
  "dry-run": "true"})
```

Omit `dry-run` to apply the changes to the session.

Bottom to top:

1. **The trunk.** Its head T is read (`ls-remote`). If `00-base` is not T, T
   is imported and becomes `00-base`; `00-base.source.json` gets the new commit
   and observation time.
2. **Each layer**, in name order. A described layer has a branch; its remote
   head R is read. Every R the stack does not already hold is imported before
   anything reads it: a commit someone else pushed is on GitHub but not in the
   server's store, and reading it from there fails ("not our ref"). The agent
   never imports the trunk or R itself before a sync.
   - R absent: not published yet. R equal to the layer's tip: in sync. R an
     ancestor of the tip: local edits are ahead, and publishing will
     fast-forward. Nothing to do in any of these.
   - Otherwise the branch was rewritten or pushed to. If the
     tip, or a first-parent ancestor of it, has R's exact tree, R is a rewrite
     of that commit (GitHub's rebase after a merge, when the trunk did not
     move otherwise): it is adopted. With no local edits the layer simply
     becomes R; with edits, a merge from that ancestor puts the edits on top
     of R, with parents [tip, R], so the layer now descends from R. If no
     ancestor has R's tree (the trunk moved too, so the rebased tree carries
     other changes, or someone pushed real changes), the layer and R are
     merged from their common ancestor. Identical changes on both sides merge
     cleanly, which is what a rebase plus a moved trunk produces; a real
     conflict stops the sync here (below).
   - A layer whose PR is merged is removed with its `.pr.md` once everything
     it holds is on the trunk: merging it into the trunk's head changes
     nothing, it has no commit of its own beyond what it published, or what
     it changes over the layer below is what its PR's merge commit changed
     (compared by patch id, which sees through a squash merge whose lines the
     trunk has since changed again). Left in
     place it is not harmless: `stack-publish` finds no open PR on its branch
     and would open a new one for work that already merged. A merged layer
     that still holds changes the trunk lacks is kept and flagged, and
     `stack-publish` refuses it.
   - **Restack.** If the layer does not contain the layer below it (or the new
     `00-base`), the one below is merged in. The merge is a REPLAY of the
     layer's own change, `git rebase --onto <below now> <below as it was>
     <layer>` done as one merge: its base is the layer below as it was before
     this sync (the commit of a layer the sync removes, when that is what was
     below), ours is the layer and theirs is what is below it now, and the
     commit has parents [tip, below] like every other merge here. Where the
     layer below only gained commits, that base is also their common
     ancestor, the one git finds, and nothing differs. It differs when what
     is below now does not descend from what was: the layers below were
     squash-merged from GitHub's page and their branches not rebased, so the
     trunk holds their content in commits of its own. The common ancestor is
     then a commit from before those layers, both sides change the same
     lines, and every line the layer edits next to them conflicts over
     identical content (seen on 2026-12-07: a one-line addition in
     `dev/stack-up` above four squash-merged layers, where the trunk's tree
     was byte-identical to the layer below). The replay is used when the old
     layer below is in the layer's history (checked before the sync for a
     published layer) and the common ancestor is not later than it; a layer
     that already holds commits of the new layer below, from a remote merge,
     is merged from the common ancestor, which knows that. A replay can
     still conflict, and should: the squash was not what the layer held (the
     PR was edited before it merged), or the trunk changed the lines the
     layer changes. The report says the restack was a replay and its `merge`
     call carries the `merge-base`. The undescribed layers on top
     (`99-dirty`) are restacked too.
3. **Apply.** Every minted commit is pushed to the server's store, then the
   gitlinks (and the provenance file, and any removals) change in the same
   append that completes the call, so a sync is all or nothing.

A conflict, in an adoption, a remote merge or a restack, stops the sync at
that layer. The layers below it are applied; the ones above are not touched.
The report names the `caos-std/merge` call that reproduces the merge with a
conflict ledger (`merge` takes a full commit hash, and the remote head is
imported by then), so the agent resolves it and runs `stack-sync` again.

After a sync every layer descends from its branch's remote head, so
`stack-publish` pushes fast-forwards, and the PRs' diffs are right: a layer
above a merged one contains the squash commit through the adopted rebase, so
its merge base with the trunk is that commit, not the old trunk.

`stack-sync` needs no pin. It writes nothing remote, and its one session
write is the completing append; an attempt that dies before it leaves
unreferenced commits in the store and nothing else, and the next attempt
recomputes everything.

## `stack-merge-to-master`: merging the stack, with its descriptions as the commits

The trunk squash-merges, and what a squash commit says is up to whoever
merges. GitHub's default for a squash is the PR title plus the messages of
every commit in the branch, which for a caos layer is a column of "Edit
source tree". The PR page lets a person edit that for one PR; merging a
whole stack from the page offers no editor at all, so the repository's
default is what lands. The repository can be set to use the PR title and
description (std/GIT.md, "The repository's squash setting"), but a merge
that sets its own message does not depend on any setting.
The [`stack-merge-to-master` worker](../std/stack-merge-to-master/worker.go)
takes each message from the layer's `.pr.md` and calls GitHub through
`std/github`.

```text
run_tool(path="caos-std/stack-merge-to-master", arguments={
  "root": "sources/repo",
  "up-to": "02-tests",
  "branch-prefix": "malcolm/",
  "dry-run": "true"})
```

This previews the merge through `02-tests`. Omit `dry-run` only when
authorized to merge.

1. **Read, refusing before anything merges.** The stack and its
   descriptions as `stack-publish` reads them; the layers selected (every
   described layer up to `up-to`); for each, its branch's open PR. A layer
   with no open PR whose branch has a merged one is already merged and is
   skipped; one with neither is refused (publish first). A draft is refused.
   A PR whose head is not the layer's commit is refused: the merge must land
   what the stack holds and what was reviewed, and the fix is `stack-sync`
   then `stack-publish`. Then the checks on every head, as `ci-status` reads
   them: anything failing or unfinished refuses the whole merge unless
   `force`.
2. **Merge bottom to top.** For each PR: wait until its base is the trunk
   (GitHub retargets a stacked PR itself once the one below merges; an
   unlinked one is retargeted with a `PATCH`), then
   `PUT /pulls/{n}/merge-async` with `merge_method: squash`,
   `merge_action: direct_merge`, `sha` set to the head just read, and
   `commit_title` / `commit_message` from the `.pr.md` (the title gets
   ` (#n)`, as GitHub writes it). The asynchronous endpoint is the only one
   that merges a PR in a GitHub stack; merging PR k through it would merge
   every PR below it too, with default messages, which is why the loop goes
   one PR at a time from the bottom. The result is polled at
   `GET /pulls/{n}/merge-async/{uuid}` until it is `merged` or `failed`.
3. **Stop at the first failure.** The layers below it are merged, the ones
   above are not touched, and a second run skips the merged ones and carries
   on. A repository with a merge queue answers `enqueued`, which merges on
   the queue's schedule with the repository's default message; that is
   reported and stops the loop.

The name says where the stack goes. `merge` alone already means the
three-way merge of `caos-std/merge`, which `stack-sync` and the restacking
moves use. The trunk is whatever `00-base` was imported from.

CI is read only before the first merge. After PR k merges, GitHub rebases
the branches above it and CI runs again on the new heads; the operation does
not wait for that, because the content it merges is what was checked, and
waiting would make a three-layer merge take three CI runs. The checks that
matter for the trunk are its own, after the merge.

## `ci-status`: what CI says about a branch

`std/ci-status` (`std/llm-step/src/ci_status.rs`) reads, for a branch, a
commit, or a stack layer (by name, with `stack`), the head commit's check
runs (`GET /commits/{sha}/check-runs`, paged) and commit statuses
(`GET /commits/{sha}/status`), prints each with its state and link, and
gives a verdict: FAILING if any failed (a completed run whose conclusion is
not success, neutral or skipped; a status of failure or error), else pending
if any has not finished, else passing; `no checks` when there are none,
which does not block a merge. `stack-merge-to-master` gates on the same
verdict. The verdict is the first line of the output and the failing checks
are listed first, so a failure is never buried under a long list.

Waiting (`wait-min` here, `wait-for-ci-min` on `stack-merge-to-master`) is a
poll: GitHub's REST API has no long poll and its webhooks need a listener we
do not have. Every 15 seconds the unfinished heads are read again, until a
check fails (the verdict cannot recover, so there is no point waiting for the
rest) or none is pending, for at most the given minutes, which have no upper limit. Up to
three failed reads in a row are ridden out. A wait does not know about checks
that have not been created yet: right after a push it can end at once on `no
checks`. It is a step operation only for the token: a worker of its own
would need its own secret grant.

## `move-sed`: renaming a layer and its description together

`copy`, `move` and `remove` act on one path, and a layer is two: the gitlink
and its `.pr.md` (and for `00-base`, its `.source.json`). Renumbering a stack
or renaming a layer means moving both, and two `move` calls are two
proposals, each checked against a tree the other may have changed.
`move-sed` renames the entries of ONE directory by a regular expression, in
one proposal:

```text
run_tool(path="caos-std/move-sed", arguments={
  "dir": "sources/repo",
  "pattern": "^01-feature(\\..+)?$",
  "replacement": "02-y$1"})
```

- `pattern` is a Go regular expression (RE2), matched anywhere in an entry's
  name as sed's `s` does; anchor it with `^` and `$` to match the whole
  name. `replacement` uses Go's `$1` and `${name}`; sed's `\1` is refused
  with the correction, because Go would write it literally and the file
  would be called `\1`.
- Every matching entry is renamed; non-matching entries are untouched.
  Nothing matching, two entries mapping to one name, a new name that is
  empty, `.`, `..`, contains `/`, or is `.caos` at the root, and a
  destination that exists and is not itself being renamed are all refusals,
  before anything changes. A directory inside a source tree is refused too:
  renaming files in code is `move`'s job, and this tool rebuilds session
  trees, not commits.
- The result lists every rename, old name to new, and `dry-run=true` lists
  them without renaming.

It is a writer on the session (`@writer`, `@in`), a Go program on
`std/go` like `create-squashed-stack`, and its proposal is the session
with that one directory rebuilt. The whole rename is one tree, so a shift
such as `02-tests` to `03-tests` and `01-feature` to `02-y` in one call has
no ordering problem. Regex replacement cannot count, so renumbering a run of
layers is one call per layer; stacks are short.

## Tests

- `tests/stack-publish`: llm-step's real tool loop with a scripted model,
  the shape of `tests/chat-squash-publish`. It builds a stack with
  descriptions in a session and calls `caos-std/stack-publish` against
  a `.invalid` repository, so no push happens: the call must get through
  every check and stop at reading the remote; a stack with a described layer
  above an undescribed one, and one whose upper layer lacks the lower, must
  be refused before the remote is read; `dry-run` must report the plan.
- `tests/move-sed`: a worker test over a fixture session, the shape of
  `tests/create-squashed-stack`: a success is checked by the exact tree it
  proposes, a refusal by an unchanged proposal and its message.
- Unit tests in `stack_publish.rs` for the pure parts: reading a stack
  directory, parsing a description, branch names, the GitHub stack
  reconciliation decision.

## Open

- Merging after review is `stack-merge-to-master`. Deleting the branches of
  merged layers is the next operation in this family.
