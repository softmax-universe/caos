#!/bin/bash
# shellcheck disable=SC1090,SC1091,SC2034,SC2154
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
source /cas/args/common

SYSTEM="You are a coding agent operating on a git source_tree."
SUBAGENT_PROMPT="write child-output.txt with the delegated result"
TERMINAL_TEXT="subagent test round complete"
LLM_TEST_USERNAME=Alice

# The child's terminal checkpoint on the parent, then the harvest turn. Run at
# the end of `spawned`, and again as stage `relay` for as long as the checkpoint
# has not been appended yet.
check_relay() {
  local tip
  stage "relay terminal checkpoint"
  tip=$($TOOL fetch --repo /tmp/repo --ref "$session_ref") || fail "fetching the parent session"
  head1=${tip#head }
  terminal_record=$($TOOL children --repo /tmp/repo --head "$head1" \
    | jq -c --arg child "$child" 'select(.id == $child and .status != "running")')
  if [ -z "$terminal_record" ]; then
    # Not appended yet: the server waits for the parent's next commit.
    ref_then "$session_ref" "$head1" relay
  fi
  [ "$(jq -r '.status' <<<"$terminal_record")" = completed ] \
    || fail "child terminal status is not completed"
  terminal_head=$(jq -r '.terminal_head' <<<"$terminal_record")
  assert_oid "$terminal_head" "child terminal head"
  child_ref=$(session_ref_of "$child")
  child_tip_output=$($TOOL fetch --repo /tmp/repo --ref "$child_ref") \
    || fail "fetching terminal child ref"
  [ "${child_tip_output#head }" = "$terminal_head" ] \
    || fail "parent terminal checkpoint is not the child ref head"
  child_main=$(source_tree_commit "$terminal_head")
  assert_oid "$child_main" "terminal child main"
  terminal_count=$($TOOL parents --repo /tmp/repo --head "$head1" \
    | while read -r _ kind; do if [ "$kind" = subagent.terminal ]; then echo x; fi; done \
    | wc -l | tr -d ' ')
  [ "$terminal_count" -eq 1 ] || fail "parent has $terminal_count subagent.terminal commits"
  fetch_code "$child_main" "fetching terminal child source_tree"
  [ "$(git show "$child_main:child-output.txt")" = "written by child" ] \
    || fail "child did not write child-output.txt"

  stage "next parent turn harvests child code"
  head=$head1
  # The harvest turn's calls name the child's commit, which did not exist when
  # the first model was scripted. So this turn is answered by a second model.
  #
  # Promotion mounts a NEW source tree beside the existing one, so its shell has
  # to run over the SESSION tree: the tool's path lies outside every source
  # tree, which is what selects that scope. `write` stages the tool first -- a
  # directory whose `.caos-expr` names std/bash-tool's image, which nothing
  # registers.
  rm -rf /tmp/harvest
  mkdir -p /tmp/harvest
  printf '{"content":[{"id":"toolu_tool","input":{"content":"curry --base:hash=%s\\n","file-path":"tools/sh/.caos-expr"},"name":"write","type":"tool_use"},{"id":"toolu_promote","input":{"arguments":{"root":".","cmd":"caos get-hash %s /cas/promoted && ln -s /cas/promoted review"},"path":"tools/sh"},"name":"run_tool","type":"tool_use"},{"id":"toolu_harvest","input":{"child":"%s"},"name":"harvest_agent","type":"tool_use"}],"stop_reason":"tool_use"}\n' \
    "$(caos hash /cas/args/bash-tool)" "$child_main" "$child" > /tmp/harvest/response-1.json
  printf '{"content":[{"text":"%s","type":"text"}],"stop_reason":"end_turn"}\n' \
    "$TERMINAL_TEXT" > /tmp/harvest/response-2.json
  scripted_model llm-subagent-harvest /tmp/harvest
  curry_llm llm-subagent-harvest scripted "$SYSTEM"
  admit_turn "apply the child result"
  turn_then harvested
}

# In stages (worker-common.sh, "Scripted model and staged turns").
LLM_TEST_CARRY="child pre_spawn parent_main terminal_head child_main"
llm_test_setup

case "$STAGE" in

start)
stage "source tree and scripted parent/child model"

rm -rf /tmp/ws
mkdir -p /tmp/ws/notes
echo "hello notes" > /tmp/ws/notes/todo.txt
ws=$(publish_tree /tmp/ws /cas/ws "publishing the source tree")

