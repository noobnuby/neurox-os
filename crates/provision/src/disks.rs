//! Disk discovery and the Neurox partition layout (ADR 0012 "Installation").
//!
//! GPT with `BOOT` (ESP, 512 MiB, vfat) and `neurox` (btrfs with the
//! subvolumes below). The NixOS host configuration mounts them by label.

use serde::Deserialize;

pub const BOOT_LABEL: &str = "BOOT";
pub const ROOT_LABEL: &str = "neurox";
pub const ESP_SIZE: &str = "512M";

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

/// Writable whole disks from `lsblk` JSON.
pub fn parse_lsblk(json: &str) -> Result<Vec<Disk>, serde_json::Error> {
    let lsblk: Lsblk = serde_json::from_str(json)?;
    Ok(lsblk
        .blockdevices
        .into_iter()
        .filter(|d| d.kind == "disk" && !d.ro && d.size > 0)
        .collect())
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

/// The interactive confirmation accepts the disk's name or its path.
pub fn confirms(disk: &Disk, typed: &str) -> bool {
    let typed = typed.trim();
    !typed.is_empty() && (typed == disk.name || typed == disk.path)
}

#[cfg(test)]
mod tests {
    use super::*;

    const LSBLK: &str = r#"{
   "blockdevices": [
      {"name":"loop0","path":"/dev/loop0","size":123,"model":null,"type":"loop","ro":true,"rm":false,"mountpoints":["/nix/.ro-store"]},
      {"name":"sr0","path":"/dev/sr0","size":1073741824,"model":"QEMU DVD-ROM","type":"rom","ro":false,"rm":true,"mountpoints":["/iso"]},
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
    fn confirmation_needs_the_exact_name() -> Result<(), serde_json::Error> {
        let disks = parse_lsblk(LSBLK)?;
        assert!(confirms(&disks[0], "vda"));
        assert!(confirms(&disks[0], " /dev/vda\n"));
        assert!(!confirms(&disks[0], "yes"));
        assert!(!confirms(&disks[0], ""));
        assert!(!confirms(&disks[0], "vd"));
        Ok(())
    }

    #[test]
    fn sizes() {
        assert_eq!(human_size(512), "512 B");
        assert_eq!(human_size(536_870_912), "512.0 MiB");
    }
}
