#!/usr/bin/env bash
# The suite, as a job on the DEV STACK: deepen the source tree so every test's
# DEPS become mounts, fan out one job per tests/<name>, assemble the report.
#
# WHERE THIS RUNS is the whole point. `caos-tools/test` stands a dev stack up
# inside its own worker and then asks THAT stack to run this — so the per-test
# jobs are cached and dispatched by the stack built from the tree under test,
# not by the host's. A test that has not changed is a hit there; the host only
# ever sees one job, this one.
#
# NO INNER STACK PER TEST. A test is a plain worker on the dev stack, which IS
# the stack under test, so there is nothing left to bring up.
#
# THREE STAGES, one script, selected by a curried --stage. Each exists because
# the thing it needs is only knowable once the previous run finished — a worker
# delegates its continuation rather than blocking on a run (design/map-then.md).
#
#   suite      (default) resolve the deep-deps image through its sentinel and
#              run it over the SOURCE TREE
#   fanout     the `then` of that: --result is the deepened tree, so each test's
#              deps are at tests/<name>/DEEP-DEPS/<mount> and the wrappers can
#              be built — one job per tests/<name>
#   summarize  the `then` of the fan-out — assemble the report
set -euo pipefail

fail() { echo "RUN-TESTS FAIL: $*" >&2; exit 1; }

# How much of a failing test's output the report inlines: enough for the stage
# heading, the assertion and its diagnostic, not enough to bury the other tests.
EXCERPT_LINES=20

