#!/bin/bash
# std/bake-worker: put a compiled worker INTO an image.
#
#   image    an image tree (design/flake-images.md): `config.json`, an optional
#            `base` naming a registry image, and `layer<NN>` directories. What
#            std/flake-builder returns for a flake.
#   worker   the program: an executable file, or what binds one as `worker1`,
#            which is what std/rustc returns.
#
# The result is the same image with one more layer, holding the program at
# /worker. Nothing is rebuilt: the server makes a layer of each `layer<NN>`
# directory when it converts the tree, so the flake's image is built once and a
# new program costs one small layer.
#
# WHY NOT `worker1`. An image whose /worker reads its program from an argument
# (std/runner, std/bash, std/git-runner) runs whatever its caller binds. That
# is fine for a job that ends with its process. It is not for a RESIDENT image
# (design/daemons.md), whose process is handed every later job for its key
# (base, affinity): there the base has to be the code. Baked, the program is
# part of the image's hash, so a different program is a different key.
set -euo pipefail
shopt -s nullglob

fail() { echo "bake-worker: $*" >&2; exit 1; }

caos get /cas/args/image >/dev/null || fail "--image is required"
caos get /cas/args/worker >/dev/null || fail "--worker is required"
[ -d /cas/args/image ] || fail "--image is not an image tree"
[ -e /cas/args/image/config.json ] || fail "--image has no config.json"

# std/rustc returns `curry(<a runner>, worker1=<the binary>)`, and a curry node
# keeps what it binds under `args/`. The runner it names is not used: the
# binary runs on --image.
program=/cas/args/worker
if [ -d "$program" ]; then
  if [ -e "$program/args" ]; then
    caos get "$program/args" >/dev/null || fail "reading what --worker binds"
    program=$program/args
  fi
  program=$program/worker1
  [ -e "$program" ] || fail "--worker is a tree that binds no worker1"
  caos get "$program" >/dev/null || fail "reading the worker"
fi
[ -f "$program" ] || fail "the worker is not a regular file"

# The image's own entries ride by hash (`caos put` resolves a link into /cas),
# so its layers are never fetched here.
out=/tmp/baked
rm -rf "$out"
mkdir -p "$out"
top=-1
for entry in /cas/args/image/*; do
  name=${entry##*/}
  ln -s "$entry" "$out/$name"
  case "$name" in
    layer*)
      number=${name#layer}
      case "$number" in '' | *[!0-9]*) continue ;; esac
      number=$((10#$number))
      if [ "$number" -gt "$top" ]; then top=$number; fi
      ;;
  esac
done
layer=$(printf '%s/layer%02d' "$out" $((top + 1)))
mkdir "$layer"
cp "$program" "$layer/worker"
chmod 755 "$layer/worker"
caos put "$out" /cas/out >/dev/null || fail "publishing the image"
