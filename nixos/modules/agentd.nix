# agentd system service (docs/spec.md §6).
#
# agentd runs as root because later milestones manage cgroups, namespaces and
# btrfs subvolumes. Its API socket is reachable only by the `neurox` group,
# which humans join and agent processes never do (docs/decisions/0002).
{ config, lib, pkgs, ... }:

let
  cfg = config.services.agentd;
in
{
  options.services.agentd = {
    enable = lib.mkEnableOption "agentd, the Neurox OS daemon";

    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing the `agentd` and `neurox` binaries.";
    };

    group = lib.mkOption {
      type = lib.types.str;
      default = "neurox";
      description = "Group allowed to talk to agentd. Only humans belong here.";
    };

    logLevel = lib.mkOption {
      type = lib.types.str;
      default = "info";
      description = "`RUST_LOG` filter for agentd.";
    };
  };

  config = lib.mkIf cfg.enable {
    environment.systemPackages = [ cfg.package ];

    users.groups.${cfg.group} = { };

    systemd.services.agentd = {
      description = "Neurox agentd";
      wantedBy = [ "multi-user.target" ];
      after = [ "local-fs.target" ];
      environment.RUST_LOG = cfg.logLevel;
      serviceConfig = {
        Type = "simple";
        ExecStart = "${cfg.package}/bin/agentd --socket /run/agentd/agentd.sock";
        User = "root";
        Group = cfg.group;
        RuntimeDirectory = "agentd";
        RuntimeDirectoryMode = "0750";
        # Keep the runtime directory across restarts so agent units started
        # in later milestones survive an agentd restart.
        RuntimeDirectoryPreserve = "yes";
        UMask = "0007";
        Restart = "on-failure";
        RestartSec = "1s";
        # Agents run in their own transient scopes (M1); stopping agentd must
        # not kill them.
        KillMode = "mixed";
      };
    };
  };
}
