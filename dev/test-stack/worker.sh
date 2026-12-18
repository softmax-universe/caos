#!/usr/bin/env bash
# dev/test-stack/worker.sh — a caos dev stack as a RESIDENT WORKER
# (design/daemons.md, Part 2).
#
# One container per TREE UNDER TEST. A message is an ordinary job whose reserved
# `affinity` arg is that tree's oid, so the server hands every message for the
# tree to this one process, one at a time, in arrival order, and this script
# answers each and calls `caos next`. The first message for a tree wakes the
# container; later ones find the dev stack it brought up still running.
#
# THE OPS (the `op` arg):
#
#   build       compile the tree with nix and answer with the log. Starts no stack.
#   start       bring the stack up if it is not, publish an iroh listener on it,
#               and answer with the ticket a cloud session reaches it by. Needs
#               `relay`, a relay of our own (design/iroh-transport.md).
#   run-tests   bring the stack up if it is not, run the suite on it, answer with
#               the suite's result tree. What `caos-test` was.
#   status      what is up, and for how long.
#   logs        a stack member's log from a cursor.
#   harvest     export refs from the stack's git to the outer server, under
#               refs/stacks/<instance>/ — the stack's sessions die with it.
#   stop        stop the stack and leave.
#
# `status`, `logs`, `harvest` and `stop` NEVER start a stack: asked of a tree
# with none, they say so. That costs a container start, and the container then
# exits, because nothing is resident for it to keep.
#
# TWO LEVELS OF CAOS, as in the old caos-test, and keeping them straight is the
# shape of this file:
#
#   OUT HERE   `caos` is the host's. /cas/args is this message's, `caos next` is
#              this container's runner, and what this puts at /cas/out goes back
#              to whoever sent the message.
#   IN THERE   the dev stack `dev/stack-up` brings up from the tree, driven by
#              the client that tree compiled, at CAOS_SERVER_URL=http://127.0.0.1.
#
# WHAT CHANGES FROM ONE MESSAGE TO THE NEXT, and so is read afresh each time:
# /cas/args (the runner replaces it), including its `salt`, and the job nonce, which
# `caos` reads from a file the runner rewrites. No worker has either in its
# environment: a daemon outlives its first job, so a copy there would go stale.
# The one place this script passes a salt on is to the inner client, below.
set -euo pipefail

fail() { echo "TEST-STACK FAIL: $*" >&2; exit 1; }

# PHASE MARKERS, as everywhere in this tree: the container log is the only
# account of where a minute went.
#
# EACH IS A NODE IN THIS MESSAGE'S TRACE TOO (`caos trace-phase`), lasting until
# the next one, so `caos-cli status` shows the build and the bring-up as it
# shows the suite: before this, they were the message's own time with nothing
# under it. `phase_end` closes the last one. Best effort, like every trace
# write, and for one more reason here: `caos` is the HOST's, which may be older
# than this tree and not know the command.
T0=$SECONDS
phase() {
  echo "==> [+$((SECONDS - T0))s] $*" >&2
  caos trace-phase "$*" >/dev/null 2>&1 || true
}
phase_end() {
  echo "==> [+$((SECONDS - T0))s] $*" >&2
  caos trace-phase >/dev/null 2>&1 || true
}

# Where this daemon keeps its own state. /tmp survives `caos next` (the runner's
# narrow reset leaves the scratch directories alone) and dies with the container,
# which is the lifetime of everything recorded here.
WS=/tmp/ws                     # the stack's own scripts, and the repo the client stands in
SRC=/tmp/src.git               # the tree under test: a bare repo holding its one commit
UP=/tmp/stack.up               # exists once the dev stack is ready
STARTED=/tmp/stack.started     # when, in $SECONDS terms of this process
IROH_PID=/tmp/iroh.pid
HARVEST_REFS=/tmp/harvest.refs # what the last `harvest` asked for, for the last one
CLI=/caos-run/bin/caos-cli
RUN=/caos-run
# Where this stack's logs are on the HOST, which is what a caller can read: /caos-run
# is a name that exists only in here.
HOST_LOGS=/caos-dev/runs/$(cat /etc/hostname)/logs

# ---- reading this message ---------------------------------------------------

have() { [ -e "/cas/args/$1" ]; }
arg() { caos get "/cas/args/$1" >/dev/null; cat "/cas/args/$1"; }
opt() { if have "$1"; then arg "$1"; fi; }

# The text this message is answered with. A BLOB, printed verbatim by both
# callers (SPEC, "Returning a result").
reply() { caos put "$1" /cas/out >/dev/null; }
reply_text() { printf '%s\n' "$*" > /tmp/reply; reply /tmp/reply; }

