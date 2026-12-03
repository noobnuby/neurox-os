# Installer ISO (ADR 0012 "Installation"): `nix build .#iso`.
#
# The NixOS minimal installer plus `neurox-install` and the complete closures
# of the target system (UEFI: systemd-boot; legacy BIOS: GRUB; ADR 0013), so
# installing needs no network. Boot it (UEFI or BIOS): the console offers
# the installer at once (`sudo neurox-install` runs it again); an
# autoinstall medium installs without questions.
{ config, lib, pkgs, modulesPath, ... }:

let
  cfg = config.neurox.installer;

  # Everything the install engine runs (crates/provision/src/install*).
  tools = [
    cfg.package
    config.system.build.nixos-install # brings nixos-enter
    config.nix.package
    pkgs.util-linux # wipefs, mount, lsblk, blkid, eject
    pkgs.gptfdisk
    pkgs.dosfstools
    pkgs.btrfs-progs
    pkgs.parted
    pkgs.grub2 # grub-install on BIOS machines (the BIOS system's GRUB)
    pkgs.efibootmgr
    pkgs.iproute2
    pkgs.openssh # ssh-keygen (host key fingerprints)
    pkgs.shadow # chpasswd
    pkgs.curl
  ];
in
{
  imports = [ "${modulesPath}/installer/cd-dvd/installation-cd-minimal.nix" ];

  options.neurox.installer = {
    system = lib.mkOption {
      type = lib.types.package;
      description = "Toplevel of the system to install on UEFI machines (nixosConfigurations.neurox).";
    };
    biosSystem = lib.mkOption {
      type = lib.types.package;
      description = "Toplevel of the system to install on legacy BIOS machines (nixosConfigurations.neurox-bios).";
    };
    package = lib.mkOption {
      type = lib.types.package;
      description = "Package providing neurox-install.";
    };
  };

  config = {
    image.baseName = lib.mkForce "neurox-installer-${config.system.nixos.label}-${pkgs.stdenv.hostPlatform.system}";
    isoImage.volumeID = lib.mkForce "NEUROX_INSTALL";

    # Offline install: the target closures are in the ISO's store and
    # registered in its Nix database. They share all but the boot loader.
    isoImage.storeContents = [ cfg.system cfg.biosSystem ];
    environment.etc."neurox/install-system".text = "${cfg.system}\n";
    environment.etc."neurox/install-system-bios".text = "${cfg.biosSystem}\n";

    environment.systemPackages = tools;

    # Remote install session (ADR 0013 decision 2, step C): sshd is there
    # but off until the person at the console turns the session on; it then
    # gets a random one-time password for `nixos` (the only account allowed
    # in). Password login exists only on this live system, never on the
    # installed one.
    services.openssh = {
      enable = true;
      settings = {
        PasswordAuthentication = lib.mkForce true;
        KbdInteractiveAuthentication = lib.mkForce false;
        PermitRootLogin = lib.mkForce "no";
        AllowUsers = [ "nixos" ];
      };
    };
    systemd.services.sshd.wantedBy = lib.mkForce [ ];

    # "Reboot now" ejects the CD at the very end of the reboot, after
    # systemd-shutdown has stopped everything (the live system runs from the
    # medium until then). The install engine names the device in
    # /etc/neurox/eject-at-reboot; without that file nothing happens.
    systemd.shutdown.neurox-eject = pkgs.writeShellScript "neurox-eject" ''
      [ "$1" = reboot ] || exit 0
      [ -r /etc/neurox/eject-at-reboot ] || exit 0
      read -r dev < /etc/neurox/eject-at-reboot
      case "$dev" in /dev/sr[0-9]*) ;; *) exit 0 ;; esac
      # --no-unmount: the medium is still mounted under the root. The SCSI
      # method also unlocks the drive door that the mount holds.
      if ${pkgs.util-linux}/bin/eject --no-unmount "$dev" 2>/dev/null \
         || ${pkgs.util-linux}/bin/eject --no-unmount --scsi "$dev"; then
        echo "neurox: ejected $dev"
      fi
      exit 0
    '';

    # Autoinstall (ADR 0013 "Unattended install"): with a NEUROXCFG medium
    # (or a cidata volume whose user-data starts with #neurox-autoinstall)
    # the ISO installs without questions and reboots. Without one this
    # finishes at once. The console (tty1) waits for it, so its output is
    # what the screen shows during an unattended install.
    systemd.services.neurox-autoinstall = {
      description = "Neurox OS unattended install from an autoinstall medium";
      wantedBy = [ "multi-user.target" ];
      before = [ "getty@tty1.service" ];
      wants = [ "systemd-udev-settle.service" ];
      after = [ "systemd-udev-settle.service" "local-fs.target" ];
      path = tools;
      serviceConfig = {
        Type = "oneshot";
        RemainAfterExit = true;
        ExecStart = "${cfg.package}/bin/neurox-install --autoinstall";
        StandardOutput = "journal+console";
        StandardError = "journal+console";
        TimeoutStartSec = "infinity";
      };
    };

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
