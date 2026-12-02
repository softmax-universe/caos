#!/bin/bash
# lint-runner-auth.sh <root> — the runner protocol's auth, as stack/serve wires
# it (design/runner-protocol.md, "Wire protocol"). Checks a RULE, by running or
# reading the bring-up, not by restating a result:
#
#   1. the runner-token block generates a 0600, 256-bit token into the stack
#      state, keeps it across restarts, and prefers a given token or file;
#   2. every member that speaks the runner protocol (server, runnerd,
#      core-seeder-runner) is started holding it, and never as an `env`
#      argument (argv is world-readable);
#   3. the client caos:// endpoint splices to the server's PUBLIC listener,
#      never its main port, so the org's client ticket cannot reach /runner/*.
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }

root=${1:?usage: lint-runner-auth.sh <root>}
serve="$root/stack/serve"
[ -f "$serve" ] || fail "no stack/serve under $root"

# --- 1. the token block, run for real ---------------------------------------
block=$(mktemp)
scratch=$(mktemp -d)
trap 'rm -rf "$block" "$scratch"' EXIT
in_block=""
while IFS= read -r line; do
  if [[ "$line" == "# --- runner token"* ]]; then in_block=1; fi
  if [[ "$line" == "# The CLIENT-facing port"* ]]; then break; fi
  if [ -n "$in_block" ]; then printf '%s\n' "$line" >> "$block"; fi
done < "$serve"
[ -s "$block" ] || fail "no '# --- runner token' block in stack/serve"

run_block() { # <state dir> [VAR=value ...] — prints the token the block chose
  local state=$1
  shift
  env -i PATH="$PATH" CAOS_STACK_STATE="$state" "$@" bash -c '
    set -euo pipefail
    fail() { echo "serve: $*" >&2; exit 1; }
    source "$0"
    printf "%s" "$CAOS_RUNNER_TOKEN"
  ' "$block"
}

state="$scratch/state"
mkdir -p "$state"
first=$(run_block "$state")
if ! [[ "$first" =~ ^[0-9a-f]{64}$ ]]; then
  fail "generated token is not 64 hex chars: '$first'"
fi
mode=$(stat -c %a "$state/runner-token")
[ "$mode" = 600 ] || fail "runner-token is mode $mode, want 600"
second=$(run_block "$state")
[ "$first" = "$second" ] || fail "the token changed across a restart"
other="$scratch/other"
mkdir -p "$other"
[ "$(run_block "$other")" != "$first" ] || fail "two stacks generated the same token"
[ "$(run_block "$other" CAOS_RUNNER_TOKEN=given)" = given ] || fail "a given token was not used"
printf 'fromfile\n' > "$scratch/tok"
[ "$(run_block "$other" CAOS_RUNNER_TOKEN_FILE="$scratch/tok")" = fromfile ] \
  || fail "CAOS_RUNNER_TOKEN_FILE was not used"
if run_block "$other" CAOS_RUNNER_TOKEN_FILE="$scratch/missing" >/dev/null 2>&1; then
  fail "a missing CAOS_RUNNER_TOKEN_FILE did not fail the bring-up"
fi

# --- 2. who holds it ----------------------------------------------------------
for member in 'server' '"$name"' 'core-seeder-runner'; do
  if ! grep -qF "CAOS_RUNNER_TOKEN=\"\$CAOS_RUNNER_TOKEN\" start $member env" "$serve"; then
    fail "stack/serve does not start $member holding CAOS_RUNNER_TOKEN"
  fi
done
# `env NAME=value` puts the value in that process's argv until it execs: an
# assignment line continuing an `env \` command, as opposed to a prefix
# assignment on `start` or a plain shell assignment.
if grep -nE '^[[:space:]]+CAOS_RUNNER_TOKEN=[^ ]*[[:space:]]*\\$' "$serve"; then
  fail "CAOS_RUNNER_TOKEN passed as an env(1) argument (argv is world-readable)"
fi

# --- 3. the client endpoint never reaches the runner protocol -----------------
client=$(grep -A3 'start caos-iroh "' "$serve" | grep -- '--to' || true)
[ -n "$client" ] || fail "no client caos-iroh --to line in stack/serve"
if [[ "$client" != *'CAOS_STACK_PUBLIC_PORT'* ]]; then
  fail "the client caos:// endpoint does not splice to the public listener: $client"
fi
grep -qF 'CAOS_PUBLIC_ADDR="127.0.0.1:$CAOS_STACK_PUBLIC_PORT"' "$serve" \
  || fail "the server is not given its public listener"

echo "runner auth: ok" >&2
