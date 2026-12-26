# prod — the machines that run caos

A machine here is a **role**, named `<daemon>-<environment>`, defined as a
`nixosConfigurations` attribute in the root `flake.nix`:

| role | module | what it runs |
|---|---|---|
| `caosd-prod` | `caosd/configuration.nix` | `caosd up --iroh` as a systemd unit |
| `watchdog-prod` | `watchdog/configuration.nix` | `caos-watchdog`: probes caosd-prod, responds to its Datadog alerts |
| `runner-prod` | `runner/configuration.nix` | `caos-runnerd` on another machine, reaching caosd-prod by iroh |
| `nix-prod` | `nix/configuration.nix` | runner-prod with `required-nix=true` and a persistent data volume: the only runner for test stacks and flake builds |

All import `base.nix`: the EC2 base (SSM shell, amazon-init off, the dhcpcd
guard), secrets from AWS Secrets Manager, and the Datadog agent.

## Deploying

On the machine you want to become the host:

```sh
nix run github:softmax-universe/caos#deploy-caosd-prod
```

That is the whole procedure. It reads the host's facts, refuses if the machine
is not ready, builds the role with those facts, and switches. Add `--refresh`
if nix serves a stale revision, and pass a flake ref to deploy from somewhere
other than the revision the driver itself came from:

```sh
nix run 'git+https://github.com/softmax-universe/caos?ref=my-branch#deploy-caosd-prod'
```

The driver bakes in its own source (`-X main.defaultFlake=path:${self}`), so
the driver and the host config it applies are always the same revision. Passing
a ref means only "build from somewhere else" — it is not needed to make a
branch deploy itself.

### The nix runner

caosd-prod runs no runners. Jobs that carry `required-nix=true` (`dev/test-stack`
and every flake-builder build) run on `nix-prod`, one machine whose persistent
`/data` volume holds the warm nix store, the dev stacks' repo and their image
store. It is a single machine on purpose: a second would start with a cold
store. With it down those jobs wait for a runner and fail at the pending
deadline (900 s), and caosd's bring-up waits too, since it builds through it.

It is an instance plus a separate EBS volume (metta `devops/tf/caos/nix_runner.tf`),
so the instance can be replaced and keep the volume. On first boot the volume is
formatted by label `caos-data` (`caos-data-disk.service`); after that the label
is what finds it. `caos-runner` is the unit, as on runner-prod, and the first
boot switches to this flake's `nix-prod` the same way.

### Rolling out a revision

A push to `main` is live in six places: the runners, the server, the watchdog,
the secret store's grants, and the session environment's pin and setup script.
Do them in this order, with one revision (`REV=$(git rev-parse origin/main)`)
used in every step. **All of them are part of the rollout, and whoever runs it
does them all, in the same sitting, including step 7.** A rollout that stops
after the server leaves every new
session on the previous client: when an arg or a protocol changed (2026-12-02,
`required-caosd` to `required-nix`) those sessions build jobs no runner takes
and fail. It is not finished until step 7's fresh-session check passes.

**Read these steps at `REV`, not from whatever checkout is at hand:**
`git fetch origin && git show origin/main:prod/README.md`. A working tree on a
branch holds the steps as they were when the branch forked. On 2026-12-17 a
rollout followed a checkout 13 days behind `main`, whose copy had neither the
watchdog step nor the secret-store step; the watchdog was switched late,
after the server instead of with it.

**caosd is stopped while the runners switch.** A claimed job has no execution
deadline and the server keeps no record of which runner holds it. If a runner is
restarted while it holds a claim, the server waits on that claim forever, and
every later request for the same arg tree waits with it: recording hangs for
240 s and the session hook refuses the prompt (2026-11-27, after a rollout that
switched the server first and a runner 30 s later; a `systemctl restart caosd`
cleared it). With the server stopped, a runner has nothing to claim, and the
new caosd starts with no claims.

