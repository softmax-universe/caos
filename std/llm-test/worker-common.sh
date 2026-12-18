#!/bin/bash
# Shared worker-side plumbing for the scripted v3 session tests.

fail() { echo "FAIL: $*" >&2; exit 1; }
# error: the test could not check what it is for, as opposed to `fail`, where it
# checked and the code was wrong: something outside caos, such as GitHub, did not
# answer. Said as ERROR so nobody hunts for a regression in a network outage.
error() { echo "ERROR: $*" >&2; exit 1; }

# call_id <name>: a scripted tool call id that is new under each --test-salt.
# A tool that declares `@request-id` is keyed by its call id when the model
# passes none (llm-step), and the salt reaches nothing else of that call, so a
# fixed id would replay the first run's answer under every later salt -- a
# GitHub outage included. Needs $SALT (llm_test_setup).
call_id() {
  local salt_hash
  salt_hash=$(printf '%s' "$SALT" | git hash-object --stdin) || fail "hashing the test salt"
  printf '%s-%s' "$1" "${salt_hash:0:12}"
}

# tool_results <request.json>: every tool result the request carries, one line
# each as `<id>[ (error)]: <text>`, cut short. For a failure message: the
# request files are gone once the test ends.
tool_results() {
  jq -r '.messages[].content | select(type == "array") | .[] | select(.type == "tool_result")
    | "\(.tool_use_id)\(if .is_error then " (error)" else "" end): \(.content
      | if type == "array" then map(.text? // "") | join(" ") else tostring end
      | gsub("\n"; " ") | .[0:300])"' "$1"
}

LLM_TEST_T0=$(date +%s%3N)
LLM_TEST_PIDS=()

stage() {
  echo "== $* == [+$(( $(date +%s%3N) - LLM_TEST_T0 ))ms]" | tee -a /tmp/stages >&2
}

pass() {
  local name=$1
  stage "done"
  { cat /tmp/stages; printf '%s: ALL PASS\n' "$name"; } > /tmp/report
  cat /tmp/report >&2
  caos put /tmp/report /cas/out
}

llm_test_cleanup() {
  local pid
  for pid in "${LLM_TEST_PIDS[@]:-}"; do
    kill "$pid" 2>/dev/null || true
  done
}
trap llm_test_cleanup EXIT

assert_oid() {
  [ "${#1}" -eq 40 ] || fail "$2 is not an oid: $1"
  case "$1" in *[!0-9a-f]*) fail "$2 is not an oid: $1" ;; esac
}

publish_tree() {
  local source=$1 destination=$2 failure=$3
  caos put "$source" "$destination" >/dev/null || fail "$failure"
  caos hash "$destination"
}

fetch_code() {
  local oid=$1 failure=$2
  git -c fetch.negotiationAlgorithm=noop fetch -q caos "$oid" || fail "$failure"
}

wait_for_file() {
  local path=$1 tries=${2:-300} attempt
  for ((attempt = 0; attempt < tries; attempt++)); do
    if [ -e "$path" ]; then return 0; fi
    sleep 0.2
  done
  return 1
}

LLM_TEST_TS=1700000000

llm_test_setup() {
  if [ -e /cas/args/stub ]; then
    caos get -r /cas/args/stub || fail "reading the llm-stub entry"
    stub_bin=/tmp/llm-stub
    install -m 755 /cas/args/stub/bin/llm-stub "$stub_bin" \
      || fail "staging llm-stub"
  fi
  caos get -r /cas/args/tool || fail "reading the llm-test-tool entry"
  caos get /cas/args/test-salt || fail "reading --test-salt"
  SALT=$(cat /cas/args/test-salt)
  TOOL=/tmp/llm-test-tool
  install -m 755 /cas/args/tool/bin/llm-test-tool "$TOOL" \
    || fail "staging llm-test-tool"
  [ -e /cas/args/secret-hash ] \
    || fail "this job carries no secret-hash: caos-tools/test must grant dev/worker-test the mock key"
  LLM_TEST_SECRET_HASH=$(caos hash /cas/args/secret-hash) \
    || fail "reading the secret-hash identity"
  LLM_TEST_LLM_STEP=$(caos hash /cas/args/llm-step) \
    || fail "reading the llm-step identity"
  assert_oid "$LLM_TEST_SECRET_HASH" "the secret-hash identity"
  assert_oid "$LLM_TEST_LLM_STEP" "the llm-step identity"

  local self ip names
  self=$(cat /etc/hostname) || fail "no /etc/hostname"
  stub_host=""
  while read -r ip names; do
    case " $names " in *" $self "*) stub_host=$ip; break ;; esac
  done < /etc/hosts
  [ -n "$stub_host" ] || fail "no /etc/hosts entry for $self"

  : "${CAOS_SERVER_URL:?these tests need CAOS_SERVER_URL from the runner}"
  rm -rf /tmp/repo
  mkdir -p /tmp/repo
  cd /tmp/repo || fail "entering the test repository"
  git init -q .
  git config gc.auto 0
  git remote add caos "$CAOS_SERVER_URL"
  LLM_TEST_NEW_SESSION=1
}

