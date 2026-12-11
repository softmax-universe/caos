#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

# Declare one call the way a harness that drives the model itself does, and
# leave it pending. `$head` follows the declaration.
declare_call() {
  local call=$1 input=$2 output key value
  output=$($TOOL declare --repo /tmp/repo --head "$head" \
    --actor tester --id "$call" --tool run_tool --input "$input" \
    --ref "$session_ref") || fail "declaring $call"
  while read -r key value; do
    if [ "$key" = head ]; then head=$value; fi
  done <<<"$output"
  assert_oid "$head" "the declared session head"
}


says() {
  grep -qF -- "$2" "/tmp/$1.observation" \
    || fail "$1 does not say \"$2\": $(cat "/tmp/$1.observation")"
}

main_commit() {
  workspace=$(source_tree_commit "$head" main)
  fetch_code "$workspace" "fetching the source tree after the call"
}

# In stages (worker-common.sh, "Scripted model and staged turns"): each call's step
# runs with no test container alive, and the next stage checks it.
LLM_TEST_CARRY="ws"
llm_test_setup

case "$STAGE" in

start)
stage "a workspace with the file tools at paths inside it"

rm -rf /tmp/ws
mkdir -p /tmp/ws
echo "hello tools" > /tmp/ws/greeting.txt
printf '#!/bin/sh\necho hi\n' > /tmp/ws/run.sh
chmod +x /tmp/ws/run.sh
for tool in read ls write edit move remove; do
  mkdir -p "/tmp/ws/tools/$tool"
  printf 'curry --base:hash=%s\n' "$(caos hash "/cas/args/$tool")" \
    > "/tmp/ws/tools/$tool/.caos-expr"
done
ws=$(publish_tree /tmp/ws /cas/ws "publishing the workspace")

rm -rf /tmp/stub
mkdir -p /tmp/stub
# EMPTY on purpose: a step that reached the model would fail, unscripted.
scripted_model root-tools /tmp/stub

new_llm_session root-tools scripted "$ws" "You are a coding agent."
admit_turn "change some files"

stage "write: a new file in the source tree is a child commit of it"
declare_call w1 '{"path":"main/tools/write","arguments":{"root":"main/docs/new.txt","content":"fresh\n"}}'
call_then after-w1 w1
;;

after-w1)
resume_call w1 complete
says w1 "wrote 6 bytes"
main_commit
[ "$(git show "$workspace:docs/new.txt")" = fresh ] || fail "the written file is not in the source tree"
[ "$(git rev-parse "$workspace^")" = "$base" ] \
  || fail "the write is not a child commit of the source tree it changed"
[ "$(git log -1 --format=%s "$workspace")" = "main/tools/write main/docs/new.txt" ] \
  || fail "the commit message is $(git log -1 --format=%s "$workspace")"
[ "$(git show "$workspace:greeting.txt")" = "hello tools" ] || fail "an untouched file was lost"

stage "edit: an executable file keeps its mode"
declare_call e1 '{"path":"main/tools/edit","arguments":{"root":"main/run.sh","old-string":"hi","new-string":"bye"}}'
call_then after-e1 e1
;;

after-e1)
resume_call e1 complete
says e1 "edited (1 replacement)"
main_commit
git show "$workspace:run.sh" | grep -qF "echo bye" || fail "the edit did not apply"
read -r mode _ <<<"$(git ls-tree "$workspace" run.sh)"
[ "$mode" = 100755 ] || fail "run.sh lost its executable bit: $mode"

stage "read and ls"
declare_call r1 '{"path":"main/tools/read","arguments":{"root":"main/greeting.txt"}}'
call_then after-r1 r1
;;

after-r1)
resume_call r1 complete
says r1 "hello tools"
declare_call l1 '{"path":"main/tools/ls","arguments":{"root":"main"}}'
call_then after-l1 l1
;;

after-l1)
resume_call l1 complete
says l1 "docs/"
says l1 "greeting.txt"
declare_call l2 "{\"path\":\"main/tools/ls\",\"arguments\":{\"root\":\"$ws/tools\"}}"
call_then after-l2 l2
;;

after-l2)
resume_call l2 complete
says l2 "write/"

stage "move within the source tree, then remove a directory"
declare_call m1 '{"path":"main/tools/move","arguments":{"root":"main","from":"docs/new.txt","to":"notes/new.txt"}}'
call_then after-m1 m1
;;

after-m1)
resume_call m1 complete
main_commit
[ "$(git show "$workspace:notes/new.txt")" = fresh ] || fail "the moved file is not at its new path"
if git cat-file -e "$workspace:docs" 2>/dev/null; then fail "docs/ survived the move of its only file"; fi
declare_call x1 '{"path":"main/tools/remove","arguments":{"root":"main/notes"}}'
call_then after-x1 x1
;;

after-x1)
resume_call x1 complete
main_commit
if git cat-file -e "$workspace:notes" 2>/dev/null; then fail "notes/ was not removed"; fi

stage "a file at the top of the session, outside any source tree"
declare_call s1 '{"path":"main/tools/write","arguments":{"root":"plan.md","content":"the plan\n"}}'
call_then after-s1 s1
;;

after-s1)
resume_call s1 complete
[ "$(record "$head" plan.md)" = "the plan" ] || fail "plan.md is not at the top of the session"

stage "refusals"
declare_call f1 '{"path":"main/tools/read","arguments":{"root":"main/greeting.txt/inside"}}'
call_then after-f1 f1
;;

after-f1)
resume_call f1 failed
says f1 "which is a file"
declare_call f2 '{"path":"main/tools/write","arguments":{"root":".caos/x","content":"no"}}'
call_then after-f2 f2
;;

after-f2)
resume_call f2 failed
says f2 "protocol metadata"
declare_call f3 "{\"path\":\"main/tools/write\",\"arguments\":{\"root\":\"$ws/x\",\"content\":\"no\"}}"
call_then after-f3 f3
;;

after-f3)
resume_call f3 failed
says f3 "outside the session"
declare_call f4 '{"path":"main/tools/write","arguments":{"content":"no root"}}'
call_then after-f4 f4
;;

after-f4)
resume_call f4 failed
says f4 "root"
declare_call f5 '{"path":"main/tools/read","arguments":{"root":"main/nothing.txt"}}'
call_then after-f5 f5
;;

after-f5)
resume_call f5 complete
says f5 "nothing is at the root path"

assert_spine "$head"
assert_model_unused "a tools-only run called the model"

pass root-tools
;;

*) fail "unknown stage $STAGE" ;;
esac
