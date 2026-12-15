# The cargo toolchain + workspace-deps bake (design/cargo-workers.md,
# design/flake-images.md finding B). ONE consumer now: the root flake, which
# imports this file once with the cleaned workspace as `src` and its own
# toolchain, takes the workspace build's arguments from `commonArgsFor`, and
# uses `deps` AS its cargoArtifacts and `image` as the cargo worker image --
# one compile of the dependencies, not two. (std/cargo/flake.nix's
# lib.imageFor returns the same `image`.)
#
# It used to have two — the published std/cargo flake tree built itself from
# vendored manifests and stubs, and the root built a separate deps-only base
# for the suite's retired D2 pipeline. Both are gone: std/cargo is a
# host-built streamed core, and the suite builds the test stack image
# (design/test-stack-image.md) instead. The caller supplies its own
# locked inputs (the published flake's lock is derived from the root's at
# publish, so both resolve the same nixpkgs/rust-overlay/crane).
#
# The bake must be SELF-CONSISTENT: cargo fingerprints are keyed on the exact
# compiler build, and dep artifacts contain proc-macro dylibs / build-script
# binaries linked against the compiling toolchain's glibc — so the toolchain
# that baked the deps must be the toolchain that uses them at runtime. That is
# why `env` pins everything the worker sees to the exact store paths baked
# against.
{
  pkgs,
  crane,
  src,
  toolchain,
}:
let
  muslTarget =
    if pkgs.stdenv.hostPlatform.isAarch64 then
      "aarch64-unknown-linux-musl"
    else
      "x86_64-unknown-linux-musl";

  # The toolchain comes from the CALLER, and that is the whole point: the root
  # flake passes the same one it builds the workspace with, so this bake and
  # the root's cargoArtifacts are ONE derivation instead of two compiles of
  # the same ~176 crates. (They used to differ only by minimal-vs-default,
  # a --workspace flag, pname, and the postInstall below — none of which
  # changes what is compiled, but cargo fingerprints on the exact compiler
  # build, so the work happened twice.)
  craneLib = (crane.mkLib pkgs).overrideToolchain toolchain;

  # The vendored crates.io sources for Cargo.lock, plus crane's
  # source-replacement config pointing at them. A store path — the same
  # absolute path at bake time and in-worker, which the fingerprints require.
  vendor = craneLib.vendorCargoDeps { inherit src; };

  # A musl C cross-compiler: rustc links musl self-contained, but C-carrying
  # deps (ring) compile via cc-rs, which needs a real musl cc. The env var must
  # be identical at bake time and in-worker, or the baked fingerprints go stale
  # (rerun-if-env-changed).
  muslCrossCC =
    if pkgs.stdenv.hostPlatform.isAarch64 then
      pkgs.pkgsCross.aarch64-multiplatform-musl.stdenv.cc
    else
      pkgs.pkgsCross.musl64.stdenv.cc;
  muslCCEnvName = "CC_${builtins.replaceStrings [ "-" ] [ "_" ] muslTarget}";
  muslCCEnv = "${muslCCEnvName}=${muslCrossCC}/bin/${muslCrossCC.targetPrefix}cc";

  # DO NOT WRITE THE VENDOR PATHS INTO THE BINARIES (see `vendorRemap` in the
  # root flake for the full reasoning): rustc writes `/vendor/...` instead of
  # the vendor dir's store path, so nix records no reference to the ~500
  # vendored crate sources and crane's blanking pass has nothing to do.
  #
  # It lives HERE, in the one definition of the dependency build, because it
  # is part of every dependency's fingerprint. It used to be set only on the
  # root's `cargoArtifacts`, which made that and `deps` below two derivations
  # compiling the same ~176 crates. `env` repeats it for the same reason: an
  # in-worker cargo without it re-fingerprints every baked dependency.
  vendorRemap = "--remap-path-prefix=${vendor}=/vendor";

  # THE ARGUMENTS OF THE WORKSPACE BUILD, shared field-for-field by every
  # build of the workspace: the root flake's `cargoArtifacts`, its
  # `workspaceBins`, and `deps` below. One attrset, so they cannot drift -- and
  # the root flake asserts at evaluation that its dependency build IS `deps`
  # (`cargoBakeParity` there), so a field added on one side fails evaluation
  # rather than silently compiling everything twice.
  #
  # `profile` is the cargo profile: `dev` for the bake, the dev stack and every
  # local build; `release` for the prod hosts' binaries.
  commonArgsFor =
    profile:
    {
      inherit src;
      cargoVendorDir = vendor;
      RUSTFLAGS = vendorRemap;
      strictDeps = true;
      # pname is part of the derivation name, so a different one is a
      # different build of the same crates.
      pname = "caos-workspace";
      version = "0.1.0";
      cargoExtraArgs = "--locked --workspace";
      CARGO_BUILD_TARGET = muslTarget;
      # dev: opt-level 0 for the workspace (Cargo.toml raises dependencies to
      # 2), no LTO, many codegen units -- the fast-iteration profile.
      # release: Cargo.toml's [profile.release]; the prod hosts only.
      CARGO_PROFILE = profile;
      # Smaller debuginfo (file:line in backtraces, no full DWARF). `env`
      # repeats it: a profile-key mismatch is a silent full rebuild.
      CARGO_PROFILE_DEV_DEBUG = "line-tables-only";
      # Record both absolute paths Cargo fingerprints. The worker must use
      # these exact locations: build-script executables and their OUT_DIRs
      # are keyed on the target directory too.
      postInstall = ''
        wsroot=$(pwd -P)
        echo -n "$wsroot" > $out/ws-root
        targetdir="''${CARGO_TARGET_DIR:-target}"
        case "$targetdir" in /*) ;; *) targetdir="$wsroot/$targetdir" ;; esac
        echo -n "$targetdir" > $out/target-dir
      '';
    }
    // {
      ${muslCCEnvName} = "${muslCrossCC}/bin/${muslCrossCC.targetPrefix}cc";
    };
  commonArgs = commonArgsFor "dev";

  # PER-MEMBER FEATURE RESOLUTIONS. `--workspace` unifies features across
  # every member; `-p <member>` resolves a NARROWER set, so the same
  # dependency gets different flags, a different fingerprint, and is
  # recompiled. Without this loop every per-crate job (decompose.rs
  # `mode=all`) re-checks the whole dep graph.
  #
  # One warm per command decompose.rs runs, with its exact flags, because the
  # flags change the resolution too: `--all-targets` and `test` bring a
  # member's dev-dependencies in, `build` and plain `check` leave them out
  # (caos-iroh's `tempfile` adds bitflags/std and rustix, which
  # re-fingerprints most of iroh's graph). `doc --no-deps -p` reads what plain
  # `check` warms. To see a miss, run a job's command in the image with
  # CARGO_LOG=cargo::core::compiler::fingerprint=info: each dirty dependency
  # names its reason.
  #
  # The members are crane's DUMMY sources, and that is the point -- their
  # dependencies are the target; their own artifacts are discarded when the
  # real build runs.
  #
  # jq by store path, NOT nativeBuildInputs: crane sets that attribute itself,
  # so assigning it here takes the build's own tools out with it.
  #
  # No `|| true`: a warm that silently does not warm is the silent full
  # rebuild this file exists to prevent.
  warmMembers = ''
    for m in $(cargo metadata --no-deps --format-version 1 --offline \
                 | ${pkgs.jq}/bin/jq -r '.packages[].name'); do
      echo "bake: warming -p $m" >&2
      cargo check --locked -p "$m"
      cargo check --locked -p "$m" --all-targets
      cargo clippy --locked -p "$m" --all-targets
      cargo build --locked -p "$m"
      cargo test --no-run --locked -p "$m"
    done
  '';

  # THE workspace-deps bake: every dependency pre-compiled for (musl, dev)
  # against crane's dummy workspace sources -- keyed on manifests + lockfile
  # only, so source edits never re-bake. This one derivation serves both the
  # cargo worker image (inflated below) and, on Linux, the root flake's
  # `cargoArtifacts`: ONE compile of the ~176 dependencies for both.
  deps = craneLib.buildDepsOnly (commonArgs // { postBuild = warmMembers; });

  # The image builder may run on a different platform from the Linux worker
  # contents. Use tools for the platform executing fakeRootCommands while
  # continuing to inflate the Linux-built dependency archive.
  inflateWith = buildPkgs: ''
    wsroot=$(cat ws-root)
    targetdir=$(cat target-dir)
    mkdir -p ".$targetdir"
    ${buildPkgs.gnutar}/bin/tar --use-compress-program=${buildPkgs.zstd}/bin/zstd \
      -xf ${deps}/target.tar.zst -C ".$targetdir"
    chown -R 1000:1000 ".$wsroot"
    chmod -R u+w ".$wsroot"
  '';
in
# rec: `image` (at the end) is assembled from the attributes above it.
rec {
  inherit
    muslTarget
    toolchain
    vendor
    vendorRemap
    commonArgs
    commonArgsFor
    warmMembers
    muslCrossCC
    muslCCEnvName
    muslCCEnv
    deps
    craneLib
    inflateWith
    ;

  # The image root shared by both consumers: only the two recorded paths. The
  # baked target/ is deliberately NOT inflated into a store path — dockerTools
  # would symlink its files read-only into /nix/store, and the worker must
  # overwrite the dummy workspace-crate artifacts in place — hence `inflate`
  # below, run in the image's fakeRootCommands instead.
  rootEnv = pkgs.runCommand "cargo-bake-root" { } ''
    mkdir -p $out
    cp ${deps}/ws-root $out/ws-root
    cp ${deps}/target-dir $out/target-dir
  '';

  # The worker-side env: the pinned toolchain, a C linker (the same cc-wrapper
  # the bake's build scripts and proc macros linked under, so everything
  # resolves against one glibc), the musl cross cc, and git (the workspace's
  # git-spawning unit tests) — all riding the image closure via these
  # references. /bin is where each consumer's caos (and, for the D2 image, its
  # shell) lives.
  env = [
    "PATH=${toolchain}/bin:${pkgs.stdenv.cc}/bin:${muslCrossCC}/bin:${pkgs.gitMinimal}/bin:/bin"
    # A writable home; the worker copies the vendor config here.
    "CARGO_HOME=/tmp/cargo"
    "CAOS_VENDOR_CONFIG=${vendor}/config.toml"
    # Both must match the bake above.
    "CARGO_PROFILE_DEV_DEBUG=line-tables-only"
    "RUSTFLAGS=${vendorRemap}"
    "${muslCCEnv}"
    # The value stdenv gave the bake. blake3's build script reruns when CC
    # changes, and unset is a change: every job that reached iroh rebuilt
    # blake3, iroh-relay and iroh (cargo's fingerprint log: `EnvVarChanged {
    # name: "CC", old_value: Some("gcc"), new_value: None }`).
    "CC=gcc"
  ];

  # fakeRootCommands fragment: inflate the baked (musl, dev) target/ as REAL,
  # writable files at the exact path the bake recorded, owned by the worker
  # (uid 1000 — it materializes sources at the workspace root and cargo
  # rewrites target/). Crane archives the CONTENTS of CARGO_TARGET_DIR, so
  # extract at $targetdir, not $wsroot.
  inflate = inflateWith pkgs;

  # The cargo worker IMAGE, minus the dockerTools call: the root flake turns
  # this into `workerCargoImage`, and std/cargo/flake.nix's `lib.imageFor`
  # returns it as-is. One definition, so the root needs one import of this
  # file rather than a second one through the subflake.
  image = {
    contents = [ rootEnv ];
    config = {
      # runnerd forces the entrypoint anyway; set it so the streamed compose
      # (which renders config.Entrypoint into a Dockerfile) always has one --
      # same reason the runner image sets it.
      Entrypoint = [
        "/bin/caos"
        "runner"
      ];
      # The /bin on this PATH is the caos the additions layer brings.
      Env = env;
    };
    fakeRootCommands = inflate;
  };
}
