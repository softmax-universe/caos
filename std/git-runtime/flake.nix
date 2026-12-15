{
  # std/git-runtime: the image a COMPILED worker that needs git is baked onto
  # (std/image-with-worker): git with its smart-HTTP helpers, CA certificates,
  # a shell and coreutils. One image for every such worker: std/llm-step,
  # std/model-http,
  # std/run-and-update-ref, the history tools (std/log, std/show, std/diff) and
  # std/merge.
  #
  # THERE IS NO /worker HERE. A worker's expression compiles it (rustc
  # `--output=binary`, or std/go-build) and std/image-with-worker adds the
  # binary as a layer of this image, so the program is part of the image and of
  # its hash, and this flake is not rebuilt when a worker's source changes.
  #
  # IT DECLARES ITSELF RESIDENT (design/daemons.md), so a worker baked onto it
  # MAY answer every job of one key from one process, as llm-step does for a
  # session. That is only safe because the image is the program: a resident key
  # is (base, affinity), and an image that ran a caller-supplied `worker1`
  # would let any caller own a key and be handed its later jobs. A job that
  # names no `affinity` is not resident, whatever its image says: the other
  # workers here run one job in one container, as on any image.
  description = "caos std/git-runtime — the image a compiled worker that needs git is baked onto";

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
          name = "caos-git-runtime";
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
