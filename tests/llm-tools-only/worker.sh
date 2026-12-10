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
  if [ "$(head -n1 /tmp/step-timing.txt)" = "llm-step timing v2" ]; then
    found=1
    break
  fi
  seen="$seen [$oid: $(head -c 200 /tmp/step-timing.txt | tr '\n' '|')]"
done
[ "$found" = 1 ] || fail "no out-trace is the step's timing:$seen"
grep -qP '^[0-9]+\t[0-9]+\tstate\.open$' /tmp/step-timing.txt \
  || fail "the timing has no state.open phase: $(cat /tmp/step-timing.txt)"
grep -qP '^[0-9]+\t[0-9]+\texit$' /tmp/step-timing.txt \
  || fail "the timing has no exit phase: $(cat /tmp/step-timing.txt)"
stage "phases (ms, commands, name): $(tail -n +2 /tmp/step-timing.txt | tr '\t\n' ' :')"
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

stage "a call costs the same however long its session is"
# What made a small tool take 30 seconds in a long session: every leg of the
# step read the session's whole history, one `caos` command for each commit
# and each transcript entry. The step counts the commands it runs and leaves
# the count beside each phase (std/llm-step/src/timing.rs), so the same call is
# run before and after the session is made longer and must cost the same.

# The commands one tools-only run cost: "<legs> <commands>", with the phases of
# every leg left in $2. A leg's last line carries its total.
step_cost() {
  local tree=$1 phases=$2 oid legs=0 commands=0 last
  : > "$phases"
  curl -fsS "$CAOS_SERVER_URL/status/$tree?all=1" > /tmp/cost-status.json 2>/dev/null || true
  for oid in $(jq -r '[.. | objects | .out_trace? // empty | .[]?] | unique | .[]' \
    /tmp/cost-status.json 2>/dev/null || true); do
    if [ ! -f "/tmp/cost-$oid" ]; then
      caos get-hash "$oid" "/cas/cost-$oid" 2>/dev/null || continue
      cp "/cas/cost-$oid" "/tmp/cost-$oid" 2>/dev/null || continue
    fi
    [ "$(head -n1 "/tmp/cost-$oid")" = "llm-step timing v2" ] || continue
    last=$(tail -n1 "/tmp/cost-$oid" | cut -f2)
    legs=$((legs + 1))
    commands=$((commands + last))
    { echo "-- leg $legs"; tail -n +2 "/tmp/cost-$oid"; } >> "$phases"
  done
  echo "$legs $commands"
}

# A leg's out-trace arrives after its job ends, so wait until two looks half a
# second apart agree, and there are at least $3 legs.
settled_cost() {
  local tree=$1 phases=$2 least=$3 attempt cost="" previous=""
  for ((attempt = 0; attempt < 80; attempt++)); do
    cost=$(step_cost "$tree" "$phases")
    if [ "${cost%% *}" -ge "$least" ] && [ "$cost" = "$previous" ]; then
      echo "$cost"
      return 0
    fi
    previous=$cost
    sleep 0.5
  done
  echo "the out-traces of $tree never settled at $least legs or more: $cost" >&2
  return 1
}

# Run one call and measure it: `cost_legs` and `cost_commands`, with its phases
# in /tmp/<call>.phases. $4 is the fewest legs to wait for.
measure_call() {
  local call=$1 tool=$2 input=$3 least=$4 cost
  declare_call "$call" "$tool" "$input"
  run_tools_only "$call"
  cost=$(settled_cost "$arg_tree" "/tmp/$call.phases" "$least") || fail "measuring $call"
  cost_legs=${cost%% *}
  cost_commands=${cost##* }
}

# Two shapes of call. A tool the step runs itself is one leg. A tool reached by
# path is several: the step evaluates the path, dispatches the tool, and is
# called back with its result, and each leg opens the session afresh.
builtin_input='{"source_tree":"main","file-path":"greeting.txt"}'
by_path_input='{"arguments":{"root":"main","cmd":"cat out.txt","paths":["out.txt"]},"path":"main/tools/sh"}'

measure_call toolu_short_builtin read "$builtin_input" 1
short_builtin_legs=$cost_legs short_builtin=$cost_commands
measure_call toolu_short_by_path run_tool "$by_path_input" 2
short_by_path_legs=$cost_legs short_by_path=$cost_commands

# Longer by PADDING commits and transcript entries: calls that are declared and
# never run, which is the cheapest thing that lengthens both.
PADDING=30
for ((n = 0; n < PADDING; n++)); do
  declare_call "toolu_pad_$n" read "$builtin_input"
done

measure_call toolu_long_builtin read "$builtin_input" "$short_builtin_legs"
long_builtin_legs=$cost_legs long_builtin=$cost_commands
measure_call toolu_long_by_path run_tool "$by_path_input" "$short_by_path_legs"
long_by_path_legs=$cost_legs long_by_path=$cost_commands

stage "commands, short then $PADDING entries longer: a tool of the step $short_builtin then $long_builtin ($short_builtin_legs leg); a tool by path $short_by_path then $long_by_path ($short_by_path_legs legs)"

[ "$long_builtin_legs" = "$short_builtin_legs" ] && [ "$long_by_path_legs" = "$short_by_path_legs" ] \
  || fail "the same calls took $short_builtin_legs and $short_by_path_legs legs, then $long_builtin_legs and $long_by_path_legs"

# A few of slack per leg, for a push that was retried. Nothing like one per
# entry.
grew=""
for shape in builtin by_path; do
  short=short_$shape long=long_$shape legs=short_${shape}_legs
  if [ "${!long}" -gt $((${!short} + 3 * ${!legs})) ]; then
    grew="$grew $shape"
    {
      echo "---- $shape, short session: phases (ms, commands so far, name) ----"
      cat "/tmp/toolu_short_$shape.phases"
      echo "---- $shape, $PADDING entries longer ----"
      cat "/tmp/toolu_long_$shape.phases"
    } >&2
  fi
done
[ -z "$grew" ] || fail "a call's cost grew with its session ($grew): a tool of the step ran $short_builtin commands, then $long_builtin after $PADDING more entries; a tool by path $short_by_path, then $long_by_path. The phase whose count grew is the one reading history."

pass llm-tools-only
