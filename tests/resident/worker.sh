#!/bin/bash
# tests/resident — a WORKER test of resident workers (design/daemons.md).
#
# A resident worker calls `caos next` when it finishes a job, and the SERVER
# hands every later job for the same instance to that one worker, in order. The
# instance is the job's reserved `affinity` arg. Covered here, end to end:
#
#   start        three messages sent at once to one instance
#   batch        …were handled by ONE process (same host and token), one at a
#                time (n is 1, 2 and 3 once each), and /cas content a job fetched
#                outside /cas/args was still there for the later ones
#   after-stop   an explicit `stop` is answered by the same process, which then
#                leaves
#   after-again  the next message for the instance wakes a NEW container
#   after-evict  that daemon, idle, is evicted for a job that needs its slot,
#                and the instance's next message wakes a NEW container
#   after-crash  a worker killed mid-job fails THAT job, and is not cached
#   after-reborn the instance is usable again afterwards, in a new container
#   after-bash   `caos next` is refused on an image that is not resident
#   after-keyless `caos next` is refused for a job with no `affinity`
#
# Not covered end to end: the lifetime cap and a lapsed lease. Each needs a
# clock a test cannot wait out, and the server side of each is covered by the
# unit tests in crates/server/src/runner.rs.
#
# THE DAEMON RUNS ON A POOL OF ITS OWN, and that is what makes this test
# deterministic at any load. An idle daemon is evicted for any waiting job its
# runner could serve (design/daemons.md), and between the batch and `stop` it
# is always idle: `stop` is sent from the batch's continuation, and a resident
# worker's last result is posted by the same `caos next` that parks it. On the
# generic pool "any waiting job" is the rest of the suite, which on a loaded
# stack is never nothing, so `stop` met a new daemon (CI 2026-12-10 and
# 2026-12-22). Every daemon job here carries `--required-resident-test=true`,
# so it runs only on the one-slot `runnerd-resident-test` the dev stack starts
# (CAOS_STACK_TEST_POOLS, stack/serve), and only a job carrying that arg can
# evict it. The only such job is `after-again`'s evictor, sent exactly when the
# test means to evict. The stage jobs themselves stay on the generic pool.
#
# THE INSTANCE NAME IS MADE ONCE, at `start`, and carried: it is part of every
# message's cache key, so a name that repeated across runs would answer from the
# cache and never reach a daemon at all.
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }

stage=start
if caos get /cas/args/stage 2>/dev/null; then stage=$(cat /cas/args/stage); fi
next() { local s=$1; shift; caos curry --base:@=/cas/args/base \
  --worker1:@=/cas/args/worker1 --stage="$s" --test-salt:@=/cas/args/test-salt \
  --bash:@=/cas/args/bash --resident:@=/cas/args/resident \
  --daemon:@=/cas/args/daemon --refuse:@=/cas/args/refuse \
  --evictor:@=/cas/args/evictor "$@"; }

arg() { caos get "/cas/args/$1" >/dev/null; cat "/cas/args/$1"; }
result_text() { caos get /cas/args/result >/dev/null; cat /cas/args/result; }
# `key=value` out of a reply (no sed or awk in std/bash).
field() { local word; for word in $1; do case "$word" in "$2="*) printf '%s' "${word#"$2="}"; return ;; esac; done; }

# The test's own pool (see the header): every job that may run a daemon, and
# the evictor, carries this.
POOL=--required-resident-test=true
# The resident image, running the daemon, for instance $1, on the test's pool.
daemon() { caos curry --base:@=/cas/args/resident --worker1:@=/cas/args/daemon "--affinity=$1" "$POOL"; }
# A message: a blob at /cas/msg-<name>, returned as the path.
message() {
  printf '%s' "$1" > "/tmp/msg-$1"
  caos put "/tmp/msg-$1" "/cas/msg-$1" >/dev/null
  echo "/cas/msg-$1"
}

case "$stage" in

start)
  name="resident-$(date +%s%N)-$$-$RANDOM"
  mkdir -p /tmp/msgs
  for m in a b c; do printf '%s' "$m" > "/tmp/msgs/$m"; done
  caos put /tmp/msgs /cas/msgs
  echo "== three messages for instance $name, sent at once ==" >&2
  # `map-then` runs the image once per child of /cas/msgs, in parallel, binding
  # each as `in`. Every child carries the same `affinity`, so the server must
  # give the three to one owner.
  caos map-then /cas/msgs --map:hash="$(daemon "$name")" \
    --then:hash="$(next batch "--name=$name")"
  ;;

batch)
  name=$(arg name)
  caos get /cas/args/children >/dev/null
  hosts="" tokens="" ns="" kepts=""
  for m in a b c; do
    caos get "/cas/args/children/$m" >/dev/null
    r=$(cat "/cas/args/children/$m")
    echo "  $m -> $r" >&2
    [ "$(field "$r" in)" = "$m" ] || fail "message $m was answered with: $r"
    hosts+="$(field "$r" host)"$'\n'
    tokens+="$(field "$r" token)"$'\n'
    ns+="$(field "$r" n)"$'\n'
    kepts+="$(field "$r" kept)"$'\n'
  done
  [ "$(sort -u <<<"$hosts" | grep -c .)" -eq 1 ] || fail "more than one container answered: $hosts"
  [ "$(sort -u <<<"$tokens" | grep -c .)" -eq 1 ] || fail "more than one process answered: $tokens"
  [ "$(sort -n <<<"$ns" | grep . | tr '\n' ' ')" = "1 2 3 " ] \
    || fail "jobs did not run one at a time in one process; n was: $(tr '\n' ' ' <<<"$ns")"
  [ "$(grep -c '^no$' <<<"$kepts")" -eq 1 ] \
    || fail "exactly the first job should have found /cas/kept absent; got: $(tr '\n' ' ' <<<"$kepts")"
  echo "  ok: one process, three jobs, serialized, /cas content kept" >&2

  host=$(head -n1 <<<"$hosts")
  token=$(head -n1 <<<"$tokens")
  echo "== an explicit stop is answered by that same process ==" >&2
  caos run-then "$(message stop)" --run:hash="$(daemon "$name")" \
    --then:hash="$(next after-stop "--name=$name" "--host=$host" "--token=$token")"
  ;;

