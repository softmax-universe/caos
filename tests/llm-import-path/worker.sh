#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
set -euo pipefail
caos get /cas/args/common
# shellcheck disable=SC1090
source /cas/args/common

# In stages (worker-common.sh, "Scripted model and staged turns"): `start` runs
# the turn, and `check` reads what it did.
llm_test_setup

# Every run_tool call reaches import-source, which declares `@request-id`, so each
# id is salted (call_id): a fixed one replayed one run's GitHub outage forever.
import_id=$(call_id import)
occupied_id=$(call_id occupied)
stray_id=$(call_id stray)
local_id=$(call_id local)
missing_id=$(call_id missing)

case "$STAGE" in

start)
stage "an import run by path, in an empty session"
# The turn helper fetches its configuration before publishing the session; git
# refuses that when every server ref is hidden, so advertise one private fixture ref.
fixture_ref="refs/heads/llm-import-path-fixture-$(date +%s%N)-$$"
fixture=$(git -c user.name=test -c user.email=test@example.invalid commit-tree "$(git mktree </dev/null)" -m fixture)
git push -q caos "$fixture:$fixture_ref"
trap 'git push -q caos ":$fixture_ref" >/dev/null 2>&1 || true; llm_test_cleanup' EXIT

# The entry is a tool like any other: a directory whose `.caos-expr` names an image
# (the built std/import-source, by hash). The model stages it with `write`.
entry=$(caos hash /cas/args/import-source)
mkdir -p /tmp/stub
jq -n --arg entry "$entry" '{content:[{type:"tool_use",id:"stage",name:"write",
  input:{"file-path":"tools/import-source/.caos-expr",content:("curry --base:hash=" + $entry + "\n")}}],
  stop_reason:"tool_use"}' > /tmp/stub/response-1.json
cat > /tmp/stub/response-2.json <<JSON
{"content":[{"type":"tool_use","id":"help","name":"tool_help","input":{"path":"tools/import-source"}},{"type":"tool_use","id":"$import_id","name":"run_tool","input":{"path":"tools/import-source","arguments":{"root":"imports/hello","source":"https://github.com/octocat/Hello-World.git","into":"base"}}}],"stop_reason":"tool_use"}
JSON
cat > /tmp/stub/response-3.json <<JSON
{"content":[{"type":"tool_use","id":"read","name":"read","input":{"file-path":"imports/hello/base/README"}},{"type":"tool_use","id":"$occupied_id","name":"run_tool","input":{"path":"tools/import-source","arguments":{"root":"imports/hello","source":"https://github.com/octocat/Hello-World.git","into":"base"}}},{"type":"tool_use","id":"$stray_id","name":"run_tool","input":{"path":"tools/import-source","arguments":{"root":"imports","source":"https://github.com/octocat/Hello-World.git","into":"other","branch":"main"}}},{"type":"tool_use","id":"$local_id","name":"run_tool","input":{"path":"tools/import-source","arguments":{"root":"imports","source":"/tmp/repo","into":"local"}}},{"type":"tool_use","id":"$missing_id","name":"run_tool","input":{"path":"tools/import-source","arguments":{"root":"imports","source":"https://github.com/octocat/Hello-World.git","revision":"refs/heads/caos-nonexistent-import-fixture","into":"missing"}}}],"stop_reason":"tool_use"}
JSON
printf '%s\n' '{"content":[{"type":"text","text":"done"}],"stop_reason":"end_turn"}' > /tmp/stub/response-4.json
scripted_model llm-import-path /tmp/stub
new_llm_session llm-import-path scripted - "Import the requested code and report errors."
admit_turn "Import the public Hello-World repository by path. ($SALT)"
turn_then check
;;

check)
resume_session
model_requests /tmp/stub

# The import reaches GitHub. When GitHub does not answer the test cannot check
# anything it is for: that is an ERROR, not a FAIL. Any other refusal is a FAIL.
import_error=$(jq -r --arg id "$import_id" '.messages[].content | select(type == "array") | .[]
  | select(.type == "tool_result" and .tool_use_id == $id and .is_error == true)
  | .content | if type == "array" then map(.text? // "") | join(" ") else tostring end' /tmp/stub/request-3.json)
case "$import_error" in
  "") ;;
  *"reading the refs of"*" failed"* | *"importing "*" failed"*) error "GitHub did not answer the import: $import_error" ;;
  *) fail "the import was refused: $import_error" ;;
esac

imported=$(source_tree_commit "$head" imports/hello/base)
fetch_code "$imported" "fetching imported history"
[ "$(git show "$imported:README")" = "Hello World!" ] || fail "wrong imported README"
[ "$(git rev-list --count "$imported")" -gt 1 ] || fail "missing ancestor history"
record "$head" imports/hello/base.source.json > /tmp/provenance
jq -e --arg commit "$imported" '.commit == $commit and .repository == "https://github.com/octocat/Hello-World.git"' /tmp/provenance >/dev/null \
  || fail "wrong provenance"

# `tool_help` describes the entry: its parameters are the model's whole documentation.
jq -r '.messages[].content | select(type == "array") | .[] | select(.type == "tool_result" and .tool_use_id == "help") | .content | if type == "array" then .[0].text else . end' /tmp/stub/request-3.json > /tmp/help.text
grep -q "into" /tmp/help.text || fail "tool_help did not describe the entry: $(cat /tmp/help.text)"
grep -q "Unused name inside root" /tmp/help.text || fail "tool_help lost the parameter docs: $(cat /tmp/help.text)"
grep -qF 'Hello World!' /tmp/stub/request-4.json \
  || fail "the read could not see the imported blob; the tool results were:
$(tool_results /tmp/stub/request-4.json)"

# The import is reached only by path: llm-step registers no import tool of its own.
jq -e '.tools | any(.name == "import_source") | not' /tmp/stub/request-1.json >/dev/null \
  || fail "the session still offers the built-in import_source"

# Mistakes are values the model can act on: a taken path, an argument the operation
# does not declare, a source that is not an HTTPS repository, and a revision the
# remote does not have, each a single error result.
for call in "$occupied_id" "$stray_id" "$local_id" "$missing_id"; do
  jq -e --arg id "$call" '[.messages[].content | select(type == "array") | .[] | select(.type == "tool_result" and .tool_use_id == $id)] | length == 1 and .[0].is_error == true' /tmp/stub/request-4.json >/dev/null \
    || fail "$call did not yield one error result; the tool results were:
$(tool_results /tmp/stub/request-4.json)"
done
[ "$(source_tree_commit "$head" imports/hello/base)" = "$imported" ] || fail "the occupied import changed existing code"
assert_spine "$head"
pass llm-import-path
;;

*) fail "unknown stage $STAGE" ;;
esac
