//! The commands that lay out the disk (ADR 0012 layout plus the BIOS boot
//! partition of ADR 0013). Pure: they only build command lines.

use super::cmd::Cmd;
use super::Firmware;
use crate::disks::{self, partition_path};

/// Erase `disk` and create the GPT:
/// 1 `bios` (1 MiB, EF02: GRUB's core image on legacy BIOS),
/// 2 `BOOT` (512 MiB ESP),
/// 3 `neurox` (the rest, btrfs).
///
/// The BIOS boot partition is created in both modes, so the layout is the
/// same everywhere; on BIOS the protective MBR is also marked bootable,
/// which some older BIOSes need to boot a GPT disk.
pub fn partition_commands(disk: &str, firmware: Firmware) -> Vec<Cmd> {
    let mut cmds = vec![
        Cmd::new("wipefs", ["--all", disk]),
        Cmd::new("sgdisk", ["--zap-all", disk]),
        Cmd::new(
            "sgdisk",
            [
                format!(
                    "--new={}:0:+{}",
                    disks::BIOS_BOOT_PARTITION,
                    disks::BIOS_BOOT_SIZE
                ),
                format!("--typecode={}:ef02", disks::BIOS_BOOT_PARTITION),
                format!(
                    "--change-name={}:{}",
                    disks::BIOS_BOOT_PARTITION,
                    disks::BIOS_BOOT_LABEL
                ),
                format!("--new={}:0:+{}", disks::BOOT_PARTITION, disks::ESP_SIZE),
                format!("--typecode={}:ef00", disks::BOOT_PARTITION),
                format!(
                    "--change-name={}:{}",
                    disks::BOOT_PARTITION,
                    disks::BOOT_LABEL
                ),
                format!("--new={}:0:0", disks::ROOT_PARTITION),
                format!("--typecode={}:8300", disks::ROOT_PARTITION),
                format!(
                    "--change-name={}:{}",
                    disks::ROOT_PARTITION,
                    disks::ROOT_LABEL
                ),
                disk.to_owned(),
            ],
        ),
    ];
    if firmware == Firmware::Bios {
        cmds.push(Cmd::new(
            "parted",
            ["--script", disk, "disk_set", "pmbr_boot", "on"],
        ));
    }
    cmds.push(Cmd::new("partprobe", [disk]));
    cmds.push(Cmd::new("udevadm", ["settle", "--timeout=30"]));
    cmds
}

/// File systems on the new partitions.
pub fn mkfs_commands(disk: &str) -> Vec<Cmd> {
    let boot = partition_path(disk, disks::BOOT_PARTITION);
    let root = partition_path(disk, disks::ROOT_PARTITION);
    vec![
        // The old partitions' signatures may still be there.
        Cmd::new("wipefs", ["--all", boot.as_str()]),
        Cmd::new("wipefs", ["--all", root.as_str()]),
        Cmd::new(
            "mkfs.vfat",
            ["-F", "32", "-n", disks::BOOT_LABEL, boot.as_str()],
        ),
        Cmd::new(
            "mkfs.btrfs",
            ["--force", "--label", disks::ROOT_LABEL, root.as_str()],
        ),
    ]
}

/// Mounts of the installed system under `target`, in order: each subvolume,
/// then the ESP at `/boot`.
pub fn mount_commands(disk: &str, target: &str) -> Vec<(Cmd, String)> {
    let boot = partition_path(disk, disks::BOOT_PARTITION);
    let root = partition_path(disk, disks::ROOT_PARTITION);
    let mut out: Vec<(Cmd, String)> = disks::SUBVOLUMES
        .iter()
        .map(|(subvol, mountpoint)| {
            let dir = format!(
                "{target}{}",
                if *mountpoint == "/" { "" } else { mountpoint }
            );
            let cmd = Cmd::new(
                "mount",
                [
                    "-o".to_owned(),
                    format!("subvol={subvol},{}", disks::MOUNT_OPTIONS),
                    root.clone(),
                    dir.clone(),
                ],
            );
            (cmd, dir)
        })
        .collect();
    let dir = format!("{target}/boot");
    out.push((
        Cmd::new("mount", ["-o", "umask=0077", boot.as_str(), dir.as_str()]),
        dir,
    ));
    out
}

