#!/usr/bin/env bash
# Execute serve's storage bring-up with process/CLI doubles. No network, Nix,
# Python, sed, or awk required: this runs in std/bash as well as on a host.
set -euo pipefail
root=${1:?usage: lint-storage-isolation.sh ROOT}
fail() { printf 'FAIL: %s\n' "$*" >&2; exit 1; }
work=$(mktemp -d "${TMPDIR:-/tmp}/caos-storage-lint.XXXXXXXX")
trap 'rm -rf "$work"' EXIT
block=$work/block
copy=no
while IFS= read -r line; do
  case "$line" in
    '# --- redis:'*) copy=yes ;;
    '# --- server '*) break ;;
  esac
  if [ "$copy" = yes ]; then printf '%s\n' "$line" >> "$block"; fi
done < "$root/stack/serve"
[ -s "$block" ] || fail 'missing storage block'
CAOS_STACK_STATE=$work/state
mkdir -p "$CAOS_STACK_STATE"
CAOS_STACK_REDIS=yes
CAOS_STACK_REDIS_PERSIST=yes
CAOS_STACK_REDIS_PORT=16379
CAOS_STACK_REGISTRY=no
CAOS_STACK_WORKER_REDIS=yes
CAOS_STACK_RUNNER_REDIS_ADDR=caos-redis:6380
REDIS_ADDR=127.0.0.1:16379
pids=()
names=()
# Record exact startup argv without starting daemons. Passwords must appear in
# private files, not in either the Redis or registry command line.
start() {
  printf '%s\n' "$*" >> "$work/starts"
  pids+=("$$")
  names+=("$1")
}
redis-cli() {
  [ -n "${REDISCLI_AUTH:-}" ] || fail 'unauthenticated Redis probe'
  case " $* " in
    *' ping '*) printf 'PONG\n' ;;
    *' info persistence '*) printf 'loading:0\r\n' ;;
    *) fail 'unexpected Redis probe' ;;
  esac
}
# shellcheck source=/dev/null
source "$block"
[ "$(stat -c %a "$CAOS_STACK_STATE/redis-password")" = 600 ] || fail 'Redis password mode'
[ "$(stat -c %a "$CAOS_STACK_STATE/redis-auth.conf")" = 600 ] || fail 'Redis config mode'
password=$(cat "$CAOS_STACK_STATE/redis-password")
[ "${#password}" = 64 ] || fail 'Redis password entropy'
grep -F -- '--bind 127.0.0.1' "$work/starts" >/dev/null || fail 'server Redis not loopback-bound'
grep -F -- '--maxmemory-policy noeviction' "$work/starts" >/dev/null || fail 'server Redis evicts records'
grep -F -- 'worker-redis redis-server --port 6380' "$work/starts" >/dev/null || fail 'scratch Redis port'
[ "$WORKER_REDIS_ADDR" = caos-redis:6380 ] || fail 'scratch address'
if grep -F -- "$password" "$work/starts" >/dev/null; then fail 'password in argv'; fi
grep -F 'requirepass ' "$CAOS_STACK_STATE/redis-auth.conf" >/dev/null || fail 'Redis requires no password'
source "$block"
[ "$password" = "$(cat "$CAOS_STACK_STATE/redis-password")" ] || fail 'password rotates on restart'
# Files handed to workers are grants from the secrets store, never a default
# credential mount or the server password.
grep -F 'CAOS_REDIS_PASSWORD_FILE=' "$root/stack/serve" >/dev/null || fail 'server password file not wired'
if grep -F 'CAOS_REDIS_PASSWORD=' "$root/stack/serve" >/dev/null; then fail 'password exported or on argv'; fi
grep -F 'CAOS_WORKER_REDIS_ADDR="$WORKER_REDIS_ADDR"' "$root/stack/serve" >/dev/null || fail 'runner inherits server Redis'
grep -F 'start_runner_endpoint redis 11207 "127.0.0.1:$WORKER_REDIS_PORT"' "$root/stack/serve" >/dev/null || fail 'remote ticket exposes server Redis'
grep -F '0.0.0.0:6380=/tickets/redis' "$root/prod/runner/configuration.nix" >/dev/null || fail 'remote pin is not scratch'
grep -F 'CAOS_STACK_STATE="$run"' "$root/dev/stack-up" >/dev/null || fail 'dev credentials shared across runs'
grep -F 'CAOS_STACK_REDIS_PORT=16379' "$root/dev/stack-up" >/dev/null || fail 'dev Redis not local'
printf 'storage isolation: ALL PASS\n'
