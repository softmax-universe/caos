#!/usr/bin/env bash
# Exercise the actual verdict and summary stages without a caos stack. Only
# filesystem roots and the CAS transport are replaced; reporting code is not.
set -euo pipefail
root=$(cd "${1:-.}" && pwd)
work=$(mktemp -d "${TMPDIR:-/tmp}/caos-test-reporting.XXXXXX")
trap 'rm -rf "$work"' EXIT
mkdir -p "$work/cas/args" "$work/tmp"
caos() {
  case "$1" in
    get) return 0 ;;
    hash) printf '%040d\n' 1 ;;
    put) cp -RL "$2" "$3" ;;
    *) echo "unexpected mock CAS call: $*" >&2; return 1 ;;
  esac
}
export -f caos
for name in run-test run-tests; do
  script=$(<"$root/dev/$name/worker.sh")
  script=${script//\/tmp\//$work/tmp/}
  script=${script//\/cas\//$work/cas/}
  printf '%s\n' "$script" > "$work/$name.sh"
done

verdict() {
  local expected=$1 narration=$2
  rm -rf "$work/cas/out" "$work/tmp/out" "$work/cas/args/result" "$work/cas/args/error"
  printf 'verdict' > "$work/cas/args/stage"
  date +%s > "$work/cas/args/start"
  printf '%s\n' "$narration" > "$work/cas/args/result"
  bash "$work/run-test.sh"
  grep -qxF "RUN-TEST: $expected" "$work/cas/out/verdict"
}
verdict PASS 'hello: ALL PASS'
verdict SKIP 'llm-subagent-path: SKIPPED (disabled)'
# Mere mentions of skips do not turn a passing result into a skip.
verdict PASS 'checked that the report mentions SKIPPED'
# A caught job error must remain a failure, even if its text mentions a skip.
printf 'failed: SKIPPED (not a result)' > "$work/cas/args/error"
rm -rf "$work/cas/out" "$work/tmp/out"
bash "$work/run-test.sh"
grep -qxF 'RUN-TEST: FAIL' "$work/cas/out/verdict"
rm "$work/cas/args/error" "$work/cas/args/result"
mkdir "$work/cas/args/result"
rm -rf "$work/cas/out" "$work/tmp/out"
bash "$work/run-test.sh"
grep -qxF 'RUN-TEST: PASS' "$work/cas/out/verdict"

summary() {
  local expected=$1 status n=0
  shift
  rm -rf "$work/cas/out" "$work/tmp/rep" "$work/cas/args/children"
  mkdir "$work/cas/args/children"
  printf 'summarize' > "$work/cas/args/stage"
  date +%s > "$work/cas/args/start-time"
  for status in "$@"; do
    n=$((n + 1))
    mkdir "$work/cas/args/children/test-$n"
    printf 'RUN-TEST: %s\n' "$status" > "$work/cas/args/children/test-$n/verdict"
    printf '0\n' > "$work/cas/args/children/test-$n/seconds"
    printf 'failure diagnostic\n' > "$work/cas/args/children/test-$n/output"
  done
  bash "$work/run-tests.sh"
  grep -qxF "$expected" "$work/cas/out/report"
}
summary 'SUITE OK: 1/2 passed, 1 skipped, 0 failed' PASS SKIP
grep -qE '^  SKIP +test-2 ' "$work/cas/out/report"
summary 'SUITE FAILED: 1/3 passed, 1 skipped, 1 failed' PASS SKIP FAIL
grep -qF 'failure diagnostic' "$work/cas/out/report"
summary 'SUITE OK: 0/1 passed, 1 skipped, 0 failed' SKIP
if grep -qF '✓' "$work/cas/out/report"; then
  echo 'a skipped test was marked passed' >&2
  exit 1
fi
summary 'SUITE OK: 1/1 passed, 0 skipped, 0 failed' PASS
echo 'lint-test-reporting: verdict and summary PASS/SKIP/FAIL cases passed' >&2
