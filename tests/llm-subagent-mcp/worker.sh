#!/bin/bash
# shellcheck disable=SC1090,SC1091,SC2034,SC2154
#
# tests/llm-subagent-mcp — the agent operations as `caos mcp` reaches them.
#
# A session driven by an outside harness (Claude Code) has no model turn of its
# own: the server's MCP endpoint runs each tool call as ONE tools-only run of the
# step, and binds the session as `conversation` (rust/crates/server/src/mcp.rs,
# `step_params`), where a client binds `session`. tests/llm-subagent and
# tests/llm-subagent-path spawn from inside a model turn of a step bound with
# `session`, so neither saw what this one holds:
#
#   - the child's request is curried from the parent's own arguments, and the
#     parent's `conversation` must be released first, or binding the child's is
#     a rebind that curry refuses and the spawn fails before any child exists;
#   - the child must not inherit the tools-only call it was spawned by;
#   - a tools-only parent reads no system prompt and no model for itself, and
#     the child still gets both;
#   - a step that names NO model (the bare step `caos mcp` names by default)
#     refuses the spawn, saying why, rather than starting a child that cannot
#     run;
#   - the same bare step spawns a child that runs when the CALL gives the
#     model, as `model-request`: a model worker with the model's name bound on
#     it as `model`, here the scripted model under another name. That is the
#     whole of what a Claude Code session has to give, since its step has no
#     system prompt and no model of its own. The step reads the name off the
#     request, so nothing names the model a second time.
#
# Two children: the first from the bare step with the model in the call, the
# second from a step that has a system prompt and a model for it to inherit.
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
source /cas/args/common

SYSTEM="You are a coding agent operating on a git source_tree."
PROMPT="write child-output.txt with the delegated result"
LLM_TEST_USERNAME=Alice
CHILD_SYSTEM='You are a focused subagent'
# `model` is the scripted model's template (worker-common.sh, `scripted_model`),
# which the first spawn call passes, renamed, as `model-request`.
LLM_TEST_CARRY="child inherited model"
llm_test_setup

# mcp_run <base> <call> <tool path> <arguments json>: the request the MCP
# endpoint makes for one call -- the step, the session as `conversation`, and
# the call. Nothing binds `session`, `affinity`, `head` or `run`.
mcp_run() {
  local base=$1 call=$2 path=$3 arguments=$4 input
  input=$(jq -cn --arg path "$path" --argjson arguments "$arguments" \
    '{path:$path, arguments:$arguments}')
  caos prepare-request --base:hash="$base" --conversation="$conv" \
    --tools-only="$call" --tool=run_tool --arguments="$input" --max-result-chars=50000 \
    || fail "preparing the MCP run for $call"
}

# The session's configured step without the session: what `X-Caos-Step` names.
# It keeps the model, so a child has one to answer.
mcp_step() {
  caos curry --unbind=session --unbind=affinity --base:hash="$llm" \
    || fail "releasing the session from the step"
}

case "$STAGE" in

start)
stage "source tree, the three operations as tools, and a scripted child"

rm -rf /tmp/ws
mkdir -p /tmp/ws
echo "hello" > /tmp/ws/original.txt
for op in agent-spawn agent-wait agent-harvest; do
  mkdir -p "/tmp/ws/tools/$op"
  printf 'curry --base:hash=%s\n' "$(caos hash "/cas/args/$op")" > "/tmp/ws/tools/$op/.caos-expr"
done
ws=$(publish_tree /tmp/ws /cas/ws "publishing the source tree")

