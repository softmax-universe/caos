# Storage hygiene runbook

## Scheduled Docker cleanup

`../docker.nix` installs `caos-docker-prune.timer` on **caosd-prod and runner-prod
only**, daily with up to one hour of jitter and missed-run catchup. It removes
only `caos-worker-*` containers with a nonempty `caos.runnerd.owner` label,
exited/dead state, and **FinishedAt older than 24 hours**. A worker mounting
stack state or a parent directory is excluded. Removal is never forced;
Docker refuses if it started again. The ownership label is set by
`rust/crates/runnerd/src/main.rs`, not a blanket `caos` name match.

It then prunes dangling images and builder cache older than 7 days, and unused
images older than 30 days. Docker image age is **creation time**, not last use;
unused worker images can need pulling/rebuilding again. Images referenced by
any container, even a stopped stack, are protected by Docker. No container
prune, system prune, volume/network prune, or deletion under `/data/caos/stack`
is used. Stack services (`caos-stack`, `caos-runner`, redis, registry, server,
runnerd, iroh) are not container-removal candidates. Watchdog is unchanged.
Inspect `systemctl list-timers caos-docker-prune.timer` and
`journalctl -u caos-docker-prune` after rollout. A human can stop the timer to
suspend scheduling; ensure its service also finishes before maintenance.

## Read-only store report (P14 groundwork)

On caosd-prod: `sudo caos-store-census`. From a checkout:
`bash prod/storage/store-census /path/to/stack --offline` skips Docker/Redis.
It prints Git loose/packed object counts and KiB sizes (`git count-objects -v`),
req/res and other ref counts, loose-object mtime count/byte age buckets,
registry blob/total disk bytes, `/nix/store` disk bytes, Redis key counts grouped
by their first two colon components via `docker exec caos-stack redis-cli
--scan`, and `docker system df`. `CENSUS_STACK_CONTAINER` and `CENSUS_NIX_STORE`
override those probe targets. Run as root to read mixed-ownership state. No
object contents, key suffixes, secret values, GC, ref writes or Redis writes.

This can be I/O-heavy on millions of objects: run off-peak and retain reports
outside the state directory. It is an approximate live census: SCAN can repeat
keys under mutation; mtime is not access age; Git pack sizes are not semantic
class attribution. This is P14 **groundwork**, not a reachability verdict or
permission to run Git GC. Per-object class/last-touch accounting still needs
the store changes in `design/caos-store-and-gc.md`.

## Registry GC: explicit human downtime operation

There is **no registry-GC timer**. The registry is a child of `stack/serve`,
whose supervisor takes down the entire stack if any child exits. GC against a
writing registry can delete blobs concurrently being uploaded. The helper
requires inactive `caosd.service`, rejects running containers mounting the state,
and uses the original stack image's `/bin/registry` offline, with only the
registry directory writable. Do not run it from the watchdog. It does not
delete manifests or use `--delete-untagged`; retained manifests/tags remain
roots, so little may be freed. Tag retention needs a separate reviewed policy.

A human reserves downtime, drains/stops work and ensures no other process or
stack is writing this registry, including shared-directory dev stacks. Prevent
concurrent starts/deploys throughout: snapshot checks are not a cross-process
lock. Take an EBS snapshot and check completion first. Stop the prune timer
and wait for any prune service to finish: GC needs the captured image.

```sh
# Capture BEFORE stop: ExecStop removes caos-stack and its metadata.
IMAGE=$(docker inspect --format '{{.Image}}' caos-stack)
systemctl stop caosd
caos-registry-gc --confirm-offline "$IMAGE"             # dry-run; review output
caos-registry-gc --confirm-offline "$IMAGE" --delete    # destructive pass
systemctl start caosd
systemctl is-active caosd
curl --fail http://127.0.0.1:5000/v2/
```

Restore the prune timer afterwards. If any step fails, keep the window
reserved, inspect the error and recover from the snapshot if necessary; the
helper never restarts on error. Verify a known image pull and a fresh job
through an existing client ticket; the HTTP probe alone is not acceptance.

