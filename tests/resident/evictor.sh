#!/usr/bin/env bash
# A plain job on the test's pool (`--required-resident-test=true`, see
# worker.sh). The pool has one slot, and an idle daemon holds it, so this runs
# only once the server has evicted that daemon. What it does is beside the
# point; that it ran is the check.
set -euo pipefail
printf 'evictor ran' > /tmp/out
caos put /tmp/out /cas/out
