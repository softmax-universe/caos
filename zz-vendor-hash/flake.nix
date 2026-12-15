{
  description = "scratch: report the vendor hashes of the two host programs";

  inputs.nixpkgs.url = "github:NixOS/nixpkgs/nixos-unstable";

  outputs =
    { self, nixpkgs }:
    let
      forSystem =
        system:
        let
          pkgs = import nixpkgs { inherit system; };
          prelude = builtins.path { path = ./DEEP-DEPS/prelude; name = "prelude"; };
          deploy = builtins.path { path = ./DEEP-DEPS/deploy; name = "deploy"; };
          watchdog = builtins.path { path = ./DEEP-DEPS/watchdog; name = "watchdog"; };
          src = pkgs.runCommand "vendor-hash-source" { } ''
            mkdir -p $out/prod/caosd/deploy $out/prod/watchdog $out/std/go/prelude
            cp -RL "${prelude}/." "$out/std/go/prelude/"
            cp -RL "${deploy}/." "$out/prod/caosd/deploy/"
            cp -RL "${watchdog}/." "$out/prod/watchdog/"
          '';
          d = pkgs.buildGoModule {
            pname = "deploy-caosd-prod";
            version = "0.1.0";
            inherit src;
            modRoot = "prod/caosd/deploy";
            vendorHash = "sha256-AAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAAA=";
          };
          wd = pkgs.buildGoModule {
            pname = "caos-watchdog";
            version = "0.1.0";
            inherit src;
            modRoot = "prod/watchdog";
            vendorHash = "sha256-BBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBBA=";
          };
        in
        {
          caosImage = pkgs.runCommand "both" { } ''
            echo ${d.goModules} ${wd.goModules} > $out
          '';
        };
    in
    {
      packages = builtins.listToAttrs (
        map
          (system: {
            name = system;
            value = forSystem system;
          })
          [
            "x86_64-linux"
            "aarch64-linux"
          ]
      );
    };
}
