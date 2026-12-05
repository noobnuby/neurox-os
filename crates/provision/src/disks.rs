//! Disk discovery and the Neurox partition layout (ADR 0012 "Installation").
//!
//! GPT with, in this order, a 1 MiB BIOS boot partition (GRUB's core image
//! on legacy BIOS machines, ADR 0013), `BOOT` (ESP, 512 MiB, vfat) and
//! `neurox` (btrfs with the subvolumes below). The NixOS host configuration
//! mounts `BOOT` and `neurox` by label.

use serde::Deserialize;

pub const BOOT_LABEL: &str = "BOOT";
pub const ROOT_LABEL: &str = "neurox";
pub const ESP_SIZE: &str = "512M";
/// GPT name of the BIOS boot partition (type EF02, no file system).
pub const BIOS_BOOT_LABEL: &str = "bios";
pub const BIOS_BOOT_SIZE: &str = "1M";

/// Partition numbers of the layout.
pub const BIOS_BOOT_PARTITION: u32 = 1;
pub const BOOT_PARTITION: u32 = 2;
pub const ROOT_PARTITION: u32 = 3;

/// Smallest disk the installer accepts (ADR 0013 "System check"): 20 GB.
pub const MIN_DISK_BYTES: u64 = 20_000_000_000;

/// btrfs subvolumes and where they are mounted (`nixos/hosts/neurox.nix`).
pub const SUBVOLUMES: &[(&str, &str)] = &[
    ("@root", "/"),
    ("@nix", "/nix"),
    ("@home", "/home"),
    ("@var-lib-neurox", "/var/lib/neurox"),
];

/// Options for every subvolume mount.
pub const MOUNT_OPTIONS: &str = "compress=zstd,noatime";

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct Disk {
    pub name: String,
    pub path: String,
    /// Bytes.
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub model: Option<String>,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub ro: bool,
    #[serde(default)]
    pub rm: bool,
    #[serde(default)]
    pub mountpoints: Vec<Option<String>>,
    #[serde(default)]
    pub children: Vec<Disk>,
}

#[derive(Debug, Deserialize)]
struct Lsblk {
    blockdevices: Vec<Disk>,
}

/// Arguments for `lsblk` whose output [`parse_lsblk`] reads.
pub const LSBLK_ARGS: &[&str] = &[
    "--json",
    "--bytes",
    "--output",
    "NAME,PATH,SIZE,MODEL,TYPE,RO,RM,MOUNTPOINTS",
];

/// Writable whole disks from `lsblk` JSON. Floppy drives (`fd0`, which
/// QEMU and Proxmox VMs often have) are not disks to install on; listing
/// them also made `disk = "auto"` see two disks.
pub fn parse_lsblk(json: &str) -> Result<Vec<Disk>, serde_json::Error> {
    Ok(parse_lsblk_all(json)?
        .into_iter()
        .filter(|d| d.kind == "disk" && !d.ro && d.size > 0 && !is_floppy(&d.name))
        .collect())
}

