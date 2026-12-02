# Operator policy for privileged image grants

An image's `CAOS_GRANT_*` Config.Env declares a request, not authorization.
User flakes can produce arbitrary images; content addressing does not establish
trust. The engine socket is host-root-equivalent, SYS_ADMIN disables the default
seccomp and AppArmor profiles as well as adding the capability, devices expose
host resources, and named volumes expose shared host data. Runnerd grants each
only when an operator policy also allows it.

## Syntax

Runnerd reads its own `CAOS_RUNNER_GRANT_POLICY` (inline text) and
`CAOS_RUNNER_GRANT_POLICY_FILE` (UTF-8 path) once, before polling. If both are
provided their rules are additive. Empty/absent means deny every privileged
grant. Invalid syntax, non-UTF-8 policy or an unreadable configured file is a
fatal startup error. Restart runnerd to apply a policy change.

Each line is `<image-match> <grant>[,<grant>...]`. Blank lines and `#` comments
are ignored; whitespace separates the matcher and comma-separated grant list.
Grants are `socket`, `sys_admin`, `volumes`, and `device:<absolute /dev/path>`.
Every device must be named explicitly: there are no device wildcards, permissions
suffixes or traversal components. Rules are additive; there are no deny rules.

Image matchers:

- `sha256:<64 lowercase hex>`: exact image config Id or manifest digest from
  RepoDigests. This is the preferred multi-tenant policy.
- `registry:5000/team/image`: exact repository from RepoDigests, any digest.
- `registry:5000/team/*`: explicit namespace prefix (including the `/` boundary).
- `*`: explicit operator opt-in to trusting **every image** for those grants.

For example (replace the illustrative digest with an approved real digest):

```text
# Exact approved image
sha256:aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa socket
# Only use repository rules for repositories whose publication you control
trusted.example/team/devbox sys_admin,device:/dev/fuse,volumes
trusted.example/stack/* socket
```

Id, RepoDigests and Config.Env come from the **same** `docker image inspect
--format '{{json .}}'` call. Config.Env cannot forge identity by declaring env
variables named Id or RepoDigests. Successfully inspected immutable references
are cached; failed pulls, failed inspects and invalid inspect responses are not.
A transient failure grants nothing for that attempt and is retried next time.
Denials name the image, grant and operator configuration needed to allow it.

The image must still declare the grant. Socket access also requires the runner's
`CAOS_RUNNER_SOCKET`. Volumes also require a runner whose own
`CAOS_RUNNER_REQUIRE` includes `required-caosd=true`; **a plain runner never
mounts these volumes even with a `* volumes` policy**. `CAOS_WORKER_UID=0` is
unchanged: `caos runner` selects root inside the container/user namespace, not
host privilege, and this policy does not gate it.

## Placement and rollout

`stack/serve` strips inherited `CAOS_RUNNER_GRANT_POLICY_FILE`, overrides the
inline policy with empty text for the plain runner, and gives only the dedicated
caosd runner `CAOS_STACK_CAOSD_GRANT_POLICY` (empty by default).

`caosd up` supplies a development-compatible default for that dedicated runner:

```text
* socket,sys_admin,device:/dev/fuse,volumes
```

Override with `CAOS_CAOSD_GRANT_POLICY` on the caller of `caosd up`, including an
explicit empty value to deny all. This is intentionally not a safe multi-tenant
default. Server `compute.rs::image_ref` converts git images into
`<registry>/caos@sha256:<digest>`; flake tags (`flake-<H>`) are build cache tags,
not separate trusted repository names. A rule allowing the whole `caos`
repository therefore trusts arbitrary user flakes too. Per-build devbox and
stack digests change, which is why the local host workflow needs the explicit
wildcard rather than a misleading repository allowlist.

**Routing is not authorization.** A job can set `--required-caosd=true`. Before
using this in a multi-tenant deployment, the caosd-prod operator must set
`CAOS_CAOSD_GRANT_POLICY` to approved digests (and update them on rebuild), or
empty to disable privileges. The wildcard otherwise preserves the host-root
risk on that dedicated pool. No secrets are required to configure this policy.

**caosd-prod's chosen policy is an approved image-digest allowlist**, updated on
each rebuild of the images that need privileges. It is the NixOS option
`caos.grantPolicy` (`prod/caosd/configuration.nix`): one
`<registry>/caos@sha256:<digest> <grants>` rule per line, exported to
`caosd up` from a store file. Unset, the host keeps the wildcard and the build
prints a warning; an empty string denies every privileged grant. Fill in the
digests before deploying a revision that sets it, or privileged jobs routed to
that pool (test stacks) will be refused.

The general remote runner image (`prod/runner/configuration.nix`) no longer
sets `CAOS_RUNNER_SOCKET` and sets no grant policy. It keeps its own Docker
socket mount solely for runnerd to start containers. Deploying that runner
configuration and the new runnerd closes image self-authorization there. This
change does not deploy or restart production.

Nested tests: `std/caos-test` invokes `dev/test-stack`, running the devbox image;
its `dev/stack-up` starts `stack/serve` on its **own nested podman engine**, not
the outer host engine. That placement explicitly supplies the same compatibility
policy to its nested caosd runner (override with `CAOS_DEV_CAOSD_GRANT_POLICY` in
that placement, including empty). It is not read from a job arg. Outer operator
approval of devbox's SYS_ADMIN, `/dev/fuse`, and volumes remains required. Only
the dedicated inner runner receives the policy; the plain inner runner does not.
