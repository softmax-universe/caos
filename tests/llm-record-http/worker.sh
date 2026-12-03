#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
#
# tests/llm-record-http — what `caos mcp hook` used to write from the harness's
# checkout, written by the step over HTTP:
#
#   POST /eval/run   base:hash=<llm-step>  session=<id>  record=<prompt|stop|failure>
#                    message-id=<32 hex>  actor=<who>  text=<...>  [model=...]
#                    [timings=<...> timings-message-id=<32 hex>, with a stop]  [content:hash=<tree>]
#
# The first prompt CREATES the session, so nothing exists beforehand: no
# repo, no ref, no turn. Each event names its own message id, so repeating one
# writes nothing.
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

server="${CAOS_SERVER_URL:?the runner supplies CAOS_SERVER_URL}"

# Record one event, leaving what the step answered in $status and the head it
# left in $recorded_head. A fresh salt per call keeps a call from being answered
# by the memo of one that looked the same.
calls=0
record() { # <kind> <message-id> <text> [extra name=value ...]
  local kind=$1 mid=$2 text=$3
  shift 3
  calls=$((calls + 1))
  local -a data=(
    --data-urlencode "base:hash=$LLM_TEST_LLM_STEP"
    --data-urlencode "session=$conv"
    --data-urlencode "record=$kind"
    --data-urlencode "message-id=$mid"
    --data-urlencode "actor=tester"
    --data-urlencode "text=$text"
    --data-urlencode "salt=$SALT-$calls"
  )
  local pair
  for pair in "$@"; do data+=(--data-urlencode "$pair"); done
  local code
  code=$(curl -sS -X POST -o /tmp/record.body -w '%{http_code}' "${data[@]}" "$server/eval/run") \
    || fail "POST /eval/run ($kind) did not complete"
  [ "$code" = 200 ] || fail "record $kind: HTTP $code: $(cat /tmp/record.body)"
  local tree
  tree=$(cat /tmp/record.body)
  case "$tree" in "tree "*) tree=${tree#tree } ;; *) fail "record $kind answered: $tree" ;; esac
  local dir=/cas/rec-$calls
  caos get-hash "$tree" "$dir" || fail "reading the result of $kind"
  caos get "$dir" || fail "expanding the result of $kind"
  caos get "$dir/status" || fail "fetching the status of $kind"
  status=$(cat "$dir/status")
  recorded_head=$(caos hash "$dir/session")
  assert_oid "$recorded_head" "the session after $kind"
}