/// `fd0`, `fd1`, …: the kernel's floppy drives.
fn is_floppy(name: &str) -> bool {
    name.strip_prefix("fd")
        .is_some_and(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

/// Every top-level block device from `lsblk` JSON (loop devices, CD
/// drives and read-only disks included), with partitions as children.
pub fn parse_lsblk_all(json: &str) -> Result<Vec<Disk>, serde_json::Error> {
    let lsblk: Lsblk = serde_json::from_str(json)?;
    Ok(lsblk.blockdevices)
}

/// Finds the disk to install on among `lsblk` devices (`wanted` is a path
/// or a name) and checks that it can be erased: a writable whole disk,
/// large enough, nothing on it mounted. The error says why not.
pub fn check_install_disk(devices: &[Disk], wanted: &str) -> Result<Disk, String> {
    let wanted = wanted.trim();
    let matches = |d: &Disk| d.path == wanted || d.name == wanted;
    let Some(disk) = devices.iter().find(|d| matches(d)) else {
        if let Some(parent) = devices.iter().find(|d| d.children.iter().any(matches)) {
            return Err(format!(
                "{wanted} is a partition; give the whole disk ({})",
                parent.path
            ));
        }
        return Err(format!("{wanted} does not exist"));
    };
    if disk.kind != "disk" {
        return Err(format!(
            "{} is not a disk (it is a {} device)",
            disk.path, disk.kind
        ));
    }
    if disk.ro {
        return Err(format!("{} is read-only", disk.path));
    }
    if disk.size < MIN_DISK_BYTES {
        return Err(format!(
            "{} is too small ({}; at least 20 GB is needed)",
            disk.path,
            human_size(disk.size)
        ));
    }
    if disk.in_use() {
        return Err(format!(
            "{} is in use (something on it is mounted or is swap)",
            disk.path
        ));
    }
    Ok(disk.clone())
}

/// Disks that [`check_install_disk`] accepts.
pub fn install_candidates(devices: &[Disk]) -> Vec<Disk> {
    devices
        .iter()
        .filter_map(|d| check_install_disk(devices, &d.path).ok())
        .collect()
}

/// `dev` is `disk` itself or one of its partitions (`/dev/sda` →
/// `/dev/sda3`, `/dev/nvme0n1` → `/dev/nvme0n1p2`).
pub fn is_on_disk(disk: &str, dev: &str) -> bool {
    if dev == disk {
        return true;
    }
    let Some(rest) = dev.strip_prefix(disk) else {
        return false;
    };
    let digits = if disk.ends_with(|c: char| c.is_ascii_digit()) {
        match rest.strip_prefix('p') {
            Some(d) => d,
            None => return false,
        }
    } else {
        rest
    };
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

impl Disk {
    /// Something on this disk is mounted (e.g. the installer medium).
    pub fn in_use(&self) -> bool {
        self.mountpoints.iter().any(Option::is_some) || self.children.iter().any(Disk::in_use)
    }

    pub fn describe(&self) -> String {
        format!(
            "{} {} {}{}",
            self.path,
            human_size(self.size),
            self.model.as_deref().unwrap_or("").trim(),
            if self.in_use() { " (in use)" } else { "" }
        )
    }
}

/// Partition `n` of `disk`: `/dev/sda` → `/dev/sda1`, `/dev/nvme0n1` →
/// `/dev/nvme0n1p1` (names ending in a digit take a `p`).
pub fn partition_path(disk: &str, n: u32) -> String {
    if disk.ends_with(|c: char| c.is_ascii_digit()) {
        format!("{disk}p{n}")
    } else {
        format!("{disk}{n}")
    }
}

pub fn human_size(bytes: u64) -> String {
    const UNITS: &[&str] = &["B", "KiB", "MiB", "GiB", "TiB", "PiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

/// The interactive confirmation accepts the disk's name, its path or
/// `yes` (ADR 0013: typing `/dev/sda` for `sda` must not fail).
pub fn confirms(disk: &Disk, typed: &str) -> bool {
    let typed = typed.trim();
    !typed.is_empty()
        && (typed == disk.name || typed == disk.path || typed.eq_ignore_ascii_case("yes"))
}

#[cfg(test)]
mod tests {
    use super::*;

    const LSBLK: &str = r#"{
   "blockdevices": [
      {"name":"loop0","path":"/dev/loop0","size":123,"model":null,"type":"loop","ro":true,"rm":false,"mountpoints":["/nix/.ro-store"]},
      {"name":"sr0","path":"/dev/sr0","size":1073741824,"model":"QEMU DVD-ROM","type":"rom","ro":false,"rm":true,"mountpoints":["/iso"]},
      {"name":"fd0","path":"/dev/fd0","size":4096,"model":null,"type":"disk","ro":false,"rm":true,"mountpoints":[null]},
      {"name":"vda","path":"/dev/vda","size":21474836480,"model":null,"type":"disk","ro":false,"rm":false,"mountpoints":[null],
       "children":[{"name":"vda1","path":"/dev/vda1","size":1000,"model":null,"type":"part","ro":false,"rm":false,"mountpoints":["/mnt"]}]},
      {"name":"nvme0n1","path":"/dev/nvme0n1","size":512110190592,"model":"Samsung SSD 980 ","type":"disk","ro":false,"rm":false,"mountpoints":[null]}
   ]
}"#;

    #[test]
    fn lists_writable_disks() -> Result<(), serde_json::Error> {
        let disks = parse_lsblk(LSBLK)?;
        let names: Vec<_> = disks.iter().map(|d| d.name.as_str()).collect();
        assert_eq!(names, ["vda", "nvme0n1"]);
        assert!(disks[0].in_use());
        assert!(!disks[1].in_use());
        assert_eq!(
            disks[1].describe(),
            "/dev/nvme0n1 476.9 GiB Samsung SSD 980"
        );
        assert_eq!(disks[0].describe(), "/dev/vda 20.0 GiB  (in use)");
        Ok(())
    }

    #[test]
    fn partition_names() {
        assert_eq!(partition_path("/dev/sda", 1), "/dev/sda1");
        assert_eq!(partition_path("/dev/vda", 2), "/dev/vda2");
        assert_eq!(partition_path("/dev/nvme0n1", 2), "/dev/nvme0n1p2");
        assert_eq!(partition_path("/dev/mmcblk0", 1), "/dev/mmcblk0p1");
    }

    #[test]
    fn confirmation_takes_name_path_or_yes() -> Result<(), serde_json::Error> {
        let disks = parse_lsblk(LSBLK)?;
        assert!(confirms(&disks[0], "vda"));
        assert!(confirms(&disks[0], " /dev/vda\n"));
        assert!(confirms(&disks[0], "yes"));
        assert!(confirms(&disks[0], "YES"));
        assert!(!confirms(&disks[0], "y"));
        assert!(!confirms(&disks[0], ""));
        assert!(!confirms(&disks[0], "vd"));
        assert!(!confirms(&disks[0], "/dev/nvme0n1"));
        Ok(())
    }

    #[test]
    fn install_disk_checks() -> Result<(), serde_json::Error> {
        let all = parse_lsblk_all(LSBLK)?;
        let ok = check_install_disk(&all, "/dev/nvme0n1");
        assert_eq!(ok.map(|d| d.name), Ok("nvme0n1".to_owned()));
        assert!(check_install_disk(&all, "nvme0n1").is_ok());
        let err = |w: &str| check_install_disk(&all, w).err().unwrap_or_default();
        assert!(err("/dev/vda").contains("in use"), "{}", err("/dev/vda"));
        assert!(err("/dev/vda1").contains("partition; give the whole disk (/dev/vda)"));
        assert!(err("/dev/sdz").contains("does not exist"));
        assert!(err("/dev/sr0").contains("not a disk"));
        assert!(err("/dev/loop0").contains("not a disk"));
        let names: Vec<_> = install_candidates(&all)
            .into_iter()
            .map(|d| d.name)
            .collect();
        assert_eq!(names, ["nvme0n1"]);
        Ok(())
    }

    #[test]
    fn small_read_only_and_swap_disks_are_refused() -> Result<(), serde_json::Error> {
        let json = r#"{"blockdevices":[
          {"name":"sda","path":"/dev/sda","size":10737418240,"model":null,"type":"disk","ro":false,"rm":false,"mountpoints":[null]},
          {"name":"sdb","path":"/dev/sdb","size":107374182400,"model":null,"type":"disk","ro":true,"rm":false,"mountpoints":[null]},
          {"name":"sdc","path":"/dev/sdc","size":21474836480,"model":null,"type":"disk","ro":false,"rm":false,"mountpoints":[null],
           "children":[{"name":"sdc1","path":"/dev/sdc1","size":1000,"model":null,"type":"part","ro":false,"rm":false,"mountpoints":["[SWAP]"]}]}
        ]}"#;
        let all = parse_lsblk_all(json)?;
        let err = |w: &str| check_install_disk(&all, w).err().unwrap_or_default();
        assert!(
            err("/dev/sda").contains("too small (10.0 GiB"),
            "{}",
            err("/dev/sda")
        );
        assert!(err("/dev/sdb").contains("read-only"));
        assert!(err("/dev/sdc").contains("in use"));
        Ok(())
    }

    #[test]
    fn devices_on_a_disk() {
        assert!(is_on_disk("/dev/sda", "/dev/sda"));
        assert!(is_on_disk("/dev/sda", "/dev/sda3"));
        assert!(!is_on_disk("/dev/sda", "/dev/sdaa1"));
        assert!(!is_on_disk("/dev/sda", "/dev/sdb1"));
        assert!(is_on_disk("/dev/nvme0n1", "/dev/nvme0n1p2"));
        assert!(!is_on_disk("/dev/nvme0n1", "/dev/nvme0n12"));
        assert!(!is_on_disk("/dev/nvme0n1", "/dev/nvme0n1p"));
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(536_870_912), "512.0 MiB");
    }
}