after-stop)
  name=$(arg name)
  r=$(result_text)
  [ "$(field "$r" host)" = "$(arg host)" ] && [ "$(field "$r" token)" = "$(arg token)" ] \
    || fail "stop was answered by a different process: $r"
  [ "$(field "$r" n)" = 4 ] || fail "stop should have been the fourth job; got: $r"
  echo "  ok: $r" >&2

  echo "== the next message wakes a new container ==" >&2
  caos run-then "$(message again)" --run:hash="$(daemon "$name")" \
    --then:hash="$(next after-again "--name=$name" "--host=$(arg host)")"
  ;;

after-again)
  name=$(arg name)
  r=$(result_text)
  [ "$(field "$r" host)" != "$(arg host)" ] || fail "no new container after the stop: $r"
  [ "$(field "$r" n)" = 1 ] && [ "$(field "$r" kept)" = no ] \
    || fail "the new daemon should start from nothing; got: $r"
  echo "  ok: $r" >&2

  # That daemon is now idle, holding the pool's only slot. A job that needs
  # the pool and is not the instance's can only run once it is gone, so the
  # server must evict it, once it has been idle for CAOS_EVICT_AFTER_IDLE_SECS
  # (design/daemons.md). Nothing here waits on that clock: the evictor simply
  # runs when the slot is free, however long that takes.
  # The evictor's args include the instance name, so it is never a cache hit.
  echo "== an idle daemon is evicted for a job that needs its slot ==" >&2
  caos run-then "$(message evict)" \
    --run:hash="$(caos curry --base:@=/cas/args/bash --worker1:@=/cas/args/evictor \
      "--name=$name" "$POOL")" \
    --then:hash="$(next after-evict "--name=$name" "--host=$(field "$r" host)" \
      "--token=$(field "$r" token)")"
  ;;

after-evict)
  name=$(arg name)
  r=$(result_text)
  [ "$r" = "evictor ran" ] || fail "the evictor did not run: $r"
  echo "  ok: $r" >&2

  echo "== the instance's next message wakes a new container ==" >&2
  caos run-then "$(message after)" --run:hash="$(daemon "$name")" \
    --then:hash="$(next after-evicted "--name=$name" "--host=$(arg host)" \
      "--token=$(arg token)")"
  ;;

after-evicted)
  name=$(arg name)
  r=$(result_text)
  [ "$(field "$r" token)" != "$(arg token)" ] || fail "the evicted daemon answered: $r"
  [ "$(field "$r" host)" != "$(arg host)" ] || fail "the evicted daemon's container answered: $r"
  [ "$(field "$r" n)" = 1 ] && [ "$(field "$r" kept)" = no ] \
    || fail "the new daemon should start from nothing; got: $r"
  echo "  ok: $r" >&2

  echo "== a worker killed mid-job fails that job ==" >&2
  caos run-then "$(message crash)" --run:hash="$(daemon "$name")" \
    --then:hash="$(next after-crash "--name=$name" "--host=$(field "$r" host)")" --catch
  ;;

after-crash)
  name=$(arg name)
  [ -e /cas/args/error ] || fail "expected the killed worker's job to fail, got: $(result_text)"
  caos get /cas/args/error >/dev/null
  grep -q "exit status: 137" /cas/args/error || fail "no kill reported; got: $(cat /cas/args/error)"
  echo "  ok: the job failed ($(head -c 120 /cas/args/error | head -n1))" >&2

  echo "== and the instance is usable again, in a new container ==" >&2
  caos run-then "$(message reborn)" --run:hash="$(daemon "$name")" \
    --then:hash="$(next after-reborn "--name=$name" "--host=$(arg host)")"
  ;;

after-reborn)
  r=$(result_text)
  [ "$(field "$r" host)" != "$(arg host)" ] || fail "the killed daemon's container answered: $r"
  [ "$(field "$r" n)" = 1 ] || fail "expected a new daemon, got: $r"
  echo "  ok: $r" >&2

  echo "== caos next is refused on an image that is not resident ==" >&2
  caos run-then "$(message x)" \
    --run:hash="$(caos curry --base:@=/cas/args/bash --worker1:@=/cas/args/refuse)" \
    --then:hash="$(next after-bash)"
  ;;

after-bash)
  r=$(result_text)
  grep -q "CAOS_RESIDENT=1" <<<"$r" || fail "wrong refusal: $r"
  echo "  ok: $r" >&2

  echo "== and for a job that names no instance, even on a resident image ==" >&2
  caos run-then "$(message y)" \
    --run:hash="$(caos curry --base:@=/cas/args/resident --worker1:@=/cas/args/refuse)" \
    --then:hash="$(next after-keyless)"
  ;;

after-keyless)
  r=$(result_text)
  grep -q "affinity" <<<"$r" || fail "wrong refusal: $r"
  echo "  ok: $r" >&2

  printf 'resident: ALL PASS\n' > /tmp/report
  cat /tmp/report >&2
  caos put /tmp/report /cas/out
  ;;

*) fail "unknown --stage: $stage" ;;
esac
