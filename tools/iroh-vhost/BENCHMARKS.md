# Release benchmarks for PR #513

Before: `3c7eb5ab`. After: `04d8e9a3` plus the benchmark fixtures in this
change. Linux x86_64/KVM, Intel Xeon 6975P-C, 32 logical CPUs (`nproc`),
Rust 1.100.1. These are local measurements, not WAN/relay latency estimates.

| Metric | Before @3c7eb5ab | After | How measured |
| --- | ---: | ---: | --- |
| Chunked response, 1 MiB | 0.001912248 s | 0.000263524 s | Median of 3 release runs through `http::read_response` |
| Chunked response, 16 MiB | 0.600583606 s | 0.005166440 s | Same |
| Chunked response, 64 MiB | 35.070026011 s | 0.024701126 s | Same; each size capped at 120 s for all 3 runs |
| Pin: request p50 | 0.997655 ms | 0.193942 ms | 200 sequential requests, new TCP connection per request |
| Pin: request p99 | 1.389937 ms | 0.418652 ms | Nearest-rank percentile, including cold first request |
| Pin: total | 0.314145494 s | 0.049261159 s | Includes first QUIC dial; no warmup |
| Pin: completed QUIC dials | 200 | 1 | Count server's `caos-iroh: connected` log records |

The decoder fixture uses 8 KiB HTTP chunks and an `AsyncRead` capped at
16 KiB per read, so framing is split across reads. It calls the actual response
reader, not a standalone copy of either decoder. The wire response is generated
before timing; header parsing, buffering and body decoding are timed, with full
body/status validation afterward. The read helpers accept `AsyncRead` for the
fixture; the production `RecvStream` still uses the same Tokio read operation.
The ignored benchmark is never part of ordinary test execution.

Raw decoder samples (seconds, in execution order):

| MiB | Before | After |
| --- | --- | --- |
| 1 | 0.008487611, 0.001912248, 0.001171724 | 0.000517338, 0.000263524, 0.000062651 |
| 16 | 2.205099503, 0.600583606, 0.586357966 | 0.006205125, 0.005166440, 0.001284841 |
| 64 | 40.656878572, 33.839357818, 35.070026011 | 0.024701126, 0.024660522, 0.024736608 |

The old repeated decode exhibits quadratic/superlinear growth (allocation and
cache effects also matter); the new reader scales approximately with body size.
Small measurements are sensitive to first-touch allocation and cache state.
No transport or bandwidth speedup is inferred from this decoder-only fixture.

The pin fixture runs the real `iroh-vhost pin` binary against a relay-disabled,
loopback `caos_iroh::Server`, forwarding to a local HTTP backend that returns
`OK`. It checks all 200 responses. One fresh fixture server/pin pair is used per
revision. Both relay-only and per-connection override variables are cleared.

## Rerun

From the PR checkout, with `BASE` naming a **throwaway** baseline worktree:

```sh
ROOT="$PWD"
BASE="$HOME/caos-iroh-benchmark-base"
git worktree add --detach "$BASE" 3c7eb5ab
mkdir -p "$BASE/rust/crates/caos-iroh/examples"
cp rust/crates/caos-iroh/src/http_benchmark.rs "$BASE/rust/crates/caos-iroh/src/"
cp rust/crates/caos-iroh/examples/pin_benchmark_server.rs "$BASE/rust/crates/caos-iroh/examples/"
# Test-only fixture hook and identical AsyncRead seam; leave old algorithm intact.
python3 - "$BASE" <<'PY'
from pathlib import Path
import sys
p = Path(sys.argv[1]) / 'rust/crates/caos-iroh/src/http.rs'
s = p.read_text()
for name in ('read_response', 'read_more'):
    old = f'async fn {name}(recv: &mut RecvStream,'
    assert s.count(old) == 1
    s = s.replace(old, f'async fn {name}(recv: &mut (impl tokio::io::AsyncRead + Unpin),')
marker = '#[cfg(test)]\nmod tests {'
assert s.count(marker) == 1
s = s.replace(marker, '#[cfg(test)]\n#[path = "http_benchmark.rs"]\nmod benchmark;\n\n' + marker)
p.write_text(s)
PY
for TREE in "$BASE" "$ROOT"; do
  (cd "$TREE/rust" && cargo test --locked --release -p caos-iroh --lib chunked_response_benchmark --no-run)
  for MIB in 1 16 64; do
    (cd "$TREE/rust" && timeout 120 env BENCH_MIB="$MIB" BENCH_REPS=3 cargo test --locked --release -p caos-iroh --lib chunked_response_benchmark -- --ignored --nocapture)
  done
  (cd "$TREE/tools/iroh-vhost" && cargo build --locked --release)
done
(cd rust && cargo build --locked --release -p caos-iroh --example pin_benchmark_server)
python3 tools/iroh-vhost/bench_pin.py rust/target/release/examples/pin_benchmark_server "$BASE/tools/iroh-vhost/target/release/iroh-vhost"
python3 tools/iroh-vhost/bench_pin.py rust/target/release/examples/pin_benchmark_server tools/iroh-vhost/target/release/iroh-vhost
git worktree remove --force "$BASE"
```

Use separate/default Cargo target directories for the two worktrees. The
baseline only receives benchmark fixture files and read-helper signature
changes, not the new decoder or pin implementation. A timeout is a lower bound,
not a completed sample; report it as `>120 s` rather than inventing a time.
