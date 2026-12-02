#!/usr/bin/env bash
# Runs cwd'd into a client repo with this test tree at ./test and $CAOS_CLI
# set, INSIDE the dev stack — the suite's per-test job
# (dev/cli-test stages the repo, then runs this).
#
# The dogfood: `cargo check` of the caos workspace ITSELF, in a caos worker
# (design/archive/cargo-workers.md). This is what an agent's `build` tool runs on
# every edit, so it's the one that matters: the baked deps must be reused
# (a check that recompiles 170 deps blows the whole point — and the time
# budget below is the tripwire for that regression), and the workspace's own
# crates must compile against them.
#
# The workspace source is this test's declared dependency (`../../rust`) —
# exactly the tree an agent's session would carry.
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }
ms() { date +%s%3N; } # epoch milliseconds
commit() { git add -A && git -c user.email=test@caos -c user.name=caos commit -qm "$1"; }

# Target musl: that is the one target the deps bake carries, so a check
# reuses it instead of recompiling the dep graph. A host build has no bake
# to reuse and no consumer — every test runs in the Linux stack, where musl
# statics run fine.
tgt="$(uname -m)-unknown-linux-musl"

# The caos workspace source, as git records it (tracked files only — target/,
# .caos-dev etc. are untracked or ignored and never land here).
# THE WORKSPACE IS THIS TEST'S OWN DEPENDENCY, not something handed to it:
# `DEPS` names `../../rust`, and everything cargo compiles lives under that one
# directory. Copied out of the mount because the tripwire edits below write to
# it, and DEEP-DEPS is staged from read-only CAS content.
mkdir ws
cp -rL DEEP-DEPS/rust/. ws/
chmod -R u+w ws
commit "caos workspace snapshot"

# A GENUINELY cold run needs a salt. `ws` is a snapshot of $CAOS_PROJECT HEAD,
# which does not change between suite runs, so without one the "cold" run is
# served from the PREVIOUS suite's cache and both numbers below are fixed
# overhead. That is why this test has been flaky: it was often comparing two
# cache hits. One fresh salt, shared by both runs, so the first genuinely
# computes and the second genuinely reuses it. That the salt TOOK is checked
# comparatively (cold_hits << edit_hits) once both runs are in, not by
# demanding the cold run have exactly zero hits (intra-run diamond dedup makes
# that count jitter — see below).
CAOS_SALT="cargo-self-$(date +%s%N)"
export CAOS_SALT

# How many nodes under a request were REUSED rather than performed by it — the
# trace's own answer (SPEC, "Tracing"), read after the run from the completed
# view. `prepare-request` forms and pushes the very ArgTree `run` will use, so
# the hash is known before the work starts and without running anything.
reused() { # <request hash> <name for the saved json>
  "$CAOS_CLI" status --all "$1" > "$2.status" 2>/dev/null \
    || fail "reading the trace for $1"
  jq '[.. | objects | select(.reused == true)] | length' "$2.status"
}

echo "== per-crate (mode=all): cold, then a one-crate edit ==" >&2
cold_req=$("$CAOS_CLI" prepare-request --base:@=DEEP-DEPS/cargo \
  --tree:@=ws --cmd=check --mode=all "--target=$tgt")
t2=$(ms)
"$CAOS_CLI" run r2 --base:@=DEEP-DEPS/cargo \
  --tree:@=ws --cmd=check --mode=all "--target=$tgt"
t3=$(ms)
[ "$(cat r2/exit)" = "0" ] || fail "mode=all check failed: $(tail -c 2000 r2/stderr)"
cold=$((t3 - t2))
cold_hits=$(reused "$cold_req" cold)
echo "  ok: per-crate check clean (${cold}ms cold, ${cold_hits} jobs reused)" >&2
# The cold mode=all run checks every workspace crate, so it is also the
# deps-reuse tripwire. A fingerprint regression recompiles ~170 dependencies
# and blows well past this generous bound; a separate whole-workspace check
# tested the same property and only added another cargo job.
[ "$cold" -lt 300000 ] \
  || fail "per-crate self-check took ${cold}ms — baked deps likely not reused"