# write_report <records> <start-time> [<rerun names>]: the report, on stdout,
# for the per-test records under <records> (a /cas path; one directory per
# test, each {verdict, seconds, output}). <start-time> is when the tests
# started, in seconds since the epoch. Tests named in <rerun names>
# (space-separated) are marked as rerun.
#
# TWO CALLERS, one report. `summarize` writes the suite's. dev/test-stack
# writes a RERUN's (caos-test `rerun-of`): it merges an earlier suite's records
# with those of the tests it ran again and calls this script, read from the
# tree under test, as `worker.sh --report <records> <start-time> <names>`,
# outside any stage, so both reports have one format.
write_report() {
  local records=$1 start_time=$2 rerun=" ${3:-} "
  local passn=0 failn=0 errn=0 names=() marks=() times=() hashes=() excerpts=()
  local width=0 c t s excerpt mark note i line total errors
  caos get "$records"
  for c in "$records"/*; do
    t=$(basename "$c")
    caos get "$c"
    caos get "$c/verdict"
    caos get "$c/seconds"
    s=$(cat "$c/seconds")
    excerpt=""
    if grep -q "^RUN-TEST: PASS" "$c/verdict"; then
      mark="✓"; passn=$((passn + 1))
    else
      # ERROR (!): the test could not check what it is for, because
      # something outside caos did not answer (dev/run-test, "verdict").
      # Not a regression, so counted apart from the failures.
      if grep -q "^RUN-TEST: ERROR" "$c/verdict"; then
        mark="!"; errn=$((errn + 1))
      else
        mark="✗"; failn=$((failn + 1))
      fi
      # THE LAST LINES, NOT THE FIRST: a test narrates its way down and
      # ends at `fail`, so the tail is the assertion that broke with its stage
      # heading right above it.
      caos get "$c/output"
      excerpt=$(tail -n "$EXCERPT_LINES" "$c/output")
    fi
    note=""
    case "$rerun" in *" $t "*) note="  (rerun)" ;; esac
    names+=("$t"); marks+=("$mark"); times+=("$s"); excerpts+=("$excerpt")
    hashes+=("$(caos hash "$c")$note")
    if [ ${#t} -gt "$width" ]; then width=${#t}; fi
  done

  echo "tests ($(($(date +%s) - start_time))s)"
  # A mark rather than a word, and no color: this report is a VALUE in a git
  # tree, so a worker cannot know whether whoever reads it is a terminal, and
  # ANSI escapes would be baked into the artifact and every log that shows it.
  for i in "${!names[@]}"; do
    printf '  %s %-*s %4s  %s\n' \
      "${marks[$i]}" "$width" "${names[$i]}" "${times[$i]}s" "${hashes[$i]}"
  done
  echo
  total=$((passn + failn + errn))
  errors=""
  if [ "$errn" -gt 0 ]; then
    errors=", $errn could not run (!: something outside caos did not answer; caos-test rerun-of=<the suite record below> runs just those again)"
  fi
  if [ "$failn" -gt 0 ]; then
    echo "SUITE FAILED: $passn/$total passed, $failn failed$errors"
  elif [ "$errn" -gt 0 ]; then
    echo "SUITE ERROR: $passn/$total passed$errors"
  else
    echo "SUITE OK: $passn/$total passed"
  fi
  echo "(times are each test's LAST ACTUAL RUN; an unchanged test is a cache"
  echo " hit and replays the time it recorded then."
  echo " Pass \`--test-salt=\$(date --iso=s)\` to rerun all tests.)"

  # The excerpts go LAST, after the banner: both readers of this report
  # truncate by keeping the TAIL, so a suite where half the tests fail must
  # not spend its budget on the passing table and lose every diagnostic.
  for i in "${!names[@]}"; do
    if [ -z "${excerpts[$i]}" ]; then continue; fi
    echo
    echo "---- ${names[$i]}: last $EXCERPT_LINES lines ----"
    # A bash loop, not `sed`: std/bash has no gnused, and this path only runs
    # when a test FAILS — which is exactly when the report must not break.
    while IFS= read -r line; do printf '  %s\n' "$line"; done <<< "${excerpts[$i]}"
  done
}

if [ "${1:-}" = --report ]; then
  write_report "$2" "$3" "${4:-}"
  exit 0
fi

# Args are lazy placeholders — fetch before reading. The first invocation
# carries no --stage, so the fetch fails and we default to the first.
stage=suite
if caos get /cas/args/stage 2>/dev/null; then stage=$(cat /cas/args/stage); fi

# The optional args every stage has to hand to the next, because a `then`
# receives only `--in`/`--result` — anything else must be curried through by
# name. One function so a new one is added in one place rather than three, which
# is how the old version of this lost `--only` for a while.
forwarded() {
  for a in only test-salt max-parallel; do
    if [ -e "/cas/args/$a" ]; then printf '%s ' "--$a:@=/cas/args/$a"; fi
  done
}

case "$stage" in

suite)
  # THE IMAGE A TEST RUNS IN — the same one this script is running in, resolved
  # again as a CLEAN image. Currying the map off /cas/args/base instead would
  # hand each test this job's own bindings (observed once as a map job whose
  # args were `image in worker1`, running as the wrong uid).
  #
  # `dev/devbox` is a source directory carrying a `.caos-expr`, not an
  # image, and turning one into the other is evaluation — which a worker may not
  # do itself, because `eval_path` on a `run` BLOCKS on the result and a worker
  # must never hold a slot waiting (design/map-then.md). `eval-path-then` is the
  # supported way out: the server walks the expressions on a request thread and
  # hands the result to the `then`.
  #
  # NOT a hand-rolled sentinel request. The older shape here formed a seeded
  # core item's arg tree by hand — strip the `.caos-expr`, name
  # `docker://seeded-…` — and CLAUDE.md records what that costs: it has to match
  # build-builtins.sh's seed record EXACTLY, `strip_caos_expr` included, nothing
  # checks that agreement, and a disagreement is a job that waits in silence
  # until the server 503s. Evaluation asks for the thing by name instead.
  next=$(caos curry --base:@=/cas/args/base \
    "--worker1:@=/cas/args/worker1" --stage=deepen \
    "--ws:@=/cas/args/in" "--cli:@=/cas/args/cli" \
    $(forwarded)) || fail "currying the deepen stage"
  caos eval-path-then /cas/args/in --eval=dev/run-test --then:hash="$next"
  ;;

deepen)
  # `--result` is the devbox IMAGE. Now evaluate the tree's own root
  # expression — `run --base:@=std/deep-deps --in:@=.` — which is what turns
  # every directory's `DEPS` into `DEEP-DEPS/<name>` mounts. Same mechanism,
  # second use: the root expression is just another path to evaluate.
  next=$(caos curry --base:@=/cas/args/base \
    "--worker1:@=/cas/args/worker1" --stage=fanout \
    "--ws:@=/cas/args/ws" "--cli:@=/cas/args/cli" \
    "--runner:@=/cas/args/result" \
    $(forwarded)) || fail "currying the fan-out stage"
  caos eval-path-then /cas/args/ws --eval=. --then:hash="$next"
  ;;

fanout)
  # `--result` is the DEEPENED source tree, so a test's own `DEPS` have already
  # become `tests/<name>/DEEP-DEPS/<mount>` — which is what a test's
  # `.caos-expr` names its dependencies by. `--ws` is the source tree as it
  # arrived, used only to enumerate which tests exist.
  caos get /cas/args/ws
  caos get /cas/args/ws/tests
  caos get /cas/args/result
  caos get /cas/args/result/tests
  caos get /cas/args/cli
  caos get /cas/args/runner

  # THE IMAGE MAPPED OVER THE PER-TEST TREES: dev/run-test, which evaluates one
  # and runs what evaluation returns. It is the same image for every test, so
  # what a test needs that varies per RUN rather than per tree — the client
  # under test, and the salt — is curried HERE, once, and dev/run-test passes it
  # to the test's ArgTree when it calls it.
  #
  # Not staged into the test's own tree, which is what this did before: a
  # checked-in `.caos-expr` reading `--cli:@=cli` named a path that is not in
  # its directory and only resolved because this loop grafted a file in. An
  # expression should name what is beside it.
  #
  # `--test-salt`, not `--salt`: that name is RESERVED, and the dispatcher
  # merges the run's own salt last (compute.rs, `run_image`), so a per-test
  # value bound under it is silently overwritten and never reaches the key —
  # two different --test-salt values would produce one request and the test
  # would not re-run. Nothing READS this; its presence in the ArgTree is the
  # whole mechanism. Empty when none was passed, so the binding is uniform.
  salt=""
  if [ -e /cas/args/test-salt ]; then
    caos get /cas/args/test-salt
    salt=$(cat /cas/args/test-salt)
  fi
  map=$(caos curry --base:@=/cas/args/runner \
    "--cli:@=/cas/args/cli" "--test-salt=$salt") \
    || fail "currying the per-test image"

  only=""
  if [ -e /cas/args/only ]; then
    caos get /cas/args/only
    only=" $(cat /cas/args/only) "
  fi

  mkdir /tmp/sel
  for d in /cas/args/ws/tests/*/; do
    t=$(basename "$d")
    if [ -n "$only" ]; then
      case "$only" in *" $t "*) ;; *) continue ;; esac
    fi
    # A TEST IS A DIRECTORY UNDER tests/, AND NOTHING ELSE IS ASKED OF IT.
    # DO NOT ADD A CONTENT CHECK HERE — not `.caos-expr`, and above all not a
    # script by name. What a test is made of is the test's business: its
    # `worker1` may be `worker.sh` on std/bash or `worker.go` on std/go, and
    # its own `.caos-expr` names the pair.
    #
    # A check here can only SKIP, and a skipped test is invisible: `--only`
    # then reports "matched no tests" for a name that is right there, blaming
    # the name rather than the filter a hundred lines away. dev/run-test
    # already makes the judgment properly — it evaluates each tree and runs
    # the result in SEPARATE stages so a broken entry is caught at `launch`
    # and says so, with `--catch` making that one test's FAIL rather than the
    # suite's. A directory that is not a runnable entry belongs in the report
    # with a diagnostic, not in silence.

    # THE CHILD IS THE TEST'S OWN DEEPENED TREE, and only that. One symlink:
    # `caos put` resolves it to the recorded hash, so no bytes move and the
    # child IS the tree rather than a wrapper around it.
    #
    # There used to be a wrapper here, because some tests were handed things
    # from outside — the client, the salt, a source tree, an api key. None is
    # handed in any more: the first two are curried onto the map image and
    # passed when dev/run-test calls the test's ArgTree, and the last two turned
    # out to be things the tests could DECLARE (`../../rust`, `../../std`) or
    # read from `/secret`. A test is self-contained, so its tree is the child.
    ln -s "/cas/args/result/tests/$t" "/tmp/sel/$t"
  done
  # AN EMPTY SELECTION IS A USER ERROR, said here. `--only` is SPACE-separated
  # (the match above is `*" $t "*`), so the comma form everyone reaches for first
  # selects nothing — and an empty map has no children, which surfaced two
  # containers later as the summarizer's `/cas/args/children/*: No such file or
  # directory`, a message about neither `--only` nor the names it was given.
  if [ -z "$(ls -A /tmp/sel)" ]; then
    # The two usual causes, named: a `tests/` prefix (the names are the
    # directories under tests/, so `tests/hello` matches nothing) and a separator
    # other than a space. List what is there so the retry needs no `ls`.
    hint=""
    case "$only" in
      *" tests/"*) hint=" Names have NO tests/ prefix (only=\"hello\", not \"tests/hello\")." ;;
    esac
    avail=$(for d in /cas/args/ws/tests/*/; do basename "$d"; done | tr '\n' ' ')
    fail "--only matched no tests:$only(the list is SPACE-separated).$hint Available: $avail"
  fi
  caos put /tmp/sel /cas/sel

  # --start-time is the clock for the test phase, taken HERE because this is the
  # last point that certainly runs when the tests might. It cannot be recovered
  # from the tests themselves: a test's start and end are files in its RESULT,
  # so a cache hit replays the pair from whenever it last ran.
  #
  # A timestamp in args means the summarizer never caches. That is the point: it
  # is one cheap container, and it only runs at all when this stage does.
  then_img=$(caos curry --base:@=/cas/args/base \
    "--worker1:@=/cas/args/worker1" --stage=summarize \
    "--start-time=$(date +%s)") || fail "currying the summarize stage"
  if [ -e /cas/args/max-parallel ]; then
    caos get /cas/args/max-parallel
    mp=$(cat /cas/args/max-parallel)
  else
    mp=8
  fi
  parallel=("--max-parallel=$mp")
  caos map-then /cas/sel --map:hash="$map" --then:hash="$then_img" "${parallel[@]}"
  ;;

summarize)
  # Every test job's result arrives under --children, by test name. Assemble the
  # report and carry the children through as `results` (a symlink put, so no
  # bytes move). This job always SUCCEEDS with a report: failures are values, so
  # one broken test never hides the others.
  caos get /cas/args/children
  caos get /cas/args/start-time
  # Its own assignment, not inline: `set -e` sees a failed `$( )` here, not in a word.
  start_time=$(cat /cas/args/start-time)
  mkdir -p /tmp/rep
  passn=0 failn=0 errn=0
  {
    names=() marks=() times=() hashes=() excerpts=()
    width=0
    for c in /cas/args/children/*; do
      t=$(basename "$c")
      caos get "/cas/args/children/$t"
      caos get "/cas/args/children/$t/verdict"
      caos get "/cas/args/children/$t/seconds"
      s=$(cat "$c/seconds")
      excerpt=""
      if grep -q "^RUN-TEST: PASS" "$c/verdict"; then
        mark="✓"; passn=$((passn + 1))
      else
        # ERROR (!): the test could not check what it is for, because
        # something outside caos did not answer (dev/run-test, "verdict").
        # Not a regression, so counted apart from the failures.
        if grep -q "^RUN-TEST: ERROR" "$c/verdict"; then
          mark="!"; errn=$((errn + 1))
        else
          mark="✗"; failn=$((failn + 1))
        fi
        # THE LAST LINES, NOT THE FIRST: a test narrates its way down and
          # ends at `fail`, so the tail is the assertion that broke with its stage
        # heading right above it.
        caos get "/cas/args/children/$t/output"
        excerpt=$(tail -n "$EXCERPT_LINES" "$c/output")
      fi
      names+=("$t"); marks+=("$mark"); times+=("$s"); excerpts+=("$excerpt")
      hashes+=("$(caos hash "/cas/args/children/$t")")
      if [ ${#t} -gt "$width" ]; then width=${#t}; fi
    done

    echo "tests ($(($(date +%s) - start_time))s)"
    # A mark rather than a word, and no color: this report is a VALUE in a git
    # tree, so a worker cannot know whether whoever reads it is a terminal, and
    # ANSI escapes would be baked into the artifact and every log that shows it.
    for i in "${!names[@]}"; do
      printf '  %s %-*s %4s  %s\n' \
        "${marks[$i]}" "$width" "${names[$i]}" "${times[$i]}s" "${hashes[$i]}"
    done
    echo
    total=$((passn + failn + errn))
    errors=""
    if [ "$errn" -gt 0 ]; then
      errors=", $errn could not run (!: something outside caos did not answer; run again with a fresh --test-salt)"
    fi
    if [ "$failn" -gt 0 ]; then
      echo "SUITE FAILED: $passn/$total passed, $failn failed$errors"
    elif [ "$errn" -gt 0 ]; then
      echo "SUITE ERROR: $passn/$total passed$errors"
    else
      echo "SUITE OK: $passn/$total passed"
    fi
    echo "(times are each test's LAST ACTUAL RUN; an unchanged test is a cache"
    echo " hit and replays the time it recorded then."
    echo " Pass \`--test-salt=\$(date --iso=s)\` to rerun all tests.)"

    # The excerpts go LAST, after the banner: both readers of this report
    # truncate by keeping the TAIL, so a suite where half the tests fail must
    # not spend its budget on the passing table and lose every diagnostic.
    for i in "${!names[@]}"; do
      if [ -z "${excerpts[$i]}" ]; then continue; fi
      echo
      echo "---- ${names[$i]}: last $EXCERPT_LINES lines ----"
      # A bash loop, not `sed`: std/bash has no gnused, and this path only runs
      # when a test FAILS — which is exactly when the report must not break.
      while IFS= read -r line; do printf '  %s\n' "$line"; done <<< "${excerpts[$i]}"
    done
  } > /tmp/rep/report
  ln -s /cas/args/children /tmp/rep/results
  caos put /tmp/rep /cas/out
  ;;

*)
  fail "unknown --stage: $stage"
  ;;
esac
