#!/bin/bash
# `caos ref-set` over several refs is one transaction, any ref outside the
# secret store can be set, and the secret store cannot.
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }

work=$(mktemp -d)
cd "$work"

# Shared state: a run-unique prefix, deleted at the end (tests/README.md).
prefix="refs/caos/tests/ref-transaction/$(date +%s%N)-$$"
ref_a="$prefix/a"
ref_b="$prefix/b"

: >tree
caos put-object tree tree >/dev/null || fail "storing the empty tree"
mint() {
  printf 'tree 4b825dc642cb6eb9a060e54bf8d69288fbee4904\nauthor t <t@t> 1 +0000\ncommitter t <t@t> 1 +0000\n\n%s\n' "$1" >"commit-$1"
  caos put-object commit "commit-$1"
}
c1=$(mint one) || fail "minting a commit"
c2=$(mint two) || fail "minting a second commit"

# What the ref holds: its commit, or `absent`. Each read records at a path of its
# own (a CAS path is written once), and this runs in a subshell, so no counter.
value_of() {
  local code=0 at="/cas/read-$$-$RANDOM-$(date +%s%N)"
  caos ref-get "$1" "$at" || code=$?
  case $code in
    0) caos hash "$at" ;;
    2) echo absent ;;
    *) fail "ref-get $1 exited $code" ;;
  esac
}
expect() { [ "$(value_of "$1")" = "$2" ] || fail "$1 is $(value_of "$1"), expected $2"; }

# Two refs created in one call, neither under refs/heads/.
caos ref-set "$ref_a" --new="$c1" --expected=absent \
  "$ref_b" --new="$c2" --expected=absent || fail "creating two refs"
expect "$ref_a" "$c1"
expect "$ref_b" "$c2"

# One expectation is stale: it is refused, names that ref, and the other ref,
# whose own expectation held, does not move either.
if caos ref-set "$ref_a" --new="$c2" --expected="$c1" \
  "$ref_b" --new="$c1" --expected="$c1" 2>stale.err; then
  fail "a transaction with a stale expectation succeeded"
fi
grep -q "$ref_b" stale.err || fail "the refusal does not name $ref_b: $(cat stale.err)"
expect "$ref_a" "$c1"
expect "$ref_b" "$c2"

# A move and a delete together.
caos ref-set "$ref_a" --new="$c2" --expected="$c1" \
  "$ref_b" --delete --expected="$c2" || fail "a move and a delete"
expect "$ref_a" "$c2"
expect "$ref_b" absent

# The secret store is the one place refs do not reach.
if caos ref-set refs/keys/ref-transaction --new="$c1" --force 2>keys.err; then
  fail "a ref under refs/keys was set"
fi
if caos ref-get refs/keys/ref-transaction /cas/keys 2>/dev/null; then
  fail "a ref under refs/keys was read"
fi

# One ref is still the plain request.
caos ref-set "$ref_a" --delete --expected="$c2" || fail "deleting $ref_a"
expect "$ref_a" absent

echo "ref-transaction: ok"
