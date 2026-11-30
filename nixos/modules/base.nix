# Base system shared by every Neurox image: kernel, SSH, the human user.
{ config, lib, pkgs, ... }:

let
  cfg = config.neurox;
in
{
  options.neurox = {
    user = lib.mkOption {
      type = lib.types.str;
      default = "neurox";
      description = "Login name of the (single) human user.";
    };

    sshKeys = lib.mkOption {
      type = lib.types.listOf lib.types.str;
      default = [ ];
      description = "SSH public keys allowed to log in as the human user.";
    };
  };

  config = {
    system.stateVersion = "26.05";

    # Latest LTS kernel (docs/spec.md §4). The kernel itself is not modified.
    boot.kernelPackages = lib.mkDefault pkgs.linuxPackages;
    boot.supportedFilesystems = [ "btrfs" ];

    services.openssh = {
      enable = true;
      settings = {
        PasswordAuthentication = false;
        KbdInteractiveAuthentication = false;
        PermitRootLogin = "no";
      };
    };

    users.users.${cfg.user} = {
      isNormalUser = true;
      extraGroups = [ config.services.agentd.group "wheel" ];
      openssh.authorizedKeys.keys = cfg.sshKeys;
    };
    security.sudo.wheelNeedsPassword = false;

    services.agentd.enable = true;

    nix.settings.experimental-features = [ "nix-command" "flakes" ];
  };
}
