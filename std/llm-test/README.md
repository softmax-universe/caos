# Scripted LLM test support

`worker-common.sh` contains fixture plumbing shared by the independent v3
session integration tests. This source-only std entry has no
`.caos-expr`; deepening mounts the files themselves rather than producing a
runnable image.

A test that scripts the model's replies up front uses `std/scripted-model` as
its model and runs in stages (`scripted_model`, `turn_then`, `call_then`,
`resume_session`, `resume_call`): a stage starts a turn or a tool call and
exits, and the next stage runs when that has ended. No test container is alive
in between, so nothing waits on a clock. The HTTP stub (`start_stub`,
`wait_turn`) remains for tests that act while a turn is running, or whose
subject is the HTTP call itself.

Keep behavioral assertions in the consuming test. Sharing the stub setup,
temporary session naming, admission, leased ref updates, and record
readers lets those tests fan out without copying a second test framework into
every directory.