# THE STACK'S OWN LOGS, AS A TREE ON THE OUTER SERVER: store a snapshot of every
# member's log and print the tree's hash. $HOST_LOGS is a path on the host, which
# only someone with a shell there can read; a hash is readable by whoever got
# the report (`caos-test-result hash=<hash> log=<name>`, or `read` with
# root=<hash>/<name>.log). Flat, one `<name>.log` per member, which is the shape
# `caos-test-result` already reads a `log` from.
#
# A SNAPSHOT, copied before it is put: the members are still appending.
# `secrets-push.log` is this daemon's own, the mock key push's stderr, which is
# the only account of why a reader was not granted.
stack_logs() {
  local snap=/tmp/stack-logs.$n f
  rm -rf /tmp/stack-logs.*
  mkdir -p "$snap"
  cat /etc/hostname > "$snap/container"
  for f in "$RUN"/logs/*.log /tmp/secrets-push.log; do
    if [ -f "$f" ]; then cp "$f" "$snap/"; fi
  done
  caos put "$snap" "/cas/stack-logs.$n" >/dev/null
  caos hash "/cas/stack-logs.$n"
}

# The names `caos-test-result`'s `log` takes for the last snapshot, on one line.
stack_log_names() {
  local f base names=""
  for f in "/tmp/stack-logs.$n"/*.log; do
    base=${f##*/}
    names+="${base%.log} "
  done
  printf '%s' "${names% }"
}

