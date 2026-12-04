#!/bin/bash
# `caos put-object` and `caos cat-object` round-trip git objects through the
# server with no repository on this side, and a missing object is an error.
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }

work=$(mktemp -d)
cd "$work"

# The oid git gives `<kind> <len>\0<content>`, from sha1sum alone.
oid_of() {
  local kind=$1 file=$2
  { printf '%s %s\0' "$kind" "$(wc -c <"$file")"; cat "$file"; } | sha1sum | cut -d' ' -f1
}

# A blob, byte for byte, including a NUL and a trailing newline.
printf 'cas-store blob\0with a NUL\n' >blob
want=$(oid_of blob blob)
got=$(caos put-object blob blob) || fail "put-object blob"
[ "$got" = "$want" ] || fail "put-object printed $got, expected $want"
caos cat-object "$want" >blob.out || fail "cat-object $want"
length=$(wc -c <blob)
head -n1 blob.out | grep -qx "blob $length" || fail "header was $(head -n1 blob.out)"
tail -n +2 blob.out | cmp - blob || fail "the blob came back different"

# The empty tree, which git does not need written but every session names.
: >tree
empty=4b825dc642cb6eb9a060e54bf8d69288fbee4904
[ "$(oid_of tree tree)" = "$empty" ] || fail "sha1sum disagrees about the empty tree"
got=$(caos put-object tree tree) || fail "put-object tree"
[ "$got" = "$empty" ] || fail "put-object tree printed $got"
caos cat-object "$empty" | head -n1 | grep -qx 'tree 0' || fail "cat-object of the empty tree"

# A commit on that tree.
cat >commit <<EOF
tree $empty
author t <t@t> 1 +0000
committer t <t@t> 1 +0000

cas-store test
EOF
want=$(oid_of commit commit)
got=$(caos put-object commit commit) || fail "put-object commit"
[ "$got" = "$want" ] || fail "put-object commit printed $got, expected $want"
caos cat-object "$want" | tail -n +2 | cmp - commit || fail "the commit came back different"

# Not a commit: refused before it is sent.
printf 'not a commit\n' >bad
if caos put-object commit bad 2>bad.err; then fail "a malformed commit was stored"; fi
# Not a kind it stores.
if caos put-object tag blob 2>/dev/null; then fail "a tag was stored"; fi

# An object nobody stored.
if caos cat-object 0000000000000000000000000000000000000001 2>missing.err; then
  fail "a missing object was read"
fi

echo "cas-store: ok"
