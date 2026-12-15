#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

assert_parent_dates() {
  local session_head=$1 parents oid kind root="" last="" child_time="" parent_time
  parents=$($TOOL parents --repo /tmp/repo --head "$session_head" --validate) \
    || fail "walking the session spine"
  while read -r oid kind; do
    last=$kind
    if [ "$kind" = session.root ]; then root=$oid; fi
  done <<<"$parents"
  [ "$last" = session.root ] || fail "the session spine did not end at its root"

  while read -r oid parent_time; do
    if [ -n "$child_time" ] && [ "$child_time" != "$parent_time" ]; then
      fail "worker-minted commit before $oid did not inherit its parent's time"
    fi
    if [ "$oid" = "$root" ]; then break; fi
    child_time=$parent_time
  done < <(git log --first-parent --format='%H %ct' "$session_head")
}

# `cmd` is relative to the tree the call names as `root`: the tool sees that
# tree's top as its working directory rather than the session root.
R1='[{"signature":"sig-abc","thinking":"I should create the file.","type":"thinking"},{"text":"Creating out.txt.","type":"text"},{"id":"toolu_01","input":{"arguments":{"cmd":"echo hi > out.txt","root":"main"},"path":"main/tools/sh"},"name":"run_tool","type":"tool_use"}]'
R2='[{"id":"toolu_03","input":{"arguments":{"cmd":"echo boom >&2; exit 3","root":"main"},"path":"main/tools/sh"},"name":"run_tool","type":"tool_use"}]'
EARLY_INTERJECTION_TEXT="also keep the notes subtree"
INTERJECTION_TEXT="one more thing before you finish"
STALE_T2_TEXT="the source tree still holds out.txt"
T2_TEXT="yes, I also saw your last message"
SYSTEM="You are a coding agent operating on a git source_tree."

# In stages (worker-common.sh, "Scripted model and staged turns"). Two of them,
# `race` and `interrupt`, are run BY THE MODEL, before it answers a request
# (std/model-scripted, `before-N`): that is how this test acts while a turn is
# waiting on its model, with no container of its own alive to do it.
LLM_TEST_CARRY="model conv2 source_tree1 admitted2 queued_prompt queued_interrupt"
llm_test_setup

case "$STAGE" in

start)
stage "source tree and scripted model"

rm -rf /tmp/ws
mkdir -p /tmp/ws/notes
echo "hello notes" > /tmp/ws/notes/todo.txt
# A TOOL IN THE TREE, because that is the only way a shell is reachable: nothing
# registers std/bash-tool, so the model runs it as `run_tool main/tools/sh`.
# Curried by hash rather than mounted through DEPS, so the fixture tree needs no
# deep-deps of its own and the tool's own help (`@writer`, `@root`) comes along.
mkdir -p /tmp/ws/tools/sh
printf 'curry --base:hash=%s\n' "$(caos hash /cas/args/bash-tool)" \
  > /tmp/ws/tools/sh/.caos-expr
ws=$(publish_tree /tmp/ws /cas/ws "publishing the source tree")

# Both session ids, chosen before either session exists: the model's script
# names the requests that interject into one and interrupt the other.
LLM_TEST_CONV="$(date +%s%N)-$$-$RANDOM-llm-step"
conv2="$(date +%s%N)-$$-$RANDOM-llm-interrupt"
first_ref=$(session_ref_of "$LLM_TEST_CONV")

rm -rf /tmp/stub
mkdir -p /tmp/stub
printf '{"content":%s,"stop_reason":"tool_use"}' "$R1" > /tmp/stub/response-1.json
printf '{"content":%s,"stop_reason":"tool_use"}' "$R2" > /tmp/stub/response-2.json
printf '%s\n' \
  '{"content":[{"text":"done: out.txt contains hi","type":"text"}],"stop_reason":"end_turn"}' \
  > /tmp/stub/response-3.json
# Request 4 is the second turn's first. Before the model answers it, `race`
# interjects; the answer is then stale and must be thrown away.
hook_request race --hook-ref="$first_ref" > /tmp/stub/before-4
printf '{"content":[{"text":"%s","type":"text"}],"stop_reason":"end_turn"}' \
  "$STALE_T2_TEXT" > /tmp/stub/response-4.json
printf '{"content":[{"text":"%s","type":"text"}],"stop_reason":"end_turn"}' \
  "$T2_TEXT" > /tmp/stub/response-5.json