/// `nixos-install` of a prebuilt closure, offline.
pub fn nixos_install_command(target: &str, system: &str) -> Cmd {
    Cmd::new(
        "nixos-install",
        [
            "--root",
            target,
            "--system",
            system,
            "--no-root-passwd",
            "--no-channel-copy",
        ],
    )
}

/// GRUB into the MBR gap / BIOS boot partition of `disk`, reading its
/// configuration from the ESP (`<target>/boot/grub/grub.cfg`, written by
/// NixOS' `install-grub` during `nixos-install`).
pub fn grub_bios_command(target: &str, disk: &str) -> Cmd {
    Cmd::new(
        "grub-install",
        [
            "--target=i386-pc".to_owned(),
            format!("--boot-directory={target}/boot"),
            disk.to_owned(),
        ],
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    fn lines(cmds: &[Cmd]) -> Vec<String> {
        cmds.iter().map(Cmd::line).collect()
    }

    #[test]
    fn uefi_layout() {
        assert_eq!(
            lines(&partition_commands("/dev/sda", Firmware::Uefi)),
            [
                "wipefs --all /dev/sda",
                "sgdisk --zap-all /dev/sda",
                "sgdisk --new=1:0:+1M --typecode=1:ef02 --change-name=1:bios \
                 --new=2:0:+512M --typecode=2:ef00 --change-name=2:BOOT \
                 --new=3:0:0 --typecode=3:8300 --change-name=3:neurox /dev/sda",
                "partprobe /dev/sda",
                "udevadm settle --timeout=30",
            ]
        );
    }

    #[test]
    fn bios_marks_the_protective_mbr_bootable() {
        let l = lines(&partition_commands("/dev/vda", Firmware::Bios));
        assert_eq!(l[3], "parted --script /dev/vda disk_set pmbr_boot on");
        assert_eq!(l.len(), 6);
    }

    #[test]
    fn file_systems_and_mounts_use_the_partition_numbers() {
        assert_eq!(
            lines(&mkfs_commands("/dev/nvme0n1")),
            [
                "wipefs --all /dev/nvme0n1p2",
                "wipefs --all /dev/nvme0n1p3",
                "mkfs.vfat -F 32 -n BOOT /dev/nvme0n1p2",
                "mkfs.btrfs --force --label neurox /dev/nvme0n1p3",
            ]
        );
        let mounts = mount_commands("/dev/sda", "/mnt");
        let l: Vec<String> = mounts
            .iter()
            .map(|(c, d)| format!("{} → {d}", c.line()))
            .collect();
        assert_eq!(
            l,
            [
                "mount -o subvol=@root,compress=zstd,noatime /dev/sda3 /mnt → /mnt",
                "mount -o subvol=@nix,compress=zstd,noatime /dev/sda3 /mnt/nix → /mnt/nix",
                "mount -o subvol=@home,compress=zstd,noatime /dev/sda3 /mnt/home → /mnt/home",
                "mount -o subvol=@var-lib-neurox,compress=zstd,noatime /dev/sda3 /mnt/var/lib/neurox → /mnt/var/lib/neurox",
                "mount -o umask=0077 /dev/sda2 /mnt/boot → /mnt/boot",
            ]
        );
    }

    #[test]
    fn install_and_boot_loader() {
        assert_eq!(
            nixos_install_command("/mnt", "/nix/store/x-system").line(),
            "nixos-install --root /mnt --system /nix/store/x-system --no-root-passwd --no-channel-copy"
        );
        assert_eq!(
            grub_bios_command("/mnt", "/dev/sda").line(),
            "grub-install --target=i386-pc --boot-directory=/mnt/boot /dev/sda"
        );
    }
}
