# The caosd-prod host: a machine whose job is to run `caosd up --iroh`.
#
# Apply it with the deploy driver, NOT with nixos-rebuild:
#
#   nix run github:softmax-universe/caos#deploy-caosd-prod
#
# `nixos-rebuild switch --flake ...#caosd-prod` cannot work on its own: this
# role leaves caos.advertiseAddress undefined because it differs per machine,
# so a bare rebuild fails on that option. prod/caosd/deploy reads it off the
# host and layers it on with extendModules -- see prod/README.md.
#
# Nothing here is specific to one instance: the address is supplied at deploy
# time and the data disk is found by label, so a fresh machine needs no edit.

{
  config,
  lib,
  pkgs,
  ...
}:

let
  # The stack's state: the docker images, the registry, redis and the server
  # repo. Named once, because the unit, the caos user's home and every
  # interactive `caosd` have to agree on it.
  dataDir = "/data/caos";
  cfg = config.caos;

  # The redis memory cap lives in a file on the machine, not in this config, so
  # raising it is an edit on the box rather than a deploy. serve's own default
  # (2gb, stack/serve) is far too small for a prod cache: at the cap redis
  # evicts live `caos:result:` and blob keys under allkeys-lru, which shows up
  # as rebuilds, failed registry copies and timeouts, not as an error. The
  # file wins over that default; delete it to fall back. Its content is any
  # value redis accepts, e.g. `16gb`. Read at every start, so a change takes
  # effect on `systemctl restart caosd`.
  redisMaxmemFile = "${dataDir}/redis-maxmemory";
  startCaosd = pkgs.writeShellScript "caosd-up" ''
    if [ -s ${redisMaxmemFile} ]; then
      CAOS_STACK_REDIS_MAXMEM="$(${pkgs.coreutils}/bin/tr -d '[:space:]' < ${redisMaxmemFile})"
      export CAOS_STACK_REDIS_MAXMEM
    fi
    ${cfg.package}/bin/caosd up --iroh || exit 1
    # `up` returns once the stack is ready and leaves its container running on
    # its own, so nothing here noticed it die: caosd-prod sat with the server
    # aborted and the unit still "active" for 23 hours. Say ready, then stay
    # alive exactly as long as the container does. Its exit is this unit
    # failing, and Restart= runs `up` again.
    ${pkgs.systemd}/bin/systemd-notify --ready
    ${config.virtualisation.docker.package}/bin/docker wait caos-stack > /dev/null
    echo "caosd: the caos-stack container exited" >&2
    exit 1
  '';