# Request 6 is the second session's only one. Before the model answers it,
# `interrupt` interrupts that session.
hook_request interrupt --hook-ref="$(session_ref_of "$conv2")" > /tmp/stub/before-6
printf '%s\n' \
  '{"content":[{"text":"I had started this response.","type":"text"},{"id":"toolu_interrupted","input":{"file-path":"interrupted.txt","content":"must not run\n"},"name":"write","type":"tool_use"}],"stop_reason":"tool_use"}' \
  > /tmp/stub/response-6.json
scripted_model llm-step /tmp/stub

new_llm_session llm-step scripted "$ws" "$SYSTEM"

stage "first turn: pre-dispatch interjection and durable tool records"
admit_turn "create out.txt containing hi, then confirm"
[ "$session_ref" = "$first_ref" ] \
  || fail "the session is on $session_ref, not the $first_ref the script was written for"
interject_output=$($TOOL interject --repo /tmp/repo --head "$head" \
  --actor racer --text "$EARLY_INTERJECTION_TEXT" --ref "$session_ref") \
  || fail "publishing the pre-dispatch interjection"
early_head=${interject_output%%$'\n'*}
head=${early_head#head }
turn_then first
;;

# Run by the model before it answers request 4.
race)
$TOOL interject --repo /tmp/repo \
  --actor racer --text "$INTERJECTION_TEXT" --ref "$(carried hook-ref)" > /tmp/hook \
  || fail "publishing the terminal-race interjection"
caos put /tmp/hook /cas/out
;;

# Run by the model before it answers request 6.
interrupt)
$TOOL interrupt --repo /tmp/repo --ref "$(carried hook-ref)" > /tmp/hook \
  || fail "publishing the interruption"
caos put /tmp/hook /cas/out
;;

first)
resume_session
model_requests /tmp/stub
head1=$head

$TOOL transcript --repo /tmp/repo --head "$head1" > /tmp/transcript1
roles=$(while read -r _ role _; do printf '%s\n' "$role"; done \
  < /tmp/transcript1 | paste -sd,)
case "$roles" in user,user,assistant*) ;;
  *) fail "transcript does not begin user, user-interjection, assistant: $roles" ;;
esac

grep -qF "\"messages\":[{\"content\":\"create out.txt containing hi, then confirm\",\"role\":\"user\"},{\"content\":\"$EARLY_INTERJECTION_TEXT\",\"role\":\"user\"}]" \
  /tmp/stub/request-1.json || fail "queued messages were not replayed"
grep -qF "\"content\":$R1,\"role\":\"assistant\"" /tmp/stub/request-2.json \
  || fail "round-one response was not replayed verbatim"
grep -qF '"tool_use_id":"toolu_01","type":"tool_result"' /tmp/stub/request-2.json \
  || fail "round-one result missing"
grep -qF "\"content\":$R2,\"role\":\"assistant\"" /tmp/stub/request-3.json \
  || fail "round-two response was not replayed verbatim"
grep -qF 'exit: 3' /tmp/stub/request-3.json || fail "failed command result missing"
[ ! -f /tmp/stub/request-4.json ] || fail "unexpected extra model round"

source_tree1=$(source_tree_commit "$head1")
fetch_code "$source_tree1" "fetching the first-turn source_tree"
[ "$(git show "$source_tree1:out.txt")" = hi ] || fail "out.txt is missing"
[ "$(git show "$source_tree1:notes/todo.txt")" = "hello notes" ] \
  || fail "untouched subtree lost"
assert_parent_dates "$head1"

stage "second turn: terminal-race interjection"
admit_turn "and now?"
admitted2=$head
turn_then second
;;

second)
resume_session
model_requests /tmp/stub
head2=$head

# What `race` did, as the model recorded it.
[ -f /tmp/stub/before-4 ] || fail "the model never ran the interjection before request 4"
interject_output=$(cat /tmp/stub/before-4)
interjected_onto=""
while read -r key value; do
  if [ "$key" = parent ]; then interjected_onto=$value; fi
done <<<"$interject_output"
# The step keeps no turn state: while it waits on the model, nothing has been
# recorded after the prompt it answers.
[ "$interjected_onto" = "$admitted2" ] \
  || fail "something was recorded between the prompt and the interjection"
