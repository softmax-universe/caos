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
  local call=$1 attempt status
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
declare_call toolu_read read '{"source_tree":"main","file-path":"greeting.txt"}'
run_tools_only toolu_read
$TOOL tool-observation --repo /tmp/repo --head "$head" \
  --id toolu_read > /tmp/read.observation \
  || fail "the read call recorded no observation"
grep -qF "hello tools" /tmp/read.observation || fail "the read did not return the file"

stage "the step leaves its phase timings beside its result"
# Perf data, NOT part of the result: it rides at /cas/out-trace, which /status
# lists on the node that left it, so a result keeps its key and the model never
# sees it. Some node of the run (the first leg or a later one) left it.
status_json=/tmp/step-status.json
out_traces=""
for ((attempt = 0; attempt < 50; attempt++)); do
  curl -fsS "$CAOS_SERVER_URL/status/$arg_tree?all=1" > "$status_json" 2>/dev/null || true
  out_traces=$(jq -r '[.. | objects | .out_trace? // empty | .[]?] | unique | .[]' \
    "$status_json" 2>/dev/null || true)
  [ -n "$out_traces" ] && break
  sleep 0.2
done
[ -n "$out_traces" ] || fail "no node of the step left an out-trace: $(cat "$status_json")"
found=0
seen=""
for oid in $out_traces; do
  # `get-hash` fetches by oid to a CAS path; a plain `get` takes only a path.
  rm -f /tmp/step-timing.txt
  if ! caos get-hash "$oid" "/cas/timing-$oid" 2>/tmp/step-timing.err \
    || ! cp "/cas/timing-$oid" /tmp/step-timing.txt 2>>/tmp/step-timing.err; then
    seen="$seen [$oid: get failed: $(cat /tmp/step-timing.err)]"
    continue
  fi
  if [ "$(head -n1 /tmp/step-timing.txt)" = "llm-step timing v1" ]; then
    found=1
    break
  fi
  seen="$seen [$oid: $(head -c 200 /tmp/step-timing.txt | tr '\n' '|')]"
done
[ "$found" = 1 ] || fail "no out-trace is the step's timing:$seen"
grep -qP '^[0-9]+\tstate\.open$' /tmp/step-timing.txt \
  || fail "the timing has no state.open phase: $(cat /tmp/step-timing.txt)"
grep -qP '^[0-9]+\texit$' /tmp/step-timing.txt \
  || fail "the timing has no exit phase: $(cat /tmp/step-timing.txt)"
stage "phases (ms, name): $(tail -n +2 /tmp/step-timing.txt | tr '\t\n' ' :')"
# The same facts, kept out of the observation the model reads.
! grep -qF "llm-step timing" /tmp/read.observation \
  || fail "the timing leaked into the observation"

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

stage "a command that only reads leaves the source tree's commit alone"
declare_call toolu_look run_tool \
  '{"arguments":{"root":"main","cmd":"cat out.txt","paths":["out.txt"]},"path":"main/tools/sh"}'
run_tools_only toolu_look
[ "$(source_tree_commit "$head" main)" = "$workspace" ] \
  || fail "a read-only command made a commit on the source tree"

stage "nothing but the facts is recorded"
# The prompt and the three declarations: a tools-only run ends nothing, and
# records no turn of its own.
roles=$($TOOL transcript --repo /tmp/repo --head "$head" \
  | while read -r _ role _; do printf '%s\n' "$role"; done | paste -sd,)
[ "$roles" = user,assistant,assistant,assistant ] \
  || fail "the transcript is $roles, not the prompt and three declarations"
assert_spine "$head"
[ ! -f /tmp/stub/request-1.json ] || fail "a tools-only run called the model"

pass llm-tools-only
