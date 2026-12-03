# First boot (docs/spec.md §13, docs/decisions/0012 "Installation").
#
# `neurox-firstboot` applies neurox.toml once: from /boot or /etc/neurox
# (installer, baked image), a cloud-init NoCloud volume labelled `cidata`, or
# the EC2-style metadata service. The human user is created at runtime, so
# users stay mutable; the host name is left to /etc/hostname.
{ config, lib, pkgs, ... }:

let
  cfg = config.neurox.firstboot;
  agentd = config.services.agentd;
in
{
  options.neurox.firstboot = {
    enable = lib.mkEnableOption "applying neurox.toml at first boot";

    metadata = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = "Ask the EC2-style metadata service (169.254.169.254) when no local file or `cidata` volume is found.";
    };

    defaultHostname = lib.mkOption {
      type = lib.types.str;
      default = "neurox";
      description = "Host name set when neurox.toml has no `[system] hostname`.";
    };
  };

  config = lib.mkIf cfg.enable {
    # The NixOS default; declarative-only users would delete the account
    # first boot creates at the next activation.
    assertions = [{
      assertion = config.users.mutableUsers;
      message = "neurox.firstboot creates the user from neurox.toml at runtime; it needs users.mutableUsers = true.";
    }];

    # hostnamectl writes /etc/hostname; a NixOS-managed one would be a
    # read-only store link.
    networking.hostName = lib.mkForce "";

    # Kernel modules are locked after boot (ADR 0005): load the ones that
    # reading a `cidata` volume (vfat or iso9660) needs before that.
    boot.kernelModules = [ "vfat" "nls_cp437" "nls_iso8859_1" "isofs" ];

    systemd.services.neurox-firstboot = {
      description = "Neurox first boot: apply neurox.toml";
      wantedBy = [ "multi-user.target" ];
      # agentd must answer for agent.default; the user must exist before
      # anyone logs in.
      after = [ "agentd.service" "network-online.target" "local-fs.target" "systemd-hostnamed.service" ];
      wants = [ "network-online.target" ];
      before = [ "sshd.service" "systemd-user-sessions.service" ];
      unitConfig.ConditionPathExists = "!/var/lib/neurox/firstboot.done";
      path = [
        pkgs.shadow
        pkgs.util-linux
        pkgs.curl
        config.systemd.package
      ];
      environment.RUST_LOG = "info";
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = lib.escapeShellArgs ([
          "${agentd.package}/bin/neurox-firstboot"
          "--groups"
          "${agentd.group},wheel"
          "--default-user"
          config.neurox.user
          "--default-hostname"
          cfg.defaultHostname
        ] ++ lib.optional (!cfg.metadata) "--no-metadata");
        StandardOutput = "journal+console";
        StandardError = "journal+console";
        TimeoutStartSec = "5min";
      };
    };

    # Missing items are asked at the first SSH login only (spec §13): a
    # one-time hint when the default agent has no credential yet.
    environment.interactiveShellInit = ''
      if [ -n "''${SSH_CONNECTION-}" ] && [ ! -e "$HOME/.cache/neurox/login-hint" ] \
         && id -nG 2>/dev/null | tr ' ' '\n' | grep -qx ${lib.escapeShellArg agentd.group}; then
        _neurox_agents=$(neurox --json agent list 2>/dev/null) && {
          _neurox_missing=$(printf '%s' "$_neurox_agents" | ${pkgs.jq}/bin/jq -r \
            '.[] | select(.is_default and .needs_login and (.logged_in | not)) | .name')
          if [ -n "$_neurox_missing" ]; then
            printf 'Neurox: no credential for the default agent (%s) yet. Run: neurox agent login %s\n' \
              "$_neurox_missing" "$_neurox_missing"
          fi
          mkdir -p "$HOME/.cache/neurox" && touch "$HOME/.cache/neurox/login-hint"
        }
        unset _neurox_agents _neurox_missing
      fi
    '';
  };
}