**Apply metta's `devops/tf/caos` first when `REV` needs something from it**:
a permission, a secret, a parameter. A unit that fails while the server
switches fails the whole switch (status 4), and the driver stops before it
records `/caos/deployed-revision`, so new runner hosts keep booting the
previous revision. On 2026-12-26, #683's `caos-runner-slots` got `AccessDenied`
putting metrics to CloudWatch because metta#33670, which grants it, was planned
to land after the rollout. caosd came up, but the deploy had to be run again
once the grant was applied. A revision's PR should say when it depends on a
metta change.

1. **Build the release for that commit, and wait for it.** Nothing builds it
   on a push: the `release` workflow's `client` job runs when dispatched.

   ```sh
   gh workflow run release.yml --ref main
   gh run watch "$(gh run list --workflow release.yml --event workflow_dispatch \
     --limit 1 --json databaseId --jq '.[0].databaseId')" --exit-status
   ```

   Check the run's commit is `REV` (`gh run view <id> --json headSha`): it
   builds whatever `main` is when dispatched. It fills the binary cache and
   publishes `build-<the first 12 characters of REV>`, which step 7 pins and
   which CI's `test` job then drives the suite with. Until it finishes, a host
   deploy builds instead of substituting. About 3 to 6 minutes.
2. **Stop caosd**, on caosd-prod over SSM. This drops everything in flight.
   Note `readlink -f /run/current-system` first: that is the rollback target.

   ```sh
   readlink -f /run/current-system
   systemctl stop caosd
   ```

3. **Each runner**, over SSM, on every instance of the `caos-runner`
   autoscaling group, and on `nix-prod` with `#nix-prod` in place of
   `#runner-prod`. A host that booted since the last rollout runs that
   rollout's revision: first boot switches to the `/caos/deployed-revision`
   SSM parameter, which step 4 writes.

   ```sh
   systemd-run --wait --collect --setenv=HOME=/root \
     --setenv=PATH=/run/wrappers/bin:/run/current-system/sw/bin \
     nixos-rebuild switch --refresh \
       --flake "github:softmax-universe/caos/$REV#runner-prod"
   ```

   Then `systemctl is-active caos-runner`. The `iroh-vhost` lines in
   `journalctl -u caos-runner` will report a lost connection until caosd is
   back; the runner iroh endpoints, and so the tickets, survive.
4. **The server, which starts caosd.** The driver reads the host's own facts,
   so run it on caosd-prod, over SSM, pinned to `REV`. `systemd-run` keeps it
   alive through the switch, but gives it no PATH:

   ```sh
   systemd-run --unit=caos-deploy --collect --setenv=HOME=/root \
     --setenv=PATH=/run/wrappers/bin:/run/current-system/sw/bin \
     --setenv=NIX_CONFIG='experimental-features = nix-command flakes' \
     nix run "github:softmax-universe/caos/$REV#deploy-caosd-prod" --refresh
   ```

   About 45 s. After the switch the driver writes `REV` to the
   `/caos/deployed-revision` SSM parameter, through the instance role. It
   refuses a flake with no git revision, since no runner could boot that.
   If `systemctl is-active caosd` is not `active` afterwards,
   `systemctl start caosd`. Then check that the three `iroh-vhost` lines in
   each runner's `journalctl -u caos-runner` are current.

   Stopping caosd first and letting the driver start it was run on 2026-12-01
   (one runner, whose system did not change, so it did not restart): the driver
   ran with caosd stopped, switched in 36 s and left caosd `active`. On
   2026-12-08 it was run with two runners and `nix-prod`, whose systems all
   changed: the driver took 2 min 56 s, most of it the stack's bring-up, and
   the runners took jobs within 30 s of the stack coming up.
