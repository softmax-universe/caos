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
    '# --- registry:'*) copy=yes ;;
    '# --- server '*) break ;;
  esac
  if [ "$copy" = yes ]; then printf '%s\n' "$line" >> "$block"; fi
done < "$root/stack/serve"
[ -s "$block" ] || fail 'missing storage block'
CAOS_STACK_STATE=$work/state
mkdir -p "$CAOS_STACK_STATE"
CAOS_STACK_REGISTRY=yes
pids=()
names=()
# Record exact startup argv without starting daemons. Passwords must appear in
# private files, not in either the Redis or registry command line.
start() {
  printf '%s\n' "$*" >> "$work/starts"
  pids+=("$$")
  names+=("$1")
}
htpasswd() {
  [ "$*" = '-niB caos' ] || fail 'htpasswd password on argv or bcrypt missing'
  local password
  IFS= read -r password || true
  [ -n "$password" ] || fail 'no htpasswd stdin'
  printf 'caos:TEST-DOUBLE\n'
}
curl() {
  case "$*" in
    *':5001/v2/'*) printf 401 ;;
    *':5000/v2/'*) printf 200 ;;
    *) fail 'unexpected registry probe' ;;
  esac
}
# shellcheck source=/dev/null
source "$block"
[ "$(stat -c %a "$REGISTRY_AUTH_FILE")" = 600 ] || fail 'registry credential mode'
[ "$(stat -c %a "$CAOS_STACK_STATE/registry-auth")" = 700 ] || fail 'registry directory mode'
grep -F 'readonly:' "$CAOS_STACK_STATE/registry.yml" >/dev/null || fail 'anonymous registry writable'
grep -F 'htpasswd:' "$CAOS_STACK_STATE/registry-write.yml" >/dev/null || fail 'writer registry anonymous'
[ "$CAOS_REGISTRY_PUSH_URL" = http://127.0.0.1:5001 ] || fail 'server writes to anonymous port'
[ "$CAOS_REGISTRY_WRITE_HTTP" = 127.0.0.1:5001 ] || fail 'seed writes to anonymous port'
grep -F 'REGISTRY_AUTH_FILE=/secret/registry-auth' "$root/dev/stack-up" >/dev/null || fail 'dev writer secret not wired'
grep -F 'missing /secret/registry-auth' "$root/std/flake-builder/worker" >/dev/null || fail 'builder has no missing-secret diagnostic'
grep -F 'registry_push=caos-registry:5001' "$root/std/flake-builder/worker" >/dev/null || fail 'builder writes to anonymous port'
# Exercise the self-curry path, not only a string match: the worker base alone
# drops the grant marker/routing curry entries. Substitute only its CAS prefix
# into this test's private tree and capture the actual CLI calls.
copy=no
: > "$work/orchestrate"
while IFS= read -r line; do
  if [ "$line" = 'orchestrate)' ]; then copy=yes; continue; fi
  if [ "$copy" = yes ]; then
    if [ "$line" = '  ;;' ]; then break; fi
    printf '%s\n' "${line//\/cas\/args/$work/args}" >> "$work/orchestrate"
  fi
done < "$root/std/flake-builder/worker"
mkdir -p "$work/args"
printf marker > "$work/args/secret-hash"
printf lock > "$work/args/lock"
caos() {
  printf '%s\n' "$*" >> "$work/curry-calls"
  if [ "$1" = curry ]; then printf image; fi
}
source "$work/orchestrate"
[ "$(grep -c -- '--required-caosd=true' "$work/curry-calls")" = 2 ] || fail 'self stages lose central-host routing'
[ "$(grep -c -- "--secret-hash:@=$work/args/secret-hash" "$work/curry-calls")" = 2 ] || fail 'self stages lose writer grant'
grep -F 'value:@=/secret/registry-auth' "$root/dev/test-stack/worker.sh" >/dev/null || fail 'inner writer not provisioned'
grep -F 'std/flake-builder' "$root/dev/test-stack/worker.sh" >/dev/null || fail 'inner builder not approved'
printf 'registry isolation: ALL PASS\n'
