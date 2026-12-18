#!/usr/bin/env bash
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }
commit() { git add -A && git -c user.email=test@caos -c user.name=caos commit -qm "$1"; }
mkcommit() {
  local tree=$1 message=$2 parent=${3:-}
  local parents=()
  if [ -n "$parent" ]; then parents=(-p "$parent"); fi
  git -c user.email=test@caos -c user.name=caos \
    commit-tree "$tree" "${parents[@]}" -m "$message"
}
remote_tip() {
  local lines
  lines=$(git ls-remote --refs caos "$1") || return 1
  [ -n "$lines" ] || return 1
  [ "${lines#*$'\n'}" = "$lines" ] || fail "remote advertised $1 more than once"
  printf '%s\n' "${lines%%[[:space:]]*}"
}

echo "== stage fixture and scripted LLM ==" >&2
"$CAOS_CLI" get DEEP-DEPS/llm-stub /tmp/llm-stub-entry \
  || fail "resolving std/llm-stub"
"$CAOS_CLI" get DEEP-DEPS/llm-test-tool /tmp/llm-test-tool-entry \
  || fail "resolving std/llm-test-tool"
stub_bin=/tmp/llm-stub-bin
TOOL=/tmp/llm-test-tool
install -m 755 /tmp/llm-stub-entry/bin/llm-stub "$stub_bin"
install -m 755 /tmp/llm-test-tool-entry/bin/llm-test-tool "$TOOL"

mkdir -p ws/notes
echo "hello notes" > ws/notes/todo.txt
commit "chat fixture"
git config user.name tester
git config user.email tester@example.com
base=$(mkcommit "HEAD:ws" "base")

TALK_TEXT="remote session reply"
mkdir stub
mkfifo stub/response-1.json

stub_pid=""
client_pid=""
cleanup() {
  if [ -n "$client_pid" ]; then kill "$client_pid" 2>/dev/null || true; fi
  if [ -n "$stub_pid" ]; then kill "$stub_pid" 2>/dev/null || true; fi
}
trap cleanup EXIT

for _ in 1 2 3 4 5; do
  port=$((20000 + RANDOM % 20000))
  "$stub_bin" "0.0.0.0:$port" "$PWD/stub" 2>stub/log &
  stub_pid=$!
  ready=0
  for _ in {1..400}; do
    if ! kill -0 "$stub_pid" 2>/dev/null; then break; fi
    if (exec 3<>"/dev/tcp/127.0.0.1/$port") 2>/dev/null; then
      ready=1
      break
    fi
    sleep 0.005
  done
  if [ "$ready" = 1 ]; then break; fi
  kill "$stub_pid" 2>/dev/null || true
  wait "$stub_pid" 2>/dev/null || true
  stub_pid=""
done
[ -n "$stub_pid" ] || fail "could not start llm-stub: $(cat stub/log)"