# Percent-encode a value for a form body. The values here are ASCII (hashes,
# locators, test names); curl's --data-urlencode cannot be used because a field
# named `base:@@` reads to it as `name@file`.
urlencode() {
  local value=$1 out="" char i
  for ((i = 0; i < ${#value}; i++)); do
    char=${value:i:1}
    case "$char" in
      [a-zA-Z0-9._~-]) out+=$char ;;
      *) printf -v char '%%%02X' "'$char"; out+=$char ;;
    esac
  done
  printf '%s' "$out"
}

# ---- the stack --------------------------------------------------------------

# This message's salt, for the inner client. See the header.
salt() { opt salt; }

# THE TREE UNDER TEST AS A COMMIT ON THE HOST, because a locator pins a commit,
# nix builds from one, and a message carries a tree. One object, written at a
# fixed date so an unchanged tree is an unchanged commit, which is also why a
# second message for a tree repeats this harmlessly. The host serves any object
# by hash (uploadpack.allowAnySHA1InWant), so the commit needs no ref.
tested_commit() {
  if [ ! -s /tmp/tested.commit.hash ]; then
    printf 'tree %s\nauthor caos <dev@caos> 0 +0000\ncommitter caos <dev@caos> 0 +0000\n\ntested tree\n' \
      "$(arg affinity)" > /tmp/tested.commit
    caos put-object commit /tmp/tested.commit > /tmp/tested.commit.hash \
      || fail "writing the tested tree's commit"
  fi
  cat /tmp/tested.commit.hash
}

# THE TREE IS NOT CHECKED OUT. It used to be: `caos get -r` on the message's
# `in`, one request per object (6.6 s for 813 files from this runner), then a
# copy, so that nix, stack-up and the tested client each had a directory. None
# of them needs one. The host holds a commit of the tree (`tested_commit`), so
# it arrives as one packed fetch into a bare repo, and nix builds from that
# commit. The commit has no parent, so the fetch is the commit and its tree and
# the repo is not shallow. Once per container: a later message finds it there.
fetch_tree() {
  local commit
  commit=$(tested_commit)
  if git -C "$SRC" cat-file -e "$commit^{commit}" 2>/dev/null; then return 0; fi
  rm -rf "$SRC"
  git init -q --bare -b main "$SRC"
  git -C "$SRC" fetch -q "${CAOS_SERVER_URL%/}" "$commit" || fail "fetching the tree's commit from the host"
  git -C "$SRC" update-ref refs/heads/main "$commit"
}

# Bring the dev stack up from the tree under test, once. Everything that stood in
# std/caos-test/worker.sh above "the suite" is here, unchanged but for being a
# function: the stack's processes are children of THIS container and outlive the
# message that started them, which is the whole point.
ensure_stack() {
  if [ -e "$UP" ]; then return 0; fi

  phase "fetching the tree under test"
  local commit
  commit=$(tested_commit)
  fetch_tree

  # The wrong tree is a CLEAN RESULT, not an error: caos-test and caos-stack are
  # offered on every session, and run on one that is not caos they have no
  # stack to build. The routers say so before sending a message at all; this is
  # the same guard for a message that arrived without them.
  if ! git -C "$SRC" cat-file -e "$commit:flake.nix" 2>/dev/null \
    || ! git -C "$SRC" cat-file -e "$commit:dev/stack-up" 2>/dev/null; then
    fail "this tree is not the caos codebase (no flake.nix / dev/stack-up)"
  fi

  # ONE nix build for everything the stack needs; stack-up resolves nothing.
  # From the commit: nix exports the tree into its store itself, which is the
  # only copy of it this container makes.
  phase "building the stack (nix build)"
  inputs=$(nix build "git+file://$SRC?rev=$commit#caos-test-stack-inputs" --no-link --print-out-paths) \
    || fail "building the stack inputs"
  echo "$inputs" > /tmp/stack.inputs

  # What this container RUNS from the tree is stack-up and the scripts under
  # stack/, so those are the files it has. `flake.nix` is there because stack-up
  # checks for it: stack-up is the TREE's, this script is the deployed std's, and
  # the two are different versions more often than not, so what this hands it
  # has to satisfy an older one. stack-up commits whatever it finds here; that
  # commit is not the tree and nothing below uses it.
  rm -rf "$WS"
  mkdir -p "$WS"
  git -C "$SRC" archive "$commit" flake.nix dev/stack-up stack | tar -x -C "$WS" \
    || fail "extracting the stack's scripts"
  cd "$WS"
  phase "starting the dev stack"
  ./dev/stack-up --inputs="$inputs" >&2 || fail "bringing the dev stack up"
  [ -x "$CLI" ] || fail "no client at $CLI after stack-up"
  echo "$SECONDS" > "$STARTED"
  touch "$UP"
  phase_end "the dev stack is up"
}

# Put the iroh listener in front of the stack, if it is not, and print its
# ticket. A MEMBER OF THIS CONTAINER like the rest of the stack, started here
# rather than through stack/serve's CAOS_STACK_IROH because the stack may already
# be up, brought up by a `run-tests`, when the first `start` arrives — and a
# listener needs only the server, which is.
#
# The state directory is this stack's own (under $RUN), so the key and token are
# minted on first use here and the daemon needs no secret and takes no ticket in.
ensure_iroh() {
  local relay=$1 advertise=${2:-}
  local state=$RUN/iroh
  if [ -e "$IROH_PID" ] && kill -0 "$(cat "$IROH_PID")" 2>/dev/null; then
    cat "$state/ticket"
    return 0
  fi
  mkdir -p "$state"
  rm -f "$state/ticket"
  local inputs
  inputs=$(cat /tmp/stack.inputs)
  local flags=()
  local addr
  for addr in $advertise; do
    flags+=(--advertise "$addr")
  done
  "$inputs/bin/caos-iroh" serve \
    --state "$state" \
    --to 127.0.0.1:80 \
    --relay "$relay" \
    "${flags[@]}" > "$RUN/logs/iroh.log" 2>&1 &
  echo $! > "$IROH_PID"
  local _
  for _ in $(seq 1 600); do
    if [ -s "$state/ticket" ]; then cat "$state/ticket"; return 0; fi
    if ! kill -0 "$(cat "$IROH_PID")" 2>/dev/null; then
      cat "$RUN/logs/iroh.log" >&2
      fail "the iroh listener died (relay $relay)"
    fi
    sleep 0.1
  done
  cat "$RUN/logs/iroh.log" >&2
  fail "the iroh listener published no ticket in 60s (relay $relay)"
}

# ---- ops --------------------------------------------------------------------

# Compile the tree with nix: what `caos-build` is. It needs nix and the source
# tree and NOTHING of the stack, so it builds from this message's own copy of the
# tree and leaves no stack behind: asked of a tree with none, the container answers
# and exits like any other not-running op. The nix store is the persistent volume
# either way, so a build after `start` or `run-tests` is a lookup.
op_build() {
  phase "fetching the tree"
  fetch_tree

  # From the tree's commit, as `ensure_stack` builds: nix exports the tree into
  # its store itself, so nothing is checked out here.
  phase "building (nix build)"
  local status=0
  nix build "git+file://$SRC?rev=$(tested_commit)" --no-link > /tmp/build.log 2>&1 || status=$?
  phase_end "built"

  # A tree whose flake builds something else is not a failed build but the wrong
  # tree: the session root of an ordinary session is exactly this case, since
  # a repo pinning caos has a flake of its own. Nix's own message is the cheapest
  # reliable test for it.
  if [ "$status" -ne 0 ] && grep -q "does not provide attribute" /tmp/build.log; then
    {
      echo "caos-build compiles the caos source tree with nix, and this tree's flake"
      echo "builds something else — it has no default package."
      echo "caos-build is specific to the caos codebase; run it there, or pass the"
      echo "caos tree's session path as \`in\`."
    } > /tmp/build.log
    reply /tmp/build.log
    return 0
  fi

  # A FAILED BUILD IS A VALUE, not a job error: a build tool is called precisely
  # when something might not compile. The banner goes LAST because both readers of
  # a tool result truncate by keeping the tail.
  if [ "$status" -ne 0 ]; then
    echo "BUILD FAILED (exit $status)" >> /tmp/build.log
  else
    echo "BUILD OK" >> /tmp/build.log
  fi
  reply /tmp/build.log
}

# Publish the tree and a client for it as `refs/caos/dev` on THIS stack's own
# server, once, and print the commit. It is what a cloud session's setup installs
# from (`--dev-commit=<sha> --server=<ticket>`), so a session against this stack
# runs the client built from the tree under test.
#
# THE CLIENT IS THE STACK'S OWN, from the inputs the stack was built from, so a
# session against this stack runs the client of the tree under test.
#
# Over plain HTTP to the local server: no ticket and no git-remote-caos needed
# from in here. The commit's parent is the workspace's HEAD, as `caosd up`'s is.
ensure_dev_commit() {
  if [ -s /tmp/dev.commit ]; then cat /tmp/dev.commit; return 0; fi
  local inputs idx tree commit tested
  inputs=$(cat /tmp/stack.inputs)
  tested=$(tested_commit)
  idx=/tmp/dev-publish.index
  rm -f "$idx"
  (
    export GIT_DIR=$SRC GIT_INDEX_FILE=$idx
    git read-tree "$tested"
    blob=$(git hash-object -w "$inputs/bin/caos-cli")
    git update-index --add --cacheinfo "100755,$blob,dev-bin/caos"
    blob=$(git hash-object -w "$inputs/bin/git-remote-caos")
    git update-index --add --cacheinfo "100755,$blob,dev-bin/git-remote-caos"
    git write-tree
  ) > /tmp/dev.tree || fail "snapshotting the tree for refs/caos/dev"
  tree=$(cat /tmp/dev.tree)
  commit=$(printf 'test stack dev publish: %s\n' "$(arg affinity)" \
    | git -C "$SRC" -c user.name=caos -c user.email=dev@caos commit-tree "$tree" -p "$tested") \
    || fail "committing refs/caos/dev"
  git -C "$SRC" push -q --force http://127.0.0.1 "$commit:refs/caos/dev" \
    || fail "publishing refs/caos/dev to the stack"
  rm -f "$idx"
  echo "$commit" > /tmp/dev.commit
  echo "$commit"
}

op_start() {
  local relay
  relay=$(opt relay)
  # Before anything is brought up: a refused message should cost nothing.
  if [ -z "$relay" ]; then
    fail "start needs a relay: a caos:// ticket is reached through a relay of your own, and n0's are never used"
  fi
  ensure_stack
  local ticket
  ticket=$(ensure_iroh "$relay" "$(opt advertise)")
  local dev_commit
  dev_commit=$(ensure_dev_commit)
  {
    echo "ticket=$ticket"
    echo "dev_commit=$dev_commit"
    echo "phase=ready"
    echo "instance=$(arg affinity)"
    echo "logs=$HOST_LOGS"
  } > /tmp/reply
  reply /tmp/reply
}

op_run_tests() {
  # A RERUN (caos-test `rerun-of`): the record of an earlier suite of THIS tree,
  # whose tests that ERRORED are run again while every other test keeps the
  # record it has there. The answer is that record with the rerun's records
  # merged in, so it holds every test, and a rerun of it reruns what errored in
  # it. Read before the stack is brought up, so a refused message costs nothing.
  #
  # CACHED LIKE ANY SUITE. The message is keyed by `rerun-of`, so asking for the
  # same rerun again answers from the cache; the tests run again because their
  # salt names the record (`rerun:<hash>`), which no earlier run of them had.
  local rerun_of="" errored="" rerun_start d
  rerun_start=$(date +%s)
  if have rerun-of; then
    if have only; then fail "rerun-of and only do not go together: a rerun runs the tests that errored"; fi
    rerun_of=$(caos hash /cas/args/rerun-of)
    caos get /cas/args/rerun-of || fail "reading the record rerun-of names"
    if [ ! -e /cas/args/rerun-of/tree ] || [ ! -e /cas/args/rerun-of/results ]; then
      fail "rerun-of $rerun_of is not a suite record that can be rerun: it has no tree and results (the \`suite record:\` line of a caos-test report names one)"
    fi
    caos get /cas/args/rerun-of/tree
    if [ "$(cat /cas/args/rerun-of/tree)" != "$(arg affinity)" ]; then
      fail "rerun-of $rerun_of records tree $(cat /cas/args/rerun-of/tree), not this one ($(arg affinity)): a rerun mixes records of one tree only"
    fi
    caos get /cas/args/rerun-of/results
    for d in /cas/args/rerun-of/results/*; do
      caos get "$d"
      caos get "$d/verdict"
      if grep -q '^RUN-TEST: ERROR' "$d/verdict"; then errored+="${d##*/} "; fi
    done
    errored=${errored% }
    if [ -z "$errored" ]; then
      # Nothing errored: the record is the answer, as it stands.
      rm -rf /tmp/rerun-none
      mkdir -p /tmp/rerun-none
      caos get /cas/args/rerun-of/report
      { echo "rerun of $rerun_of: no test errored there, so nothing ran again."
        echo
        cat /cas/args/rerun-of/report
      } > /tmp/rerun-none/report
      ln -s /cas/args/rerun-of/results /tmp/rerun-none/results
      cp /cas/args/rerun-of/tree /tmp/rerun-none/tree
      reply /tmp/rerun-none
      return 0
    fi
  fi

  ensure_stack
  cd "$WS"
  phase "handing the stack the tree and granting the mock key"

  # THE SUITE IS DRIVEN OVER HTTP, BY HASH AND BY LOCATOR, and not by the tested
  # client from a checkout. The client names things by path (`--in:@=.`), so it
  # needed the tree as a git worktree, the built client added to that tree and a
  # commit of the result. The expression endpoints (spec/http-api.md) have no
  # `:@=` at all: a `:@@=` locator names the tree by its commit.
  #
  # THE DEV STACK IS GIVEN THE COMMIT, in one pack from the bare repo, and the
  # locator's URL is a name nothing fetches from: a server answers a locator
  # from its own store when it holds the pinned commit. Pointing the locator at
  # the host instead, for the stack to fetch, works on a server that has this
  # tree's fix to its grant-history staging repo and fails the mock key on one
  # that does not (four readers at once race to create it), and the server here
  # is whatever tree is under test.
  local commit at
  commit=$(tested_commit)
  git -C "$SRC" push -q http://127.0.0.1 "$commit:refs/heads/caos-test/$commit" \
    || fail "pushing the tree's commit to the dev stack"
  at="git+http://caos.invalid/caos-test?rev=$commit"

  # THE TESTED CLIENT IS ITS OWN ARGUMENT, a blob the dev stack is handed
  # directly. It is part of what the suite tests, and as an argument it still
  # re-keys the suite when it changes, without being a file in the tree.
  local cli
  cli=$(CAOS_SERVER_URL=http://127.0.0.1 caos put-object blob "$CLI") \
    || fail "handing the tested client to the dev stack"

  # The suite's own arguments, as form fields. `salt` is this message's, for the
  # request's cache key (a worker has none of its own; see the header).
  local fields=("base:@@=$at&dir=dev/run-tests" "in:@@=$at&raw=1" "cli:hash=$cli")
  if [ -n "$(salt)" ]; then fields+=("salt=$(salt)"); fi
  if [ -n "$rerun_of" ]; then
    # Only the tests that errored, under a salt that names the record, so they
    # run again (and a rerun of this rerun's record is a salt of its own).
    local rerun_salt="rerun:$rerun_of"
    if have test-salt; then rerun_salt+=" $(arg test-salt)"; fi
    fields+=("test-salt=$rerun_salt" "only=$errored")
  else
    if have test-salt; then fields+=("test-salt=$(arg test-salt)"); fi
    if have only; then fields+=("only=$(arg only)"); fi
  fi
  # HOW MANY TESTS RUN AT ONCE, passed to the suite's `map-then`, which is the
  # only place that can bound it.
  if have max-parallel; then fields+=("max-parallel=$(arg max-parallel)"); fi

  # A MOCK KEY for the tools the tree names (tests/mock-key-readers: std/llm-call,
  # std/model-http, the model worker llm-step runs and what holds the key,
  # dev/worker-test and std/go, as this is written) — not a
  # secret: the value is a constant, and the only thing that ever sees it is a
  # stub HTTP server a test starts in its own container. Granted by locator to
  # paths in the commit above, so it is pushed ONCE: the store is a function of
  # that commit and a second push of an unchanged one is a no-op the server
  # sequence check would refuse. `since=` that same commit, because the suite
  # runs no other: without it the push also evaluates the commit's ancestors,
  # and each is a walk of its own from a root nothing else builds.
  local store=/tmp/caos-test-secrets
  if [ ! -e /tmp/secrets.pushed ]; then
    local key
    key=$("$CLI" secrets-init --dir="$store") || fail "creating the test store"
    printf '%s' "$key" > /tmp/secret-readers.key
    # WHO IS GRANTED IT IS THE TREE'S TO SAY: tests/mock-key-readers at the
    # commit, one path a line. This script comes from the std the tool was run
    # from, which is older than the tree more often than not, and which tool
    # holds the key changes with the tree (it moved from std/llm-step to
    # std/model-http). A list kept here granted the old holder on a tree with
    # the new one, and every test that calls the stub failed for want of a key.
    # A tree from before that file gets the list this script had.
    local readers=() reader line
    if git -C "$SRC" cat-file -e "$commit:tests/mock-key-readers" 2>/dev/null; then
      while IFS= read -r line || [ -n "$line" ]; do
        line=${line%%#*}
        line=${line//[[:space:]]/}
        if [ -n "$line" ]; then readers+=("$line"); fi
      done < <(git -C "$SRC" show "$commit:tests/mock-key-readers")
      [ "${#readers[@]}" -gt 0 ] || fail "tests/mock-key-readers names no reader"
    else
      readers=(std/llm-call std/model-http dev/worker-test std/go)
    fi
    {
      printf 'name=anthropic-api-key\n'
      printf 'value=mock-key-for-the-llm-call-stub\n'
      printf 'entropy=fedcba9876543210fedcba9876543210\n'
      for reader in "${readers[@]}"; do
        printf 'reader:@@=%s&dir=%s since=%s\n' "$at" "$reader" "$commit"
      done
    } > "$store/llm-mock"

    # A READER THAT IS NOT GRANTED IS AN ERROR HERE, and no test runs.
    # `secrets-push` asks the stack to evaluate each reader's directory at the
    # commit, and by design a reader whose evaluation fails or times out (a cold
    # core is the usual reason) only WARNS and "approves nothing": the push still
    # succeeds, holding a key nobody is granted. That is right for a user's
    # store, which covers old commits, and wrong for this one, which names one
    # commit and the tools it lists, which must all exist. It used to be recorded as done
    # regardless, and then surfaced a suite later as one test's guess ("the stub
    # received no request at all", "a missing secret grant fails here") with the
    # reason already discarded to /dev/null.
    #
    # THE CHECK IS POSITIVE: every reader must report `the tool at <n> of`, the
    # line `approve` (crates/caos-cli/src/secret_store.rs) prints for a reader
    # that approved a tree. Counting successes rather than grepping for
    # `warning:` means a reworded message fails loudly here instead of passing
    # in silence. Read from the client's stderr, not a flag on it: this script
    # comes from the std the tool was run from and the client from the tree
    # under test, so the two are different versions more often than not.
    #
    # NOT RETRIED. `fail` ends this daemon and its stack, so the next run starts
    # a fresh one; a grant that fails is a problem to find, and its log is in
    # the message and in the stack logs the message names.
    local push_status=0 granted logs_hash
    "$CLI" secrets-push --dir="$store" --server=http://127.0.0.1 \
      >/dev/null 2>/tmp/secrets-push.log || push_status=$?
    granted=$(grep -c ': the tool at [1-9]' /tmp/secrets-push.log || true)
    if [ "$push_status" -ne 0 ] || [ "$granted" -ne "${#readers[@]}" ]; then
      logs_hash=$(stack_logs 2>/dev/null) || logs_hash=""
      {
        echo "TEST-STACK FAIL: the mock API key was granted to $granted of ${#readers[@]} readers" \
          "(secrets-push exit $push_status), so no test was run."
        echo "Every test that calls the stub LLM would have failed for want of the key."
        echo "--- secrets-push said:"
        cat /tmp/secrets-push.log
        if [ -n "$logs_hash" ]; then
          echo "--- stack logs: $logs_hash"
          echo "    (caos-test-result hash=$logs_hash log=<name>, one of: $(stack_log_names))"
        fi
      } >&2
      exit 1
    fi
    cat /tmp/secrets-push.log >&2
    touch /tmp/secrets.pushed
    echo "==> granted ${readers[*]} a mock key" >&2
  fi

  # THE SUITE'S TICKET, KNOWN BEFORE IT RUNS, so the suite hangs under THIS job
  # in the one trace a caller already has: the `trace:` hash every tool result
  # ends with. The dev stack writes its trace records to the SAME redis as the
  # host — a trace key carries no cache namespace — so both sets already sit side
  # by side; what links them is an edge from this job to the suite's, and `caos
  # trace-child` records exactly that. `POST /start/run` answers with the ticket
  # at once and runs the request on its own thread; `GET /wait/<ticket>` blocks
  # for the answer. The ticket is deliberately NOT printed or put in the report:
  # there is one root trace, and it already contains the suite.
  #
  # The reader key rides as a header, where the client sent it from git config.
  phase "starting the suite"
  local body="" field ticket
  for field in "${fields[@]}"; do
    body+="${body:+&}${field%%=*}=$(urlencode "${field#*=}")"
  done
  ticket=$(curl -sS --fail-with-body -X POST http://127.0.0.1/start/run \
    -H "X-Caos-Secret-Readers: $(cat /tmp/secret-readers.key)" --data "$body") \
    || fail "starting the suite: $ticket"
  caos trace-child suite "$ticket" || fail "linking the suite's trace to this job"

  phase "running the suite"
  local answer
  answer=$(curl -sS --fail-with-body "http://127.0.0.1/wait/$ticket") \
    || fail "the suite did not produce a report: $answer"
  # A previous run's checkout is read-only, and this one is its replacement.
  if [ -e /tmp/suite ]; then chmod -R u+w /tmp/suite; fi
  rm -rf /tmp/suite
  CAOS_SERVER_URL=http://127.0.0.1 "$CLI" get "${answer##* }" /tmp/suite \
    || fail "reading the suite's result ($answer)"

  # WHERE THE STACK'S OWN LOGS ARE goes in the report, since this job's stderr is
  # relayed only when it FAILS. (There is no trace line: the call's trace is the
  # `trace:` hash the tool result already ends with.) The result tree is a
  # checkout, so its files are read-only.
  #
  # THE LOGS THEMSELVES RIDE IN THE RESULT TREE, as `stack-logs/<name>.log` beside
  # `report` and `results/`, and their hash is the report's last line: the host
  # path below is no use to a reader without a shell on the host, which is every
  # CI run and every cloud session. A snapshot as of the end of this suite.
  local logs_hash out=/tmp/suite
  logs_hash=$(stack_logs) || fail "storing the stack's logs"
  chmod u+w /tmp/suite /tmp/suite/report

  # A RERUN'S ANSWER is the earlier record's results with the rerun's in place
  # of theirs, and a report of all of them, written by the tree's own
  # dev/run-tests (`--report`) so it reads as any suite's does.
  if [ -n "$rerun_of" ]; then
    phase "merging the rerun into $rerun_of"
    out=/tmp/rerun
    if [ -e /tmp/rerun ]; then chmod -R u+w /tmp/rerun; fi
    rm -rf /tmp/rerun /tmp/rerun-results
    mkdir -p /tmp/rerun /tmp/rerun-results
    for d in /cas/args/rerun-of/results/*; do
      ln -s "$d" "/tmp/rerun-results/${d##*/}"
    done
    for d in /tmp/suite/results/*; do
      rm -f "/tmp/rerun-results/${d##*/}"
      cp -R "$d" "/tmp/rerun-results/${d##*/}"
    done
    # Numbered like the stack logs: this daemon answers many messages.
    caos put /tmp/rerun-results "/cas/rerun-results.$n" >/dev/null || fail "storing the merged records"
    git -C "$SRC" show "$(tested_commit):dev/run-tests/worker.sh" > /tmp/run-tests.sh \
      || fail "reading dev/run-tests from the tree"
    {
      echo "rerun of $rerun_of: ran again the tests that errored there ($errored);"
      echo "every other record is that run's."
      echo
      bash /tmp/run-tests.sh --report "/cas/rerun-results.$n" "$rerun_start" "$errored"
    } > /tmp/rerun/report || fail "writing the rerun's report"
    ln -s "/cas/rerun-results.$n" /tmp/rerun/results
  fi

  cp -R "/tmp/stack-logs.$n" "$out/stack-logs" || fail "adding the stack's logs to the result"
  # The tree the records are of, so a rerun can refuse a record of another.
  arg affinity > "$out/tree"
  {
    echo
    if [ -f "$RUN/logs/runnerd.log" ]; then
      echo "runnerd: $(grep -c 'running job' "$RUN/logs/runnerd.log" || true) claimed," \
        "$(wc -l < "$RUN/logs/runnerd.log") lines"
      echo "this stack's logs, on the host: /caos-dev/runs/$(cat /etc/hostname)/logs"
    fi
    echo "stack logs: $logs_hash"
    echo "  (caos-test-result hash=$logs_hash log=<name>, one of: $(stack_log_names))"
  } >> "$out/report"

  # THE WHOLE RESULT TREE, not just the report. A tree with a `report` file has
  # the report printed, and a FAILED banner in it marks the call a failure, while
  # `results/<test>` stays addressable, which is what lets `caos-test-result
  # <hash>` read one test's full output.
  phase_end "done"
  reply "$out"
}

# Answer "not running" for an op that would not start a stack. True if it did.
not_running() {
  if [ -e "$UP" ]; then return 1; fi
  reply_text "not running: no stack has been started for $(arg affinity)"
  return 0
}

op_status() {
  if not_running; then return 0; fi
  local up=$((SECONDS - $(cat "$STARTED")))
  {
    echo "instance=$(arg affinity)"
    echo "stack=up"
    echo "uptime_seconds=$up"
    echo "container=$(cat /etc/hostname)"
    echo "logs=$HOST_LOGS"
    if [ -e "$IROH_PID" ] && kill -0 "$(cat "$IROH_PID")" 2>/dev/null; then
      echo "iroh=listening"
      echo "ticket=$(cat "$RUN/iroh/ticket")"
    else
      echo "iroh=off"
    fi
    # A member that died is the failure worth being loud about, and the log
    # names are the ones `logs` takes.
    if [ -s /tmp/dev.commit ]; then echo "dev_commit=$(cat /tmp/dev.commit)"; fi
    echo "logs_available=$(ls "$RUN/logs" | tr '\n' ' ')"
  } > /tmp/reply
  reply /tmp/reply
}

# `logs`: bytes of one member's log from a cursor. The reply's FIRST line is the
# cursor to pass next time, so a caller that loops never repeats a line.
op_logs() {
  if not_running; then return 0; fi
  local name cursor file size
  name=$(opt log)
  name=${name:-serve}
  case "$name" in
    *[!a-z0-9-]* | "") fail "log name $name is not a log: use the name of a file in $RUN/logs, without .log" ;;
  esac
  cursor=$(opt cursor)
  cursor=${cursor:-0}
  case "$cursor" in
    *[!0-9]*) fail "cursor $cursor is not a byte offset" ;;
  esac
  file=$RUN/logs/$name.log
  if [ ! -f "$file" ]; then
    reply_text "no log $name; available: $(ls "$RUN/logs" | tr '\n' ' ')"
    return 0
  fi
  size=$(wc -c < "$file")
  # Capped, so one call cannot carry a whole log back as a result.
  local want=$((size - cursor))
  if [ "$want" -gt 65536 ]; then want=65536; fi
  if [ "$want" -lt 0 ]; then cursor=0; want=$size; fi
  {
    echo "cursor=$((cursor + want))"
    # `dd`, not `tail | head`: head closes the pipe at its byte count, tail takes
    # SIGPIPE, and pipefail turns that into a failed op for any log over the cap.
    dd if="$file" bs=1 skip="$cursor" count="$want" 2>/dev/null
  } > /tmp/reply
  reply /tmp/reply
}

