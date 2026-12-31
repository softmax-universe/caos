#!/usr/bin/env bash
# Bootstrap must run BEFORE cargo: rocaos-sys/build.rs itself needs Nim.
set -euo pipefail
ROOT="$(cd "$(dirname "$0")/../../.." && pwd)"
if ! command -v nim >/dev/null 2>&1; then
  python3 - <<'PY'
import hashlib
import io
from pathlib import Path
import tarfile
import urllib.request
url = 'https://nim-lang.org/download/nim-2.2.6-linux_x64.tar.xz'
expected = '38b8407f87d78bd207390051e4c76f38a45d0a26983cb262017c899b56ad8d06'
archive = urllib.request.urlopen(url, timeout=120).read()
if hashlib.sha256(archive).hexdigest() != expected:
    raise SystemExit('Nim download SHA-256 mismatch')
dest = Path('/tmp/rocaos-nim')
dest.mkdir(parents=True, exist_ok=True)
with tarfile.open(fileobj=io.BytesIO(archive), mode='r:xz') as tar:
    tar.extractall(dest, filter='data')
PY
  export PATH="/tmp/rocaos-nim/nim-2.2.6/bin:$PATH"
fi
export OMP_NUM_THREADS=2 RUST_TEST_THREADS=2
cargo test --manifest-path "$ROOT/rust/Cargo.toml" -p rocaos-cli --jobs 2 "$@"
