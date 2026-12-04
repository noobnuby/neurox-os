# ADR 0013 step A acceptance: the ISO installs by itself and the installed
# system boots from the disk. Run once per firmware (`firmware` = "uefi":
# OVMF, systemd-boot; "bios": SeaBIOS, GRUB).
#
# The machine looks like a default Proxmox VM: the empty disk on VirtIO
# SCSI (the driver the installed initrd once lacked), the ISO on an IDE
# CD-ROM, boot order disk first, then CD. A second medium labelled
# NEUROXCFG carries an autoinstall file with the snakeoil test key.
#
# 1. The ISO boots (the empty disk is skipped), finds the autoinstall
#    medium, installs on /dev/sda without questions and reboots (QEMU runs
#    with -no-reboot, so the reboot ends the process). The ISO is ejected
#    by the shutdown hook at the very end.
# 2. The same disk, ISO and medium boot again: the installed system must
#    come up from the disk (on UEFI through BootNext / its boot entry, on
#    BIOS through GRUB in the MBR), apply neurox.toml at first boot and
#    accept SSH with the key.
#
# The installed system has no test backdoor (it is the shipped closure), so
# the test logs in over SSH from the driver through QEMU's user network
# (port 2222 on the driver's loopback).
{ pkgs, self, firmware ? "uefi" }:

let
  lib = pkgs.lib;
  uefi = firmware == "uefi";
  keys = import "${pkgs.path}/nixos/tests/ssh-keys.nix" pkgs;
  qemu-common = import "${pkgs.path}/nixos/lib/qemu-common.nix" {
    inherit lib;
    inherit (pkgs) stdenv;
  };
  qemu = qemu-common.qemuBinary pkgs.qemu_test;

  # The shipped ISO, with its console also on the serial port so that the
  # test can follow the unattended install.
  iso = (self.nixosConfigurations.neurox-installer.extendModules {
    modules = [{ boot.kernelParams = [ "console=tty0" "console=ttyS0,115200n8" ]; }];
  }).config.system.build.isoImage;
  isoFile = "${iso}/iso/${iso.isoName}";

  autoinstall = pkgs.writeText "autoinstall.toml" ''
    #neurox-autoinstall
    [install]
    disk = "/dev/sda"
    finish = "reboot"

    [user]
    name = "alice"
    ssh_keys = ["${keys.snakeOilPublicKey}"]

    [agent]
    default = "codex"

    [system]
    hostname = "neurox-installed"
  '';
  medium = pkgs.runCommand "neuroxcfg.img"
    { nativeBuildInputs = [ pkgs.dosfstools pkgs.mtools ]; }
    ''
      mkfs.vfat -C -n NEUROXCFG $out 2048
      mcopy -i $out ${autoinstall} ::autoinstall.toml
    '';

  # @DISK@ and @VARS@ are files the test script creates.
  startCommand = lib.concatStringsSep " " ([
    qemu
    "-m 3072 -smp 2"
    "-netdev user,id=net0,hostfwd=tcp:127.0.0.1:2222-:22"
    "-device virtio-net-pci,netdev=net0"
    "-device virtio-scsi-pci,id=scsi0"
    "-drive id=hd0,if=none,format=qcow2,file=@DISK@"
    "-device scsi-hd,drive=hd0,bus=scsi0.0,bootindex=1"
    "-drive id=cd0,if=none,media=cdrom,readonly=on,format=raw,file=${isoFile}"
    "-device ide-cd,drive=cd0,bus=ide.1,bootindex=2"
    "-drive id=cfg,if=none,readonly=on,format=raw,file=${medium}"
    "-device virtio-blk-pci,drive=cfg"
  ] ++ lib.optionals uefi [
    "-drive if=pflash,format=raw,unit=0,readonly=on,file=${pkgs.OVMF.firmware}"
    "-drive if=pflash,format=raw,unit=1,file=@VARS@"
  ]);
in
pkgs.testers.runNixOSTest {
  name = "neurox-install-${firmware}";
  nodes = { };

  testScript = ''
    import os
    import shutil
    import subprocess
    import tempfile
    import time

    work = tempfile.mkdtemp(prefix="neurox-install-")
    disk = os.path.join(work, "disk.qcow2")
    subprocess.run(["${pkgs.qemu-utils}/bin/qemu-img", "create", "-f", "qcow2", disk, "25G"], check=True)
    vars_file = os.path.join(work, "OVMF_VARS.fd")
    if ${if uefi then "True" else "False"}:
        shutil.copy("${pkgs.OVMF.variables}", vars_file)
        os.chmod(vars_file, 0o644)
    start = "${startCommand}".replace("@DISK@", disk).replace("@VARS@", vars_file)

    key = os.path.join(work, "id_snakeoil")
    shutil.copy("${keys.snakeOilPrivateKey}", key)
    os.chmod(key, 0o600)
    SSH = ["${pkgs.openssh}/bin/ssh", "-n", "-p", "2222", "-i", key,
           "-o", "BatchMode=yes", "-o", "ConnectTimeout=10", "-o", "IdentitiesOnly=yes",
           "-o", "StrictHostKeyChecking=no", "-o", "UserKnownHostsFile=/dev/null",
           "-o", "LogLevel=ERROR", "alice@127.0.0.1"]

    def ssh(command):
        r = subprocess.run(SSH + [command], capture_output=True, text=True, timeout=120)
        if r.returncode != 0:
            raise Exception(f"ssh {command!r} failed ({r.returncode}): {r.stdout}{r.stderr}")
        return r.stdout

    with subtest("the ISO installs by itself from the autoinstall medium"):
        installer = create_machine(start, name="installer")
        installer.start()
        installer.wait_for_console_text("neurox-autoinstall: found autoinstall.toml", timeout=900)
        installer.wait_for_console_text("neurox-autoinstall: installed Neurox OS on /dev/sda", timeout=3000)
        installer.wait_for_console_text("neurox-autoinstall: rebooting", timeout=60)
        # -no-reboot: the reboot ends QEMU.
        installer.wait_for_shutdown()
        console_text = installer.get_console_log()
        assert "Boot loader done" in console_text, "no boot loader step in the log"
        assert "neurox: ejected /dev/sr0" in console_text, "the ISO was not ejected at the reboot"

    with subtest("the installed system boots from the disk and accepts the key"):
        installed = create_machine(start, name="installed")
        installed.start()
        deadline = time.time() + 900
        while True:
            try:
                ssh("true")
                break
            except Exception as e:
                if time.time() > deadline:
                    raise Exception(f"no SSH login on the installed system: {e}")
                time.sleep(5)
        version = ssh("neurox --version")
        assert "neurox" in version, version
        # Not the live system: root on the installed btrfs, no ISO mount.
        assert ssh("findmnt -no SOURCE /").strip().startswith("/dev/sda3"), ssh("findmnt -no SOURCE /")
        ssh("test ! -e /iso")
        assert ssh("hostname").strip() == "neurox-installed"
        ssh("grep -q 'default = \"codex\"' /etc/neurox/neurox.toml")
        assert ssh("cat /etc/neurox/boot-firmware").strip() == "${firmware}"
        ssh("${if uefi then "test -d /sys/firmware/efi" else "test ! -d /sys/firmware/efi"}")
        # The SCSI controller's driver came from the initrd.
        ssh("test -d /sys/module/virtio_scsi")
        installed.crash()
  '';
}
