# Installer ISO (ADR 0012 "Installation"): `nix build .#iso`.
#
# The NixOS minimal installer plus `neurox-install` and the complete closure
# of the target system, so installing needs no network. Boot it (UEFI): the
# console offers the installer at once (`sudo neurox-install` runs it again).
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

    # The console's automatic login offers the installer right away, once
    # per boot and only on the first console. Answering no (or leaving the
    # installer) gives a normal shell; nothing is erased without the
    # installer's own confirmation (typing the disk name).
    programs.bash.loginShellInit = ''
      if [ "$(tty)" = /dev/tty1 ] && [ "$(id -un)" = nixos ] \
         && [ ! -e /run/neurox-install-offered ]; then
        sudo touch /run/neurox-install-offered
        printf '\nInstall Neurox OS now? [Y/n] '
        read -r _neurox_answer
        case "$_neurox_answer" in
          [nN]*) printf 'Run `sudo neurox-install` when you are ready.\n\n' ;;
          *) sudo neurox-install
             printf '\nThe installer finished. Run `sudo neurox-install` to start it again.\n\n' ;;
        esac
        unset _neurox_answer
      fi
    '';
  };
}