# Export refs from the stack's git to the OUTER server. The stack's repo is
# in this container and dies with it, and so would the sessions a cloud
# session recorded in it.
#
# The daemon does the pushing, with the OUTER client's server URL; the code under
# test never gets outer write access. Under refs/stacks/<instance>/, so a stack's
# harvest can overwrite only its own.
#
# The source repo, /caos-dev/git, is SHARED by every dev stack on the host, so a
# pattern broader than sessions may export a neighbor's refs too. The
# default is the sessions, which are named by hash and so are no one else's.
harvest() { # <refs, one pattern per line>
  local instance patterns pattern dst
  instance=$(arg affinity)
  patterns=$1
  : > /tmp/harvested
  while IFS= read -r pattern; do
    if [ -z "$pattern" ]; then continue; fi
    case "$pattern" in
      refs/*) ;;
      *) fail "harvest pattern $pattern must start with refs/" ;;
    esac
    dst=refs/stacks/$instance/${pattern#refs/}
    # A pattern that matches nothing is the normal case early in a session.
    if [ -n "$(git -C /caos-dev/git for-each-ref --count=1 --format=x "$pattern")" ]; then
      git -C /caos-dev/git push -q "$CAOS_SERVER_URL" "+$pattern:$dst" \
        || fail "pushing $pattern to the outer server"
      echo "$dst" >> /tmp/harvested
    fi
  done <<<"$patterns"
}

# Session heads: v4, and v3 for sessions recorded before the rename.
DEFAULT_HARVEST='refs/caos/v4/sessions/*
refs/caos/v3/conversations/*'

op_harvest() {
  if not_running; then return 0; fi
  local refs
  refs=$(opt refs)
  refs=${refs:-$DEFAULT_HARVEST}
  # Remembered, so the last harvest — during the grace period after a leave — is
  # the same one the caller last asked for.
  printf '%s\n' "$refs" > "$HARVEST_REFS"
  harvest "$refs"
  {
    echo "harvested=$(grep -c . /tmp/harvested || true)"
    cat /tmp/harvested
  } > /tmp/reply
  reply /tmp/reply
}

# The last harvest, as the runner's SIGTERM-to-SIGKILL grace period allows: an
# eviction or a lifetime cap loses little. Never fatal — the stack is going away
# either way, and an error here would hide why.
final_harvest() {
  if [ ! -e "$UP" ] || [ ! -e "$HARVEST_REFS" ]; then return 0; fi
  phase "final harvest"
  (harvest "$(cat "$HARVEST_REFS")") || echo "final harvest failed" >&2
}

op_stop() {
  if not_running; then return 0; fi
  reply_text "stopped $(arg affinity)"
  # Leaving is exiting normally: the runner reaps what this container started —
  # the stack, the listener — and the container goes with them.
  exit 0
}

# ---- the loop ---------------------------------------------------------------

handle() {
  case "$(arg op)" in
    build) op_build ;;
    start) op_start ;;
    run-tests) op_run_tests ;;
    status) op_status ;;
    logs) op_logs ;;
    harvest) op_harvest ;;
    stop) op_stop ;;
    *) fail "unknown op $(arg op)" ;;
  esac
}

# A daemon is asked for its own tree and no other. The router names the tree
# twice — as `affinity` and as `in` — so the two disagreeing is a caller that
# formed the message by hand.
check_affinity() {
  if have in && [ "$(caos hash /cas/args/in)" != "$(arg affinity)" ]; then
    fail "affinity $(arg affinity) is not the hash of in $(caos hash /cas/args/in)"
  fi
}

n=0
while true; do
  n=$((n + 1))
  check_affinity
  handle

  # A message answered "not running" by a daemon with no stack has nothing to
  # keep resident: exit as any worker does, and the runner goes back to polling.
  if [ ! -e "$UP" ]; then exit 0; fi

  # `caos next` returns 0 with the next message's args at /cas/args, or 10 to say
  # leave — evicted, past its lifetime, or its lease lapsed. Anything else is an
  # error, and dying on it is right.
  if caos next; then continue; fi
  rc=$?
  if [ "$rc" -eq 10 ]; then
    final_harvest
    exit 0
  fi
  exit "$rc"
done
