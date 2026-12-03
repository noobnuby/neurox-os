# Default server system: the target of the installer ISO and the base of the
# cloud image. Disk layout (ADR 0012, created by neurox-install or the image
# build): GPT with `BOOT` (ESP, vfat) and `neurox` (btrfs) holding the
# subvolumes @root, @nix, @home and @var-lib-neurox, all mounted by label.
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

  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = lib.mkDefault true;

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
