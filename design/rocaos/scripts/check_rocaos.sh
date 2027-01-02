#!/usr/bin/env bash
# Canonical verification gate for softmax-universe/rocaos & Vulcan lane emmett/rocaos.
set -euo pipefail

REPO_ROOT="$(cd "$(dirname "${BASH_SOURCE[0]}")/.." && pwd)"
cd "$REPO_ROOT"

export OMP_NUM_THREADS=2

# One stage per run where a single command may not take long; `all` runs them in this order.
STAGE="${ROCAOS_CHECK_STAGE:-all}"
case "$STAGE" in
  static|nim|ffi|python|rust|scale|all) ;;
  *) echo "FATAL: ROCAOS_CHECK_STAGE must be one of static,nim,ffi,python,rust,scale,all (got '$STAGE')" >&2
     exit 2 ;;
esac
want() { [ "$STAGE" = "all" ] || [ "$STAGE" = "$1" ]; }
# `nim` and `scale` are too long for one command there: ROCAOS_CHECK_SHARD runs one part of
# them (`nim`: 1-4, `scale`: 1-3). Unset runs the whole stage.
SHARD="${ROCAOS_CHECK_SHARD:-}"
case "$STAGE" in nim) SHARDS=4 ;; scale) SHARDS=3 ;; *) SHARDS=0 ;; esac
if [ -n "$SHARD" ]; then
  if [[ ! "$SHARD" =~ ^[1-9]$ ]] || [ "$SHARD" -gt "$SHARDS" ]; then
    echo "FATAL: ROCAOS_CHECK_SHARD is 1-4 with STAGE=nim or 1-3 with STAGE=scale (got '$SHARD' with '$STAGE')" >&2
    exit 2
  fi
fi
shard() { [ -z "$SHARD" ] || [ "$SHARD" = "$1" ]; }
passed() {
  if [ "$STAGE" = "all" ]; then echo "[check_rocaos] ALL CHECKS PASSED."
  else echo "[check_rocaos] STAGE $STAGE${SHARD:+ SHARD $SHARD/$SHARDS} PASSED (the rest was not run)."; fi
}

static_checks() {

echo "[check_rocaos] 1/6 Checking .github/ directory absence / immutability..."
if [ "${ALLOW_GITHUB_WORKFLOW_EDIT:-0}" != "1" ]; then
  if [ -d .github ] && [ -n "$(find .github -type f 2>/dev/null)" ]; then
    echo "FATAL: .github/ workflows/files are not used on this repository" >&2
    exit 1
  fi
fi

echo "[check_rocaos] 2/6 Auditing repository for hardcoded personal paths & credentials..."
BAD_PATHS="$(grep -rnE '/home/ubuntu|(^|[^~$A-Za-z0-9_`])/workspace/' \
  include src rust python tests formal neural_rope site \
  --exclude='*.md' --exclude-dir=target --exclude-dir=__pycache__ 2>/dev/null || true)"
if [ -n "$BAD_PATHS" ]; then
  echo "FATAL: Hardcoded personal/container paths detected:" >&2
  echo "$BAD_PATHS" >&2
  exit 1
fi

BAD_SECRETS="$(grep -rnE 'ghp_[A-Za-z0-9]{20,}|github_pat_[A-Za-z0-9_]{20,}|sk-[A-Za-z0-9]{24,}|AKIA[0-9A-Z]{16}|_unlock\?token=[A-Za-z0-9]' \
  include src rust python tests formal neural_rope site scripts AGENTS.md README.md CAOS_PITCH.md PROPOSAL.md \
  --exclude='check_rocaos.sh' --exclude='check_site.py' --exclude-dir=target --exclude-dir=__pycache__ 2>/dev/null || true)"
if [ -n "$BAD_SECRETS" ]; then
  echo "FATAL: Secret or signed preview token detected:" >&2
  echo "$BAD_SECRETS" >&2
  exit 1
fi

echo "[check_rocaos] 3/6 Validating JSON artifacts..."
python3 -B - <<'PY'
import json
from pathlib import Path

for pattern in ("results/*.json", "formal/*.json", "neural_rope/results/*.json", "site/data/*.json"):
    for p in sorted(Path(".").glob(pattern)):
        json.loads(p.read_text(encoding="utf-8"))
print("[check_rocaos] JSON parse check passed.")
PY

echo "[check_rocaos] 4/6 Verifying zero-axiom Metamath theorems & finite models..."
python3 -B formal/build_and_verify_rocaos_mm.py --verify-only

echo "[check_rocaos] 5/6 Verifying Softmax project web page (site/)..."
python3 -B scripts/check_site.py
}

if want static; then static_checks; fi
if [ "$STAGE" = "static" ]; then passed; exit 0; fi

echo "[check_rocaos] 6/6 Running Nim 2.2.6 + librocaos.a C FFI + Git fsck test suites..."
export PATH="/tmp/rocaos-nim/nim-2.2.6/bin:${HOME}/.nimble/bin:${PATH}"

