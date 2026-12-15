#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

SYSTEM="You are a coding agent operating on a git source_tree."
ASYNC_QUEUED_TEXT="the independent task is queued"
ASYNC_OBSERVED_TEXT="I observed the independent task completion"

# In stages (worker-common.sh, "Scripted model and staged turns"). Between the
# first turn and the completion nothing of this test is alive: the independent
# task waits on a ref, and this test waits on the session's.
LLM_TEST_CARRY="head1 source_tree1 task task_result"
llm_test_setup

case "$STAGE" in

start)
stage "source_tree, worker barrier, and scripted model"
caos get /cas/args/async || fail "reading async.sh"

rm -rf /tmp/ws
mkdir -p /tmp/ws/notes
echo "hello notes" > /tmp/ws/notes/todo.txt
ws=$(publish_tree /tmp/ws /cas/ws "publishing the source tree")

# The barrier: a ref the independent worker waits for (async.sh).
gate_ref="refs/heads/actors/llm-test-gate-$(date +%s%N)-$$-$RANDOM"
async_request=$(caos prepare-request --base:hash="$(caos hash /cas/args/bash)" \
  --worker1:@=/cas/args/async --gate="$gate_ref") \
  || fail "preparing the independent subrequest"
assert_oid "$async_request" "independent subrequest"

mkdir -p /tmp/stub
printf '{"content":[{"id":"toolu_async","input":{"request":"%s"},"name":"run_async","type":"tool_use"}],"stop_reason":"tool_use"}' \
  "$async_request" > /tmp/stub/response-1.json
printf '{"content":[{"text":"%s","type":"text"}],"stop_reason":"end_turn"}' \
  "$ASYNC_QUEUED_TEXT" > /tmp/stub/response-2.json
printf '{"content":[{"text":"%s","type":"text"}],"stop_reason":"end_turn"}' \
  "$ASYNC_OBSERVED_TEXT" > /tmp/stub/response-3.json
scripted_model llm-async /tmp/stub

new_llm_session llm-async scripted "$ws" "$SYSTEM"

stage "primary turn records pending work and becomes idle"
admit_turn "queue the independent request"
turn_then queued --gate-ref="$gate_ref"
;;

queued)
resume_session
model_requests /tmp/stub
head1=$head
source_tree1=$(source_tree_commit "$head1")
$TOOL async --repo /tmp/repo --head "$head1" > /tmp/async.pending
task=$(jq -r 'select(.status == "pending") | .task' /tmp/async.pending)
assert_oid "$task" "pending task"
[ "$(grep -c '"status":"pending"' /tmp/async.pending)" -eq 1 ] \
  || fail "run_async did not record exactly one pending task"
grep -qF '"name":"run_async"' /tmp/stub/request-1.json \
  || fail "run_async was not registered for the model"
grep -qF '"tool_use_id":"toolu_async"' /tmp/stub/request-2.json \
  || fail "run_async's immediate result was not replayed"
grep -qF "$task" /tmp/stub/request-2.json \
  || fail "run_async's immediate result omitted the task"

# The independent work cannot have finished: its gate is not open yet.
[ "$(remote_tip "$session_ref")" = "$head1" ] \
  || fail "session advanced while independent work was blocked"

stage "open the gate; the completion is the session's next commit"
mkdir -p /tmp/gate
echo open > /tmp/gate/gate
mint_commit /cas/gate-commit "$(publish_tree /tmp/gate /cas/gate "publishing the gate")" "gate" >/dev/null
caos ref-set "$(carried gate-ref)" --new:@=/cas/gate-commit --expected=absent \
  || fail "opening the gate"
ref_then "$session_ref" "$head1" completed
;;

completed)
restore_session
tip=$($TOOL fetch --repo /tmp/repo --ref "$session_ref") || fail "fetching the session"
completion_head=${tip#head }
assert_oid "$completion_head" "the session head after the gate opened"
if ! $TOOL async --repo /tmp/repo --head "$completion_head" --task "$task" \
  | jq -e '.status == "complete"' >/dev/null 2>&1; then
  # Something else was appended first: wait for the next commit.
  ref_then "$session_ref" "$completion_head" completed
fi

stage "completion changes only the async record"
[ "$(git rev-parse "$completion_head^1")" = "$head1" ] \
  || fail "completion did not append to the idle head"
changed=$(git diff-tree --no-commit-id --name-only -r "$head1" "$completion_head")
[ "$changed" = ".caos/records/tasks/$task.json" ] \
  || fail "completion changed more than its task record: $changed"
[ "$(source_tree_commit "$completion_head")" = "$source_tree1" ] \
  || fail "completion changed main"
$TOOL async --repo /tmp/repo --head "$completion_head" --task "$task" > /tmp/async.complete
task_result=$(jq -r 'select(.status == "complete") | .result' /tmp/async.complete)
assert_oid "$task_result" "independent task result"

stage "the next turn receives a durable system notice"
head=$completion_head
admit_turn "what completed?"
turn_then noticed
;;

noticed)
resume_session
model_requests /tmp/stub
head2=$head
notice="Independent task $task is complete. Its result is $task_result."
grep -qF "$notice" /tmp/stub/request-3.json \
  || fail "later model step did not observe independent completion"
$TOOL transcript --repo /tmp/repo --head "$head2" > /tmp/async.transcript
system_notice=0
while read -r _ role _ _ encoded; do
  if [ "$role" = system ] && [ "$(printf '%s' "$encoded" | jq -r .)" = "$notice" ]; then
    system_notice=1
  fi
done < /tmp/async.transcript
[ "$system_notice" -eq 1 ] || fail "completion notice is not a system transcript entry"
[ "$(source_tree_commit "$head2")" = "$source_tree1" ] \
  || fail "post-completion observation changed main"

pass llm-async
;;

*) fail "unknown stage $STAGE" ;;
esac
