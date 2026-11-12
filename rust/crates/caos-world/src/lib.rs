//! Shared protocol pieces the caos client, server and runners agree on: the MCP
//! message shapes, the secret formats, and the reserved argument names.

pub mod mcp;
pub mod secrets;

/// The reserved ArgTree entry carrying a run's secret-cache-isolation tag
/// (design/secrets.md). Present only when the run is granted ≥1 secret.
pub const SECRET_HASH_ARG: &str = "secret-hash";

/// Canonical bytes to hash for the [`SECRET_HASH_ARG`] entry: the granted
/// secrets' `(worker-visible name, entropy)` pairs, sorted and de-duplicated,
/// each serialized `name\0entropy\n`. Whoever assembles an ArgTree hashes THIS
/// (as a git blob) and stores the resulting digest as the entry — so the key
/// depends on the entropy's DIGEST, never the entropy itself (which is a bearer
/// capability for the cache). The canonical form lives here, in the crate the
/// client and server share, because both compute it and a disagreement would
/// silently split or merge their caches.
pub fn secret_hash_material(pairs: &[(&str, &str)]) -> Vec<u8> {
    let mut pairs: Vec<(&str, &str)> = pairs.to_vec();
    pairs.sort_unstable();
    pairs.dedup();
    let mut out = Vec::new();
    for (name, entropy) in pairs {
        out.extend_from_slice(name.as_bytes());
        out.push(0);
        out.extend_from_slice(entropy.as_bytes());
        out.push(b'\n');
    }
    out
}

/// The bytes whose git blob oid is a session's trace ticket, the root that
/// every tool call of the session hangs off (`caos-cli watch <ticket>` follows
/// it). Derived from the session id alone, so the client can name it without
/// asking a server. Both sides hash THIS, so the ticket the hook prints is the
/// one the server records under; the canonical form lives here for the same
/// reason as [`secret_hash_material`].
pub fn session_trace_material(session: &str) -> Vec<u8> {
    serde_json::json!(["session", session])
        .to_string()
        .into_bytes()
}

/// Arg-name prefix reserved for RUNNER SELECTION (SPEC, "Misc"): an ArgTree
/// entry whose name starts with this must be matched EXACTLY by the runner that
/// takes the job.
///
/// It makes the rendezvous symmetric. A runner's `required` set says which jobs
/// it will accept; a `required*` arg says which runners the JOB will accept —
/// so the generic pool, which requires nothing and therefore matches everything,
/// is excluded from a job that names one. `required-caosd` (below) is the live
/// example: it keeps host-only jobs off the generic runnerd.
pub const REQUIRED_ARG_PREFIX: &str = "required";

<<<<<<< 39364b413c4b26585f225372b3eada7146c3372b
/// The arg a job carries when it must run ON THE CENTRAL SERVER (the caosd
/// host): it needs something that only exists there. Bound as
/// `--required-caosd=true`. Today that is two workers:
=======
/// The one such arg in use: which runner POOL may answer this job.
pub const REQUIRED_POOL_ARG: &str = "required-pool";

/// The pool the core-seeder-runner serves. A seeded entry's `.caos-expr` binds
/// `--required-pool=seeded` and `build-builtins.sh` puts the same pair in the
/// record's `required`, so the seeder satisfies the demand and the generic pool
/// cannot.
///
/// Before this, the seeder won only by being MORE SPECIFIC: the server hands a
/// job to the parked poll with the longest `required` (`offer_job`'s
/// `max_by_key`), and a full arg-tree match beats runnerd's empty one. That is a
/// preference among polls parked AT THAT INSTANT — so whenever the seeder was
/// between polls (it rescans every 5s and its TTL turns over every 20s) the only
/// match was the generic runner, which took a job nothing but a seeder can
/// answer. Intermittent, and it presented as a nix error about a missing flake
/// attribute. An exclusion cannot race; a preference can.
pub const SEEDED_POOL: &str = "seeded";

/// The arg a job carries when it needs a NIX RUNNER: one machine whose
/// persistent volumes hold a warm nix store. Bound as `--required-nix=true`.
/// Today that is two workers:
>>>>>>> 72e089bea37bf554e1eaaadaf3aa41296ce97178
///
/// - dev/test-stack, the devbox daemon, which needs the runner's persistent
///   volumes (`CAOS_GRANT_VOLUMES`: the shared nix store, the dev stacks' git
///   repo, their podman store) and reaches the server's redis and registry by
///   name;
/// - every flake-builder build, which pushes to the registry as
///   `caos-registry:5000`. std/flake-builder curries the arg onto its image, so
///   a `run --base:@=DEEP-DEPS/flake-builder` carries it without saying so. The
///   IMAGE such a build produces runs anywhere.
///
/// It is a `required*` arg on purpose, so the rendezvous does the routing: a
/// plain runnerd requires nothing and so never runs such a job, and only a
/// nix runner — a runnerd started with `CAOS_RUNNER_REQUIRE=required-nix=true`
/// — can. `stack/serve` starts one beside the plain one on a dev stack; prod
/// runs it on its own machine (prod/nix). That runnerd is also the ONLY kind
/// that grants volumes at all, so any other runner mounts nothing of its host's
/// into anything, whatever an image asks for. Being `required*`, it is also
/// inherited by a job's continuations (server `inherited_pool_entries`).
pub const REQUIRED_NIX_ARG: &str = "required-nix";

/// The value [`REQUIRED_NIX_ARG`] is bound to. One spelling, because the
/// rendezvous compares blob oids: `yes` or `1` would name a runner that does
/// not exist.
pub const REQUIRED_NIX_VALUE: &str = "true";

/// The reserved ArgTree entry that names an INSTANCE (design/daemons.md). A job
/// with one is keyed by `(base, affinity)`: the server gives that key a single
/// owner runner and queues every job for it behind that owner, so two jobs for
/// one instance never run in two containers. A job without it is dispatched as
/// any other. The entry is an ordinary arg, so it is part of the cache key.
pub const AFFINITY_ARG: &str = "affinity";

#[cfg(test)]
mod tests {
    /// The server records under, and the hook prints, the oid of these bytes:
    /// changing them renames every session's trace.
    #[test]
    fn a_session_trace_ticket_hashes_the_session_id_alone() {
        assert_eq!(
            super::session_trace_material("cc/abc"),
            br#"["session","cc/abc"]"#
        );
    }

    use super::*;

    #[test]
    fn secret_hash_material_is_order_independent_and_deduped() {
        let a = secret_hash_material(&[("gh", "E1"), ("npm", "E2")]);
        let b = secret_hash_material(&[("npm", "E2"), ("gh", "E1"), ("gh", "E1")]);
        assert_eq!(a, b, "sorted + de-duplicated, so caller order can't matter");
        // Rotating an entropy changes the material (hence the cache namespace).
        assert_ne!(a, secret_hash_material(&[("gh", "E9"), ("npm", "E2")]));
        // The name is part of it (same secret at a different mount is distinct).
        assert_ne!(a, secret_hash_material(&[("GH", "E1"), ("npm", "E2")]));
    }
}