if ! command -v nim >/dev/null 2>&1; then
  if [ "${REQUIRE_NIM:-0}" = "1" ]; then
    echo "FATAL: nim compiler not available and REQUIRE_NIM=1" >&2
    exit 1
  fi
  echo "[check_rocaos] WARNING: nim unavailable in offline container; warm local verification enforces REQUIRE_NIM=1."
  exit 0
fi

WORK_TMP="$(mktemp -d /tmp/rocaos_check.XXXXXX)"
trap 'rm -rf "$WORK_TMP"' EXIT

build_static_lib() {
  [ -f "$WORK_TMP/librocaos.a" ] && return 0
  nim c --parallelBuild:2 --app:staticLib --noMain --mm:atomicArc --threads:on -d:useMalloc -d:release --passC:-fPIC \
    --nimcache:"$WORK_TMP/nc_ffi" -o:"$WORK_TMP/librocaos.a" src/rocaos_c_api.nim >/dev/null
}

build_shared_lib() {
  [ -f "$WORK_TMP/librocaos.so" ] && return 0
  nim c --parallelBuild:2 --app:lib --mm:atomicArc --threads:on -d:useMalloc -d:release \
    --nimcache:"$WORK_TMP/nc_dso" -o:"$WORK_TMP/librocaos.so" src/rocaos_c_api.nim >/dev/null
}

if want nim; then
  if shard 1; then
    nim c -r --parallelBuild:2 --threads:off -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_deflate" -o:"$WORK_TMP/test_rocaos_deflate" tests/test_rocaos_deflate.nim >/dev/null

    nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_core" -o:"$WORK_TMP/test_rocaos" tests/test_rocaos.nim >/dev/null
    "$WORK_TMP/test_rocaos"

    nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_crash" -o:"$WORK_TMP/test_rocaos_disk_crash" tests/test_rocaos_disk_crash.nim >/dev/null
    "$WORK_TMP/test_rocaos_disk_crash"

    # Release gates: multi-ref CAS batches (reader isolation, power cuts), lazy `.ridx`, reader doctor.
    nim c -r --parallelBuild:2 --threads:on --mm:atomicArc -d:useMalloc -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_batch_refs" -o:"$WORK_TMP/test_batch_refs" tests/test_rocaos_batch_refs.nim >/dev/null
  fi

  if shard 2; then
    nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_v2" -o:"$WORK_TMP/test_rocaos_v2_prod" tests/test_rocaos_v2_prod.nim >/dev/null
    "$WORK_TMP/test_rocaos_v2_prod"
  fi

  if shard 3; then
    # Deterministic history, LtHash1024/mounts/IBLT, mixed accounting, and atomic write-batch + Pack v2 ingest regressions.
    for suite in history mixed_fuzz batch_pack; do
      nim c -r --parallelBuild:2 --threads:off -d:release --assertions:on \
        --nimcache:"$WORK_TMP/nc_$suite" -o:"$WORK_TMP/test_$suite" "tests/test_rocaos_$suite.nim" >/dev/null
    done
  fi

  if shard 4; then
    nim c -r --parallelBuild:2 --threads:off -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_reader" -o:"$WORK_TMP/test_reader" tests/test_rocaos_reader.nim >/dev/null

    nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_lthash_mounts" -o:"$WORK_TMP/test_rocaos_lthash_mounts" tests/test_rocaos_lthash_mounts.nim >/dev/null
    "$WORK_TMP/test_rocaos_lthash_mounts"

    # Horizon-bounded commit GC (500-step chain, reader threads, `git index-pack --strict`).
    nim c -r --parallelBuild:2 --threads:on --mm:atomicArc -d:useMalloc -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_horizon" -o:"$WORK_TMP/test_rocaos_horizon_gc" tests/test_rocaos_horizon_gc.nim >/dev/null
  fi
fi

if want ffi; then
  build_static_lib
  cc -O2 -Wall -Wextra -Werror -Iinclude tests/test_rocaos_c_ffi.c "$WORK_TMP/librocaos.a" -lm -lpthread -o "$WORK_TMP/test_rocaos_c_ffi"
  "$WORK_TMP/test_rocaos_c_ffi"

  # Concurrent snapshot readers (never more than two active threads).
  cc -O2 -Wall -Wextra -Werror -Iinclude tests/test_rocaos_concurrent_readers.c "$WORK_TMP/librocaos.a" \
    -lm -lpthread -o "$WORK_TMP/test_rocaos_concurrent_readers"
  "$WORK_TMP/test_rocaos_concurrent_readers"

  # Failure points after a batch's WAL commit, from a library that can inject them.
  nim c --parallelBuild:2 --app:staticLib --noMain --mm:atomicArc --threads:on -d:useMalloc -d:release --passC:-fPIC \
    -d:rocaosFaultInjection --nimcache:"$WORK_TMP/nc_fault" -o:"$WORK_TMP/librocaos_fault.a" src/rocaos_c_api.nim >/dev/null
  cc -O2 -Wall -Wextra -Werror -Iinclude tests/test_rocaos_fault_ffi.c "$WORK_TMP/librocaos_fault.a" \
    -lm -lpthread -o "$WORK_TMP/test_rocaos_fault_ffi"
  mkdir "$WORK_TMP/fault_ffi"
  "$WORK_TMP/test_rocaos_fault_ffi" "$WORK_TMP/fault_ffi"