5. **The watchdog**, over SSM on `watchdog-prod`. Its run probe executes the
   `std/hello` of the revision the watchdog was built from, and a server can
   refuse an older std: on 2026-12-08 the new server answered the old hello
   with `docker image "seeded-deep-deps" is mutable`, and `caos.probe.run`
   was CRITICAL every two minutes until the watchdog was switched.

   ```sh
   systemd-run --wait --collect --setenv=HOME=/root \
     --setenv=PATH=/run/wrappers/bin:/run/current-system/sw/bin \
     nixos-rebuild switch --refresh \
       --flake "github:softmax-universe/caos/$REV#watchdog-prod"
   systemctl start caos-watchdog-probe
   journalctl -u caos-watchdog-probe -n 8 -o cat
   ```

   All three probes should read `OK`. The first `caos.probe.run` compiles the
   new hello (4.9 s on 2026-12-08, against under 1 s cached).
6. **The secret store.** A grant covers the commits a reader named when the
   store was pushed (the root README, "Secrets"). Step 4 published a new
   commit on `refs/caos/dev` and `main` has moved, so neither is granted: step
   7's `drive` fails with `drive: no token at /secret/claude-oauth-token`.
   (On 2026-12-17 `drive` ran with no push after step 4, though `std/go`, which
   it is built on, had changed. Why is not known, and it says nothing about
   the other secrets, so push anyway.)
   Whoever holds the secrets directory pushes it again, from their own
   machine:

   ```sh
   caos-cli secrets-push --dir=<d> --server=caos://<ticket>
   ```

   It reports, per reader, the commits it approved. A reader on a branch
   covers its newest 20 commits, so it also warns for each of those that the
   new server cannot evaluate (`docker image "seeded-deep-deps" is mutable`
   for commits before #496). Only a warning that names a branch's newest
   commit means a tool is broken.

   **If the holder is not at hand, do not wait on step 7.** Run its `drive`
   from the previous rollout's worktree (`../rollout-<previous REV>`), with the
   client built at `REV`. That tree's `drive` was granted by the last push and
   stays granted, and `env-show`, `env-update`, `start`, `conv` and `archive`
   are calls to the Claude Code API, the same from either tree. On 2026-12-18
   `drive` at `REV` failed as above while the same command from the previous
   tree ran, and the pin, the bump and the fresh-session check were done that
   way. The push is still owed: a tool at `REV` is granted no secret
   until it happens, and `drive` at `REV` running is the check that it did.

   **The fallback fails when `REV` changes what a runner hands a worker.** The
   previous tree's `drive` runs on images built at that tree, so their `caos`
   is the old one, and the new runners may not speak to it. On 2026-12-26,
   after #672 (the job on stdin, not argv), it failed with
   `caos: invalid job json: EOF while parsing a value at line 1 column 1`, and
   so did every other client still on an older image. Then step 7 waits for
   the push, and sessions are broken until it is done: an old session's jobs
   fail on the new runners, and the moved pin alone leaves a new one on
   `STALE INSTALL`. Before such a rollout, make sure the holder can push in
   the same sitting.

   `drive` answering `OAuth access token has expired` is a different fault:
   the token lasts 30 days. Mint one with `integrations/claude-code/drive/authorize.go`,
   put it in `claude-oauth-token` and no other secret, and push again.
7. **The session environment.** Sessions install the caos that the
   `caos-session` repo pins, not `main`. Move the pin there (its README,
   "Moving the pin"), to `REV` and not to whatever `main` is by then:
   `nix flake lock --override-input caos github:softmax-universe/caos/$REV`
   (`nix flake update caos` takes `main`'s head, which had moved past the
   deployed commit during the 2026-12-10 rollout). Then set both `rev=` values
   in `.caos-expr`, land it, and bump the first-line date of the `Caos`
   environment's setup script with `drive env-update`
   (`integrations/claude-code/drive`), which takes the whole script. Change
   only that line. `drive env-show` and `env-update` print the setup line, which
   holds the server ticket and the reader key: redact the output.

   Run `drive` from a scratch worktree of `REV` that can reach the server
   (or of the previous `REV`, when step 6 has not been done: see there),
   with a locally built client. Do not mint a ticket for this (`caosd ticket`
   over SSM writes a bearer credential into SSM command history):

   ```sh
   git worktree add --detach ../rollout-$REV $REV && cd ../rollout-$REV
   git remote add caos <the caos:// remote of an existing checkout>  # ticket
   git config caos.secret-readers "$CAOS_READER_KEY"
   nix build github:softmax-universe/caos/$REV#caos-cli -o /tmp/caos-cli
   export PATH=/tmp/caos-cli/bin:$PATH
   drive() { caos-cli run --base:@=integrations/claude-code/drive \
               --at="$(date +%s)" "$@"; }

   drive --verb=env-show --env=Caos > /tmp/show.out
   ```

   Worktrees share one git config, so `git remote add` fails if the remote
   exists and `git config caos.secret-readers` overwrites the key every
   checkout of that repo uses. `env-show` prints a header, then the script
   after the `--- setup / init script ---` line. Copy that script, replace
   only its first line (`echo <date>`), and check the rest is identical.

   `caos-cli` ingests only git-tracked paths inside the worktree, so stage the
   file, run, and remove it. It holds the ticket and key: never commit it.

   ```sh
   git add init-script.tmp
   drive --verb=env-update --env=Caos --init-script:@=init-script.tmp
   git rm -qf init-script.tmp
   ```

   The reply prints `mcp=<nil>` even though the setting is kept; run
   `env-show` again and confirm `mcp=true`, the new first line, and an
   unchanged server and reader key. The stored script gains one trailing blank
   line; compare everything after the first line ignoring trailing blank lines.

   To inspect a session you were given as a `claude.ai/code/cshk_…` link, take
   its id from `drive --verb=list` (`cse_` plus the first 24 characters): `drive`
   rejects the longer share form.

   `caos-session` has no branch protections, so push the pin commit straight to
   `main` instead of opening a PR: it is the lock update above plus both
   `rev=` edits, and earlier pin commits there were pushed that way. A direct
   push skips review, so pin only a commit whose release build succeeded
   (step 1). Land it BEFORE the `env-update`: an environment reruns its setup
   only when the script text changes, so a bump made first installs the old
   client again, and the pin that lands afterwards leaves sessions on
   `STALE INSTALL` until a second bump.

Check it with a fresh session: `drive start --env=Caos
--repo=softmax-universe/caos-session` asking for caos `help` with no path
(there is no `caos_status` tool). It should report `client CAOS_REV:
build-<the first 12 characters of REV>` and `server: reachable`, with no
`STALE INSTALL`. `drive info` shows only provisioning (look for "Running setup
script"). Read the reply at the session's `view:` URL, or without a browser:
`drive conv` prints the session's ref, and the reply is the last file under
`.caos/transcript/` in that ref's tree, fetched into a scratch bare repository.
Archive it after (`drive archive`).

Run on one runner, and on 2026-12-08, 2026-12-17 and 2026-12-18 on two runners
and `nix-prod`. A revision whose runner protocol changed has not been tried.

### Do not use `nixos-rebuild` directly

```sh
nixos-rebuild switch --flake github:softmax-universe/caos#caosd-prod   # FAILS
# error: The option `caos.advertiseAddress' was accessed but has no value defined
```

That is deliberate. The address clients reach the machine on differs per box,
so a role several machines share cannot declare it, and a pure flake cannot
read it. The driver reads it from IMDS and layers it on with `extendModules`.
An unset option is a named build failure rather than a machine that quietly
advertises a private address and makes every client fall back to an iroh relay
(~4.6s versus ~100ms for a cached run).

## What the machine needs first

* **A NixOS EC2 instance.** Any recent NixOS AMI.
* **A data volume labeled `caos-data`.** It carries docker's `data-root`, the
  registry, redis and the server's git repo; without it they land on the small
  root disk. Label it once — this **erases** that disk:

  ```sh
  sudo mkfs.ext4 -L caos-data /dev/nvme1n1
  ```

  To adopt a volume that already holds a filesystem, relabel instead:
  `sudo e2label /dev/nvme1n1 caos-data`.
* **A public IPv4, ideally an Elastic IP.** It goes into the iroh ticket, so it
  should not change under clients. The driver refuses if there is none.
* **Inbound UDP 11204**, the iroh transport's fixed port. Nothing else needs to
  be open: there is no sshd, and shell access is over SSM.

## After deploying

`caosd` is a systemd unit, enabled, so it comes back on its own after a reboot.
It also comes back when the stack's container dies: the unit waits on `caos-stack`
and fails when it exits, and `Restart=always` runs `caosd up` again 30 seconds
later. `journalctl -u caosd` shows "the caos-stack container exited".

```sh
systemctl status caosd          # the stack
journalctl -u caosd             # why it did not start
sudo cat /data/caos/stack/iroh/ticket
sudo -u caos caosd doctor       # is every stored object's history stored?
```

`caosd doctor` reads every object in the store: about 14 minutes on 1.38M
loose objects (2026-11-10). It is read-only and runs beside the live stack.

The ticket is the one string a client needs, and it survives restarts:

```sh
git remote add caos caos://<ticket>
```

## Tuning redis memory

Redis is capped at 2gb unless the machine says otherwise, and at the cap it
evicts live results and blobs (`allkeys-lru`) rather than failing. Set the cap
in a file on the box; no deploy is needed, only a restart:

```sh
echo 16gb | sudo -u caos tee /data/caos/redis-maxmemory
sudo systemctl restart caosd
```

The file overrides the default for the `caosd` unit; delete it to go back to
2gb. Check with `docker exec caos-stack redis-cli info memory` (`maxmemory_human`,
`evicted_keys`).

## Blocking a worker or a reader key

The server refuses work named in `/data/caos/stack/blacklist` (set
`CAOS_BLACKLIST` to move it). It reads the file again whenever it changes, so
a block or its removal takes effect on the next request, with no restart.
One entry per line; text after the value is a reason, quoted in the refusal:

```text
# a tool's worker, by the oid of its script arg
oid 00bf3d1669124c36f6d513cb5560ef91c4254a85 beta-test burns every core; talk to malcolm
# everything presenting this SecretReaderKey, by the key's sha256
reader-key <64 hex>
# a docker image, by digest
image sha256:<64 hex>
```

- `oid` matches a job's arg tree or any top-level arg of it. To name a tool,
  take its `worker1` from `git ls-tree <arg tree>` in `/data/caos/stack/git`
  (the arg tree is the `req` of a worker's `--job=`). Do not block a `base`:
  every tool written on that image shares it.
- `reader-key` is `printf %s "$KEY" | sha256sum`, the digest the
  `caos:secret-readers:active` set in redis already holds. A blocked key is
  refused at admission and at every later dispatch, so a session already
  running stops at its next job.
- A refused job fails with 403 and is not cached: delete the line and the same
  work runs.
- A line that does not parse fails every request with 500 until it is fixed.
  Write the new file beside it and `mv` it into place.

A block refuses new jobs. It does not stop one already running: kill its
worker container for that (`docker ps` on the runner, then `docker stop`).

## Migrating a machine that already ran caos by hand

Wipe the stack state; do **not** chown it.

```sh
sudo systemctl stop caosd
sudo rm -rf /data/caos/stack
sudo systemctl start caosd
```

The state tree is deliberately mixed-ownership — the top level belongs to the
host user running caosd, while `git/`, `redis/` and `registry/` are created by
the stack container as root. A blanket `chown -R` looks like the fix and breaks
the server, which then reports the repo as `fatal: not in a git directory`.

## The watchdog

`watchdog-prod` is a t3.small in the same account that shares none of the
server's failure modes: no docker, no stack, no `/data`. It exists because the
failures that matter most (a container veth swallowing the metadata route and
killing SSM; disk or memory exhaustion) are exactly the ones a process on the
server cannot report.

Detection is Datadog's. The agent on each host reports units, disk, memory
and containers; `caos-watchdog probe` runs every two minutes and adds three
service checks: `caos.probe.iroh` (a real `git ls-remote caos://<ticket>`),
`caos.probe.run` (`caos-cli run std/hello` with a fresh `--date`, so the
server has to compute, not just answer) and `caos.probe.ssm` (an SSM
RunCommand round trip). The two client latencies go up as gauges,
`caos.probe.iroh.seconds` and `caos.probe.run.seconds`. The monitors over
all of it are code in metta, `devops/tf/datadog-monitors/caos_monitors.tf`,
tagged `service:caos`.

Response is `caos-watchdog respond`, a daemon that polls those monitors.
When any alert, it posts to Slack #alerts-caos at once (no model in that path),
waits 90 s for the rest of the storm, then runs ONE Claude Code session over
the whole set with `watchdog/runbook/CLAUDE.md` as its instructions. The
session reaches the host only through `caos-watchdog ssh`, which refuses
reboots, redeploys and anything that rewrites `/data/caos/stack`; those it
asks for in Slack. `watchdog/respond.go` has the caps: one incident at a
time, a session only when something NEW alerts, at most 3 per incident and 8
per day. The ledger is `/var/lib/caos-watchdog/incident.json` and
`incidents.jsonl`; transcripts are under `sessions/`.

Deploying it:

```sh
sudo nixos-rebuild switch --refresh --flake github:softmax-universe/caos#watchdog-prod
```

The instance, its IAM role (SSM on the one prod instance, read of four
secrets, nothing that reboots) and the empty secrets are OpenTofu in metta,
`devops/tf/caos`. The secret VALUES are set by hand once:

```sh
aws secretsmanager put-secret-value --profile caos-admin --region us-east-1 \
  --secret-id caos/datadog-api-key --secret-string "$DD_API_KEY"
# likewise caos/watchdog/datadog-app-key, caos/watchdog/anthropic-api-key,
# caos/watchdog/slack-webhook
```

From a shell on the box: `caos-watchdog ssh -- <cmd>` runs a command on the
server, `systemctl status caos-watchdog caos-watchdog-probe.timer` shows the
two units, `journalctl -u caos-watchdog-probe` the probe results.

## Runners on other machines

`runner-prod` adds compute without adding a server. Each such host runs the
same runnerd caosd-prod's stack runs, and its workers see the same names —
`caos-server`, `caos-registry:5000`, `caos-redis:6379`, and `localhost:5000`
for the docker daemon's pulls — but behind each is `iroh-vhost pin`, splicing
to that service on caosd-prod over iroh. `runner/configuration.nix` has the
diagram. No address and no VPC rule is involved, so a runner can be anywhere
that can reach caosd-prod's UDP ports.

The server side is `caosd up --runner-tickets` (on in `caosd/configuration.nix`):
three more endpoints, each with its own key, on UDP 11205 (server), 11206
(registry) and 11207 (redis). They are separate from the client ticket because
they reach more — the registry and an unauthenticated redis — so they go only to
runner hosts, and rotating them does not touch anyone's `caos://` remote.

Copy them into Secrets Manager once, from a shell on caosd-prod; they survive
restarts, like the client ticket. `caosd runner-ticket` prints the bare endpoint
ticket (no `caos://`), which is what the runner's `iroh-vhost pin` reads:

```sh
for s in server registry redis; do
  aws secretsmanager put-secret-value --region us-east-1 \
    --secret-id caos/runner-ticket/$s --secret-string "$(caosd runner-ticket $s)"
done
```

(The secrets themselves, the runner instances and their role are OpenTofu in
metta, `devops/tf/caos`; caosd-prod's role may write these three.) Then on each
runner host:

```sh
sudo nixos-rebuild switch --refresh --flake github:softmax-universe/caos#runner-prod
```

`systemctl status caos-runner` shows the unit; `journalctl -u caos-runner` the
gateway and runnerd together. The tickets carry caosd-prod's public address,
so a runner should reach it directly; if UDP 11205-11207 is blocked it falls
back to the relay, which works but turns a 1.5 GB image pull into a crawl.
To rotate the tickets: on caosd-prod,
`rm -r /data/caos/stack/iroh-runner && systemctl restart caosd`, put the new
values as above, and restart `caos-runner` on every runner host.

What a runner host does not share with caosd-prod: the persistent volumes an
image asks for (`CAOS_GRANT_VOLUMES`, e.g. cargo's target cache) are per engine,
so work that lands on a different machine starts those cold. And its runnerd is
the revision the HOST was deployed at, not the server's; redeploy runners with
the server when the runner protocol changes.

### Autoscaling

The runner-prod hosts are an autoscaling group (metta, `devops/tf/caos/runner.tf`)
that tracks the generic pool's utilization, `busy / (busy + idle)` from
`caos_runner_generic_slots` (spec/metrics.md). caosd-prod puts the two counts to
CloudWatch every minute (`caos-runner-slots` in `caosd/configuration.nix`), and
the group adds hosts while utilization stays above its target and removes them
while it stays well below. A busy slot is one running a job; an idle resident
worker does not count, because a waiting job can evict it. caosd-prod's own
runnerd is part of the pool but not of the group, so it shifts the ratio and
never scales. Jobs pinned to another pool, such as the nix runner's, are in
neither count.

Scale-in drains first. The group's termination hook holds the host while
`caos-runner-drain` (in `runner/configuration.nix`) sends runnerd `SIGUSR1`,
which stops it taking jobs. The host then waits up to 45 minutes for its
workers to finish, stops the resident ones that remain, and completes the hook;
after an hour the hook lets termination go on regardless.
`journalctl -u caos-runner-drain` on the host shows how far it got. Draining
matters because a claimed job has no deadline: a host that vanished mid-job
would leave its caller waiting forever.

A new host takes some minutes to join: first boot switches to the deployed
revision from the nix cache, then pulls worker images as jobs need them. Bursts
shorter than that are absorbed by the hosts already running.

## The binary cache

Hosts never build caos. `s3://caos-nix-cache-109251245574` is a private
binary cache in the account; both roles list it as a substituter with its
public key (`prod/base.nix`) and read it through their instance role. The
`release` GitHub Actions workflow fills it when dispatched for a commit
(rollout step 1), from the same build that ships the client (caos-tools, the
deploy driver, the watchdog's system closure), so for a commit built that way
a host deploy is substitution. To push by hand, for a commit CI has not
built yet:

```sh
KEY=$(mktemp) && aws secretsmanager get-secret-value --profile caos-admin \
  --region us-east-1 --secret-id caos/nix-cache-signing-key \
  --query SecretString --output text > "$KEY"
AWS_PROFILE=caos-admin nix copy \
  --to "s3://caos-nix-cache-109251245574?region=us-east-1&secret-key=$KEY" \
  .#nixosConfigurations.watchdog-prod.config.system.build.toplevel
rm "$KEY"
```

Then on the host, `nixos-rebuild switch --refresh --flake
github:softmax-universe/caos#watchdog-prod` is substitution, not compilation, and
`deploy-caosd-prod` on the server stops rebuilding 498 crates.

## Adding a role

Add `prod/<daemon>/configuration.nix` and a `nixosConfigurations.<daemon>-<env>`
entry in the root `flake.nix`, merged **outside** `flake-utils.lib.eachDefaultSystem`
— `nixosConfigurations` is not per-system. Take the daemon from
`self.packages.x86_64-linux.*` so the machine and the checkout are one revision.

Import `base.nix` for the EC2 base, secrets and Datadog; add the role's
units to `caos.datadog.units` so the shared unit monitor covers them.
