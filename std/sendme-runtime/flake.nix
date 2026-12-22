{
  # std/sendme-runtime: the image std/sendme-import and std/sendme-export are
  # baked onto (std/image-with-worker). It carries sendme, iroh's file transfer
  # tool, and what running it needs. It has no /worker: each tool's compiled
  # program is added as a layer, so the flake is not rebuilt when one changes.
  #
  # RESIDENT, for sendme-export: its job returns the ticket and the process
  # stays up serving it (std/sendme-export/worker.go). sendme-import names no
  # `affinity`, so it is not resident on this image, whatever the image says.
  #
  # sendme's version is whatever the shared flake.lock's nixpkgs gives. A
  # sender and a receiver must agree on it, so both tools print it.
  description = "caos std/sendme-runtime: sendme and script(1), for the sendme tools to be baked onto";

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
          name = "caos-sendme-runtime";
          tag = "latest";
          # No Entrypoint: runnerd forces `/bin/caos runner`, which execs the
          # baked /worker.
          contents = [
            pkgs.sendme
            pkgs.coreutils
            pkgs.cacert
            # `script`, for a pseudo-terminal: `sendme send` panics a few
            # seconds in without one (its "press c to copy" key listener
            # cannot enable raw mode: "reader source not set"). script runs
            # the command through $SHELL, hence bash.
            pkgs.util-linux
            pkgs.bash
            # A tree is sent as a tar: sendme does not carry file modes, so an
            # executable would arrive without its x bit.
            pkgs.gnutar
          ];
          config = {
            Env = [
              "PATH=/bin"
              "HOME=/tmp"
              "SHELL=/bin/bash"
              "SSL_CERT_FILE=/etc/ssl/certs/ca-bundle.crt"
              "CAOS_RESIDENT=1"
              # How long a sendme-export process lives, at most: it stays
              # until evicted or this cap, and refuses an export longer than
              # it (240 minutes).
              "CAOS_RESIDENT_MAX_SECS=14400"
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
