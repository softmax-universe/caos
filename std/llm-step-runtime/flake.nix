{
  # std/llm-step-runtime: what llm-step needs around it at run time (git with
  # its smart-HTTP helpers, CA certificates), on an image that DECLARES ITSELF
  # RESIDENT (design/daemons.md), so llm-step may answer every step of one
  # session from one process.
  #
  # THERE IS NO /worker HERE. std/llm-step's expression compiles llm-step and
  # std/image-with-worker adds the binary as a layer of the image, so the program is
  # part of the image and of its hash. A resident key is (base, affinity): an
  # image that ran a caller-supplied `worker1`, as std/git-runner does, would
  # let any caller own a session's key and be handed its later steps. Nothing
  # here reads a program from its arguments, and the flake is not rebuilt when
  # llm-step's source changes.
  description = "caos std/llm-step-runtime — the resident image llm-step's compiled worker is baked onto";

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
          name = "caos-llm-step-runtime";
          tag = "latest";
          # No Entrypoint: runnerd forces `/bin/caos runner`, which execs the
          # baked /worker. gitMinimal includes the smart-HTTP remote helpers.
          contents = [
            pkgs.bash
            pkgs.coreutils
            pkgs.gitMinimal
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
