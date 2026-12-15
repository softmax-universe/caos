#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

# Declare one call the way a harness that drives the model itself does -- an
# assistant message carrying the tool_use -- and leave it PENDING. A fourth
# argument is the message id to give the declaration. `$head`
# follows the declaration.
declare_call() {
  local call=$1 tool=$2 input=$3 output key value
  local -a named=()
  if [ -n "${4:-}" ]; then named=(--message-id "$4"); fi
  output=$($TOOL declare --repo /tmp/repo --head "$head" \
    --actor tester --id "$call" --tool "$tool" --input "$input" \
    --ref "$session_ref" "${named[@]}") || fail "declaring $call"
  while read -r key value; do
    if [ "$key" = head ]; then head=$value; fi
  done <<<"$output"
  assert_oid "$head" "the declared session head"
}


# What made a small tool take 30 seconds in a long session: every leg of the
# step read the session's whole history, one `caos` command for each commit
# and each transcript entry. The step counts the commands it runs and leaves
# the count beside each phase (std/llm-step/src/timing.rs), so the last stages
# run the same calls before and after the session is made longer, and they must
# cost the same.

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

# measure <name> <run> <least legs>: `cost_legs` and `cost_commands` of a run
# that has ended, with its phases in /tmp/<name>.phases. A leg's out-trace
# arrives after its job ends, so wait until two looks half a second apart agree.
measure() {
  local name=$1 tree=$2 least=$3 attempt cost="" previous=""
  for ((attempt = 0; attempt < 80; attempt++)); do
    cost=$(step_cost "$tree" "/tmp/$name.phases")
    if [ "${cost%% *}" -ge "$least" ] && [ "$cost" = "$previous" ]; then
      cost_legs=${cost%% *}
      cost_commands=${cost##* }
      return 0
    fi
    previous=$cost
    sleep 0.5
  done
  fail "the out-traces of $name ($tree) never settled at $least legs or more: $cost"
}

# Two shapes of call. A tool the step runs itself is one leg. A tool reached by
# path is several: the step evaluates the path, dispatches the tool, and is
# called back with its result, and each leg opens the session afresh.
builtin_input='{"source_tree":"main","file-path":"greeting.txt"}'
by_path_input='{"arguments":{"root":"main","cmd":"cat out.txt","paths":["out.txt"]},"path":"main/tools/sh"}'
# Longer by PADDING commits and transcript entries.
PADDING=30

# step_call_then <stage> <call>: as `call_then`, for a call nobody declared: the
# step is given the tool and its arguments, declares the call and runs it. What
# `caos mcp` does for every tool call.
step_call_then() {
  local next=$1 call=$2 step
  step=$(caos prepare-request --base:hash="$llm" --head:commit="$human" \
    --run="$request" --tools-only="$call" --tool=read --arguments="$builtin_input") \
    || fail "preparing the step-declared run for $call"
  run_then "$step" "$next"
}

# Which of its process's jobs answered the first leg in a phases file (the <n>
# of its `job <n>` phase), or nothing.
first_job_of() {
  { grep -E $'\tjob [0-9]+$' "$1" || true; } | head -n1 | cut -f3 | cut -d' ' -f2
}

# In stages (worker-common.sh, "Scripted model and staged turns"): each call's step
# runs with no test container alive, and the next stage checks it.
LLM_TEST_CARRY="workspace run_short_builtin run_short_by_path run_long_builtin run_step_first step_later_tries"

llm_test_setup

case "$STAGE" in

start)
stage "workspace and a step with no model to call"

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

# EMPTY on purpose: the model has no scripted response, so a step that reaches
# the model fails rather than passing on a fixture. Tools-only never should.
rm -rf /tmp/stub
mkdir -p /tmp/stub
scripted_model tools-only /tmp/stub

new_llm_session tools-only scripted "$ws" \
  "You are a coding agent operating on a git workspace."
admit_turn "read the greeting, then write a file"

stage "a read the harness declared, run by the step"
declare_call toolu_read read '{"source_tree":"main","file-path":"greeting.txt"}'
call_then after-toolu_read toolu_read
;;

after-toolu_read)
resume_call toolu_read complete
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
  curl -fsS "$CAOS_SERVER_URL/status/$step?all=1" > "$status_json" 2>/dev/null || true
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
call_then after-toolu_write toolu_write
;;

after-toolu_write)
resume_call toolu_write complete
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
call_then after-toolu_look toolu_look
;;

after-toolu_look)
resume_call toolu_look complete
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
assert_model_unused "a tools-only run called the model"

stage "a call costs the same however long its session is"
declare_call toolu_short_builtin read "$builtin_input"
call_then cost-short-builtin toolu_short_builtin
;;

cost-short-builtin)
resume_call toolu_short_builtin complete
run_short_builtin=$step
declare_call toolu_short_by_path run_tool "$by_path_input"
call_then cost-short-by-path toolu_short_by_path
;;

cost-short-by-path)
resume_call toolu_short_by_path complete
run_short_by_path=$step
# Calls that are declared and never run: the cheapest thing that lengthens both
# the history and the transcript.
for ((n = 0; n < PADDING; n++)); do
  declare_call "toolu_pad_$n" read "$builtin_input"
done
declare_call toolu_long_builtin read "$builtin_input"
call_then cost-long-builtin toolu_long_builtin
;;

cost-long-builtin)
resume_call toolu_long_builtin complete
run_long_builtin=$step
declare_call toolu_long_by_path run_tool "$by_path_input"
call_then cost-long-by-path toolu_long_by_path
;;