# The session as the server holds it, in the checkout the test tool keeps.
subjects() { # -> the commit subjects, newest first, on one line
  local head
  head=$($TOOL fetch --repo /tmp/repo --ref "$ref") || fail "fetching the session"
  head=${head#head }
  git -C /tmp/repo log --format=%s "$head" | tr '\n' ' '
}

# The transcript's roles, oldest first, and its newest entry's text.
roles() {
  local head
  head=$($TOOL fetch --repo /tmp/repo --ref "$ref") || fail "fetching the session"
  head=${head#head }
  $TOOL transcript --repo /tmp/repo --head "$head" \
    | while read -r _ role _; do printf '%s\n' "$role"; done | paste -sd,
}

newest_text() {
  local head
  head=$($TOOL fetch --repo /tmp/repo --ref "$ref") || fail "fetching the session"
  head=${head#head }
  $TOOL transcript --repo /tmp/repo --head "$head" | tail -1 \
    | { read -r _ _ _ _ encoded; printf '%s' "$encoded" | jq -r .; }
}

new_id() { od -An -N16 -tx1 /dev/urandom | tr -d ' \n'; }

stage "a session that does not exist yet"
llm_test_setup
conv="record-http-$(date +%s%N)-$$"
ref="refs/caos/v4/sessions/$(printf '%s' "$conv" | od -An -tx1 | tr -d ' \n')/head"
mkdir -p /tmp/repo
git -C /tmp/repo init -q 2>/dev/null || true
rm -rf /tmp/ws && mkdir -p /tmp/ws
echo "hello record" > /tmp/ws/greeting.txt
content=$(publish_tree /tmp/ws /cas/ws "publishing the content")

stage "the first prompt creates it, from the content it names"
p1=$(new_id)
record prompt "$p1" "read the greeting" "model=claude-code" "content:hash=$content"
[ "$status" = created ] || fail "the first prompt was '$status', not created"
# The prompt is all that is recorded: no turn is opened for it.
case "$(subjects)" in
  "message.append session.root "*) echo "  ok: $(subjects)" >&2 ;;
  *) fail "unexpected history: $(subjects)" ;;
esac

stage "the same event again writes nothing"
before=$recorded_head
record prompt "$p1" "read the greeting" "model=claude-code" "content:hash=$content"
[ "$status" = recorded ] || fail "a repeated prompt was '$status'"
[ "$recorded_head" = "$before" ] || fail "a repeated prompt moved the head"

stage "a tool call on the new session"
code=$(curl -sS -X POST -o /tmp/call.body -w '%{http_code}' \
  --data-urlencode "base:hash=$LLM_TEST_LLM_STEP" --data-urlencode "session=$conv" \
  --data-urlencode "tools-only=toolu_one" --data-urlencode "tool=read" \
  --data-urlencode 'arguments={"file-path":"greeting.txt"}' \
  --data-urlencode "salt=$SALT-call" "$server/eval/run") || fail "the tool call did not complete"
[ "$code" = 200 ] || fail "tool call: HTTP $code: $(cat /tmp/call.body)"

stage "a stop records the closing message, once"
[ "$(roles)" = user,assistant ] || fail "the call was not declared: $(roles)"
s1=$(new_id)
record stop "$s1" "I read it."
[ "$status" = recorded ] || fail "the stop was '$status'"
[ "$(roles)" = user,assistant,assistant ] || fail "the stop recorded $(roles)"
[ "$(newest_text)" = "I read it." ] || fail "the closing message is '$(newest_text)'"
record stop "$s1" "I read it."
[ "$status" = recorded ] || fail "a repeated stop was '$status'"
[ "$(roles)" = user,assistant,assistant ] || fail "a repeated stop recorded again"

stage "a stop with no closing message records nothing"
before=$recorded_head
record stop "$(new_id)" ""
[ "$status" = nothing ] || fail "an empty stop was '$status'"
[ "$recorded_head" = "$before" ] || fail "an empty stop moved the head"

stage "a second prompt, and a failure, are facts like any other"
p2=$(new_id)
record prompt "$p2" "do something else" "model=claude-code"
[ "$status" = recorded ] || fail "the second prompt was '$status'"
record failure "$(new_id)" "overloaded_error: try later"
[ "$status" = recorded ] || fail "the failure was '$status'"
[ "$(roles)" = user,assistant,assistant,user,system ] \
  || fail "the prompt and failure recorded $(roles)"
[ "$(newest_text)" = "overloaded_error: try later" ] \
  || fail "the failure message is '$(newest_text)'"

stage "a turn's call timings are one system entry, written once, with the stop"
timings=$'caos-timings v1\ntoolu_one\trun caos-std/read\t2026-12-03T01:30:44Z\t32.2s\tserver 32.2s (step 32.2s, decode 0.0s); step trace: 0000'
# They ride on the stop, in the same request, ahead of the closing message.
t1=$(new_id)
c1=$(new_id)
record stop "$c1" "Closing, with timings." "timings=$timings" "timings-message-id=$t1"
[ "$status" = recorded ] || fail "the stop with timings was '$status'"
[ "$(roles)" = user,assistant,assistant,user,system,system,assistant ] \
  || fail "the stop with timings recorded $(roles)"
[ "$(newest_text)" = "Closing, with timings." ] \
  || fail "the closing message is not the turn's last entry: '$(newest_text)'"
before=$recorded_head
record stop "$c1" "Closing, with timings." "timings=$timings" "timings-message-id=$t1"
[ "$status" = recorded ] || fail "a repeated stop with timings was '$status'"
[ "$recorded_head" = "$before" ] || fail "a repeated stop with timings moved the head"
# They are about the calls, not the closing message: with none, they still land,
# and as the entry's text exactly.
record stop "$(new_id)" "" "timings=$timings" "timings-message-id=$(new_id)"
[ "$status" = recorded ] || fail "timings alone were '$status'"
[ "$(roles)" = user,assistant,assistant,user,system,system,assistant,system ] \
  || fail "timings alone recorded $(roles)"
[ "$(newest_text)" = "$timings" ] || fail "the timings entry is '$(newest_text)'"
# Only a stop carries them.
code=$(curl -sS -X POST -o /tmp/badtimings.body -w '%{http_code}' \
  --data-urlencode "base:hash=$LLM_TEST_LLM_STEP" --data-urlencode "session=$conv" \
  --data-urlencode "record=failure" --data-urlencode "message-id=$(new_id)" \
  --data-urlencode "actor=tester" --data-urlencode "text=x" \
  --data-urlencode "timings=$timings" --data-urlencode "timings-message-id=$(new_id)" \
  "$server/eval/run") || fail "the failure with timings did not complete"
[ "$code" -ge 400 ] || fail "timings on a failure were accepted: $(cat /tmp/badtimings.body)"

stage "a stop for a session nobody created is refused"
code=$(curl -sS -X POST -o /tmp/none.body -w '%{http_code}' \
  --data-urlencode "base:hash=$LLM_TEST_LLM_STEP" --data-urlencode "session=no-such-$conv" \
  --data-urlencode "record=stop" --data-urlencode "message-id=$(new_id)" \
  --data-urlencode "actor=tester" --data-urlencode "text=x" "$server/eval/run") \
  || fail "the stop did not complete"
[ "$code" -ge 400 ] || fail "a stop with no session was accepted: $(cat /tmp/none.body)"

stage "the history is a valid spine"
head=$($TOOL fetch --repo /tmp/repo --ref "$ref")
assert_spine "${head#head }"

pass llm-record-http