start_stub() {
  local fixture_dir=$1 pid_variable=${2:-STUB_PID} port_variable=${3:-STUB_PORT}
  local candidate_pid candidate_port ready

  for _ in 1 2 3 4 5; do
    candidate_port=$((20000 + RANDOM % 20000))
    "$stub_bin" "0.0.0.0:$candidate_port" "$fixture_dir" 2>"$fixture_dir/log" &
    candidate_pid=$!
    ready=0
    for _ in {1..400}; do
      if ! kill -0 "$candidate_pid" 2>/dev/null; then break; fi
      if (exec 3<>"/dev/tcp/127.0.0.1/$candidate_port") 2>/dev/null; then
        ready=1
        break
      fi
      sleep 0.005
    done
    if [ "$ready" = 1 ]; then
      LLM_TEST_PIDS+=("$candidate_pid")
      printf -v "$pid_variable" '%s' "$candidate_pid"
      printf -v "$port_variable" '%s' "$candidate_port"
      return
    fi
    kill "$candidate_pid" 2>/dev/null || true
    wait "$candidate_pid" 2>/dev/null || true
  done

  fail "could not start llm-stub for $fixture_dir: $(cat "$fixture_dir/log")"
}

mint_commit() {
  local dst=$1 tree=$2 message=$3
  shift 3
  local p
  { printf 'tree %s\n' "$tree"
    for p in "$@"; do printf 'parent %s\n' "$p"; done
    printf 'author caos <test@caos> %s +0000\n' "$LLM_TEST_TS"
    printf 'committer caos <test@caos> %s +0000\n' "$LLM_TEST_TS"
    printf '\n%s\n' "$message"
  } > /tmp/llm-test-commit
  caos put-commit /tmp/llm-test-commit "$dst" || fail "minting $dst"
}

new_llm_session() {
  local suffix=$1 stub_port=$2 tree=$3 system=${4:-You are a coding agent.}
  local existing_base=${5:-} curry_failure=${6:-currying llm-step} test_run_id
  test_run_id="$(date +%s%N)-$$-$RANDOM"
  # A test that must know the session id before the session exists (to script
  # replies that name a child of it) picks the id first, as LLM_TEST_CONV.
  conv=${LLM_TEST_CONV:-"${test_run_id}-${suffix}"}
  LLM_TEST_CONV=""
  session_ref=""
  LLM_TEST_ROOT_WORKSPACE=""
  if [ "$tree" != - ]; then
    base=$(mint_commit "/cas/conv-base-$suffix" "$tree" "base ($SALT)")
    LLM_TEST_ROOT_WORKSPACE=$base
  elif [ -n "$existing_base" ]; then
    base=$existing_base
    LLM_TEST_ROOT_WORKSPACE=$base
  fi
  head=""
  LLM_TEST_NEW_SESSION=1
  curry_llm "$suffix" "$stub_port" "$system" "$curry_failure"
}

