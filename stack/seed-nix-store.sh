# Shared by stack/bootstrap and dev/devbox's interpreter. Source this file;
# the subshell keeps fd 9 and the dump private to this operation.
seed_nix_store() (
  set -euo pipefail
  local store=$1 dump
  if [ ! -d "$store" ]; then
    echo "seed-nix-store: no $store — the caller must mount it" >&2
    exit 1
  fi
  exec 9>"$store/.caos-seed.lock"
  flock -w 600 9 || {
    echo "seed-nix-store: another container held the $store seed lock for 600s" >&2
    exit 1
  }
  dump=$(mktemp)
  trap 'rm -f "$dump"' EXIT
  # Hold the volume's lock across copy AND bind AND database merge. cp writes
  # in place, so two seeders must not expose half-written store paths.
  # -n preserves the volume's newer truth; register the image's closure too.
  cp -an /nix/. "$store/" 2>/dev/null || true
  nix-store --dump-db > "$dump" 2>/dev/null || : > "$dump"
  mount --bind "$store" /nix || {
    echo "seed-nix-store: cannot bind $store over /nix (CAP_SYS_ADMIN?)" >&2
    exit 1
  }
  nix-store --load-db < "$dump" 2>/dev/null || true
)