# The child's id is derived from the durable spawn call (the parent session and
# the call id), so it is known before the child exists.
LLM_TEST_CONV="$(date +%s%N)-$$-$RANDOM-llm-subagent-mcp"
child=$($TOOL child-id --parent "$LLM_TEST_CONV" --tool toolu_spawn) || fail "deriving the child id"
child=${child#child }
[ -n "$child" ] || fail "the child id is empty"
inherited=$($TOOL child-id --parent "$LLM_TEST_CONV" --tool toolu_spawn_inherit) \
  || fail "deriving the second child's id"
inherited=${inherited#child }
[ -n "$inherited" ] || fail "the second child's id is empty"

# Only the CHILD asks the model anything: the parent is the harness. Each reply is
# tied to what the request says (std/model-scripted, "rules").
rule() {
  local name=$1 response=$2 needle
  shift 2
  mkdir -p "/tmp/stub/rules/$name"
  printf '%s\n' "$response" > "/tmp/stub/rules/$name/response.json"
  : > "/tmp/stub/rules/$name/contains"
  : > "/tmp/stub/rules/$name/lacks"
  for needle in "$@"; do
    case "$needle" in
      '!'*) printf '%s\n' "${needle#!}" >> "/tmp/stub/rules/$name/lacks" ;;
      *) printf '%s\n' "$needle" >> "/tmp/stub/rules/$name/contains" ;;
    esac
  done
}
rm -rf /tmp/stub
mkdir -p /tmp/stub
# Both children are answered by these: what tells them apart is checked in the
# requests the model recorded (the model's name, and the parent's system prompt).
rule 01-child-reports \
  '{"content":[{"text":"child done","type":"text"}],"stop_reason":"end_turn"}' \
  "$CHILD_SYSTEM" '"tool_use_id":"toolu_child_write"'
rule 02-child-writes \
  '{"content":[{"id":"toolu_child_write","input":{"content":"written by child\n","file-path":"main/child-output.txt"},"name":"write","type":"tool_use"}],"stop_reason":"tool_use"}' \
  "$CHILD_SYSTEM"
scripted_model llm-subagent-mcp /tmp/stub

new_llm_session llm-subagent-mcp scripted "$ws" "$SYSTEM"
# Opening the session is a prompt hook's job; the turn's own request never runs.
admit_turn "delegate a focused edit"

stage "a step that binds no model refuses the spawn"
run_then "$(mcp_run "$LLM_TEST_LLM_STEP" toolu_no_model main/tools/agent-spawn \
  "$(jq -cn --arg prompt "$PROMPT" '{prompt:$prompt}')")" refused
;;

refused)
resume_call toolu_no_model any
grep -qF "needs a model" /tmp/toolu_no_model.observation \
  || fail "the refusal does not say a model is missing: $(cat /tmp/toolu_no_model.observation)"
$TOOL children --repo /tmp/repo --head "$head" > /tmp/children.refused.jsonl
[ ! -s /tmp/children.refused.jsonl ] || fail "a refused spawn recorded a child: $(cat /tmp/children.refused.jsonl)"

stage "the same bare step spawns when the call gives a model request"
run_then "$(mcp_run "$LLM_TEST_LLM_STEP" toolu_spawn main/tools/agent-spawn \
  "$(jq -cn --arg prompt "$PROMPT" --arg request "$(renamed_model spawn-model)" \
    '{prompt:$prompt, "model-request":$request}')")" spawned
;;

spawned)
resume_call toolu_spawn complete
spawned_child=$(jq -r '.child // empty' /tmp/toolu_spawn.observation)
[ "$spawned_child" = "$child" ] \
  || fail "spawn made child ${spawned_child:-none}, not the derived $child: $(cat /tmp/toolu_spawn.observation)"
$TOOL children --repo /tmp/repo --head "$head" > /tmp/children.jsonl
relay=$(jq -r --arg child "$child" 'select(.id == $child) | .relay' /tmp/children.jsonl)
assert_oid "$relay" "child relay"

stage "wait, as a second tools-only run"
run_then "$(mcp_run "$(mcp_step)" toolu_wait main/tools/agent-wait \
  "$(jq -cn --arg child "$child" '{child:$child}')")" waited
;;

waited)
resume_call toolu_wait complete
[ "$(jq -r '.child' /tmp/toolu_wait.observation)" = "$child" ] \
  || fail "wait names the wrong child: $(cat /tmp/toolu_wait.observation)"
[ "$(jq -r '.status' /tmp/toolu_wait.observation)" = completed ] \
  || fail "wait did not report the child completed: $(cat /tmp/toolu_wait.observation)"

