#!/bin/bash
# The scripted model (scripted-model.sh) as a RESIDENT worker (design/daemons.md)
# instead of an actor: one process answers every request for its `affinity`,
# one at a time, so a model round is one job in a warm container.
#
#   script     response-N.json, the reply to the Nth distinct request
#   state-ref  the branch its requests are recorded on, as state/request-N.json
#   message    this request: the body llm-step would have sent to the API
#
# The server gives a key one owner and serializes its jobs, so nothing races for
# the branch. The branch is still what holds the state: a new process (after an
# eviction) loads it, and the test reads it back. The move is a compare-and-swap
# anyway, so a second writer would fail loudly instead of losing a request.
set -euo pipefail
shopt -s nullglob

fail() { echo "scripted-model: $*" >&2; exit 1; }
same() { [ "$(sha1sum < "$1")" = "$(sha1sum < "$2")" ]; }

state=/tmp/model-state
head=""
job=0

while true; do
  job=$((job + 1))
  caos get /cas/args/message >/dev/null || fail "reading the message"
  caos get /cas/args/state-ref >/dev/null || fail "reading --state-ref"
  caos get -r /cas/args/script >/dev/null || fail "reading the script"
  ref=$(cat /cas/args/state-ref)

  if [ -z "$head" ]; then
    mkdir -p "$state"
    rc=0
    caos ref-get "$ref" /cas/model-head || rc=$?
    case "$rc" in
      0)
        caos get -r /cas/model-head/state >/dev/null || fail "reading the recorded state"
        for seen in /cas/model-head/state/request-*.json; do cp "$seen" "$state/"; done
        head=$(caos hash /cas/model-head)
        ;;
      2) head=absent ;;
      *) fail "reading $ref" ;;
    esac
  fi

  count=0
  number=""
  for seen in "$state"/request-*.json; do
    count=$((count + 1))
    if same "$seen" /cas/args/message; then
      number=${seen##*/request-}
      number=${number%.json}
    fi
  done
  if [ -z "$number" ]; then
    number=$((count + 1))
    cp /cas/args/message "$state/request-$number.json"
    rm -rf /tmp/model-root
    mkdir -p /tmp/model-root
    cp -r "$state" /tmp/model-root/state
    caos put /tmp/model-root "/cas/model-root-$job" >/dev/null || fail "publishing the state"
    { printf 'tree %s\n' "$(caos hash "/cas/model-root-$job")"
      if [ "$head" != absent ]; then printf 'parent %s\n' "$head"; fi
      printf 'author model <model@caos> 0 +0000\ncommitter model <model@caos> 0 +0000\n\nmodel state\n'
    } > /tmp/model-commit
    new=$(caos put-commit /tmp/model-commit "/cas/model-commit-$job") || fail "minting the state commit"
    caos ref-set "$ref" --new:@="/cas/model-commit-$job" --expected="$head" \
      || fail "moving $ref"
    head=$new
  fi

  response=/cas/args/script/response-$number.json
  [ -f "$response" ] || fail "request $number is not scripted: $(head -c 2000 /cas/args/message)"
  # /tmp outlives a job here, and a copy out of /cas is read-only.
  rm -f /tmp/model-reply
  cp "$response" /tmp/model-reply
  caos put /tmp/model-reply /cas/out >/dev/null || fail "publishing the reply"

  # 0: the next request's args are at /cas/args. 10: leave.
  if caos next; then continue; fi
  rc=$?
  if [ "$rc" -eq 10 ]; then exit 0; fi
  exit "$rc"
done
