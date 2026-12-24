# tiny_http, patched

A copy of [tiny_http](https://github.com/tiny-http/tiny-http) 0.12.0 with one
fix. Only `crates/server` uses it; `std/llm-stub` and `crates/bake-anchor` stay
on the crates.io release.

- **Source:** `src/`, `LICENSE-MIT` and `LICENSE-APACHE` are taken from the
  crates.io package `tiny_http` 0.12.0, which was made from upstream commit
  `212b1c45852fef2093dc1374875a9393c55eb4b9`. `Cargo.toml` is ours: a different
  package name, no TLS features and no upstream dev-dependencies.
- **License:** MIT or Apache-2.0, at your choice, as upstream.
- **Changes in `src/`:** `src/util/task_pool.rs` only, marked `CAOS PATCH`.

## The fix

The library gives each connection a thread for as long as the connection stays
open. When a connection arrived, `TaskPool::spawn` started a new thread only if
no thread was idle, and otherwise queued the connection for an idle one. An
idle thread counts as idle until it has woken up and taken the lock, so several
connections arriving together could all be queued for the same idle thread. The
ones left over got no thread, and no answer, until some other connection closed.
With keep-alive that can take as long as the other client likes.

Now a new thread is started unless there are more idle threads than queued
connections.

Upstream knows the bug: issue 295, and the open pull requests 291 and 292 make the
same change to the condition (checked 2026-12-25). Drop this copy when a
tiny_http release has the fix.