# curry_llm <suffix> <stub port | scripted> <system> [failure]: `llm`, the
# llm-step configuration of session `conv`. `scripted` names the scripted
# model `model`. A later turn of a session may be admitted with a new one.
curry_llm() {
  local suffix=$1 stub_port=$2 system=$3 curry_failure=${4:-currying llm-step}
  printf '%s' "$system" > /tmp/system.txt
  caos put /tmp/system.txt "/cas/system-$suffix" >/dev/null || fail "publishing the system prompt"
  # The step is given its model as a request with the model's name bound on
  # it: the scripted one (`scripted_model`), or std/model-http pointed at the
  # test's stub, which such a test binds as its `model-http` argument.
  local request=${model:-}
  if [ "$stub_port" != scripted ]; then
    caos get /cas/args/model-http >/dev/null \
      || fail "reading --model-http: a test that stubs the API binds std/model-http"
    request=$(caos curry --base:@=/cas/args/model-http --model=test-model \
      --base-url="http://$stub_host:$stub_port") || fail "currying the model worker"
  fi
  # `affinity` is the session, as the client passes it: one resident llm-step
  # answers every step of a session (std/llm-step/src/main.rs, `main`).
  llm=$(caos curry --base:hash="$LLM_TEST_LLM_STEP" \
    --system:@="/cas/system-$suffix" \
    --model-request:hash="$request" --session="$conv" --affinity="$conv") \
    || fail "$curry_failure"
}

# --- Scripted model and staged turns -----------------------------------------
#
# A test that scripts the model up front needs no server of its own, so it need
# not stay alive while its turn runs. It runs as STAGES, each a new container:
# one starts a turn with `turn_then <stage>` and exits, and the server runs that
# stage once the turn has ended. `ref_then` does the same for a ref that some
# other job moves. Nothing waits and nothing polls.

STAGE=start
step=none
model_ref=none
if [ -e /cas/args/stage ]; then
  caos get /cas/args/stage || fail "reading --stage"
  STAGE=$(cat /cas/args/stage)
fi

carried() {
  caos get "/cas/args/$1" >/dev/null || fail "reading --$1"
  cat "/cas/args/$1"
}

# scripted_model <suffix> <dir>: the model whose Nth reply is
# <dir>/response-N.json, as the request template `model` for llm-step's
# `model-request` (pass `scripted` as new_llm_session's stub port). It is an
# actor (std/actor) whose inner is std/model-scripted's program with this
# script, and whose state is the branch `model_ref`: that is where each request
# it answers is recorded. Both the wrapper and the inner are resident, keyed by
# that branch, so a model round after the first starts no container.
scripted_model() {
  local suffix=$1 dir=$2 inner
  caos put "$dir" "/cas/script-$suffix" >/dev/null || fail "publishing the model script"
  model_ref="refs/heads/actors/llm-test-$(date +%s%N)-$$-$RANDOM-$suffix"
  # --model-scripted is the actor wrapper, curried with the inner's image as
  # `impl`; a curried template keeps what it binds under args/.
  caos get /cas/args/model-scripted >/dev/null || fail "reading --model-scripted"
  caos get /cas/args/model-scripted/args >/dev/null || fail "reading --model-scripted's bindings"
  inner=$(caos curry --base:@=/cas/args/model-scripted/args/impl \
    --script:@="/cas/script-$suffix" --affinity="$model_ref") \
    || fail "currying the scripted model's inner"
  # `model` is the name llm-step asks it for, which the step reads off the
  # request it is given (std/llm-step/src/main.rs, `model_name`).
  model=$(caos curry --base:@=/cas/args/model-scripted --model=test-model \
    --state-ref="$model_ref" --affinity="$model_ref" --inner:hash="$inner") \
    || fail "currying the scripted model"
}

# renamed_model <name>: the scripted model `model` under another name: the
# same script and the same branch of requests.
renamed_model() {
  caos curry --unbind=model --base:hash="$model" --model="$1" \
    || fail "renaming the scripted model to $1"
}

# seed_model: record a first state on the model's branch before it is ever
# called, so its process starts the way one does after an eviction: by
# loading the branch. Call it after scripted_model.
seed_model() {
  rm -rf /tmp/model-seed
  mkdir -p /tmp/model-seed/state
  echo "seeded" > /tmp/model-seed/state/log
  caos put /tmp/model-seed /cas/model-seed >/dev/null || fail "publishing the model seed"
  mint_commit /cas/model-seed-commit "$(caos hash /cas/model-seed)" "model state" >/dev/null
  caos ref-set "$model_ref" --new:@=/cas/model-seed-commit --expected=absent \
    || fail "seeding $model_ref"
}

# model_requests <dir>: the requests the scripted model answered, as
# <dir>/request-N.json.
model_requests() {
  local dir=$1 tip name
  mkdir -p "$dir"
  tip=$(remote_tip "$model_ref") || fail "the scripted model was never called"
  fetch_code "$tip" "fetching the scripted model's state"
  while read -r name; do
    git show "$tip:state/$name" > "$dir/$name" || fail "reading $name"
  done < <(git ls-tree --name-only "$tip:state")
}

