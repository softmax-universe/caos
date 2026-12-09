#!/bin/bash
# A scripted model, as the inner of an actor (std/actor/README.md): llm-step's
# `model-request` for a test. It is a pure function of its args:
#
#   script    response-N.json, the reply to the Nth distinct request
#   state     request-N.json, the requests answered so far
#   message   this request: the body llm-step would have sent to the API
#
# The reply is the scripted response; the new state also holds the request,
# which is how a test reads back what the model was sent. A request already in
# the state is answered again without being recorded twice, so a retried round
# is harmless (actor messages must be idempotent).
set -euo pipefail
shopt -s nullglob

fail() { echo "scripted-model: $*" >&2; exit 1; }

caos get /cas/args/message >/dev/null || fail "reading the message"
caos get /cas/args/state >/dev/null || fail "reading the state"
caos get -r /cas/args/script >/dev/null || fail "reading the script"

message=$(caos hash /cas/args/message)
mkdir -p /tmp/out/state
count=0
number=""
for seen in /cas/args/state/request-*.json; do
  name=${seen##*/}
  # A link to the entry: `caos put` records its hash without fetching it.
  ln -s "$seen" "/tmp/out/state/$name"
  count=$((count + 1))
  if [ "$(caos hash "$seen")" = "$message" ]; then
    number=${name#request-}
    number=${number%.json}
  fi
done
if [ -z "$number" ]; then
  number=$((count + 1))
  cp /cas/args/message "/tmp/out/state/request-$number.json"
fi

response=/cas/args/script/response-$number.json
[ -f "$response" ] || fail "request $number is not scripted: $(head -c 2000 /cas/args/message)"
cp "$response" /tmp/out/reply
caos put /tmp/out /cas/out >/dev/null || fail "publishing the reply"
