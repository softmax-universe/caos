# Registry write authentication — DRAFT, not deployable

Split from #542. This proposal has a known CI bootstrap blocker, not a transient
missing-secret issue. Dev/test stacks use CAOS_STACK_REGISTRY=no and write to the
host registry. Grants are keyed by published reader tree: every PR tree and every
flake-builder dependency/image change would need operator secrets-push before CI.
That is unacceptable and unresolved. CI test is expected to fail with missing
/secret/registry-auth. Do not publish operator grants just to make this draft green.

## Proposed boundary

One filesystem backend, two listeners: anonymous read-only :5000 (upload purging
disabled) and bcrypt/htpasswd writer :5001. Stable random password, htpasswd and
Docker auth.json are private 0600 files in a 0700 state directory. Server and seed
publisher use the host auth file. Worker builder stages preserve required-caosd
and secret-hash when self-currying; only approved builder/test-stack trees receive
the existing secrets-store credential, never generic interpreters or mock readers.
Remote runner registry pins remain pull-only. Credential headers are scoped to
exact authorities and redirects are disabled. No runnerd grant code is changed.

## Malcolm: open design decision

1. Stack-local writer for dev/test stacks. Each stack owns its registry and writer
   credentials. This loses cross-stack image cache sharing, increasing build time,
   registry storage and network transfer. It avoids giving unreviewed CI trees a
   host-wide publication credential.
2. Host runnerd delivers the credential tree-independently as an operator-policy
   grant, stacked on #520. A flake-builder/devbox image changes identity every tree:
   grants cannot be keyed by a forgeable image label, tool path, environment field
   or caller assertion. Define and verify an unforgeable host-attested identity
   and its confinement before implementing this option.
3. Operator opt-in flag for enforcement during rollout. Keeps existing CI working
   until a grant design is available, but unauthenticated writes remain possible
   wherever enforcement is disabled. This is rollout control, not a security fix.

Recommendation: option 1 as the initial secure implementation. Accept the explicit
cache-sharing cost rather than introduce a new tree-independent authority boundary
before #520 has an unforgeable admission identity. Content-addressed pull-through
or trusted cache promotion can be designed separately; do not silently share a
writer secret to preserve cache hits. Option 3 may stage rollout only with clear
exposure warnings; option 2 needs a separate reviewed threat model and proof.

## Rollout (blocked pending decision)

Reconcile #520/#528 and test the combined exact head. Back up registry storage and
retain maintenance/rollback isolation. Provision private host auth, verify reader
POST/DELETE denial, anonymous writer rejection, authenticated publication followed
by anonymous pulls. Run a cold flake build and nested suite without per-PR operator
steps and prove ordinary-worker write denial before enabling production enforcement.
Basic auth currently uses private-network HTTP, not TLS; host/root compromise is
out of scope. Never deploy this draft or rotate credentials from CI.