stage "the child ran as a session of its own and answered its model"
model_requests /tmp/stub
for name in 01-child-reports 02-child-writes; do
  used=$(grep -cF "rule $name" /tmp/stub/log || true)
  [ "$used" -ge 1 ] || fail "rule $name answered no request"
done
# Every round so far is this child's, and each asked the worker the call named
# for the model the call named, with no system prompt but the child's own: the
# bare step had none to hand down.
strays=$(jq -s --arg parent "$SYSTEM" \
  '[.[] | select(.model != "spawn-model" or (.system | contains($parent)))] | length' \
  /tmp/stub/request-*.json) || fail "reading the model's recorded requests"
[ "$strays" -eq 0 ] || fail "$strays of the child's rounds did not ask for spawn-model, or carried a parent's system prompt"
terminal_head=$($TOOL children --repo /tmp/repo --head "$head" \
  | jq -r --arg child "$child" 'select(.id == $child) | .terminal_head')
assert_oid "$terminal_head" "child terminal head"
$TOOL fetch --repo /tmp/repo --ref "$(session_ref_of "$child")" >/dev/null \
  || fail "fetching the child session"
# The child ended its turn: it did not replay the call it was spawned by.
child_roles=$($TOOL transcript --repo /tmp/repo --head "$terminal_head" \
  | while read -r _ role _; do printf '%s\n' "$role"; done | paste -sd,)
case "$child_roles" in
  user,assistant*) ;;
  *) fail "the child's transcript is $child_roles, not a prompt and its answers" ;;
esac
child_main=$(source_tree_commit "$terminal_head")
fetch_code "$child_main" "fetching the child's source tree"
[ "$(git show "$child_main:child-output.txt")" = "written by child" ] \
  || fail "the child did not write child-output.txt"

stage "harvest, as a third tools-only run"
run_then "$(mcp_run "$(mcp_step)" toolu_harvest main/tools/agent-harvest \
  "$(jq -cn --arg child "$child" '{child:$child}')")" harvested
;;

harvested)
resume_call toolu_harvest complete
source_tree=$(source_tree_commit "$head" main)
fetch_code "$source_tree" "fetching the parent's source tree"
[ "$(git show "$source_tree:child-output.txt")" = "written by child" ] \
  || fail "harvest did not bring the child's file into the parent"
[ "$(git show "$source_tree:original.txt")" = "hello" ] || fail "harvest lost the parent's own file"

stage "a second child, from a step with a system prompt and a model to inherit"
run_then "$(mcp_run "$(mcp_step)" toolu_spawn_inherit main/tools/agent-spawn \
  "$(jq -cn --arg prompt "$PROMPT" '{prompt:$prompt}')")" inherited
;;

inherited)
resume_call toolu_spawn_inherit complete
spawned_child=$(jq -r '.child // empty' /tmp/toolu_spawn_inherit.observation)
[ "$spawned_child" = "$inherited" ] \
  || fail "spawn made child ${spawned_child:-none}, not the derived $inherited: $(cat /tmp/toolu_spawn_inherit.observation)"
run_then "$(mcp_run "$(mcp_step)" toolu_wait_inherit main/tools/agent-wait \
  "$(jq -cn --arg child "$inherited" '{child:$child}')")" inherited-waited
;;

inherited-waited)
resume_call toolu_wait_inherit complete
[ "$(jq -r '.status' /tmp/toolu_wait_inherit.observation)" = completed ] \
  || fail "wait did not report the second child completed: $(cat /tmp/toolu_wait_inherit.observation)"
# The parent's system prompt and model reached this child, though the
# tools-only parent read neither for itself.
model_requests /tmp/stub
inheriting=$(jq -s --arg parent "$SYSTEM" --arg own "$CHILD_SYSTEM" \
  '[.[] | select(.model == "test-model" and (.system | contains($parent)) and (.system | contains($own)))] | length' \
  /tmp/stub/request-*.json) || fail "reading the model's recorded requests"
[ "$inheriting" -ge 1 ] || fail "no round asked for the parent's model with the parent's system prompt and the child's"
assert_spine "$head"
pass llm-subagent-mcp
;;

*) fail "unknown stage $STAGE" ;;
esac
