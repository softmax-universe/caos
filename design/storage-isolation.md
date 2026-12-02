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

## Required rollout order (operator action; do not deploy blindly)

1. Coordinate with #520 (runner policy/startup and remote runner configuration)
   and #528 (serve runner-token/public address changes). Verify the combined
   exact-head Nix build and salted suite before deployment. No runnerd grant
   implementation is changed here.
2. Drain jobs and prevent new writers. Back up the complete existing Redis
   persistence directory, including every AOF segment, manifest and RDB, and
   Git/secrets repositories. Record counts, types and lengths of
   `caos:secrets:records:*` in a protected manifest, never their values. Snapshot
   after clean shutdown or completed Redis backup, never a partial live AOF copy.
3. Retain the SAME state volume and `STATE/redis` directory. Do not FLUSH, replace
   server data with scratch, migrate only cache keys, or restore server data into
   scratch Redis. The new server loads the original AOF/RDB in place. Historical
   mixed cache data may exceed the cap: provision enough CAOS_STACK_REDIS_MAXMEM
   first; later pruning must exclude authority records. Already-evicted records
   require recovery from backup; this change cannot reconstruct them.
4. Retain/provision `STATE/redis-password` (0600, random hex line). First owned
   boot generates it and a private auth config if absent. Never pass passwords
   in argv or put them in Git/logs. External server Redis must independently
   enforce AUTH and noeviction and supply CAOS_REDIS_PASSWORD_FILE. Readiness
   rejects an unauthenticated or evicting external service. Coordinate rotation
   with all consumers.
5. Start under maintenance. Verify the protected manifest matches, anonymous
   loopback requests return NOAUTH, and worker-bridge access is refused. Check
   authenticated writes and existing records surviving noeviction OOM.
6. Update remote runner environment/pins to scratch :6380 before resuming jobs.
   Existing Redis tickets now terminate at scratch, never server state. Run a
   cold dev suite and inspect its exported trace.json before admitting jobs.
   Keep rollback backups. Rollback requires maintenance/isolation first: never
   restore an unauthenticated worker-reachable server dataset.

## Scope and verification

Registry behavior is unchanged from the base branch. Registry write authentication
is deliberately split into a separate draft: tree-scoped secret grants cannot
bootstrap every unreviewed CI tree that shares the host registry. No registry
credential or operator secrets-push is required by this Redis change.

`tests/lint/lint-storage-isolation.sh` executes the actual Redis storage block
with command/process doubles and checks modes, restart stability, noeviction,
separation and routing. Rust tests exercise binary-safe RESP AUTH framing,
strict/redacted replies and a real TCP AUTH/GET exchange. A throwaway Redis
probe checks real network denials and OOM record retention. Full Nix builds
and salted caos-test integration remain required before rollout.