test_id="$(date +%s%N)-$$-$RANDOM"
conv="${test_id}-talk"
ref=$($TOOL ref --id "$conv")
ref=${ref#ref }
queued_conv="${test_id}-queued-chat"
queued_ref=$($TOOL ref --id "$queued_conv")
queued_ref=${queued_ref#ref }
bad_conv="${test_id}-bad-chat"
bad_ref=$($TOOL ref --id "$bad_conv")
bad_ref=${bad_ref#ref }
stub_host=${CAOS_STUB_HOST:-host.containers.internal}
# The step this session runs, named in the invocation rather than looked
# up under a path this client decided on. dev/cli-test stages the test's DEPS
# at ./DEEP-DEPS, so that is where this repo keeps it; `caos-std/llm-step` in a
# repo that mounted caos, `std/llm-step` in caos itself. `--llm-call` is not
# passed: only the tui generates titles, and an unused image arg is never
# resolved.
opts=(--model test-model --base-url "http://$stub_host:$port"
      --llm-step:@=DEEP-DEPS/llm-step)

echo "== request preparation fails before admission ==" >&2
STORE=/tmp/chat-offline-secrets
if "$CAOS_CLI" chat "$queued_conv" -m "hello" --base "$base" "${opts[@]}" 2>key.err; then
  fail "chat succeeded without its model secret"
fi
grep -q "anthropic-api-key" key.err || fail "missing-key error is unclear"
grep -qF "$CAOS_CLI secrets-init" key.err \
  || fail "missing-key error does not explain creating a store"
grep -qF "$CAOS_CLI secrets-push" key.err \
  || fail "missing-key error does not explain pushing it"
if remote_tip "$queued_ref" >/dev/null; then
  fail "request-preparation failure partially admitted a session"
fi
[ ! -e stub/request-1.json ] || fail "missing-key failure reached the LLM"

# Readers grant by locator: this repo's commit, and the step's path in it. The
# chat below evaluates the step from the clean worktree, which is that tree.
git push -q caos "HEAD:refs/heads/${test_id}-chat-offline" || fail "pushing the fixture commit"
key=$("$CAOS_CLI" secrets-init --dir="$STORE") || fail "secrets-init failed"
git config caos.secret-readers "$key"
step_at="git+http://caos.invalid/chat-offline?rev=$(git rev-parse HEAD)&dir=DEEP-DEPS/llm-step"
# THE MODEL KEY'S READER IS THE MODEL WORKER, std/model-http, which the step
# runs for every round and which is the only image that reads the key. The
# step reaches it as its own DEEP-DEPS mount; DEPS stages the same directory
# beside the step, and equal trees are equal programs (SPEC, "Readers"), so a
# grant on this path is a grant on the copy the step binds.
model_at="${step_at%dir=*}dir=DEEP-DEPS/model-http"
push() { "$CAOS_CLI" secrets-push --dir="$STORE" --server="$CAOS_SERVER_URL" >/dev/null; }
echo "== stale and mismatched model readers fail before admission ==" >&2
# The last of these is the step itself: a key granted to the step and not to
# its model worker reaches nothing that calls the model.
for dir in std/removed-llm-step DEEP-DEPS/llm-test-tool DEEP-DEPS/llm-step; do
  printf '%s\n' \
    'value=test-key' \
    'entropy=0123456789abcdef0123456789abcdef' \
    "reader:@@=${step_at%dir=*}dir=$dir" > "$STORE/anthropic-api-key"
  # Another credential still marks the model worker. Its hash must not
  # disguise the missing grant for the model key.
  printf '%s\n' \
    'value=unrelated-value' \
    'entropy=abcdef0123456789abcdef0123456789' \
    "reader:@@=$model_at" > "$STORE/unrelated-key"
  push || fail "secrets-push failed"
  if "$CAOS_CLI" chat "$queued_conv" -m "hello" --base "$base" "${opts[@]}" 2>reader.err; then
    fail "chat admitted a model key granted to $dir"
  fi
  grep -qF 'is not granted to this session' reader.err || fail "reader error is unclear"
  grep -qF 'reader:@=DEEP-DEPS/model-http' reader.err || fail "reader error omits the model worker to grant"
  if remote_tip "$queued_ref" >/dev/null; then
    fail "reader failure partially admitted a session"
  fi
  [ ! -e stub/request-1.json ] || fail "reader failure reached the LLM"
done
rm "$STORE/unrelated-key"
printf '%s\n' \
  'value=test-key' \
  'entropy=0123456789abcdef0123456789abcdef' \
  "reader:@@=$model_at" > "$STORE/anthropic-api-key"
push || fail "secrets-push failed"

echo "== a session-shaped base is refused ==" >&2
fake_output=$($TOOL root --repo "$PWD" --id "${test_id}-fake-base" --title fake)
fake_base=${fake_output#head }
if "$CAOS_CLI" chat "$bad_conv" -m "hello" --base "$fake_base" "${opts[@]}" 2>base.err; then
  fail "chat accepted a base descending from G3"
fi
grep -Eq 'G3|session' base.err || fail "session-base error is unclear"
if remote_tip "$bad_ref" >/dev/null; then
  fail "session-base failure created a session"
fi
[ ! -e stub/request-1.json ] || fail "session-base failure reached the LLM"

# THE TWO WAITS BELOW BOUND A QUEUE, NOT A LATENCY. The `talk` this starts
# dispatches a real llm-step job, and under `--test-salt` that job is COLD — the
# salt reaches this client through dev/cli-test, so its ArgTree is novel and a
# container has to be scheduled for it. In a full suite that container queues
# behind 41 other tests on a bounded runner pool, which is why 30s was enough
# while the request was answering from the memo and is not enough now: measured
# 20s standalone against a >30s wait for a slot under full-suite contention.
#
# Both loops exit the moment they succeed, so a generous bound costs nothing on a
# healthy run. The first also fails fast if the client dies, so only the second
# pays the full bound before reporting a genuine hang.
echo "== remote work survives loss of its submitting client ==" >&2
"$CAOS_CLI" talk --new -c "$conv" "fresh start" --base "$base" \
  "${opts[@]}" >talk.out 2>talk.err &
client_pid=$!
request_started=0
for _ in $(seq 1 600); do
  if [ -e stub/request-1.json ]; then
    request_started=1
    break
  fi
  if ! kill -0 "$client_pid" 2>/dev/null; then
    fail "client exited before the blocked request reached the LLM: $(cat talk.err)"
  fi
  sleep 0.2
done
[ "$request_started" -eq 1 ] || fail "request never reached the LLM"
kill "$client_pid" || fail "could not terminate the submitting client"
if wait "$client_pid"; then
  fail "terminated client unexpectedly exited successfully"
fi
client_pid=""

printf '{"content":[{"text":"%s","type":"text"}],"stop_reason":"end_turn"}' \
  "$TALK_TEXT" > stub/response-1.json

recovered=0
tip=""
seen=""
for _ in $(seq 1 480); do
  if remote=$(remote_tip "$ref") && [ "$remote" != "$seen" ]; then
    seen=$remote
    fetch_output=$($TOOL fetch --repo "$PWD" --ref "$ref") \
      || fail "fetching the changed session ref"
    tip=${fetch_output#head }
    transcript=$($TOOL transcript --repo "$PWD" --head "$tip")
    if grep -qF "$TALK_TEXT" <<<"$transcript"; then
      recovered=1
      break
    fi
  fi
  sleep 0.25
done
[ "$recovered" -eq 1 ] || fail "worker did not finish after client disconnect"

echo "== canonical refs, title, spine, source_tree, and request isolation ==" >&2
session_prefix=${ref%/head}
git ls-remote --refs caos "$session_prefix/*" > session.refs
[ "$(wc -l < session.refs)" -eq 1 ] \
  || fail "session does not have exactly one canonical ref"
session_key=$(printf '%s' "$conv" | od -An -v -tx1 | tr -d '[:space:]')
git ls-remote --refs caos \
  "refs/caos/v4/users/*/sessions/active/$session_key" > membership.refs
[ "$(wc -l < membership.refs)" -eq 1 ] \
  || fail "session does not have exactly one active creator membership"
[ "$($TOOL read --repo "$PWD" --head "$tip" --path .caos/title)" = "fresh start" ] \
  || fail "session title is wrong"

$TOOL parents --repo "$PWD" --head "$tip" --validate > talk.parents \
  || fail "invalid session spine"
last_kind=""
while read -r _spine_commit spine_kind; do
  last_kind=$spine_kind
done < talk.parents
[ "$last_kind" = session.root ] || fail "session spine did not end at its root"
[ "$(git rev-list --first-parent "$tip" | tail -1)" = a2519b3360c5b1ded9a8cb7e5869d32901eae743 ] \
  || fail "session spine did not end at G3"

# THE BASE IS THE SESSION'S OWN CONTENT, at the root -- not a source tree
# at `code/dirty`, which is what this asserted before. A session starts from a
# caos CLIENT repo (SPEC, "Agent/harness integration"): a pin and an `AGENTS.md`.
# That is session content, so it lands where
# the agent's file tools land, and `--base` seeds it directly.
#
# Read the same way `.caos/title` is read above, which is the point: there is
# no source tree to resolve and fetch, because there is no source tree until
# something is imported.
[ "$($TOOL read --repo "$PWD" --head "$tip" --path notes/todo.txt)" = "hello notes" ] \
  || fail "completed session lost its base content"
if $TOOL source-tree --repo "$PWD" --head "$tip" --name code/dirty >/dev/null 2>&1; then
  fail "session still carries a code/dirty source tree; --base seeds the root now"
fi

# Nothing in the session records the request that answered it; the
# client that started it says which.
request=$(grep -o '^\[request [0-9a-f]\{40\}\]$' talk.err | head -1) || true
request=${request#"[request "}
request=${request%]}
[ -n "$request" ] || fail "the client did not report the request it started: $(cat talk.err)"
# The server formed this ArgTree, so it is read from there: the one tree
# object, not the image closure a fetch would bring with it.
curl -fsS "$CAOS_SERVER_URL/object/$request" \
  | { IFS= read -r -d '' _header; cat; } \
  | git hash-object -w -t tree --stdin >/dev/null \
  || fail "reading the request's ArgTree from the server"
request_args=$(git ls-tree --name-only "$request")
if grep -qx 'api-key' <<<"$request_args"; then
  fail "session request still contains a curried API key"
fi
# THE KEY IS THE MODEL WORKER'S, NOT THE STEP'S. The step calls no API: it runs
# the model request the client gave it, std/model-http with the model's name
# curried on, and that worker's image is what the grant marked. So the step's own ArgTree carries no
# `secret-hash`, and is still isolated by the secret, because it names the
# marked image by hash. A curry node keeps its bindings under `args/`.
if grep -qx 'secret-hash' <<<"$request_args"; then
  fail "the step itself was granted a secret; the model key belongs to its model worker"
fi
server_tree() {
  curl -fsS "$CAOS_SERVER_URL/object/$1" \
    | { IFS= read -r -d '' _header; cat; } \
    | git hash-object -w -t tree --stdin >/dev/null
}
model_request=$(git rev-parse --verify -q "$request:model-request") \
  || fail "session request names no model request"
# The client curried `--model` and `--base-url` onto the worker as a LAYER
# (`curry_client_object`): the node binds those two under `args/`, and its
# `base` is a blob naming the worker's own tree, which the grant marked.
server_tree "$model_request" || fail "reading the model request from the server"
server_tree "$(git rev-parse "$model_request:args")" \
  || fail "reading the model request's bindings from the server"
bound=$(git ls-tree --name-only "$model_request:args")
grep -qx 'model' <<<"$bound" || fail "the model request binds no model name: $bound"
grep -qx 'base-url' <<<"$bound" || fail "the model request binds no base-url: $bound"
model_image=$(curl -fsS "$CAOS_SERVER_URL/object/$(git rev-parse "$model_request:base")" \
  | { IFS= read -r -d '' _header; cat; }) \
  || fail "reading which worker the model request is a curry of"
server_tree "$model_image" || fail "reading the model worker's image from the server"
model_args=$(git ls-tree --name-only "$model_image")
if grep -qx 'args' <<<"$model_args"; then
  server_tree "$(git rev-parse "$model_image:args")" \
    || fail "reading the model worker's bindings from the server"
  model_args=$(git ls-tree --name-only "$model_image:args")
fi
grep -qx 'secret-hash' <<<"$model_args" \
  || fail "the session's model worker is not isolated by its model secret"

echo "== a fresh client fetches and replays the session closure ==" >&2
server_url=$(git remote get-url caos)
mkdir fresh-reader
git -C fresh-reader init -q
git -C fresh-reader remote add caos "$server_url"
(
  cd fresh-reader
  "$CAOS_CLI" talk -c "$conv" --log > ../fresh-reader.log
)
grep -qF "tester: fresh start" fresh-reader.log \
  || fail "fresh client did not replay the selected session"
grep -qF "assistant: $TALK_TEXT" fresh-reader.log \
  || fail "fresh client could not fetch the selected session closure"

echo "chat-offline: ALL PASS" >&2
