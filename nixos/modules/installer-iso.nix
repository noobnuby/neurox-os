# Installer ISO (ADR 0012 "Installation"): `nix build .#iso`.
#
# The NixOS minimal installer plus `neurox-install` and the complete closure
# of the target system, so installing needs no network. Boot it (UEFI), log
# in on the console and run `sudo neurox-install`.
{ config, lib, pkgs, modulesPath, ... }:

let
  cfg = config.neurox.installer;
in
{
  imports = [ "${modulesPath}/installer/cd-dvd/installation-cd-minimal.nix" ];

  options.neurox.installer = {
    system = lib.mkOption {
      type = lib.types.package;
      description = "Toplevel of the system to install (nixosConfigurations.neurox).";
    };
    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing neurox-install.";
    };
  };

  config = {
    image.baseName = lib.mkForce "neurox-installer-${config.system.nixos.label}-${pkgs.stdenv.hostPlatform.system}";
    isoImage.volumeID = lib.mkForce "NEUROX_INSTALL";

    # Offline install: the target closure is in the ISO's store and
    # registered in its Nix database.
    isoImage.storeContents = [ cfg.system ];
    environment.etc."neurox/install-system".text = "${cfg.system}\n";

    environment.systemPackages = [
      cfg.package
      pkgs.gptfdisk
      pkgs.dosfstools
      pkgs.btrfs-progs
      pkgs.parted
      pkgs.curl
    ];

    services.getty.helpLine = lib.mkAfter ''

      Neurox OS: run `sudo neurox-install` to install (erases the chosen disk).
    '';
  };
}
