# A/B system updates (docs/spec.md §14, ADR 0012): `neurox sys update`
# installs a new generation as a one-shot systemd-boot entry; this module
# adds the boot health check that makes it the default, and the fallbacks
# (panic, hang) that boot the old default again. Only with systemd-boot.
{ config, lib, ... }:

let
  cfg = config.neurox.update;
  agentd = config.services.agentd;
  active = cfg.enable && agentd.enable && config.boot.loader.systemd-boot.enable;
  units = lib.concatMapStringsSep " " (u: "--require-unit ${u}") cfg.bootCheck.units;
in
{
  options.neurox.update = {
    enable = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Boot health check and automatic fallback for `neurox sys update`.
        Has an effect only with systemd-boot (EFI).
      '';
    };

    flake = lib.mkOption {
      type = lib.types.nullOr lib.types.str;
      default = null;
      example = "github:me/neurox-config";
      description = "Flake `sys update` builds `nixosConfigurations.<host>` from by default.";
    };

    host = lib.mkOption {
      type = lib.types.str;
      default = config.networking.hostName;
      defaultText = lib.literalExpression "config.networking.hostName";
      description = "Name of this system in the flake's `nixosConfigurations`.";
    };

    keepSnapshots = lib.mkOption {
      type = lib.types.ints.positive;
      default = 3;
      description = "Read-only root snapshots kept (taken before each update; btrfs only).";
    };

    bootCheck.timeout = lib.mkOption {
      type = lib.types.ints.positive;
      default = 300;
      description = "Seconds a new system gets for agentd and the required units to come up.";
    };

    bootCheck.units = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = lib.optional config.services.openssh.enable "sshd.service";
      defaultText = lib.literalExpression ''lib.optional config.services.openssh.enable "sshd.service"'';
      description = "Units that must be active for the boot check to pass.";
    };

    hangTimeout = lib.mkOption {
      type = lib.types.str;
      default = "10min";
      description = ''
        A boot that has not reached multi-user.target after this long is
        rebooted (`JobTimeoutAction=reboot-force`). Applies to every boot.
      '';
    };

    panicTimeout = lib.mkOption {
      type = lib.types.ints.unsigned;
      default = 10;
      description = "Seconds after a kernel panic before rebooting (`panic=`).";
    };
  };

  config = lib.mkMerge [
    (lib.mkIf agentd.enable {
      services.agentd.update = {
        inherit (cfg) host;
        keep_snapshots = cfg.keepSnapshots;
      } // lib.optionalAttrs (cfg.flake != null) { inherit (cfg) flake; };
    })

    (lib.mkIf active {
      boot.kernelParams = [ "panic=${toString cfg.panicTimeout}" ];

      systemd.targets.multi-user.unitConfig = {
        JobTimeoutSec = cfg.hangTimeout;
        JobTimeoutAction = "reboot-force";
      };

      # Runs only when `sys update` left a pending trial. It removes the
      # file before anything else, so it can never cause a second reboot.
      systemd.services.neurox-boot-check = {
        description = "Neurox boot health check after a system update";
        wantedBy = [ "multi-user.target" ];
        after = [ "agentd.service" ] ++ cfg.bootCheck.units;
        wants = [ "agentd.service" ];
        unitConfig.ConditionPathExists = "/var/lib/neurox/update/pending.json";
        path = [ config.systemd.package ];
        serviceConfig = {
          Type = "oneshot";
          RemainAfterExit = true;
          ExecStart = "${agentd.package}/bin/agentd boot-check --state-dir /var/lib/neurox --timeout ${toString cfg.bootCheck.timeout} ${units}";
          TimeoutStartSec = cfg.bootCheck.timeout + 120;
        };
      };
    })
  ];
}
