# Only caosd owns the durable secrets repository and client endpoint identity.
{ config, options, lib, pkgs, ... }:
{
  options.caos.backup = {
    bucket = lib.mkOption {
      type = lib.types.strMatching "[a-z0-9][a-z0-9.-]+";
      description = "S3 backup bucket. No default: no backup unit exists until set.";
    };
    kmsKeyArn = lib.mkOption {
      type = lib.types.str;
      description = "Full customer-managed KMS key ARN for S3 encryption; required with bucket.";
    };
    recipient = lib.mkOption {
      type = lib.types.str;
      description = "age public recipient. Keep its private identity OFF the instance; required with bucket.";
    };
  };
  config = lib.mkIf options.caos.backup.bucket.isDefined {
    systemd.timers.caos-secrets-backup = {
      wantedBy = [ "timers.target" ];
      timerConfig = {
        OnCalendar = "daily";
        RandomizedDelaySec = "30min";
        Persistent = true;
      };
    };
    systemd.services.caos-secrets-backup = {
      description = "Back up caos secrets and iroh identity (age + S3 SSE-KMS)";
      wants = [ "network-online.target" ];
      after = [ "network-online.target" "data.mount" ];
      requires = [ "data.mount" ];
      path = [ pkgs.git pkgs.gnutar pkgs.gzip pkgs.age pkgs.awscli2 pkgs.coreutils pkgs.jq ];
      environment = {
        BACKUP_BUCKET = config.caos.backup.bucket;
        BACKUP_KMS_KEY = config.caos.backup.kmsKeyArn;
        BACKUP_RECIPIENT = config.caos.backup.recipient;
        AWS_DEFAULT_REGION = "us-east-1";
        AWS_PAGER = "";
      };
      serviceConfig = {
        Type = "oneshot";
        ExecStart = "${pkgs.bash}/bin/bash ${./secrets-backup}";
        RuntimeDirectory = "caos-secrets-backup";
        RuntimeDirectoryMode = "0700";
        UMask = "0077";
        ProtectSystem = "strict";
        ProtectHome = true;
        PrivateTmp = true;
        NoNewPrivileges = true;
        TimeoutStartSec = "30min";
      };
    };
  };
}