# next_stage <stage> [--name=value ...]: this test as the request for <stage>.
# The session is carried to that stage, with any extra args and every variable
# named in LLM_TEST_CARRY that is set.
next_stage() {
  local next=$1 name arg
  shift
  # What an earlier stage carried here (and what it waited for) is replaced.
  local -a keep
  keep=(--run-started="$(date +%s%3N)" --test-started="${LLM_TEST_STARTED:-$LLM_TEST_T0}")
  for name in stage conv llm session-ref request human step model-ref session-base \
    result absent run-started test-started; do
    if [ -e "/cas/args/$name" ]; then keep+=(--unbind="$name"); fi
  done
  keep+=(--stage="$next" --conv="$conv" --llm:hash="$llm"
    --session-ref="$session_ref" --request="$request" --human="$human"
    --step="$step" --model-ref="$model_ref")
  if [ -n "${base:-}" ]; then keep+=(--session-base="$base"); fi
  for name in ${LLM_TEST_CARRY:-}; do
    arg="carry-${name//_/-}"
    if [ -e "/cas/args/$arg" ]; then keep+=(--unbind="$arg"); fi
    if [ -n "${!name:-}" ]; then keep+=("--$arg=${!name}"); fi
  done
  caos curry --base:hash="$(caos hash /cas/args)" "${keep[@]}" "$@"
}

# run_then <request> <stage> [--name=value ...]: run <request> and continue this
# test at <stage> when it has ended.
run_then() {
  local run=$1 next=$2 me
  shift 2
  step=$run
  me=$(next_stage "$next" "$@") || fail "currying stage $next"
  stage "request $run, then $next"
  caos run-request-then "$run" --then:hash="$me" || fail "dispatching $run"
  exit 0
}

# ref_then <ref> <expected> <stage> [--name=value ...]: continue this test at
# <stage> once <ref> holds something other than <expected> (a commit, or
# `absent`). The server waits (design/refs.md, "Waiting"); no container does.
# The stage finds the ref's new commit at /cas/args/result.
ref_then() {
  local ref=$1 expected=$2 next=$3 me
  shift 3
  me=$(next_stage "$next" "$@") || fail "currying stage $next"
  stage "waiting for $ref to leave $expected, then $next"
  caos ref-then "$ref" --expected="$expected" --then:hash="$me" || fail "waiting on $ref"
  exit 0
}

# hook_request <stage> [--name=value ...]: this test at <stage> as a request,
# for the scripted model to run before it answers (`before-N` in its script).
# The script is written before the session exists, so such a stage is given
# only what is known by then: it calls llm_test_setup and nothing resumes it.
hook_request() {
  local next=$1
  shift
  [ ! -e /cas/args/stage ] || fail "hook_request is for the first stage"
  caos prepare-request --base:hash="$(caos hash /cas/args)" --stage="$next" "$@" \
    || fail "preparing the $next request"
}

# session_ref_of <session id>: the ref a session's head is on.
session_ref_of() {
  local out
  out=$($TOOL ref --id "$1") || fail "forming the session ref of $1"
  printf '%s\n' "${out#ref }"
}

# turn_then <stage> [--name=value ...]: run the admitted turn, then <stage>,
# which picks the session up with `resume_session`.
turn_then() {
  local next=$1
  shift
  run_then "$request" "$next" "$@"
}

# call_then <stage> <call>: run the step for one DECLARED call and nothing else
# (`--tools-only`), then <stage>, which picks it up with `resume_call`. A fresh
# arg tree each time, naming the prompt's request by `--run`: the request itself
# is one ArgTree, so a second call that reused it would be answered from the
# first's memo.
call_then() {
  local next=$1 call=$2 step
  step=$(caos prepare-request --base:hash="$llm" --head:commit="$human" \
    --run="$request" --tools-only="$call") \
    || fail "preparing the tools-only run for $call"
  run_then "$step" "$next"
}

