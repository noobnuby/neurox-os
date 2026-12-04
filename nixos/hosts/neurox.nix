# Default server system: the target of the installer ISO on UEFI machines
# and the base of the cloud image. Disk layout (ADR 0012, ADR 0013, created
# by the install engine or the image build): GPT with `BOOT` (ESP, vfat) and
# `neurox` (btrfs) holding the subvolumes @root, @nix, @home and
# @var-lib-neurox, all mounted by label; the installer also adds a 1 MiB
# BIOS boot partition. Legacy BIOS machines get `neurox-bios.nix` (GRUB).
# `vmVariant` (build-vm) uses a single btrfs disk instead.
{ lib, modulesPath, ... }:

let
  btrfs = subvol: {
    device = "/dev/disk/by-label/neurox";
    fsType = "btrfs";
    options = [ "subvol=${subvol}" "compress=zstd" "noatime" ];
  };
in
{
  imports = [
    ../modules/base.nix
    ../modules/firstboot.nix
    # The installer copies this prebuilt system as is (offline), so there is
    # no per-machine hardware-configuration.nix: the initrd carries the
    # storage drivers of common hardware and hypervisors (VirtIO, SATA, NVMe,
    # Hyper-V, VMware, …), as the NixOS installer itself does. Without it a
    # Proxmox VM (VirtIO SCSI) could not find its root disk.
    "${modulesPath}/profiles/all-hardware.nix"
  ];

  # neurox.toml is applied at first boot (user, SSH keys, host name, …).
  neurox.firstboot.enable = true;
  # Used where first boot is off (build-vm); first boot sets it at runtime.
  networking.hostName = lib.mkDefault "neurox";

  # systemd-boot: A/B updates use its one-shot entries (ADR 0012).
  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = lib.mkDefault true;
  # Which firmware this system boots with; the installer refuses to put a
  # system on a machine started the other way (ADR 0013).
  environment.etc."neurox/boot-firmware".text = lib.mkDefault "uefi\n";

  fileSystems."/" = btrfs "@root";
  fileSystems."/nix" = btrfs "@nix" // { neededForBoot = true; };
  fileSystems."/home" = btrfs "@home";
  fileSystems."/var/lib/neurox" = btrfs "@var-lib-neurox";
  fileSystems."/boot" = {
    device = "/dev/disk/by-label/BOOT";
    fsType = "vfat";
    options = [ "umask=0077" ];
  };

  # `nix build .#vm && ./result/bin/run-neurox-vm`, then
  # `ssh -p 2222 neurox@localhost` with a key listed in neurox.sshKeys.
  virtualisation.vmVariant = {
    imports = [ ../modules/vm-btrfs.nix ];
    virtualisation.memorySize = 2048;
    virtualisation.forwardPorts = [
      { from = "host"; host.port = 2222; guest.port = 22; }
    ];
    # build-vm has no neurox.toml source; keep the old fixed host name.
    neurox.firstboot.enable = lib.mkForce false;
  };
}
