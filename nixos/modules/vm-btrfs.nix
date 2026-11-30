# QEMU VMs (`nixos-rebuild build-vm`, NixOS tests) with a btrfs root disk
# instead of the default ext4 one, so the VM matches the real layout.
{ lib, pkgs, ... }:

{
  virtualisation.useDefaultFilesystems = false;
  virtualisation.rootDevice = "/dev/vda";
  virtualisation.fileSystems."/" = {
    device = "/dev/vda";
    fsType = "btrfs";
    autoFormat = true;
  };

  boot.initrd.supportedFilesystems = [ "btrfs" ];
  # autoFormat runs systemd-makefs (systemd stage 1, the 26.05 default),
  # which needs mkfs.btrfs inside the initrd.
  boot.initrd.systemd.initrdBin = [ pkgs.btrfs-progs ];
}
