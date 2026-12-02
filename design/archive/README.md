# Archived design notes

Superseded or historical design notes, kept because code comments and later
notes cite them for the reasoning behind decisions that still stand. They do
not describe the current system; read the live notes in `design/` and SPEC.md
first.

| note | what replaced it |
|------|------------------|
| `agent-harness.md` | the first chat/session prototype; superseded by `../chat.md` and `std/llm-step` |
| `runner-pool-and-cloud-builds.md` | the runner decomposition it proposed is built; the protocol is `../runner-protocol.md` |
| `cargo-workers.md` | built as `std/cargo`, `rust/crates/worker-cargo` and `worker-rustc`; the test stack moved on (`../test-stack-image.md`, `../one-stack-image.md`) |
| `fly-backend-sketch.md` | an unbuilt sketch of a Fly.io backend; nothing implements it |
