# The default server system for machines that boot with legacy BIOS (e.g.
# Proxmox' default SeaBIOS): `neurox.nix` with GRUB instead of systemd-boot
# (ADR 0013 "Decisions in implementation (engine)"). The installer ISO ships
# both systems and picks by how it was booted.
#
# GRUB's core image goes into the disk's BIOS boot partition. The disk is
# only known at install time, so the configuration names no device
# (`nodev`: NixOS writes grub.cfg on every switch but never runs
# grub-install); the install engine runs `grub-install --target=i386-pc` on
# the chosen disk once. Kernels are copied to the ESP (vfat, mounted at
# /boot), so GRUB never has to read the compressed btrfs.
#
# A/B updates need systemd-boot's one-shot entries: on this system
# `neurox sys update` refuses (agentd finds no EFI variables) and the boot
# health check is off; older generations stay in the GRUB menu ("NixOS -
# All configurations") for a manual rollback.
{ lib, ... }:

{
  imports = [ ./neurox.nix ];

  boot.loader.systemd-boot.enable = lib.mkForce false;
  boot.loader.efi.canTouchEfiVariables = lib.mkForce false;
  boot.loader.grub = {
    enable = true;
    devices = [ "nodev" ];
    copyKernels = true;
    # The ESP is 512 MiB and holds every generation's kernel and initrd.
    configurationLimit = 10;
  };

  environment.etc."neurox/boot-firmware".text = "bios\n";
}
