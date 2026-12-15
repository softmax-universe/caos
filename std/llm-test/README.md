# Scripted LLM test support

`worker-common.sh` contains fixture plumbing shared by the independent v3
session integration tests. This source-only std entry has no
`.caos-expr`; deepening mounts the files themselves rather than producing a
runnable image.

A test that scripts the model's replies up front uses `std/model-scripted` as
its model and runs in stages (`scripted_model`, `turn_then`, `call_then`,
`ref_then`, `resume_session`, `resume_call`): a stage starts a turn or a tool
call, or names a ref to wait on, and exits; the next stage runs when that has
ended or the ref has moved. No test container is alive in between, so nothing
waits on a clock.

A test that must act WHILE a turn is waiting on its model (interject,
interrupt) gives the model a `before-N` request (`hook_request`): the model
runs that stage of the test before it answers its Nth request, and records
what the stage returned beside the request.

The HTTP stub (`start_stub`, `wait_turn`) remains for tests whose subject is
the HTTP call itself. That includes `max-tokens`: continuing a reply that hit
the token cap is done by the step only when it calls the API itself.

Keep behavioral assertions in the consuming test. Sharing the stub setup,
temporary session naming, admission, leased ref updates, and record
readers lets those tests fan out without copying a second test framework into
every directory.
