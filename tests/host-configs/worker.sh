#!/bin/bash
# tests/host-configs — what the release builds still EVALUATES.
#
# The `release` workflow builds the client, the deploy driver and the prod
# hosts' system closures only when a commit is rolled out (.github/workflows/
# release.yml). Until then nothing else touches the wrappers, the driver or the
# NixOS configurations under prod/: the test stack builds the workspace with
# nix on every run, and stops there. So a change that breaks one of them would
# pass CI and fail at the next rollout, in step 1.
#
# This asks nix for each attribute's derivation and builds none of them: it
# evaluates the same expressions a build would, in about half a minute against
# 3.5 to 6.5 minutes for the build. It runs on the nix runner because that is
# where the flake's inputs already are.
#
# NOT COVERED: that the derivations BUILD. A unit file that evaluates and fails
# to assemble, or a closure that no longer fits, is still found at rollout.
set -euo pipefail

fail() { echo "FAIL: $*" >&2; exit 1; }

caos get /cas/args/in || fail "expanding this test's tree"
caos get /cas/args/in/DEEP-DEPS || fail "expanding this test's deps"

# The flake as a directory. Not the whole repository: what DEPS names, which is
# what these attributes read.
mkdir /tmp/flake
for name in flake.nix flake.lock rust std stack prod integrations tools; do
  caos get -r "/cas/args/in/DEEP-DEPS/$name" || fail "fetching $name"
  cp -rL "/cas/args/in/DEEP-DEPS/$name" "/tmp/flake/$name"
done
chmod -R u+w /tmp/flake
# As a commit, because the watchdog's configuration needs a revision
# (`self.rev`, flake.nix) and a bare directory has none: a release is always
# built from one.
git -C /tmp/flake init -q -b main
git -C /tmp/flake add -A
git -C /tmp/flake -c user.name=caos -c user.email=dev@caos commit -q -m "evaluated tree" \
  || fail "committing the flake"

failed=0
for attr in \
  caos-cli caos-tools deploy-caosd-prod \
  nixosConfigurations.watchdog-prod.config.system.build.toplevel \
  nixosConfigurations.runner-prod.config.system.build.toplevel \
  nixosConfigurations.nix-prod.config.system.build.toplevel; do
  echo "== $attr evaluates ==" >&2
  if nix eval --raw "git+file:///tmp/flake#$attr.drvPath" > /tmp/drv 2> /tmp/eval.err; then
    echo "  ok: $(cat /tmp/drv)" >&2
  else
    echo "FAIL: $attr does not evaluate:" >&2
    tail -n 40 /tmp/eval.err >&2
    failed=1
  fi
done
if [ "$failed" -ne 0 ]; then exit 1; fi
echo "host-configs: ALL PASS" >&2
