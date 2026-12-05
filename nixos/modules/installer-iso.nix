# Installer ISO (ADR 0012 "Installation", ADR 0013): `nix build .#iso`.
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
  # --- Consoles (ADR 0013, "Boot") ---------------------------------------
  # tty1: the installer, then a root shell (`exit` starts the installer
  # again). tty2: the automatic login of the NixOS installer (rescue shell).
  # tty3: the installation log.
  launcher = pkgs.writeShellScript "neurox-installer-console" ''
    # Run by getty@tty1 (or by kmscon inside it) as root, without login(1).
    export HOME=/root USER=root LOGNAME=root
    . /etc/profile
    export TERM="''${TERM:-linux}"
    export NEUROX_INSTALL_LOG=${lib.escapeShellArg cfg.logFile}
    if [ "''${1-}" = --cjk ]; then
      # The console can draw Korean (kmscon with a CJK font). On kmscon the
      # installer repaints changed screens completely, or old Hangul stays
      # on screen (installer-tui console.rs).
      export NEUROX_TUI_CJK=1 NEUROX_TUI_KMSCON=1
    fi
    touch "$NEUROX_INSTALL_LOG"
    if command -v neurox-installer >/dev/null 2>&1; then
      neurox-installer
    else
      printf 'neurox-installer is missing; starting the plain installer.\n\n'
      neurox-install
    fi
    printf '\nThe installer has ended. This is a root shell.\n'
    printf 'Type `exit` to start the installer again, `reboot` to restart.\n'
    printf 'Ctrl+Alt+F2: another shell, Ctrl+Alt+F3: installation log.\n\n'
    exec bash --login
  '';

  kmsconConfig = pkgs.writeTextDir "kmscon.conf" ''
    font-name=${cfg.cjkFont.name}
    font-size=${toString cfg.cjkFont.size}
  '';

  # ExecStart of getty@tty1. With `cjkConsole`, kmscon draws the console
  # (the Linux VT has no Korean glyphs); without a graphics device, on
  # `neurox.basic_console` on the kernel command line or when kmscon fails at
  # once, the installer runs on the plain VT in English.
  tty1 = pkgs.writeShellScript "neurox-installer-tty1" ''
    export PATH=${lib.makeBinPath [ pkgs.coreutils pkgs.gnugrep config.systemd.package ]}
    ${lib.optionalString cfg.cjkConsole ''
      if ! grep -qw neurox.basic_console /proc/cmdline; then
        udevadm settle --timeout=10 || true
        display=
        for dev in /dev/dri/card* /dev/fb0; do
          if [ -e "$dev" ]; then display=$dev; fi
        done
        if [ -n "$display" ]; then
          started=$(date +%s)
          ${pkgs.kmscon}/bin/kmscon --configdir ${kmsconConfig} --vt=tty1 \
            --no-switchvt --login -- ${launcher} --cjk
          status=$?
          # It ran (installer, shell, exit): systemd starts tty1 again.
          if [ $(( $(date +%s) - started )) -ge 10 ]; then exit "$status"; fi
          printf 'kmscon failed (status %s); using the plain console (English only).\n' "$status"
        fi
      fi
    ''}
    exec ${launcher}
  '';

  logView = pkgs.writeShellScript "neurox-installer-log" ''
    log=${lib.escapeShellArg cfg.logFile}
    ${pkgs.coreutils}/bin/touch "$log"
    printf 'Neurox OS installation log (%s)\n' "$log"
    printf 'Ctrl+Alt+F1: installer, Ctrl+Alt+F2: shell\n\n'
    exec ${pkgs.coreutils}/bin/tail -n +1 -F "$log"
  '';

  # Replaces agetty on one VT; the rest of getty@.service (TTYPath=, the
  # tty as standard input, Restart=always, VT reset) stays.
  onVt = exec: {
    overrideStrategy = "asDropin";
    serviceConfig.ExecStart = [ "" "${exec}" ];
    restartIfChanged = false;
  };
