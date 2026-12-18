#!/usr/bin/env bash
# The `caos-test` tool: send `run-tests` to the stack daemon for this tree.
#
# THE ROUTER. What this tool used to do — build the tree, stand a dev stack up in
# the container, run the suite on it — is the daemon's `run-tests` op now
# (dev/test-stack/worker.sh, which has the long account of how). This script
# only addresses the message: the daemon for a tree is keyed by that tree's oid,
# so every `caos-test` of one tree, whatever its --only or --test-salt, reaches
# the one container that already has the tree's stack up.
#
# `affinity` AND `in` BOTH NAME THE TREE. The server routes on the first and the
# daemon materializes the second; the daemon refuses a message where they
# disagree, so a hand-formed one cannot reach a stack built from another tree.
#
# CACHED LIKE ANY JOB. The message's ArgTree is the key, so the same tree, salt
# and selection answer from the cache without reaching the daemon at all, and a
# new --test-salt is a new message to the SAME daemon. That is what the
# `request-id` of `caos-stack` is for and this tool does not need: a repeated
# suite run is meant to be a hit.
set -euo pipefail

# THE ANSWER STAGE. The daemon answers with a `report` (or a blob); a `@root`
# tool answers with `{stdout, failed?}` (design/tool-contract.md), so the
# daemon's answer comes back here to be reshaped. A report that says FAILED
# marks the call failed, as the harness read it before, and so does a SUITE
# ERROR: a test that could not run has not passed (dev/run-tests).
if [ -e /cas/args/stage ]; then
  caos get /cas/args/result
  res=/tmp/caos-test-answer
  rm -rf "$res"; mkdir -p "$res"
  if [ -d /cas/args/result ]; then
    caos get /cas/args/result/report
    cp /cas/args/result/report "$res/stdout"
    # The whole result's hash, last: what `rerun-of` takes (dev/test-stack).
    # The copy keeps the checkout's read-only mode.
    chmod u+w "$res/stdout"
    printf 'suite record: %s\n' "$(caos hash /cas/args/result)" >> "$res/stdout"
  else
    cp /cas/args/result "$res/stdout"
  fi
  if grep -qE 'FAILED|^SUITE ERROR' "$res/stdout"; then
    printf 'the suite failed\n' > "$res/failed"
  fi
  caos put "$res" /cas/out
  exit 0
fi

# `root` is the tree to test (design/tool-contract.md): a source tree's commit
# resolves to its code tree, which is what the daemon is keyed by.
answer() {
  local res=/tmp/caos-test-answer
  rm -rf "$res"; mkdir -p "$res"
  cat > "$res/stdout"
  caos put "$res" /cas/out
  exit 0
}
if [ ! -e /cas/args/root ] && [ ! -L /cas/args/root ]; then
  echo "caos-test: nothing is at the root path: root is the source tree to test, such as sources/caos/02-layer" | answer
fi
caos resolve "$(caos hash /cas/args/root)" "" /cas/caos-test-tree
in=/cas/caos-test-tree

# List the tree one level — enough to look for the codebase's own files.
caos get "$in" 2>/dev/null || true
caos get "$in/dev" 2>/dev/null || true

# WRONG SOURCE TREE — a CLEAN RESULT, not an error. caos-test is registered on
# every session (it is one of the harness's own tools), so it is offered
# even when the source tree is not caos. There it has no stack to build and no
# suite to run: rather than fail the turn, put a plain note saying so and exit 0,
# so the model reads a calm "not applicable here" tool_result instead of a red
# one. A plain blob renders through the same tool conventions as the report.
if [ ! -f "$in/flake.nix" ] || [ ! -e "$in/dev/stack-up" ]; then
  { echo "caos-test builds a caos dev stack from the tree and runs the caos suite"
    echo "on it. This source tree is not the caos codebase (no flake.nix / dev/stack-up),"
    echo "so there is nothing here for it to test."
    echo "caos-test is specific to the caos codebase; run it there."
  } | answer
fi

tree=$(caos hash "$in")
forward=()
for name in test-salt only max-parallel; do
  if [ -e "/cas/args/$name" ]; then forward+=("--$name:@=/cas/args/$name"); fi
done
# `rerun-of` is a hash in text; the daemon is handed the record itself.
if [ -e /cas/args/rerun-of ]; then
  caos get /cas/args/rerun-of
  rerun_of=$(cat /cas/args/rerun-of)
  rerun_of=${rerun_of//[[:space:]]/}
  case "$rerun_of" in
    *[!0-9a-f]* | "") echo "caos-test: rerun-of must be the 40-hex hash of a \`suite record:\` line, not '$rerun_of'" | answer ;;
  esac
  [ "${#rerun_of}" -eq 40 ] \
    || echo "caos-test: rerun-of must be the 40-hex hash of a \`suite record:\` line, not '$rerun_of'" | answer
  forward+=("--rerun-of:hash=$rerun_of")
fi

request=$(caos prepare-request --base:@=/cas/args/daemon \
  "--affinity=$tree" --op=run-tests --in:@="$in" "${forward[@]}")
then=$(caos curry --base:@=/cas/args/base --worker1:@=/cas/args/worker1 --stage=answer)
caos run-request-then "$request" --then:hash="$then"