# NB: cold_hits is NOT asserted to be 0. The workspace DAG has diamonds
# (worker-common is a dependency of many members), so its single `job` is
# computed once and re-requested by every dependent. Whether a re-request lands
# as a single-flight WAITER (which performs no work of its own and records
# nothing) or, if the first finished first, as a reuse of a record that ended
# before this parent started, is pure timing — so a genuinely cold run
# legitimately shows a small, jittery number of intra-run dedup reuses.
# Asserting ==0 was the flake. The real question — "did the salt take?" — is
# answered comparatively against the edit run below, where it has meaning and
# no race.

# Edit one leaf crate: its jobs (and the whole-tree-keyed orchestration)
# re-run; every other member's compile is a CACHE HIT, and that is what this
# asserts — structurally, out of the trace records, not by stopwatch.
#
# It used to compare wall clocks: edit < 3/4 * cold. That measures what
# FRACTION of the run is compiling, not whether caching works, so every
# improvement to compile speed pushed the ratio toward 1 and failed the test.
# It broke twice in one day that way — once when dependencies got optimized,
# once when the bake started warming per-member feature resolutions (which cut
# the cold run from ~25s to ~3s and left the ratio at 0.93 with caching
# working perfectly). A count of reused jobs cannot be broken by making things
# faster.
#
# worker-runner is a LEAF — nothing depends on it — so every other member's job
# should be reused. The threshold is deliberately loose: the point is "most of
# the workspace was reused", not an exact count that would need editing whenever
# a crate is added.
echo "// tripwire edit" >> ws/crates/worker-runner/src/main.rs
commit "edit one crate"
edit_req=$("$CAOS_CLI" prepare-request --base:@=DEEP-DEPS/cargo \
  --tree:@=ws --cmd=check --mode=all "--target=$tgt")
t4=$(ms)
"$CAOS_CLI" run r3 --base:@=DEEP-DEPS/cargo \
  --tree:@=ws --cmd=check --mode=all "--target=$tgt"
t5=$(ms)
[ "$(cat r3/exit)" = "0" ] || fail "edited mode=all check failed: $(tail -c 2000 r3/stderr)"
edit_hits=$(reused "$edit_req" edit)
echo "  ok: one-crate edit reused ${edit_hits} jobs (cold reused ${cold_hits})" >&2
# The salt-took check, done comparatively and race-free. If the salt had NOT
# taken, the "cold" run would have been served wholesale from the previous
# suite's cache, so cold_hits would be the full cached-job count — at least as
# large as the edit run's reuse count. When the salt DID take, cold_hits is only
# the handful of intra-run diamond-dedup reuses, well below edit_hits. So a cold
# run with FEWER reuses than the reuse run is the honest signal, and it cannot be
# broken by the single-flight-vs-cache timing that broke the old ==0 assertion.
[ "$cold_hits" -lt "$edit_hits" ] \
  || fail "the cold run reused ${cold_hits} jobs vs ${edit_hits} in the edit run — the salt did not take, so nothing here is measuring what it claims"
[ "$edit_hits" -ge 8 ] \
  || fail "one-crate edit reused only ${edit_hits} jobs — per-crate caching regressed.
  Editing the leaf crate worker-runner should leave every other member's compile
  reused; the cold run before it reused ${cold_hits} by construction."
edit=$((t5 - t4))
# Reported, NOT asserted on. The ratio is worth seeing in the log and worthless
# as a gate (see above); the absolute bound is the one that still means
# something — a fingerprint regression that recompiles ~170 deps blows past it
# on any machine.
echo "  ok: one-crate edit checked (${edit}ms vs ${cold}ms cold)" >&2
[ "$edit" -lt 300000 ] \
  || fail "one-crate edit took ${edit}ms — the baked deps are not being reused"