# What run_then carried to this stage.
restore_session() {
  local name arg
  conv=$(carried conv)
  llm=$(caos hash /cas/args/llm) || fail "reading --llm"
  session_ref=$(carried session-ref)
  request=$(carried request)
  human=$(carried human)
  step=$(carried step)
  model_ref=$(carried model-ref)
  base=""
  if [ -e /cas/args/session-base ]; then base=$(carried session-base); fi
  for name in ${LLM_TEST_CARRY:-}; do
    arg="carry-${name//_/-}"
    if [ -e "/cas/args/$arg" ]; then printf -v "$name" '%s' "$(carried "$arg")"; fi
  done
  LLM_TEST_NEW_SESSION=0
  LLM_TEST_STARTED=$(carried test-started)
  stage "stage $STAGE: the run took $((LLM_TEST_T0 - $(carried run-started)))ms, test at $((LLM_TEST_T0 - LLM_TEST_STARTED))ms"
}

# The session of the turn that led to this stage, at its terminal head.
resume_session() {
  restore_session
  # The turn has ended, so this reads its outcome without waiting.
  wait_turn 30 >/dev/null
}

# resume_call <call> <status>: the session after the step `call_then` ran, whose
# call must have ended with <status>: `complete` for a call that ran (a tool's
# own refusal is a complete call with an error result), `failed` for one the
# harness refused before it ran, or `any` for either (CALL_STATUS says which).
# Its observation is left at
# /tmp/<call>.observation.
resume_call() {
  local call=$1 want=$2 status
  restore_session
  head=$($TOOL fetch --repo /tmp/repo --ref "$session_ref") \
    || fail "fetching the session after $call"
  head=${head#head }
  assert_oid "$head" "the session head after $call"
  status=$($TOOL tools --repo /tmp/repo --head "$head" \
    | jq -r --arg id "$call" 'select(.id == $id) | .status') || status=""
  $TOOL tool-observation --repo /tmp/repo --head "$head" --id "$call" \
    > "/tmp/$call.observation" 2>/tmp/observation.err || true
  CALL_STATUS=$status
  case "$want:$status" in any:complete | any:failed | "$status:$status") return 0 ;; esac
  cat "/tmp/$call.observation" /tmp/observation.err >&2 || true
  fail "call $call ended ${status:-with no record}, not $want"
}

# The scripted model was never asked anything.
assert_model_unused() {
  if remote_tip "$model_ref" >/dev/null; then fail "$1"; fi
}

admit_turn() {
  local message=$1 output username key value
  local parsed_head="" parsed_request="" parsed_human="" parsed_ref=""
  local -a turn_args
  username=${LLM_TEST_USERNAME:-tester}
  turn_args=(turn --repo /tmp/repo --id "$conv" --user "$username" --title "$conv"
    --actor "$username" --text "$message" --secret-hash "$LLM_TEST_SECRET_HASH"
    --configuration "$llm")
  if [ "$LLM_TEST_NEW_SESSION" -eq 1 ]; then
    if [ -n "$LLM_TEST_ROOT_WORKSPACE" ]; then
      turn_args+=(--source-tree "main=$LLM_TEST_ROOT_WORKSPACE")
    fi
  else
    turn_args+=(--head "$head")
  fi
  output=$($TOOL "${turn_args[@]}") || fail "admitting and publishing the turn"
  while read -r key value; do
    case "$key" in
      head) parsed_head=$value ;;
      request) parsed_request=$value ;;
      human) parsed_human=$value ;;
      ref) parsed_ref=$value ;;
    esac
  done <<<"$output"
  assert_oid "$parsed_head" "the admitted session head"
  assert_oid "$parsed_request" "the prepared turn request"
  assert_oid "$parsed_human" "the human message head"
  [ -n "$parsed_ref" ] || fail "the turn helper did not report the session ref"
  admitted=$parsed_head
  request=$parsed_request
  # The prompt the request answers: the head it was prepared with (`--head`).
  human=$parsed_human
  session_ref=$parsed_ref
  head=$admitted
  LLM_TEST_NEW_SESSION=0
}

start_turn() {
  stage "turn request $request"
  caos sub-run "$request" >/dev/null || fail "dispatching the turn"
}

dispatch_turn() {
  admit_turn "$1"
  start_turn
}

remote_tip() {
  local line
  line=$(git ls-remote --refs caos "$1") || return 1
  [ -n "$line" ] || return 1
  printf '%s\n' "${line%%[[:space:]]*}"
}