in
{
  imports = [
    "${modulesPath}/installer/cd-dvd/installation-cd-minimal.nix"
    # NAME="Neurox OS" in os-release (ID stays nixos) and the boot menu.
    ./branding.nix
  ];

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

    logFile = lib.mkOption {
      type = lib.types.str;
      default = "/tmp/neurox-install.log";
      description = ''
        Installation log, shown on tty3 and passed to the installer as
        `NEUROX_INSTALL_LOG`.
      '';
    };

    cjkConsole = lib.mkOption {
      type = lib.types.bool;
      default = true;
      description = ''
        Draw the installer's console (tty1) with kmscon and a CJK font, so
        the installer can offer Korean (it gets `NEUROX_TUI_CJK=1`). The
        Linux VT has no Hangul glyphs. Falls back to the plain VT without a
        graphics device or with `neurox.basic_console` on the kernel command
        line. Other consoles stay plain.
      '';
    };

    cjkFont = {
      name = lib.mkOption {
        type = lib.types.str;
        default = "D2Coding";
        description = "Fontconfig name of the console font of tty1.";
      };
      package = lib.mkOption {
        type = lib.types.package;
        default = pkgs.d2coding;
        defaultText = lib.literalExpression "pkgs.d2coding";
        description = ''
          Package of the console font: monospace with Hangul at double
          width. D2Coding is a few MB; Noto Sans Mono CJK would add over a
          hundred.
        '';
      };
      size = lib.mkOption {
        type = lib.types.ints.positive;
        default = 14;
        description = "Font size (points) of tty1 under kmscon.";
      };
    };
  };

  config = lib.mkMerge [
    # --- Contents -----------------------------------------------------------
    {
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
    #
    # The hook runs in the shutdown ramfs, not the live root: by then the
    # live /nix/store (on the medium) is gone, so the hook and eject must be
    # copied into the ramfs, and so must the device name (below).
    systemd.shutdownRamfs.contents."/etc/systemd/system-shutdown/neurox-eject".source =
      pkgs.writeShellScript "neurox-eject" ''
        [ "$1" = reboot ] || exit 0
        [ -r /etc/neurox/eject-at-reboot ] || exit 0
        read -r dev < /etc/neurox/eject-at-reboot
        case "$dev" in /dev/sr[0-9]*) ;; *) exit 0 ;; esac
        # --no-unmount: the medium may still be mounted under the old root.
        # The SCSI method also unlocks the drive door that a mount holds.
        if ${pkgs.util-linux}/bin/eject --no-unmount "$dev" 2>/dev/null \
           || ${pkgs.util-linux}/bin/eject --no-unmount --scsi "$dev" 2>/dev/null; then
          echo "neurox: ejected $dev"
          echo "<2>neurox: ejected $dev" > /dev/kmsg 2>/dev/null || true
        fi
        exit 0
      '';
    # The ramfs copies the hook itself but not what it calls.
    systemd.shutdownRamfs.storePaths = [ "${pkgs.util-linux}/bin/eject" ];
    systemd.services.neurox-eject-handoff = {
      description = "Hand the CD to eject over to the shutdown ramfs";
      wantedBy = [ "shutdown.target" ];
      before = [ "shutdown.target" ];
      after = [ "generate-shutdown-ramfs.service" ];
      unitConfig = {
        DefaultDependencies = false;
        RequiresMountsFor = "/run/initramfs";
        ConditionPathExists = "/etc/neurox/eject-at-reboot";
      };
      serviceConfig.Type = "oneshot";
      script = ''
        install -D -m 0644 /etc/neurox/eject-at-reboot /run/initramfs/etc/neurox/eject-at-reboot
      '';
    };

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
    }

    # --- Boot (ADR 0013): UEFI and legacy BIOS, from CD and USB -------------
    {
      isoImage.makeEfiBootable = true;
      isoImage.makeBiosBootable = true;
      # isohybrid: the same image boots from a USB stick (dd, Rufus DD mode).
      isoImage.makeUsbBootable = true;

      # Entry "Install Neurox OS <version>", the default of both menus.
      isoImage.prependToMenuLabel = "Install ";
      isoImage.appendToMenuLabel = "";
      boot.loader.timeout = lib.mkForce 5;

      # Neurox artwork instead of the NixOS one (nixos/artwork). Without a
      # GRUB theme the menu is drawn on efiSplashImage in dark text.
      isoImage.grubTheme = null;
      isoImage.efiSplashImage = ../artwork/efi-splash.png;
      isoImage.splashImage = ../artwork/bios-splash.png;
      isoImage.syslinuxTheme = ''
        MENU TITLE Neurox OS
        MENU RESOLUTION 800 600
        MENU CLEAR
        MENU ROWS 6
        MENU CMDLINEROW -4
        MENU TIMEOUTROW -3
        MENU TABMSGROW  -2
        MENU HELPMSGROW -1
        MENU HELPMSGENDROW -1
        MENU MARGIN 0

        #                                FG:AARRGGBB  BG:AARRGGBB   shadow
        MENU COLOR BORDER       30;44      #00000000    #00000000   none
        MENU COLOR SCREEN       37;40      #FF0B1020    #00000000   none
        MENU COLOR TABMSG       31;40      #FF5A6478    #00000000   none
        MENU COLOR TIMEOUT      1;37;40    #FF0B1020    #00000000   none
        MENU COLOR TIMEOUT_MSG  37;40      #FF0B1020    #00000000   none
        MENU COLOR CMDMARK      1;36;40    #FF0B1020    #00000000   none
        MENU COLOR CMDLINE      37;40      #FF0B1020    #00000000   none
        MENU COLOR TITLE        1;36;44    #FF2F6FE4    #00000000   none
        MENU COLOR UNSEL        37;44      #FF0B1020    #00000000   none
        MENU COLOR SEL          7;37;40    #FFFFFFFF    #FF2F6FE4   std
      '';
    }

    # --- Live system: name, help text, guest agent --------------------------
    {
      networking.hostName = "neurox-installer";

      # Shown above the login prompt of tty2 (the installer owns tty1).
      services.getty.helpLine = lib.mkForce ''

        Neurox OS installer: this is a rescue console.
          Ctrl+Alt+F1  the installer
          Ctrl+Alt+F2  this console (logged in as "nixos", sudo without password)
          Ctrl+Alt+F3  the installation log (${cfg.logFile})
        `sudo neurox-installer` starts the installer here.
      '';
      users.motd = ''
        Neurox OS installer (live system). Nothing here survives a reboot.
        `sudo neurox-installer` installs; Ctrl+Alt+F3 shows the log.
      '';

      # Proxmox shows the address and its Shutdown button works while the
      # installer runs (starts only where the virtio port exists).
      services.qemuGuest.enable = true;
    }

    # --- Consoles: tty1 installer, tty2 rescue shell, tty3 log --------------
    {
      systemd.services."getty@tty1" = onVt tty1;
      # getty.target pulls in tty1 as autovt@tty1 (an alias of getty@).
      systemd.services."autovt@tty1" = onVt tty1;
      systemd.services."getty@tty3" = onVt logView;
      systemd.services."autovt@tty3" = onVt logView;
    }

    (lib.mkIf cfg.cjkConsole {
      fonts.fontconfig.enable = true;
      fonts.packages = [ cfg.cjkFont.package ];
      environment.systemPackages = [ pkgs.kmscon ];
    })
  ];
}
