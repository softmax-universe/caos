# Redis/ticket comparative microbenchmark

Run from `rust/`:

```sh
cargo test --release --locked -p server redis_performance -- --ignored --nocapture --test-threads=1
# Optional: choose an address known to be unreachable in YOUR network.
CAOS_BENCH_DEAD_ADDR=172.31.31.254:6379 timeout 180 \
  cargo test --release --locked -p server redis_dead_address -- --ignored --nocapture --test-threads=1
```

Both tests in `src/redis_bench.rs` are ignored by default. The performance test
calls the actual cache functions, `status::serve`, `start_work` and `wait_ticket`.
It uses a self-contained threaded loopback RESP stub, with `TCP_NODELAY` on its
replies; no Redis installation or external service is required. The stub handles
only the commands this workload needs. It deliberately does not model Lua CAS,
Redis CPU costs, persistence, or peer-server behavior.

## Baseline

Create a separate detached worktree at `3c7eb5ab`, copy `src/redis_bench.rs` into
its `rust/crates/server/src/`, and add this declaration to its `compute.rs`:

```rust
#[cfg(test)]
#[path = "redis_bench.rs"]
mod redis_bench;
```

Run the same commands from the baseline's `rust/` directory. Do not copy any
production changes into the baseline. After preserving results, remove the
copied harness and declaration and remove that worktree. A shared
`CARGO_TARGET_DIR` can reuse dependency builds, but run builds sequentially;
the server binary is rebuilt for each worktree.

## Recorded sample

Host: Linux x86_64, Intel Xeon 6975P-C, `nproc=32` (16 cores / 32 threads),
Rust 1.97.1, Cargo 1.97.1, optimized **release** builds. Baseline production tree:
`3c7eb5ab`; after production tree: `8059622a` plus this opt-in harness.
`redis-server` and `nix` were absent; these are **stub** results, not real-Redis
throughput or an end-to-end HTTP benchmark. One measured run per side, on a shared
host; timings are illustrative, not timing assertions or confidence intervals.

| Metric | Before @3c7eb5ab | After | How measured |
| --- | ---: | ---: | --- |
| 10,000 sequential commands | 2,595.491 ms; 10,000 TCP connections | 333.787 ms; 1 TCP connection | 5,000 SET/GET pairs; includes validating GET results; accepted-socket counter |
| `/status?all=1`, 1,001 nodes | 152.899 ms; 1,002 LRANGEs; 1,002 new connections; 1,002 receive batches | 33.374 ms; 1,001 LRANGEs; 0 new connections; 5 receive batches | Actual status walk; root + 1,000 siblings; population excluded; warm pool |
| Local `wait_ticket` wake p50 / p99 | 52.119 / 98.736 ms | 0.227 / 1.412 ms | 200 trials; deterministic completion delays 1–95 ms after first pending read |
| Ticket GETs per wait | 2.000 (min/max 2/2) | 2.000 (min/max 2/2) | Stub counts GETs after admission and through waiter return; these short jobs finish within one old poll interval |
| 32 concurrent distinct `start_work`, 50 ms/reply | 3,227.705 ms | 113.215 ms | Barrier launch; time until all start calls return; work bodies blocked until after timing; lease already warm |
| Unreachable address | 3,069.895 ms (`No route to host`) | 2,003.367 ms (`connection timed out`) | One actual cache GET to 172.31.31.254:6379 on this host |

Receive batches count commands whose parser had to refill an empty input buffer:
a **round-trip proxy**, not packet capture or an exact TCP round-trip count.
Packet fragmentation/coalescing can affect it. The after walk is one root read
plus four chunks of up to 256 pipelined sibling reads. Only its Redis reads are
pipelined; parsing/rendering is included in wall time.

Wake latency is from the worker closure being ready to return until the waiter
returns, so it includes status completion and ticket-result persistence, not
just condvar scheduling. These short waits show latency, not a reduction in
read count for long-running jobs. The contention measurement includes the real
claim protocol and concurrent status writes, not an isolated mutex benchmark.
The stub sleeps outside its state mutex, so 50 ms replies on separate
connections can proceed concurrently.

The dead-address sample exercised an unreachable on-link address / ARP failure,
not a verified dropped-SYN TCP retransmission timeout. It demonstrates the
2-second deadline but does **not** establish how long the baseline would take
on a real SYN blackhole. The address is network-specific; do not assume it is
unreachable elsewhere.

Validation after adding the harness:

- `cargo test --locked -p server`: 121 passed, 2 ignored.
- `cargo clippy --locked -p server --all-targets -- -D warnings`: passed.
- `cargo fmt --check -p server`: passed.

Cargo prints an existing workspace-manifest warning about unused
`workspace.package.version`; no Rust/clippy warnings remain. No production
behavior was changed by the benchmark commit.
