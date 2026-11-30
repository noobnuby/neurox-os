# Default server image: btrfs root on the disk labelled `neurox`.
# The installer (M7) creates this layout; `vmVariant` is used by build-vm.
{ ... }:

{
  imports = [ ../modules/base.nix ];

  networking.hostName = "neurox";

  boot.loader.systemd-boot.enable = true;
  boot.loader.efi.canTouchEfiVariables = true;

  fileSystems."/" = {
    device = "/dev/disk/by-label/neurox";
    fsType = "btrfs";
    options = [ "subvol=@root" "compress=zstd" "noatime" ];
  };
  fileSystems."/boot" = {
    device = "/dev/disk/by-label/BOOT";
    fsType = "vfat";
  };

  # `nix build .#vm && ./result/bin/run-neurox-vm`, then
  # `ssh -p 2222 neurox@localhost` with a key listed in neurox.sshKeys.
  virtualisation.vmVariant = {
    imports = [ ../modules/vm-btrfs.nix ];
    virtualisation.memorySize = 2048;
    virtualisation.forwardPorts = [
      { from = "host"; host.port = 2222; guest.port = 22; }
    ];
  };
}