# The session id, chosen before the session exists: the parent's wait call
# names the child, whose id is derived from the durable spawn call (the parent
# session and the call id), so it is known here, before the child exists.
LLM_TEST_CONV="$(date +%s%N)-$$-$RANDOM-llm-subagent"
child=$($TOOL child-id --parent "$LLM_TEST_CONV" --tool toolu_spawn) || fail "deriving the child id"
child=${child#child }
[ -n "$child" ] || fail "the child id is empty"

rm -rf /tmp/stub
mkdir -p /tmp/stub
printf '{"content":[{"id":"toolu_spawn","input":{"prompt":"%s"},"name":"spawn_agent","type":"tool_use"}],"stop_reason":"tool_use"}' \
  "$SUBAGENT_PROMPT" > /tmp/stub/response-1.json

# After the spawn the parent and the child share one model and race for its
# next reply, so no reply can be tied to a request NUMBER. Each is tied to what
# the request SAYS instead (std/scripted-model, "rules"), all written before
# the turn starts, so the order the two arrive in does not matter.
#
# rule NAME RESPONSE [NEEDLE | !NEEDLE]...: answer a request whose body has every
# NEEDLE and none of the !NEEDLEs. Rules are tried in name order.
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
CHILD_SYSTEM='You are a focused subagent'
TERMINAL=$(printf '{"content":[{"text":"%s","type":"text"}],"stop_reason":"end_turn"}' "$TERMINAL_TEXT")
# The child (the only session with that system prompt): after its writes,
# report; before them, write.
rule 01-child-reports "$TERMINAL" "$CHILD_SYSTEM" '"tool_use_id":"toolu_child_write"'
rule 02-child-writes \
  '{"content":[{"id":"toolu_child_write","input":{"content":"written by child\n","file-path":"main/child-output.txt"},"name":"write","type":"tool_use"},{"id":"toolu_child_note","input":{"content":"remember this\n","file-path":"memories/child.md"},"name":"write","type":"tool_use"}],"stop_reason":"tool_use"}' \
  "$CHILD_SYSTEM"
# The parent: after its wait, report; otherwise (after the spawn) wait.
rule 03-parent-reports "$TERMINAL" '"tool_use_id":"toolu_wait"'
rule 04-parent-waits \
  "$(printf '{"content":[{"id":"toolu_wait","input":{"child":"%s"},"name":"wait_agent","type":"tool_use"}],"stop_reason":"tool_use"}' "$child")"
scripted_model llm-subagent /tmp/stub

new_llm_session llm-subagent scripted "$ws" "$SYSTEM"

stage "atomic spawn and independent child work"
admit_turn "delegate a focused edit"
turn_then spawned
;;

spawned)
resume_session
model_requests /tmp/stub
head1=$head

# A rule may answer more than one request (a reply that loses the race to
# append is thrown away by design), so what must hold is that each was used.
for name in 01-child-reports 02-child-writes 03-parent-reports 04-parent-waits; do
  used=$(grep -cF "rule $name" /tmp/stub/log || true)
  [ "$used" -ge 1 ] || fail "rule $name answered no request"
done

$TOOL tools --repo /tmp/repo --head "$head1" > /tmp/parent-tools.jsonl
spawn_record=$(jq -c 'select(.id == "toolu_spawn")' /tmp/parent-tools.jsonl)
[ -n "$spawn_record" ] || fail "spawn_agent has no tool record"
[ "$(jq -r '.name' <<<"$spawn_record")" = spawn_agent ] \
  || fail "spawn tool record has the wrong name"
[ "$(jq -r '.status' <<<"$spawn_record")" = complete ] \
  || fail "spawn tool record is not complete"

$TOOL tool-observation --repo /tmp/repo --head "$head1" --id toolu_spawn > /tmp/spawn-observation.json
spawned_child=$(jq -r '.child // empty' /tmp/spawn-observation.json)
child_hex=${spawned_child#subagent-}
if [ "$spawned_child" = "$child_hex" ] || [ "${#child_hex}" -ne 64 ]; then
  fail "spawn returned invalid child id: $spawned_child"
fi
case "$child_hex" in *[!0-9a-f]*) fail "spawn returned invalid child id: $spawned_child" ;; esac
[ "$spawned_child" = "$child" ] || fail "child id is not derived from the durable call"

$TOOL children --repo /tmp/repo --head "$head1" > /tmp/children.initial.jsonl
child_record=$(jq -c --arg child "$child" 'select(.id == $child)' /tmp/children.initial.jsonl)
[ -n "$child_record" ] || fail "parent has no child record"
initial_head=$(jq -r '.initial_head' <<<"$child_record")
child_request=$(jq -r '.request' <<<"$child_record")
relay=$(jq -r '.relay' <<<"$child_record")
assert_oid "$initial_head" "child initial head"
assert_oid "$child_request" "child request"
assert_oid "$relay" "child relay"
[ "$(jq -r '.task' <<<"$spawn_record")" = "$relay" ] \
  || fail "spawn call did not reference the child's task"

wait_record=$(jq -c 'select(.id == "toolu_wait")' /tmp/parent-tools.jsonl)
[ "$(jq -r '.status' <<<"$wait_record")" = complete ] \
  || fail "wait_agent did not complete"
[ "$(jq -r '.task' <<<"$wait_record")" = "$relay" ] \
  || fail "wait_agent did not join the child's relay"
$TOOL tool-observation --repo /tmp/repo --head "$head1" --id toolu_wait > /tmp/wait-observation.json
[ "$(jq -r '.child' /tmp/wait-observation.json)" = "$child" ] \
  || fail "wait_agent observation names the wrong child"
[ "$(jq -r '.status' /tmp/wait-observation.json)" = completed ] \
  || fail "wait_agent observation is not completed"
