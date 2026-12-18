#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
#
# The stub model is reached through std/model-http, with the mock key the test
# stack grants it (tests/mock-key-readers).
#
# tests/model-http: std/model-http, the model worker for an Anthropic API key,
# seen from outside, as a step runs it when given it as its `model-request`.
#
#   - A turn's round reaches the API named by `base-url`, through that worker:
#     the step holds no key and calls nothing (std/llm-step/src/main.rs,
#     `dispatch_model_round`), so a reply in the session is a round the worker
#     made.
#   - The worker is RESIDENT: the rounds of one session are handed to one
#     process, so a round starts no container after the first. Every round
#     leaves which of its process's jobs it was (`job <n>`, in its out-trace),
#     and of several rounds asked at once, one must not be the first.
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

stage "stage the stub and fixtures"
llm_test_setup

stage "a ready model request is this worker with a name and an address bound"
# std/model-api-anthropic-opus-4-8, as this test's expression reaches it by
# path. llm-step reads `model` off a request exactly here (`model_name`).
for bound in model base-url; do
  caos get /cas/args/model-api >/dev/null && caos get /cas/args/model-api/args >/dev/null \
    && caos get "/cas/args/model-api/args/$bound" >/dev/null \
    || fail "the ready model request binds no $bound"
done
[ "$(cat /cas/args/model-api/args/model)" = claude-opus-4-8 ] \
  || fail "the ready model request names $(cat /cas/args/model-api/args/model)"
[ "$(cat /cas/args/model-api/args/base-url)" = https://api.anthropic.com ] \
  || fail "the ready model request's address is $(cat /cas/args/model-api/args/base-url)"

rm -rf /tmp/ws
mkdir -p /tmp/ws
echo "hello" > /tmp/ws/greeting.txt
ws=$(publish_tree /tmp/ws /cas/ws "publishing the source tree")

# One toolless round per turn, so a turn is exactly one job for the worker.
TURNS=2
# Rounds asked of the worker directly, at once, for one instance.
BATCH=4
mkdir -p /tmp/stub
for ((turn = 1; turn <= TURNS + BATCH; turn++)); do
  printf '{"content":[{"text":"Reply %s.","type":"text"}],"stop_reason":"end_turn"}' "$turn" \
    > "/tmp/stub/response-$turn.json"
done
start_stub /tmp/stub

new_llm_session model-http "$STUB_PORT" "$ws" \
  "You are a coding agent operating on a git source_tree."

# Which of its process's jobs the model worker said the round under one request
# was (the <n> of its `job <n>` phase): the request's trace names every out-trace
# under it, and the worker's are the ones that start with its header. Empty
# until the round's job has ended.
model_jobs() {
  local tree=$1 oid
  curl -fsS "$CAOS_SERVER_URL/status/$tree?all=1" > /tmp/turn-status.json 2>/dev/null || true
  for oid in $(jq -r '[.. | objects | .out_trace? // empty | .[]?] | unique | .[]' \
    /tmp/turn-status.json 2>/dev/null || true); do
    if [ ! -f "/tmp/trace-$oid" ]; then
      caos get-hash "$oid" "/cas/trace-$oid" 2>/dev/null || continue
      cp "/cas/trace-$oid" "/tmp/trace-$oid" 2>/dev/null || continue
    fi
    [ "$(head -n1 "/tmp/trace-$oid")" = "model-http timing v1" ] || continue
    grep -E $'\tjob [0-9]+$' "/tmp/trace-$oid" | cut -f2 | cut -d' ' -f2 || true
  done
}


for ((turn = 1; turn <= TURNS; turn++)); do
  stage "turn $turn"
  dispatch_turn "question $turn"
  wait_turn || fail "turn $turn never reached a terminal head"
  [ -f "/tmp/stub/request-$turn.json" ] || fail "turn $turn's round never reached the API"
  grep -qF "question $turn" "/tmp/stub/request-$turn.json" \
    || fail "turn $turn's round did not carry its prompt"
  assistant_text=""
  while read -r _ role _ _ encoded; do
    if [ "$role" = assistant ]; then assistant_text=$(printf '%s' "$encoded" | jq -r .); fi
  done < <($TOOL transcript --repo /tmp/repo --head "$head")
  [ "$assistant_text" = "Reply $turn." ] \
    || fail "turn $turn's reply is not in the session: $assistant_text"
done
[ ! -f "/tmp/stub/request-$((TURNS + 1)).json" ] || fail "a round was sent that no turn asked for"

stage "one process answers the rounds of one instance"
# The worker itself, asked BATCH rounds for one instance at once, the way
# tests/resident asks its daemon. Sent together, the later rounds are waiting
# when the first ends, so the process that answered it is handed the next and
# never parks: a process that parks between jobs may be evicted on a busy host
# (design/daemons.md), which is why the turns above are not what is measured.
# Every round leaves which of its process's jobs it was, and with one process
# per round every one of them would be the first.
instance="model-http-test-$(date +%s%N)-$$-$RANDOM"
batch=()
for ((round = 1; round <= BATCH; round++)); do
  printf '{"model":"test-model","max_tokens":16,"messages":[{"role":"user","content":"batch %s"}]}' \
    "$round" > "/tmp/batch-$round.json"
  caos put "/tmp/batch-$round.json" "/cas/batch-$round" >/dev/null \
    || fail "publishing batch round $round"
  batch+=("$(caos prepare-request --base:@=/cas/args/model-http \
    --message:@="/cas/batch-$round" --request-id="$instance-$round" \
    --base-url="http://$stub_host:$STUB_PORT" --affinity="$instance")") \
    || fail "preparing batch round $round"
done
for tree in "${batch[@]}"; do
  caos sub-run "$tree" >/dev/null || fail "dispatching batch round $tree"
done
wait_for_file "/tmp/stub/request-$((TURNS + BATCH)).json" 900 \
  || fail "the batch's rounds did not all reach the API"
# A round's out-trace arrives after its job ends, so look until each shows one.
jobs=""
seen=0
for ((attempt = 0; attempt < 240; attempt++)); do
  jobs=""
  seen=0
  for tree in "${batch[@]}"; do
    found=$(model_jobs "$tree")
    if [ -n "$found" ]; then seen=$((seen + 1)); fi
    jobs="$jobs ${found:-none}"
  done
  if [ "$seen" -eq "$BATCH" ]; then break; fi
  sleep 0.5
done
[ "$seen" -eq "$BATCH" ] \
  || fail "not every round left its model worker's timing (per round:$jobs)"
stayed=""
for found in $jobs; do
  case "$found" in
    1 | none) ;;
    *) stayed=yes ;;
  esac
done
[ -n "$stayed" ] \
  || fail "no round was answered by a model worker that had stayed (per round:$jobs)"
echo "  ok: jobs per round:$jobs" >&2

pass model-http