in
{
  # The EC2 base (SSM, amazon-init off, the dhcpcd guard, secrets, Datadog)
  # is shared with the watchdog host; what remains here is the stack itself.
  imports = [
    ../base.nix
    ../docker.nix
  ];

  options.caos = {
    package = lib.mkOption {
      type = lib.types.package;
      description = "The caos-tools build providing bin/caosd. Supplied by the flake so the machine runs THIS revision.";
    };
    dataDevice = lib.mkOption {
      type = lib.types.str;
      default = "/dev/disk/by-label/caos-data";
      description = ''
        The bulk volume for docker images, the registry, redis and the server repo.
        By label, because EBS device enumeration order is not stable. Label it once:
          mkfs.ext4 -L caos-data /dev/nvme1n1
      '';
    };
    advertiseAddress = lib.mkOption {
      type = lib.types.str;
      description = ''
        The address clients reach this machine on, baked into the iroh ticket.

        No default: this is per-machine, so it cannot live in a role config
        that several boxes share. A pure flake cannot read it either, so
        prod/caosd/deploy.sh reads it off the host and layers it on with
        extendModules. Leaving it unset fails the build with a named option
        rather than booting a stack that advertises a private address.
      '';
      example = "34.200.32.255";
    };

    irohPort = lib.mkOption {
      type = lib.types.port;
      default = 11204;
      description = "Fixed UDP port for the iroh transport; it must be stable to be in a ticket.";
    };

    relay.enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Run an iroh relay here. caos uses no other: n0's are never dialled,
        for a relay or for discovery, so SOMEONE has to run one and every
        `caos://` endpoint is required to name it.

        A Claude Code cloud container's SETUP phase is one such network: all
        seven relays iroh ships answer 503 there with an Envoy upstream connect
        error -- under h2 and http/1.1 alike, and by bare IP -- while
        www.hetzner.com answers 200 from the same phase and four of those relays
        are Hetzner-hosted. It refuses those destinations, not relay traffic: a
        relay run HERE answered 200 from that phase, on the host and port where
        an ordinary HTTP server had.

        A dev stack points at it with CAOS_IROH_RELAY, which `caosd up --iroh`
        requires and passes to `caos-iroh serve --relay`. There is no fallback:
        one that existed minted a ticket carrying the same endpoint id and
        token as the one already in someone's environment, so it looked current
        while reaching nothing.
      '';
    };

    relay.port = lib.mkOption {
      type = lib.types.port;
      default = 80;
      description = ''
        Port for the relay. 80 or 443 and nothing else: that egress carries no
        other port, measured -- the same relay on 3340 timed out from both the
        setup and the session phase, while port 80 answered from both.
      '';
    };

    relay.url = lib.mkOption {
      type = lib.types.str;
      default =
        if cfg.relay.enable then
          "http://${cfg.advertiseAddress}${
            lib.optionalString (cfg.relay.port != 80) ":${toString cfg.relay.port}"
          }/"
        else
          "";
      description = ''
        The relay this stack's endpoint is reached through, baked into its
        ticket. Required: caos dials no relay it was not given, so `caosd up
        --iroh` refuses to start without one.

        THE PUBLIC ADDRESS, not localhost, because this one string does two
        jobs: it is what this endpoint connects to AND what every client dials
        out of the ticket. A loopback URL would leave the ticket naming a relay
        only this machine can reach.

        It defaults to the relay this host runs (relay.enable). A machine that
        runs none must name someone else's, and the assertion below says so
        rather than letting the service fail at start.
      '';
      example = "http://34.200.32.255/";
    };
  };

  config = {
    # Refused at BUILD time, where the option is named, rather than at start
    # where the failure is a dead service on a machine that was serving.
    assertions = [
      {
        assertion = cfg.relay.url != "";
        message = ''
          caos.relay.url is empty: this host runs no relay of its own
          (caos.relay.enable = false), so it must name one to be reached
          through. n0's relays are not used by caos at all.
        '';
      }
    ];

    # What Datadog watches here: the stack unit, the relay, docker under
    # both, and the shell's only entrance. Each is a `systemd.unit.state`
    # service check; the watchdog's monitors alert when one leaves `active`.
    caos.datadog.units = [
      "caosd.service"
      "docker.service"
      "amazon-ssm-agent.service"
    ] ++ lib.optional cfg.relay.enable "iroh-relay.service";

    # Queue depth and traffic: caosd's own GET /metrics. The server publishes
    # :9090 on the host, so the agent scrapes the loopback. Yields the gauges
    # caos.runner.jobs{phase}, caos.runner.parked_polls,
    # caos.runner.generic_slots{state} and caos.secret_reader_keys.active, and the counters
    # caos.git.reads.count, caos.git.writes.count and
    # caos.work.requests.count{from}. The check names a counter without its
    # `_total` and appends `.count`.
    #
    # The three histograms (caos.job.queue.seconds, caos.job.run.seconds,
    # caos.eval.seconds) are sent as Datadog distributions, which is what lets
    # a query ask for a percentile, with their `.sum` and `.count` beside them.
    #
    # openmetrics is a Python check and not in nixpkgs' default set. It goes in
    # extraIntegrations: the module rebuilds the agent's python from that option
    # (`cfg.package.override { pythonPackages = ... }`), so overriding the
    # package itself in an overlay has no effect on the running service.
    services.datadog-agent.extraIntegrations.openmetrics = _: [ ];
    services.datadog-agent.checks.openmetrics = {
      init_config = { };
      instances = [
        {
          openmetrics_endpoint = "http://127.0.0.1:9090/metrics";
          namespace = "caos";
          metrics = [
            { caos_runner_jobs = "runner.jobs"; }
            { caos_runner_parked_polls = "runner.parked_polls"; }
            { caos_runner_generic_slots = "runner.generic_slots"; }
            { caos_git_reads = "git.reads"; }
            { caos_git_writes = "git.writes"; }
            { caos_work_requests = "work.requests"; }
            { caos_job_queue_seconds = "job.queue.seconds"; }
            { caos_job_run_seconds = "job.run.seconds"; }
            { caos_eval_seconds = "eval.seconds"; }
            { caos_secret_reader_keys_active = "secret_reader_keys.active"; }
          ];
          collect_counters_with_distributions = true;
        }
      ];
    };

    # The runner-prod autoscaling group's signal (prod/README.md,
    # "Autoscaling"): the generic pool's busy and idle slots, from the same
    # GET /metrics, put to CloudWatch every minute through the instance role.
    # The group targets busy / (busy + idle). A minute with no data (caosd
    # down, a failed put) holds the group where it is.
    systemd.services.caos-runner-slots = {
      description = "Publish the generic runner pool's slots to CloudWatch";
      path = [ pkgs.curl pkgs.gnugrep pkgs.awscli2 ];
      serviceConfig.Type = "oneshot";
      script = ''
        set -euo pipefail
        metrics=$(curl -sf --max-time 10 http://127.0.0.1:9090/metrics)
        slots() {
          grep -E "^caos_runner_generic_slots\\{state=\"$1\"\\} " <<<"$metrics" | grep -oE '[0-9]+$'
        }
        busy=$(slots busy)
        idle=$(slots idle)
        aws cloudwatch put-metric-data --region us-east-1 --namespace caos \
          --metric-data \
          "MetricName=GenericSlotsBusy,Value=$busy,Unit=Count" \
          "MetricName=GenericSlotsIdle,Value=$idle,Unit=Count"
      '';
    };
    systemd.timers.caos-runner-slots = {
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnBootSec = "2min";
        OnUnitActiveSec = "1min";
        AccuracySec = "5s";
      };
    };

    virtualisation.docker.daemon.settings.data-root = "/data/docker";

    fileSystems."/data" = {
      device = cfg.dataDevice;
      fsType = "ext4";
      autoResize = true;
      # nofail: a missing data disk should degrade to a bootable machine with a
      # shell, not a brick nobody can log in to fix.
      options = [
        "nofail"
        "x-systemd.device-timeout=60"
      ];
    };

    # data-root lives under /data, so dockerd must not start first and build its
    # tree on the root disk only for the mount to shadow it.
    systemd.services.docker = {
      after = [ "data.mount" ];
      requires = [ "data.mount" ];
    };

    systemd.tmpfiles.rules = [
      "d /data      0755 root root -"
      "d /data/caos 0755 caos caos -"
    ];

    users.groups.caos = { };
    users.users.caos = {
      isSystemUser = true;
      group = "caos";
      home = dataDir;
      extraGroups = [ "docker" ];
    };
    # You arrive over SSM as ssm-user; let it drive the stack too.
    users.users.ssm-user.extraGroups = [ "docker" "caos" ];

    # The client endpoint, then the three runner endpoints (stack/serve,
    # CAOS_STACK_RUNNER_TICKETS) that prod/runner hosts dial.
    networking.firewall.allowedUDPPorts = [
      cfg.irohPort
      11205
      11206
      11207
    ];
    networking.firewall.allowedTCPPorts = lib.optional cfg.relay.enable cfg.relay.port;

    # The relay, as a UNIT rather than a shell command, because `nix run` dies
    # with the terminal that started it -- and a dead relay is indistinguishable
    # from the gateway blocking us, a confusion that has already cost two
    # debugging rounds.
    #
    # `--dev` is plain HTTP, and that is deliberate rather than provisional: the
    # relay client reads TLS off the URL scheme, so an `http://` relay URL needs
    # no certificate and no DNS name, and the hop carries nothing readable --
    # payloads stay end-to-end encrypted between endpoint keys, so the relay
    # sees ciphertext and metadata either way. TLS here would buy privacy for
    # the metadata and a way to stop strangers relaying through this box; it is
    # not what makes the transport work.
    systemd.services.iroh-relay = lib.mkIf cfg.relay.enable {
      description = "iroh relay, for clients whose network cannot reach n0's";
      wantedBy = [ "multi-user.target" ];
      wants = [ "network-online.target" ];
      after = [ "network-online.target" ];
      serviceConfig = {
        ExecStart = "${pkgs.iroh-relay}/bin/iroh-relay --dev --config-path ${
          pkgs.writeText "iroh-relay.toml" ''
            http_bind_addr = "[::]:${toString cfg.relay.port}"
            enable_metrics = false
          ''
        }";
        Restart = "always";
        RestartSec = 2;
        DynamicUser = true;
        # Port 80 is privileged and this does not run as root. Ambient rather
        # than a root ExecStart: the relay needs to bind low and nothing else.
        AmbientCapabilities = [ "CAP_NET_BIND_SERVICE" ];
        CapabilityBoundingSet = [ "CAP_NET_BIND_SERVICE" ];
        NoNewPrivileges = true;
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
      };
    };

    # Answering "does it start on boot": yes, this is that.
    systemd.services.caosd = {
      description = "caos stack: redis, registry, server, runnerd, iroh";
      wantedBy = [ "multi-user.target" ];
      after = [
        "docker.service"
        "data.mount"
      ];
      requires = [
        "docker.service"
        "data.mount"
      ];
      # caosd shells out to these. systemd units get a minimal PATH, and the
      # failure is a bare `docker: command not found` at startup.
      path = [
        config.virtualisation.docker.package
        pkgs.git
        pkgs.gnutar
        pkgs.gzip
        pkgs.coreutils
      ];
      environment = {
        CAOS_DATA = dataDir;
        CAOS_IROH_ADVERTISE = "${cfg.advertiseAddress}:${toString cfg.irohPort}";
        CAOS_IROH_RELAY = cfg.relay.url;
        # Serve runners on other machines too (prod/runner). Their tickets are
        # `caosd runner-ticket <server|registry|redis>`, copied by hand into
        # Secrets Manager once (prod/README.md).
        CAOS_RUNNER_TICKETS = "yes";
        # No runners here: the server only serves. Generic jobs run on runner-prod
        # and the nix jobs (test stacks, flake-builder builds) on nix-prod. On
        # 2026-12-02 four test stacks at once drove this 16-core host to load
        # 19-40 and std/hello from 0.7 s to 57 s. With nix-prod down those jobs
        # wait for a runner and fail at the pending deadline.
        CAOS_RUNNER_SLOTS = "0";
        CAOS_STACK_NIX_SLOTS = "0";
        # How long a job waits for a runner before it fails. This is the queue in
        # front of nix-prod's slots: a restack that pushes thirteen branches starts
        # thirteen suites at once, six run and the rest wait here, oldest first. The
        # default (900 s) failed the ones that waited longer than a quarter of an hour.
        # The cost: a job no runner will ever take (a retired arg, nix-prod down)
        # now takes this long to fail, so CI says so after two hours, not fifteen minutes.
        CAOS_PENDING_TIMEOUT_SECS = "7200";
      };
      serviceConfig = {
        # `notify`, so a start still waits for the stack to be ready (as the
        # oneshot did) and the unit stays running for as long as the container
        # does. The script above sends the notification from a child process.
        Type = "notify";
        NotifyAccess = "all";
        Restart = "always";
        RestartSec = 30;
        User = "caos";
        Group = "caos";
        WorkingDirectory = dataDir;
        ExecStart = startCaosd;
        ExecStop = "${cfg.package}/bin/caosd down";
        # A cold first run builds every std worker image before it returns.
        TimeoutStartSec = "90min";
      };
      # A stack that cannot start is retried every RestartSec forever rather
      # than given up on after five tries: a down server is worse than a noisy one.
      unitConfig.StartLimitIntervalSec = 0;
    };

    # SO AN INTERACTIVE `caosd` FINDS THIS MACHINE'S STACK. Without it the
    # command defaults CAOS_DATA to `$PWD/.caos-data` (flake.nix), so `caosd
    # logs` from a login shell reads `/.caos-data/stack/logs/*.log` and reports
    # a missing directory -- and `caosd ticket` and `caosd down` are wrong the
    # same way, more quietly. The unit sets it for itself; this is for the
    # person holding the shell.
    environment.variables.CAOS_DATA = dataDir;

    environment.systemPackages = [ cfg.package ];
  };
}
