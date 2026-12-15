#!/usr/bin/env bash
# An independently dispatched worker with a deterministic release barrier: it
# answers only once the ref `gate` is set, which the outer test does after it
# has proved the primary session is idle. The wait is the server's
# (`caos ref-then`): this job ends, and runs again with the gate's commit as
# `result`.
set -euo pipefail

if [ -e /cas/args/result ]; then
  printf 'independent work finished\n' >/tmp/async-result
  caos put /tmp/async-result /cas/out
  exit 0
fi

caos get /cas/args/gate
me=$(caos curry --base:hash="$(caos hash /cas/args)" --gate-opened=yes)
caos ref-then "$(</cas/args/gate)" --then:hash="$me"
