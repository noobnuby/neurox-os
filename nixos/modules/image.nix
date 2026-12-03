# Generic cloud / VM disk image (ADR 0012 "Cloud / VM"): `nix build .#qcow2`.
#
# Built with systemd-repart (nixpkgs image/repart.nix) because nixpkgs'
# make-disk-image only formats ext4 root partitions, and agentd needs btrfs.
# The layout is the installer's: GPT with `BOOT` (ESP) and `neurox` (btrfs,
# subvolumes @root @nix @home @var-lib-neurox), so nixos/hosts/neurox.nix
# mounts both the same way. The partition and file system grow to the disk at
# boot. The store is registered in the Nix database at first boot (as the
# SD-card images do), and the system profile is created then, so later
# `sys update`s work like on an installed machine.
#
# `neurox.image.neuroxToml` bakes a neurox.toml into /etc/neurox (used by
# `neurox-image create`); first boot applies it like any other source.
{ config, lib, pkgs, modulesPath, ... }:

let
  cfg = config.neurox.image;
  efiArch = pkgs.stdenv.hostPlatform.efiArch;
  toplevel = config.system.build.toplevel;
  closure = pkgs.closureInfo { rootPaths = [ toplevel ]; };
  systemdBoot = "${config.systemd.package}/lib/systemd/boot/efi/systemd-boot${efiArch}.efi";
  # A Boot Loader Specification entry in the form systemd-boot-builder
  # writes, so the first `switch-to-configuration boot` replaces it.
  entry = pkgs.writeText "nixos-generation-1.conf" ''
    title Neurox OS
    version Generation 1 (image)
    linux /EFI/nixos/neurox-image-kernel.efi
    initrd /EFI/nixos/neurox-image-initrd.efi
    options init=${toplevel}/init ${toString config.boot.kernelParams}
  '';
  loaderConf = pkgs.writeText "loader.conf" ''
    timeout 3
    default nixos-generation-*
    editor no
  '';
  image = config.system.build.image;
in
{
  imports = [
    "${modulesPath}/image/repart.nix"
    "${modulesPath}/profiles/qemu-guest.nix"
  ];

  options.neurox.image.neuroxToml = lib.mkOption {
    type = lib.types.nullOr lib.types.path;
    default = null;
    description = "neurox.toml baked into the image at /etc/neurox/neurox.toml (applied at first boot).";
  };

  config = {
    # Cloud firmware variables are not ours to touch.
    boot.loader.efi.canTouchEfiVariables = lib.mkForce false;
    boot.growPartition = true;
    fileSystems."/".autoResize = true;

    boot.postBootCommands = ''
      if [ -f /nix-path-registration ]; then
        ${config.nix.package.out}/bin/nix-store --load-db < /nix-path-registration
        touch /etc/NIXOS
        ${config.nix.package.out}/bin/nix-env -p /nix/var/nix/profiles/system --set /run/current-system
        rm -f /nix-path-registration
      fi
    '';

    image.repart = {
      name = "neurox";
      # OVMF does not boot 4096-byte sectors.
      sectorSize = 512;
      partitions = {
        "10-esp" = {
          contents = {
            "/EFI/BOOT/BOOT${lib.toUpper efiArch}.EFI".source = systemdBoot;
            "/EFI/systemd/systemd-boot${efiArch}.efi".source = systemdBoot;
            "/EFI/nixos/neurox-image-kernel.efi".source =
              "${config.boot.kernelPackages.kernel}/${config.system.boot.loader.kernelFile}";
            "/EFI/nixos/neurox-image-initrd.efi".source =
              "${config.system.build.initialRamdisk}/${config.system.boot.loader.initrdFile}";
            "/loader/entries/nixos-generation-1.conf".source = entry;
            "/loader/loader.conf".source = loaderConf;
          };
          repartConfig = {
            Type = "esp";
            Format = "vfat";
            Label = "BOOT";
            SizeMinBytes = "512M";
            SizeMaxBytes = "512M";
          };
        };
        "20-neurox" = {
          storePaths = [ toplevel ];
          # The store lives in the @nix subvolume, mounted on /nix.
          nixStorePrefix = "/@nix/store";
          contents = {
            "/@root/nix-path-registration".source = "${closure}/registration";
          } // lib.optionalAttrs (cfg.neuroxToml != null) {
            "/@root/etc/neurox/neurox.toml".source = cfg.neuroxToml;
          };
          repartConfig = {
            # Not `root`: the file systems are mounted by label (fileSystems),
            # never by GPT auto-discovery.
            Type = "linux-generic";
            Format = "btrfs";
            Label = "neurox";
            Subvolumes = [ "/@root" "/@nix" "/@home" "/@var-lib-neurox" ];
            MakeDirectories = [ "/@root" "/@nix" "/@home" "/@var-lib-neurox" ];
            Minimize = "guess";
            # Room for the first boot before the file system grows.
            SizeMinBytes = "4G";
          };
        };
      };
    };

    system.build.qcow2 = pkgs.runCommand "neurox-qcow2"
      { nativeBuildInputs = [ pkgs.qemu-utils ]; }
      ''
        mkdir -p $out
        qemu-img convert -f raw -O qcow2 -c ${image}/${config.image.filePath} $out/neurox.qcow2
      '';
  };
}