[ "$(jq -r '.initial_head' /tmp/spawn-observation.json)" = "$initial_head" ] \
  || fail "spawn observation initial head disagrees"
[ "$(jq -r '.request' /tmp/spawn-observation.json)" = "$child_request" ] \
  || fail "spawn observation request disagrees"

stage "child root, ownership, source_tree, and absence of membership"
spawn_commit=$($TOOL parents --repo /tmp/repo --head "$head1" \
  | while read -r oid kind; do if [ "$kind" = subagent.spawn ]; then printf '%s\n' "$oid"; fi; done)
assert_oid "$spawn_commit" "parent spawn commit"
pre_spawn=$(git rev-parse "$spawn_commit^1")
parent_main=$(source_tree_commit "$pre_spawn")
assert_oid "$(jq -r '.spawn_intent.content' <<<"$child_record")" "child content seed"

child_ref=$(session_ref_of "$child")
child_tip_output=$($TOOL fetch --repo /tmp/repo --ref "$child_ref") \
  || fail "child has no canonical ref"
child_tip=${child_tip_output#head }
assert_oid "$child_tip" "child ref head"
git merge-base --is-ancestor "$initial_head" "$child_tip" \
  || fail "child ref does not descend from its recorded initial head"
initial_kinds=$($TOOL parents --repo /tmp/repo --head "$initial_head" --validate \
  | while read -r _ kind; do printf '%s\n' "$kind"; done | paste -sd,)
[ "$initial_kinds" = message.append,session.root ] \
  || fail "child initial chain is not prompt -> root: $initial_kinds"
record "$initial_head" .caos/identity.json > /tmp/child-identity.json
[ "$(jq -r '.id' /tmp/child-identity.json)" = "$child" ] \
  || fail "child root identity id is wrong"
[ "$(jq -r '.owner.parent' /tmp/child-identity.json)" = "$conv" ] \
  || fail "child root owner parent is wrong"
[ "$(jq -r '.owner.parent_head' /tmp/child-identity.json)" = "$pre_spawn" ] \
  || fail "child root owner parent_head is not the pre-spawn head"
[ "$(source_tree_commit "$initial_head")" = "$parent_main" ] \
  || fail "child initial main does not equal parent main at spawn"

child_key=$(printf '%s' "$child" | od -An -tx1 | tr -d ' \n')
membership=$(git ls-remote --refs caos \
  "refs/caos/v4/users/*/sessions/*/$child_key") \
  || fail "checking child membership refs"
[ -z "$membership" ] || fail "child unexpectedly has a user membership ref"

check_relay
;;

relay)
restore_session
check_relay
;;

harvested)
resume_session
head2=$head
[ "$(source_tree_commit "$head2" review)" = "$child_main" ] || fail "promotion did not retain the completed child's snapshot"
parent_after=$(source_tree_commit "$head2")
[ "$parent_after" != "$parent_main" ] || fail "harvest did not move parent main"
fetch_code "$parent_after" "fetching harvested parent source_tree"
[ "$(git show "$parent_after:child-output.txt")" = "written by child" ] \
  || fail "harvested parent tree lacks the child's file"
[ "$(git show "$head2:memories/child.md")" = "remember this" ] \
  || fail "harvest omitted ordinary session content"
$TOOL tools --repo /tmp/repo --head "$head2" \
  | jq -e 'select(.id == "toolu_harvest") | .files_outcome.applied | index("memories/child.md") != null' >/dev/null \
  || fail "harvest did not use file application"

stage "spines and parent-only cost"
assert_spine "$head2"
$TOOL fetch --repo /tmp/repo --ref "$(session_ref_of "$child")" >/dev/null \
  || fail "fetching the child session"
assert_spine "$terminal_head"
spawn_count=0
terminal_count=0
harvest_complete_count=0
while read -r oid kind; do
  case "$kind" in
    subagent.spawn) spawn_count=$((spawn_count + 1)) ;;
    subagent.terminal) terminal_count=$((terminal_count + 1)) ;;
    tool.complete)
      if git show -s --format=%b "$oid" | jq -e \
          '.events[] | select(.event == "tool" and .value.id == "toolu_harvest")' >/dev/null; then
        harvest_complete_count=$((harvest_complete_count + 1))
      fi
      ;;
    message.append|tool.start|files.apply) ;;
    *) fail "unexpected parent event $kind while child ran" ;;
  esac
done < <($TOOL parents --repo /tmp/repo --head "$head2" \
  | while read -r oid kind; do
      if [ "$oid" = "$pre_spawn" ]; then break; fi
      printf '%s %s\n' "$oid" "$kind"
    done)
[ "$spawn_count" -eq 1 ] || fail "parent has $spawn_count spawn commits"
[ "$terminal_count" -eq 1 ] || fail "parent has $terminal_count terminal commits"
[ "$harvest_complete_count" -eq 1 ] \
  || fail "parent has $harvest_complete_count harvest completion commits"

pass llm-subagent
;;

*) fail "unknown stage $STAGE" ;;
esac