interjection_message=${interject_output##*$'\n'}
interjection_message=${interjection_message#message }

[ "$(source_tree_commit "$head2")" = "$source_tree1" ] \
  || fail "toolless second turn changed main"
$TOOL transcript --repo /tmp/repo --head "$head2" > /tmp/transcript2
interjection_ordinal=""
answer_ordinal=""
while read -r ordinal role _actor message_id encoded; do
  if [ "$message_id" = "$interjection_message" ]; then interjection_ordinal=$ordinal; fi
  if [ "$role" = assistant ] && [ "$(printf '%s' "$encoded" | jq -r .)" = "$T2_TEXT" ]; then
    answer_ordinal=$ordinal
  fi
done < /tmp/transcript2
[ -n "$interjection_ordinal" ] || fail "racing interjection is absent from the transcript"
[ -n "$answer_ordinal" ] && [ "$answer_ordinal" -gt "$interjection_ordinal" ] \
  || fail "final assistant entry does not follow the racing interjection"
if transcript_text "$head2" | grep -qF "$STALE_T2_TEXT"; then
  fail "stale pre-interjection response became canonical"
fi
if grep -qF "$INTERJECTION_TEXT" /tmp/stub/request-4.json; then
  fail "racing interjection leaked into the in-flight request"
fi
if grep -qF "$STALE_T2_TEXT" /tmp/stub/request-5.json; then
  fail "discarded response was replayed to the model"
fi
grep -qF "{\"content\":\"$INTERJECTION_TEXT\",\"role\":\"user\"}]" /tmp/stub/request-5.json \
  || fail "racing interjection was not replayed in the replacement call"
assert_parent_dates "$head2"

stage "a second session, interrupted at the model boundary"
rm -rf /tmp/ws
mkdir -p /tmp/ws
echo "hello" > /tmp/ws/greeting.txt
ws=$(publish_tree /tmp/ws /cas/ws-interrupt "publishing the source tree")

LLM_TEST_CONV=$conv2
new_llm_session llm-interrupt scripted "$ws" "$SYSTEM"
admit_turn "this prompt was accidental"
turn_then third
;;

third)
resume_session
model_requests /tmp/stub
[ -f /tmp/stub/before-6 ] || fail "the model never ran the interruption before request 6"
interrupt_head=$(cat /tmp/stub/before-6)
interrupt_head=${interrupt_head#head }
assert_oid "$interrupt_head" "the interruption head"
# The turn's request has ended, so the step has seen its response land on a
# moved head and stopped.
head1=$(remote_tip "$session_ref") || fail "reading the interrupted session"

stage "the turn stops before the stale response is admitted"
[ "$head1" = "$interrupt_head" ] \
  || fail "the interrupted step appended after the interruption"
$TOOL tools --repo /tmp/repo --head "$head1" > /tmp/interrupted.tools
[ ! -s /tmp/interrupted.tools ] \
  || fail "post-interruption model calls were admitted onto the session"
interrupted_transcript=$(transcript_text "$head1")
if grep -qF 'I had started this response.' <<<"$interrupted_transcript"; then
  fail "post-interruption model response became canonical"
fi
[ "$(source_tree_commit "$head1")" = "$base" ] \
  || fail "interrupted write changed main"
[ ! -e /tmp/stub/request-7.json ] || fail "the interruption allowed another model round"

stage "interrupt a turn before it is dispatched"
new_llm_session llm-interrupt-queued scripted - "$SYSTEM" "$base" \
  "currying queued-interrupt llm-step"
admit_turn "cancel this before dispatch"
queued_prompt=$head
interrupt_output=$($TOOL interrupt --repo /tmp/repo --head "$head" --ref "$session_ref") \
  || fail "interrupting the undispatched turn"
queued_interrupt=${interrupt_output#head }
assert_oid "$queued_interrupt" "the queued interruption head"
head=$queued_interrupt
turn_then fourth
;;

fourth)
restore_session
model_requests /tmp/stub
tip=$($TOOL fetch --repo /tmp/repo --ref "$session_ref") || fail "fetching the interrupted session"
[ "${tip#head }" = "$queued_interrupt" ] \
  || fail "dispatching an interrupted turn appended another event"
[ "$(git rev-parse "$queued_interrupt^1")" = "$queued_prompt" ] \
  || fail "the interruption did not append directly to the prompt"
[ ! -e /tmp/stub/request-7.json ] || fail "an interrupted turn called the model"

pass llm-step
;;

*) fail "unknown stage $STAGE" ;;
esac