dump_session() {
  local parent_ref=$1 parent_request=$2 parent_tip payload child_id child_ref child_tip child_request
  echo "--- diagnostics: parent and child state ---" >&2; parent_tip=$(remote_tip "$parent_ref") || parent_tip=""
  $TOOL fetch --repo /tmp/repo --ref "$parent_ref" >&2 || true;
  $TOOL tools --repo /tmp/repo --head "$parent_tip" > /tmp/parent-tools.jsonl 2>&2 || true; cat /tmp/parent-tools.jsonl >&2 || true
  echo "--- parent tool observations ---" >&2; jq -r '.result.observation // .result.error // empty' /tmp/parent-tools.jsonl 2>/dev/null | while read -r payload; do echo "[$payload]" >&2; $TOOL read --repo /tmp/repo --head "$parent_tip" --path "$payload" >&2 || true; echo >&2; done || true
  echo "--- parent transcript ---" >&2; $TOOL transcript --repo /tmp/repo --head "$parent_tip" >&2 || true
  echo "--- parent run trace ---" >&2; curl -s "$CAOS_SERVER_URL/status/$parent_request?all=1" 2>/dev/null | head -c 6000 >&2 || true; echo >&2
  $TOOL children --repo /tmp/repo --head "$parent_tip" > /tmp/children.jsonl 2>&2 || true; cat /tmp/children.jsonl >&2 || true; child_id=$(jq -r '.id' /tmp/children.jsonl 2>/dev/null | head -1) || true
  if [ -n "$child_id" ]; then
    child_ref=$($TOOL ref --id "$child_id") || child_ref=""; child_ref=${child_ref#ref }
    child_tip=$($TOOL fetch --repo /tmp/repo --ref "$child_ref" 2>&2) || child_tip=""; child_tip=${child_tip#head }
    echo "child ref $child_ref tip ${child_tip:-absent}" >&2
    if [ -n "$child_tip" ]; then $TOOL transcript --repo /tmp/repo --head "$child_tip" >&2 || true; fi
    child_request=$(jq -r '.request' /tmp/children.jsonl 2>/dev/null | head -1) || true
    echo "--- child run trace ---" >&2; curl -s "$CAOS_SERVER_URL/status/$child_request?all=1" 2>/dev/null | head -c 6000 >&2 || true; echo >&2
  fi
}

wait_turn() {
  local limit=${1:-120} output rc=0 key value terminal="" status=""
  output=$($TOOL wait-terminal --repo /tmp/repo --ref "$session_ref" \
    --request "$request" --timeout-secs "$limit") || rc=$?
  while read -r key value; do
    case "$key" in
      head) terminal=$value ;;
      status) status=$value ;;
      error) echo "request error: $value" >&2 ;;
    esac
  done <<<"$output"
  if [ "$rc" -ne 0 ]; then
    fail "the turn did not finish successfully (status ${status:-unknown}, exit $rc)"
  fi
  [ "$status" = idle ] || fail "the turn ended with status ${status:-unknown}"
  assert_oid "$terminal" "the terminal session head"
  stage "turn ended"
  head=$terminal
  printf '%s\n' "$terminal"
}

record() {
  $TOOL read --repo /tmp/repo --head "$1" --path "$2"
}

source_tree_commit() {
  local session_head=$1 name=${2:-main} output key value commit=""
  output=$($TOOL source-tree --repo /tmp/repo --head "$session_head" --name "$name") \
    || fail "reading source_tree $name"
  while read -r key value; do
    if [ "$key" = commit ]; then commit=$value; fi
  done <<<"$output"
  assert_oid "$commit" "source_tree $name"
  printf '%s\n' "$commit"
}

assert_spine() {
  local session_head=$1 parents last="" oid kind
  parents=$($TOOL parents --repo /tmp/repo --head "$session_head" --validate) \
    || fail "walking the session spine"
  while read -r oid kind; do
    assert_oid "$oid" "spine commit"
    [ -n "$kind" ] || fail "spine commit $oid has no registered kind"
    last=$kind
  done <<<"$parents"
  [ "$last" = session.root ] || fail "the session spine did not end at its root"
}

transcript_text() {
  local session_head=$1 _ordinal _role _actor _message_id encoded
  while read -r _ordinal _role _actor _message_id encoded; do
    printf '%s\n' "$encoded" | jq -r .
  done < <($TOOL transcript --repo /tmp/repo --head "$session_head")
}
