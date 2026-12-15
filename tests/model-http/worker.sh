#!/bin/bash
# shellcheck disable=SC1091,SC2034,SC2154
#
# tests/model-http: the model worker llm-step runs when its caller names no model
# of its own (std/model-http), seen from outside.
#
#   - A turn's round reaches the API named by `base-url`, through that worker:
#     the step holds no key and calls nothing (std/llm-step/src/main.rs,
#     `dispatch_model_round`), so a reply in the session is a round the worker
#     made.
#   - The worker is RESIDENT: the rounds of one session are handed to one
#     process, so a round starts no container after the first. Every round
#     leaves which of its process's jobs it was (`job <n>`, in its out-trace),
#     and a later turn of the session must show a job that is not the first.
set -euo pipefail

caos get /cas/args/common || { echo "FAIL: reading worker-common.sh" >&2; exit 1; }
# shellcheck disable=SC1090
source /cas/args/common

stage "stage the stub and fixtures"
llm_test_setup

rm -rf /tmp/ws
mkdir -p /tmp/ws
echo "hello" > /tmp/ws/greeting.txt
ws=$(publish_tree /tmp/ws /cas/ws "publishing the source tree")

# One toolless round per turn, so a turn is exactly one job for the worker.
TURNS=4
mkdir -p /tmp/stub
for ((turn = 1; turn <= TURNS; turn++)); do
  printf '{"content":[{"text":"Reply %s.","type":"text"}],"stop_reason":"end_turn"}' "$turn" \
    > "/tmp/stub/response-$turn.json"
done
start_stub /tmp/stub

new_llm_session model-http "$STUB_PORT" "$ws" \
  "You are a coding agent operating on a git source_tree."

# Which of its process's jobs the model worker said each round of one turn was
# (the <n> of its `job <n>` phase): the turn's trace names every out-trace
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

requests=()
for ((turn = 1; turn <= TURNS; turn++)); do
  stage "turn $turn"
  dispatch_turn "question $turn"
  wait_turn || fail "turn $turn never reached a terminal head"
  requests+=("$request")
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

stage "one process answered more than one round of the session"
# Every round is a job of the model worker, and says which. A round's out-trace
# arrives after its job ends, so look until each turn shows one. Then any turn
# after the first will do: a busy host may evict a process that is between
# jobs, and the next round then starts a new one, which is slower and not
# wrong. All of them starting anew is the worker not staying.
jobs=""
for ((attempt = 0; attempt < 120; attempt++)); do
  jobs=""
  seen=0
  for tree in "${requests[@]}"; do
    found=$(model_jobs "$tree")
    if [ -n "$found" ]; then seen=$((seen + 1)); fi
    jobs="$jobs ${found:-none}"
  done
  if [ "$seen" -eq "$TURNS" ]; then break; fi
  sleep 0.5
done
[ "$seen" -eq "$TURNS" ] \
  || fail "not every round left its model worker's timing (per turn:$jobs)"
stayed=""
for found in $jobs; do
  case "$found" in
    1 | none) ;;
    *) stayed=yes ;;
  esac
done
[ -n "$stayed" ] \
  || fail "no round was answered by a model worker that had stayed (per turn:$jobs)"

pass model-http