fi

# Zero-dependency Python 3.12+ SDK (`python/rocaos` over `librocaos.so` via ctypes).
if want python; then
  build_shared_lib
  ROCAOS_LIB_PATH="$WORK_TMP/librocaos.so" PYTHONPATH="$REPO_ROOT/python" \
    python3 -B -m unittest discover -s python/tests
fi

if want rust; then
  build_static_lib
  # Safe Rust wrapper (rust/rocaos-sys links the library built above).
  if command -v cargo >/dev/null 2>&1; then
    ROCAOS_LIB_DIR="$WORK_TMP" CARGO_TARGET_DIR="$WORK_TMP/cargo" RUST_TEST_THREADS=2 \
      cargo test --manifest-path rust/Cargo.toml --jobs 2
    # A push whose commit succeeded and whose maintenance failed, from a library that can
    # inject that.
    nim c --parallelBuild:2 --app:staticLib --noMain --mm:atomicArc --threads:on -d:useMalloc -d:release \
      --passC:-fPIC -d:rocaosFaultInjection --nimcache:"$WORK_TMP/nc_fault_rust" \
      -o:"$WORK_TMP/fault/librocaos.a" src/rocaos_c_api.nim >/dev/null
    ROCAOS_LIB_DIR="$WORK_TMP/fault" CARGO_TARGET_DIR="$WORK_TMP/cargo" RUST_TEST_THREADS=2 \
      cargo test --manifest-path rust/Cargo.toml --jobs 2 -p rocaos-cli --features fault-injection \
      --test fast_pack_push_and_doctor post_commit
  else
    echo "[check_rocaos] cargo not on PATH: skipping rust/ tests."
  fi
fi

if want scale; then
  if shard 1; then
    build_shared_lib
    # Multi-seed power-cut, bit-flip and concurrent-reader soak (docs/POWERCUT_SOAK_VERIFICATION.md;
    # ROCAOS_SOAK_STEPS / ROCAOS_SOAK_SEEDS for longer runs), then one case per defect it found.
    for suite in powercut_soak soak_regressions; do
      nim c --parallelBuild:2 --threads:on --mm:atomicArc -d:useMalloc -d:release --assertions:on \
        --nimcache:"$WORK_TMP/nc_$suite" -o:"$WORK_TMP/test_$suite" "tests/test_rocaos_$suite.nim" >/dev/null
      ROCAOS_LIB_PATH="$WORK_TMP/librocaos.so" "$WORK_TMP/test_$suite"
    done
  fi

  if shard 2; then
    # Sealed-segment `.ridx` indexes: 100k objects, reader threads across GC, damaged files.
    nim c -r --parallelBuild:2 --threads:on --mm:atomicArc -d:useMalloc -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_ridx" -o:"$WORK_TMP/test_rocaos_ridx_scale" tests/test_rocaos_ridx_scale.nim >/dev/null
  fi

  if shard 3; then
    # Online scrub (bit flips next to a writer) and hot backup across rollover + horizon GC.
    nim c -r --parallelBuild:2 --threads:on --mm:atomicArc -d:useMalloc -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_scrub" -o:"$WORK_TMP/test_rocaos_scrub_backup" tests/test_rocaos_scrub_backup.nim >/dev/null

    # 4-way replay + index.snap scaling smoke. Needs ext4; a sandbox on another filesystem sets
    # ROCAOS_ALLOW_NON_EXT4=1, and the report records the filesystem it really ran on.
    BENCH_FLAGS=(--smoke --work-dir "$WORK_TMP/replay" --out "$WORK_TMP/replay_smoke.json")
    if [ "${ROCAOS_ALLOW_NON_EXT4:-0}" = "1" ]; then
      BENCH_FLAGS+=(--allow-non-ext4)
    fi
    nim c --parallelBuild:2 --threads:off -d:release --assertions:on \
      --nimcache:"$WORK_TMP/nc_replay" -o:"$WORK_TMP/bench_caos_replay" src/bench_caos_replay.nim >/dev/null
    "$WORK_TMP/bench_caos_replay" "${BENCH_FLAGS[@]}" >/dev/null
    echo "[check_rocaos] 4-way replay + index.snap scaling smoke passed."
  fi
fi

passed