## Opt-in encrypted identity/secrets backups

No AWS resources are assumed or created. `caos.backup.bucket` has **no default**:
without setting it there is no backup timer/service. Only caosd imports the
module. Set all three in the role's managed module, not a transient `/etc/nixos`
edit that the deploy driver ignores:

```nix
caos.backup = {
  bucket = "<provisioned-private-backup-bucket>";
  kmsKeyArn = "<full-customer-managed-KMS-key-ARN>";
  recipient = "<age-public-recipient>";
};
```

Provision **before enabling**: a private, public-access-blocked, versioned S3
bucket in us-east-1, TLS-only bucket policy, SSE-KMS encryption enforced for the
chosen key, and reviewed retention/lifecycle rules including old versions.
Provision a customer-managed KMS key with policy granting the instance role
only required encrypt/data-key operations (multipart uploads may also require
`kms:Decrypt`). Scope role S3 permissions to `s3:PutObject`, `s3:GetObject`
(for HeadObject verification) and `s3:AbortMultipartUpload` on
`<bucket>/secrets/*`; the script needs no delete/list/admin permission. Use a
separate recovery principal for GetObject and KMS Decrypt. Do not grant these
to workers. Generate an age identity off-host, store its private half in the
recovery vault, and put **only its public recipient** in Nix. S3/KMS is defense
in depth: the uploaded tarball is already age-encrypted.

The daily `caos-secrets-backup.timer` has 30-minute jitter and catchup. It clones
`/data/caos/stack/secrets.git` without hardlinks, copies `iroh/key` into a
root-only ephemeral runtime directory, streams a gzipped tar through age,
uploads with the EC2 instance role and explicit SSE-KMS, then verifies object
encryption metadata with HeadObject. Systemd removes runtime plaintext when
the unit exits, including failures. Operators must monitor freshness/failures
via the journal and S3 (no new alert resources provisioned here). Git cloning
gives a Git snapshot, not an atomic filesystem snapshot: identity rotation
must not overlap backup. `iroh-runner/` keys are not included; their ticket
re-provisioning remains manual.

After a **human** deploy, run `systemctl start caos-secrets-backup`, inspect its
journal and object metadata. Perform an isolated restore drill as the recovery
role: download, decrypt with `age -d -i <identity>`, extract into an empty private
directory, run `git --git-dir=secrets.git fsck --full`, verify `iroh-key` is
nonempty and rehearse mapping it to `iroh/key`. Never print secret/key contents.
Live restoration or rotation requires a separate human maintenance window.
This is not an object-store/registry backup: snapshot those separately before
any destructive maintenance.

## Interactive dev-stack marker

Before serving an interactive session, create an empty `caos-interactive` file
**inside the Git directory passed to `stack/prune-dev-refs`**. Both normal and
`--alone` pruning return without deletion or packing while it exists. This
protects the whole shared repo, not a single session: stacks share req/res refs
and branches. Remove it only after all interactive sessions on that repo are
retired. It prevents dev ref cleanup, not Docker cleanup or object GC. Coordinate
creation/removal with stack bring-up; it is not a lock or undo for a prune
already running.

## Rollout order / remaining acceptance

1. Review and land through the human process; leave the preparation PR open.
2. Provision bucket/KMS/age recovery identity/instance IAM, then set all three
   backup options in managed configuration. No existing resources are implied.
3. Human follows `../README.md` rolling-out-a-revision: wait for release, stop
   caosd, `nixos-rebuild` the runners, then `deploy-caosd-prod` on the server.
   Watchdog has no storage-specific changes.
4. Capture before/after census, verify timer/logs, trigger backup and complete
   an isolated restore drill. Registry GC is separate approved downtime, never
   an automatic deployment side effect.

Local Nix evaluation and fixtures do not prove production disk savings,
registry-image runtime compatibility, IAM/KMS access, backup recoverability or
live service continuity. Verify these during the human rollout.