cost-long-by-path)
resume_call toolu_long_by_path complete
measure short_builtin "$run_short_builtin" 1
short_builtin_legs=$cost_legs short_builtin=$cost_commands
measure short_by_path "$run_short_by_path" 2
short_by_path_legs=$cost_legs short_by_path=$cost_commands
measure long_builtin "$run_long_builtin" "$short_builtin_legs"
long_builtin_legs=$cost_legs long_builtin=$cost_commands
measure long_by_path "$step" "$short_by_path_legs"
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
      cat "/tmp/short_$shape.phases"
      echo "---- $shape, $PADDING entries longer ----"
      cat "/tmp/long_$shape.phases"
    } >&2
  fi
done
[ -z "$grew" ] || fail "a call's cost grew with its session ($grew): a tool of the step ran $short_builtin commands, then $long_builtin after $PADDING more entries; a tool by path $short_by_path, then $long_by_path. The phase whose count grew is the one reading history."

# One process answered more than one of these steps. The legs of a call, and
# the calls of a session, are handed to the llm-step that stayed (its `main`),
# and every leg says which of its process's jobs it was. Any of the four calls
# will do: a busy host may evict a process that is between jobs, and the next
# leg then starts a new one, which is slower and not wrong.
cat /tmp/short_builtin.phases /tmp/short_by_path.phases /tmp/long_builtin.phases \
  /tmp/long_by_path.phases > /tmp/all.phases
grep -qE $'\tjob ([2-9]|[1-9][0-9]+)$' /tmp/all.phases \
  || fail "no step was answered by a process that had stayed: $(grep -E $'\tjob |^-- ' /tmp/all.phases | tr '\t\n' ' :')"

stage "a call the step declares itself costs the same however long its session is"
# The step must find out whether the call is declared, and who the prompt's
# author is, without reading the transcript: by the names of its entries.
step_call_then cost-step-first toolu_step_first
;;

cost-step-first)
resume_call toolu_step_first complete
run_step_first=$step
# Longer by calls declared as a step declares them (their message id says so),
# which is what a long turn of such calls leaves behind.
for ((n = 0; n < PADDING; n++)); do
  declare_call "toolu_step_pad_$n" read "$builtin_input" "declared-call-toolu_step_pad_$n"
done
step_call_then cost-step-later toolu_step_later
;;

cost-step-later)
# Read before the session is restored: it names the call this stage resumes.
step_later_tries=0
if [ -e /cas/args/carry-step-later-tries ]; then
  step_later_tries=$(carried carry-step-later-tries)
fi
later_call=toolu_step_later
if [ "$step_later_tries" -gt 0 ]; then later_call="toolu_step_later_$step_later_tries"; fi
resume_call "$later_call" complete
measure step_first "$run_step_first" 1
step_first_legs=$cost_legs step_first=$cost_commands
measure step_later "$step" "$step_first_legs"
# Like with like. A process answering its first job fetches what one that
# stayed already holds, which is a handful of commands and nothing to do with
# the session's length. So if the first call was answered by a process that
# had stayed and this one by a new one (a busy host evicted the step while the
# padding was declared), ask again: the new process is there for the next call.
first_job=$(first_job_of /tmp/step_first.phases)
later_job=$(first_job_of /tmp/step_later.phases)
if [ "$later_job" = 1 ] && [ "$first_job" != 1 ] && [ "$step_later_tries" -lt 5 ]; then
  step_later_tries=$((step_later_tries + 1))
  stage "the later call was answered by a new process (the first by job $first_job): asking again, try $step_later_tries"
  step_call_then cost-step-later "toolu_step_later_$step_later_tries"
fi
stage "commands for a call the step declares: $step_first, then $cost_commands after $PADDING more entries ($step_first_legs leg)"
[ "$cost_legs" = "$step_first_legs" ] \
  || fail "a step-declared call took $step_first_legs legs, then $cost_legs"
if [ "$cost_commands" -gt $((step_first + 3 * step_first_legs)) ]; then
  {
    echo "---- step-declared, first: phases (ms, commands so far, name) ----"
    cat /tmp/step_first.phases
    echo "---- step-declared, $PADDING entries longer ----"
    cat /tmp/step_later.phases
  } >&2
  fail "a step-declared call's cost grew with its session: $step_first commands (job ${first_job:-?}), then $cost_commands (job ${later_job:-?}) after $PADDING more entries. The phase whose count grew is the one reading the transcript."
fi

stage "a job whose affinity is not its session is refused"
# `affinity` picks the process a job is handed to, and a caller chooses it. The
# step holds it to the session, so naming another's gets a refusal and not that
# session's process. `--catch`: the failure is the assertion.
stranger=$(caos curry --base:hash="$llm" --unbind=affinity --affinity="not-$conv") \
  || fail "currying a step with another affinity"
refused=$(caos prepare-request --base:hash="$stranger" --head:commit="$human" \
  --run="$request" --tools-only=toolu_stranger) \
  || fail "preparing the step with another affinity"
keep=(--unbind=stage --stage=after-stranger)
if [ -e /cas/args/result ]; then keep+=(--unbind=result); fi
me=$(caos curry --base:hash="$(caos hash /cas/args)" "${keep[@]}") \
  || fail "currying stage after-stranger"
caos run-request-then "$refused" --then:hash="$me" --catch || fail "dispatching $refused"
exit 0
;;

after-stranger)
[ -e /cas/args/error ] || fail "a step whose affinity was not its session ran"
caos get /cas/args/error >/dev/null || fail "reading the refusal"
grep -qF -- "--affinity is" /cas/args/error \
  || fail "the step failed, but not for its affinity: $(cat /cas/args/error)"

pass llm-tools-only
;;

*) fail "unknown stage $STAGE" ;;
esac
