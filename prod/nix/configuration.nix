# nix-prod: the nix runner, on a machine of its own.
#
# It runs the jobs that carry `required-nix=true` (dev/test-stack and every
# flake-builder build, caos-world `REQUIRED_NIX_ARG`) and nothing else, and it is
# the only runner that grants persistent volumes: the shared nix store, the dev
# stacks' git repo and their podman store. Those volumes are why it is ONE
# machine rather than a fleet: builds share the warm store, so a second box would
# start cold and rebuild what the first has.
#
# THE RUNNER IS runner-prod's, WITH ONE ARG AND A DISK. The server, registry and
# redis are reached through the same iroh pins, so workers cannot tell which
# machine they are on (prod/runner/configuration.nix). What differs:
#
#  - `caos.runner.require = "required-nix=true"`, so only those jobs match;
#  - docker's data-root is on a separate persistent volume mounted at /data,
#    which holds the volumes above. The instance can be replaced and keep it.
#
# The volume is formatted on its first boot, by label `caos-data`.
{
  config,
  lib,
  pkgs,
  ...
}:
{
  imports = [ ../runner/configuration.nix ];

  caos.runner.require = "required-nix=true";
  caos.runner.namePrefix = "runner-nix";

  virtualisation.docker.daemon.settings.data-root = "/data/docker";

  fileSystems."/data" = {
    device = "/dev/disk/by-label/caos-data";
    fsType = "ext4";
    autoResize = true;
    # nofail: a missing data disk should leave a machine with a shell, not a
    # brick nobody can log in to fix.
    options = [
      "nofail"
      "x-systemd.device-timeout=120"
    ];
  };

  # data-root lives under /data, so dockerd must not start first and build its
  # tree on the root disk only for the mount to shadow it.
  systemd.services.docker = {
    after = [ "data.mount" ];
    requires = [ "data.mount" ];
  };

  # The data volume arrives blank and is attached after the instance starts.
  # Format it once, by label, so the mount above finds it. It formats only a
  # disk with no filesystem at all, and only when there is exactly one disk
  # besides the root disk: anything else is a surprise worth stopping on.
  systemd.services.caos-data-disk = {
    description = "Format the nix runner's data volume on first boot";
    wantedBy = [ "data.mount" ];
    before = [ "data.mount" ];
    unitConfig.DefaultDependencies = false;
    path = [
      pkgs.coreutils
      pkgs.gawk
      pkgs.e2fsprogs
      pkgs.util-linux
    ];
    serviceConfig = {
      Type = "oneshot";
      RemainAfterExit = true;
    };
    script = ''
      set -euo pipefail
      if [ -e /dev/disk/by-label/caos-data ]; then
        exit 0
      fi
      root_disk=$(lsblk -no PKNAME "$(findmnt -n -o SOURCE /)")
      data=()
      # The volume is attached a few seconds after the instance starts.
      for _ in $(seq 1 60); do
        mapfile -t data < <(lsblk -dno NAME,TYPE | awk -v root="$root_disk" '$2 == "disk" && $1 != root { print $1 }')
        if [ "''${#data[@]}" -gt 0 ]; then
          break
        fi
        sleep 5
      done
      if [ "''${#data[@]}" -ne 1 ]; then
        echo "caos-data-disk: expected one disk besides $root_disk, found ''${#data[@]}" >&2
        exit 1
      fi
      dev=/dev/''${data[0]}
      if [ -n "$(blkid -o value -s TYPE "$dev" || true)" ]; then
        echo "caos-data-disk: $dev has a filesystem but no caos-data label; not formatting it" >&2
        exit 1
      fi
      mkfs.ext4 -L caos-data "$dev"
    '';
  };

  systemd.tmpfiles.rules = [ "d /data 0755 root root -" ];
}
