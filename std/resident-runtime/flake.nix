{
  # std/resident-runtime: the smallest image a compiled worker can be RESIDENT
  # on (design/daemons.md). It declares CAOS_RESIDENT=1 and carries CA
  # certificates and coreutils; the worker itself needs nothing from it, being
  # a static binary (std/go-build) that talks to caos through /bin/caos.
  #
  # THERE IS NO /worker HERE. std/image-with-worker adds the compiled program
  # as a layer of the image, so the program is part of the image and of its
  # hash. A resident key is (base, affinity): an image that ran a
  # caller-supplied `worker1` would let any caller own a key and be handed its
  # later jobs. Nothing here reads a program from its arguments, and the flake
  # is not rebuilt when a worker baked onto it changes.
  #
  # A worker that needs more around it (git, nix) has an image of its own, as
  # std/llm-step has std/llm-step-runtime.
  description = "caos std/resident-runtime — a minimal resident image for a compiled worker to be baked onto";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      forSystem =
        system:
        let
          pkgs = import nixpkgs { inherit system; };
        in
        pkgs.dockerTools.buildLayeredImage {
          name = "caos-resident-runtime";
          tag = "latest";
          # No Entrypoint: runnerd forces `/bin/caos runner`, which execs the
          # baked /worker.
          contents = [
            pkgs.coreutils
            pkgs.cacert
          ];
          config = {
            Env = [
              "PATH=/bin"
              "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
              "CAOS_RESIDENT=1"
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
