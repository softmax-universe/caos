#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

stage "source tree and scripted inline-tool turn"
llm_test_setup

mkdir -p /tmp/ws/notes /tmp/ws/files
echo "hello notes" > /tmp/ws/notes/todo.txt
echo "hello files" > /tmp/ws/files/todo.txt

# Path tools use the std implementations, never an inline harness copy.
mkdir -p /tmp/ws/tools/read
printf 'curry --base:hash=%s\n' "$(caos hash /cas/args/read-tool)" > /tmp/ws/tools/read/.caos-expr
mkdir -p /tmp/ws/tools/write
printf 'curry --base:hash=%s\n' "$(caos hash /cas/args/write-tool)" > /tmp/ws/tools/write/.caos-expr
mkdir -p /tmp/ws/tools/edit
printf 'curry --base:hash=%s\n' "$(caos hash /cas/args/edit-tool)" > /tmp/ws/tools/edit/.caos-expr
mkdir -p /tmp/ws/tools/ls
printf 'curry --base:hash=%s\n' "$(caos hash /cas/args/ls-tool)" > /tmp/ws/tools/ls/.caos-expr

ws=$(publish_tree /tmp/ws /cas/ws "publishing the source tree")

INLINE_CALLS='[
 {"id":"tu_w","input":{"path":"main/tools/write","arguments":{"root":"main/files/new.txt","content":"hello world"}},"name":"run_tool","type":"tool_use"},
 {"id":"tu_r","input":{"path":"main/tools/read","arguments":{"root":"main/files/new.txt"}},"name":"run_tool","type":"tool_use"},
 {"id":"tu_e","input":{"path":"main/tools/edit","arguments":{"root":"main/files/new.txt","old-string":"hello","new-string":"goodbye"}},"name":"run_tool","type":"tool_use"},
 {"id":"tu_x","input":{"path":"main/tools/edit","arguments":{"root":"main/files/new.txt","old-string":"never there","new-string":"x"}},"name":"run_tool","type":"tool_use"},
 {"id":"tu_l","input":{"path":"main/tools/ls","arguments":{"root":"main/files/"}},"name":"run_tool","type":"tool_use"}]'
mkdir -p /tmp/stub
printf '{"content":%s,"stop_reason":"tool_use"}' \
  "$(printf '%s' "$INLINE_CALLS" | tr -d '\n')" > /tmp/stub/response-1.json
printf '%s\n' \
  '{"content":[{"text":"file tools done","type":"text"}],"stop_reason":"end_turn"}' \
  > /tmp/stub/response-2.json
start_stub /tmp/stub

new_llm_session tools-inline "$STUB_PORT" "$ws"
dispatch_turn "exercise the file tools"
wait_turn || fail "the turn never reached a terminal head"

source_tree=$(source_tree_commit "$head")
[ "$source_tree" != "$base" ] || fail "inline mutations did not advance main"
fetch_code "$source_tree" "fetching the resulting source_tree"
[ "$(git show "$source_tree:files/new.txt")" = "goodbye world" ] \
  || fail "write+edit did not land in main"
[ "$(git show "$source_tree:notes/todo.txt")" = "hello notes" ] \
  || fail "sibling file lost"

$TOOL tools --repo /tmp/repo --head "$head" > /tmp/tools.jsonl
jq -s -e '
  length == 5 and
  (map(.id) | sort) == (["tu_w","tu_r","tu_e","tu_x","tu_l"] | sort) and
  all(.[]; .status == "complete" and .task != null and .source_tree_name == null)
' /tmp/tools.jsonl >/dev/null || { cat /tmp/tools.jsonl >&2; fail "inline tool records are wrong"; }
[ "$($TOOL parents --repo /tmp/repo --head "$head" | grep -c ' tool.complete$')" -eq 5 ] \
  || fail "inline calls did not append five tool.complete transitions"
$TOOL tool-observation --repo /tmp/repo --head "$head" --id tu_x > /tmp/failed-edit.json
grep -qF 'old-string not found' /tmp/failed-edit.json \
  || fail "bad edit observation lacks its error"
grep -qF '"is_error":true' /tmp/failed-edit.json \
  || fail "bad edit observation is not marked is_error"

grep -qF '"hello world"' /tmp/stub/request-2.json || fail "read result not sent"
grep -qF 'wrote 11 bytes' /tmp/stub/request-2.json \
  || fail "write result not sent"
grep -qF 'edited (1 replacement)' /tmp/stub/request-2.json \
  || fail "edit result not sent"
grep -qF 'new.txt\ntodo.txt' /tmp/stub/request-2.json || fail "ls listing not sent"
grep -qF '"is_error":true' /tmp/stub/request-2.json || fail "bad edit not marked is_error"
grep -qF 'old-string not found' /tmp/stub/request-2.json \
  || fail "bad edit error not explained"
[ ! -f /tmp/stub/request-3.json ] || fail "inline tools cost extra model rounds"

stage "retired aliases give an actionable error without a source tree"
mkdir -p /tmp/stub-zero
printf '%s\n' '{"content":[{"id":"tu_retired","input":{"file-path":"plan.md","content":"not written"},"name":"write","type":"tool_use"}],"stop_reason":"tool_use"}' > /tmp/stub-zero/response-1.json
printf '%s\n' '{"content":[{"text":"retired alias checked","type":"text"}],"stop_reason":"end_turn"}' > /tmp/stub-zero/response-2.json
zero_pid=""
zero_port=""
start_stub /tmp/stub-zero zero_pid zero_port
new_llm_session tools-zero "$zero_port" - "You are a coding agent."
dispatch_turn "reject the retired direct write alias"
wait_turn || fail "the no-source-tree turn did not finish"
$TOOL tool-observation --repo /tmp/repo --head "$head" --id tu_retired > /tmp/retired.json
grep -qF 'caos-std/write' /tmp/retired.json || fail "no migration guidance"
grep -qF '"is_error":true' /tmp/retired.json || fail "retired alias did not fail"
pass chat-tools
