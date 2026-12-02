#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

# Declare one call the way a harness that drives the model itself does -- an
# assistant message carrying the tool_use -- and leave it PENDING. `$head`
# follows the declaration.
declare_call() {
  local call=$1 tool=$2 input=$3 output key value
  output=$($TOOL declare --repo /tmp/repo --head "$head" \
    --actor tester --id "$call" --tool "$tool" --input "$input" \
    --ref "$session_ref") || fail "declaring $call"
  while read -r key value; do
    if [ "$key" = head ]; then head=$value; fi
  done <<<"$output"
  assert_oid "$head" "the declared session head"
}

# Run the step for one declared call. A FRESH ARG TREE each time, naming the
# prompt's request by `--run`: the request itself is one ArgTree, so a second
# call that reused it would be answered from the first's memo.
#
# `sub-run` starts the job and returns, so the call's own record is what says
# it is done: nothing about a turn is recorded, so there is nothing terminal to
# wait on.
run_tools_only() {
  local call=$1 arg_tree attempt status
  arg_tree=$(caos prepare-request --base:hash="$llm" --head:commit="$human" \
    --run="$request" --tools-only="$call") \
    || fail "preparing the tools-only run for $call"
  caos sub-run "$arg_tree" >/dev/null || fail "dispatching the tools-only step for $call"
  for ((attempt = 0; attempt < 600; attempt++)); do
    head=$($TOOL fetch --repo /tmp/repo --ref "$session_ref") \
      || fail "fetching the session after $call"
    head=${head#head }
    assert_oid "$head" "the session head after $call"
    status=$($TOOL tools --repo /tmp/repo --head "$head" \
      | jq -r --arg id "$call" 'select(.id == $id) | .status') || status=""
    case "$status" in
      complete) return 0 ;;
      failed | cancelled)
        $TOOL tool-observation --repo /tmp/repo --head "$head" --id "$call" >&2 || true
        fail "call $call ended $status"
        ;;
    esac
    sleep 0.2
  done
  fail "call $call never completed"
}

stage "workspace and a step with no model to call"
llm_test_setup

rm -rf /tmp/ws
mkdir -p /tmp/ws
echo "hello tools" > /tmp/ws/greeting.txt
# The shell, as a tool of the tree: nothing registers std/bash-tool, so the
# mutating call below reaches it by path. Curried by hash, so the fixture needs
# no deep-deps of its own.
mkdir -p /tmp/ws/tools/sh
printf 'curry --base:hash=%s\n' "$(caos hash /cas/args/bash-tool)" \
  > /tmp/ws/tools/sh/.caos-expr

# Path tools use the std implementations, never an inline harness copy.
mkdir -p /tmp/ws/tools/read
printf 'curry --base:hash=%s\n' "$(caos hash /cas/args/read-tool)" > /tmp/ws/tools/read/.caos-expr

ws=$(publish_tree /tmp/ws /cas/ws "publishing the workspace")

# EMPTY on purpose: the stub has no scripted response, so a step that reaches
# the model fails rather than passing on a fixture. Tools-only never should.
rm -rf /tmp/stub
mkdir -p /tmp/stub
start_stub /tmp/stub

new_llm_session tools-only "$STUB_PORT" "$ws" \
  "You are a coding agent operating on a git workspace."
admit_turn "read the greeting, then write a file"

stage "a read the harness declared, run by the step"
declare_call toolu_read run_tool '{"path":"main/tools/read","arguments":{"root":"main/greeting.txt"}}'
run_tools_only toolu_read
$TOOL tool-observation --repo /tmp/repo --head "$head" \
  --id toolu_read > /tmp/read.observation \
  || fail "the read call recorded no observation"
grep -qF "hello tools" /tmp/read.observation || fail "the read did not return the file"

stage "a second call, in its own run, mutating the source tree"
declare_call toolu_write run_tool \
  '{"arguments":{"root":"main","cmd":"echo written > out.txt"},"path":"main/tools/sh"}'
run_tools_only toolu_write
$TOOL tool-observation --repo /tmp/repo --head "$head" \
  --id toolu_write > /tmp/write.observation \
  || fail "the bash call recorded no observation"
grep -qF 'exit: 0' /tmp/write.observation \
  || fail "the bash call did not report a successful exit"

workspace=$(source_tree_commit "$head" main)
fetch_code "$workspace" "fetching the source tree the tools produced"
[ "$(git show "$workspace:out.txt")" = written ] \
  || fail "the source tree does not carry the file the tool wrote"
[ "$(git show "$workspace:greeting.txt")" = "hello tools" ] \
  || fail "the source tree lost the file it started with"

stage "nothing but the facts is recorded"
# The prompt and the two declarations: a tools-only run ends nothing, and
# records no turn of its own.
roles=$($TOOL transcript --repo /tmp/repo --head "$head" \
  | while read -r _ role _; do printf '%s\n' "$role"; done | paste -sd,)
[ "$roles" = user,assistant,assistant ] \
  || fail "the transcript is $roles, not the prompt and two declarations"
assert_spine "$head"
[ ! -f /tmp/stub/request-1.json ] || fail "a tools-only run called the model"

pass llm-tools-only
