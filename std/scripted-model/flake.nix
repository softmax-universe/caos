{
  # std/scripted-model: a scripted model for session tests, as a RESIDENT worker
  # (design/daemons.md) whose program is BAKED INTO THE IMAGE. A resident key is
  # (base, affinity), so the base has to be the code: an image that ran a
  # caller-supplied `worker1` would let any caller own a key and be handed every
  # later job for it. ./worker says what the model does.
  description = "caos std/scripted-model — a scripted model for session tests, as a resident worker with its program baked in";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      forSystem =
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          workerRoot = pkgs.runCommand "scripted-model-worker-root" { } ''
            mkdir -p $out
            install -m 755 ${./worker} $out/worker
          '';
        in
        pkgs.dockerTools.buildLayeredImage {
          name = "caos-scripted-model";
          tag = "latest";
          # No Entrypoint: runnerd forces `/bin/caos runner`, which execs /worker.
          contents = [
            workerRoot
            pkgs.bash
            pkgs.coreutils
            pkgs.gnugrep
          ];
          config = {
            Env = [
              "PATH=/bin"
              "CAOS_RESIDENT=1"
              "CAOS_RESIDENT_POLL_MS=2000"
              "CAOS_RESIDENT_GRACE_SECS=2"
              "CAOS_RESIDENT_MAX_SECS=600"
            ];
          };
        };
    in
    {
      packages = builtins.listToAttrs (
        map
          (system: {
            name = system;
            value = {
              caosImage = forSystem system;
            };
          })
          [
            "x86_64-linux"
            "aarch64-linux"
          ]
      );
    };
}
