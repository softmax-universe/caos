# Server storage versus worker scratch

The server's Redis is authority-bearing state, not a worker cache. In particular,
`caos:secrets:records:*` must neither be writable by workers nor disappear under
cache pressure. `stack/serve` now uses loopback, mandatory AUTH (including in the
host-networked dev stack), and `noeviction`. Its stable password and generated
Redis config are 0600 files under `CAOS_STACK_STATE`; the password is never a
process argument or a worker environment variable. The server reads
`CAOS_REDIS_PASSWORD_FILE` and authenticates every connection. The existing
persistent Redis directory and AOF remain in place.

Worker Redis is a separate, disposable process on **6380**, with no server
records or credentials. It may evict anything. Both the local `caos-redis` alias
and the remote runner's iroh pin target this scratch service, never server Redis.
Dev server Redis is run-local on 16379; its workers share the network namespace,
so AUTH, not merely loopback, is required. Dev suite traces are exported as
`trace.json` with the result rather than fetched from the host's Redis.

The registry has one filesystem backend and two listeners:

- 5000: anonymous pulls, storage maintenance read-only, upload purging disabled;
- 5001: htpasswd/bcrypt authenticated writer (also authenticates reads).

The owned stack generates a stable random registry password under
`STATE/registry-auth/password`, bcrypt `htpasswd`, and Docker `auth.json`.
The directory is 0700; the credential files are 0600. The trusted server and
seed publisher use this auth file directly. Workers never receive a default
credential mount. Only approved `std/flake-builder` and `dev/test-stack` trees
receive `/secret/registry-auth` through the **existing secrets-store grant**.
No runnerd or grant-policy change is involved. Flake-builder preserves both the
approved image's `secret-hash` and `required-caosd=true` when currying its own
build/stack stages. The latter keeps writers on the central host: remote runners
are pull-only and intentionally have no writer ticket/pin. Missing credentials
on a write fail explicitly, never retrying anonymously on 5000.

## REQUIRED rollout order (operator action; do not deploy blindly)

1. Coordinate with #520 (runnerd policy/startup and
   `prod/runner/configuration.nix`) and #528 (`stack/serve` runner-token block
   and `CAOS_PUBLIC_ADDR`). Reconcile the combined diff and test its exact head.
   No runnerd implementation or grant code is changed here.
2. Drain jobs and prevent new writers during the maintenance window. Back up
   the full existing Redis persistence directory (including all AOF segments,
   manifest and RDB), Git/secrets repositories, and registry storage. Record
   the count of `caos:secrets:records:*` keys, their types and lengths to a
   protected local manifest; do not print their values. Snapshot after a clean
   Redis shutdown or a completed Redis backup, not while copying a live AOF.
3. Retain the **same** state volume/path and `STATE/redis` directory. Do not
   replace it with the new scratch service, do not FLUSH, and do not copy only
   cache keys. The new server Redis loads the original AOF/RDB in place, now
   bound to loopback and authenticated. Existing mixed worker-cache entries
   may exceed the old cap: provision sufficient `CAOS_STACK_REDIS_MAXMEM` first;
   any later pruning must explicitly exclude secret/authority records. Never
   restore server data into scratch Redis. Loss of previously evicted records
   cannot be repaired by this change; recover those from backup if available.
4. Before serving jobs, provision/retain `STATE/redis-password` (0600, one
   random hex line) and `STATE/registry-auth/password` (0600). First owned-stack
   boot generates them if absent, builds Redis auth config and bcrypt htpasswd,
   and writes Docker `STATE/registry-auth/auth.json`. Never pass password values
   in argv, paste them into logs, or store them in Git. For external server
   Redis, configure AUTH plus noeviction independently and supply the private
   `CAOS_REDIS_PASSWORD_FILE`; readiness refuses an unauthenticated or evicting
   service. Do not rotate the generated password without updating its consumers.
5. Start the updated central stack in maintenance mode. Confirm Redis loaded
   the original dataset, the protected manifest still matches, unauthenticated
   loopback GET returns NOAUTH, and worker-bridge connections cannot reach it.
   Confirm read-port uploads are 405, writer-port anonymous requests are 401,
   and authenticated publication is visible through anonymous pulls.
6. Publish the reviewed source commit (the normal stack publication seeds the
   builtin images directly with the trusted host auth file; it does not need a
   worker grant). In the operator's existing secrets store add a spec:

   ```text
   name=registry-auth
   value:@=/absolute/private/path/to/STATE/registry-auth/auth.json
   reader:@@=git+caos://local?ref=refs/caos/dev&dir=std/flake-builder
   reader:@@=git+caos://local?ref=refs/caos/dev&dir=dev/test-stack
   ```

   Use the actual published ref if different. Run `caos-cli secrets-push`
   against that server, present its reader key through the normal
   `caos.secret-readers`/caller scope, and verify approval includes this exact
   reviewed tree. Re-push after code/dependencies/publication change; a reader
   does not track a branch automatically. Keep this grant separate from generic
   interpreters such as `std/go`, arbitrary tools, and mock API credentials.
   `dev/test-stack` provisions a separate inner store for the same two reader
   paths using the granted file, never granting the writer to mock-key readers.
7. Run a cold flake-builder write, a dev suite, and an ordinary ungranted-worker
   denial probe. Update remote runners to the new **6380** scratch pin before
   resuming their jobs. Their existing Redis ticket now terminates at scratch;
   even an older 6379 pin can only reach that scratch ticket, not server Redis.
   No remote authenticated-writer endpoint is published. Resume job admission
   only after all checks pass. Retain the rollback backups.

Rollback must preserve the protected Redis dataset and authenticated/read-only
boundaries; do not restore the old unauthenticated stack onto a worker-reachable
network. An intentional operator rollback requires isolation/maintenance first.

## Verification coverage

`tests/lint/lint-storage-isolation.sh` executes the actual serve storage block
with command/process doubles, checks file modes, restart stability, separation,
and routing. Rust tests exercise RESP AUTH framing, strict/redacted responses,
real TCP AUTH/GET framing, exact registry authority scoping, and redirect refusal.
A throwaway Redis/registry Docker probe additionally checks real network denials,
noeviction OOM retention, authenticated OCI publication and anonymous pulls.
Full Nix builds and salted `caos-test` (including nested secret propagation) remain
required before rollout; host-level checks alone do not prove that integration.
