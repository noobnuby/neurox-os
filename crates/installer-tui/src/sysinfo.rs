//! What the system check, network and disk screens show: boot mode,
//! memory, disks (from `lsblk`, read with `neurox_provision::disks`) and
//! network (`ip -j addr`, `ip -j route`, `/etc/resolv.conf`). The parsers
//! are pure; [`gather`] runs the commands.

use std::collections::HashMap;
use std::path::Path;
use std::process::Command;

use neurox_provision::disks;
use serde::Deserialize;

/// 2 GB: less is a warning on the check screen.
pub const MIN_MEMORY: u64 = 2_000_000_000;
/// 20 GB: smaller disks are not chosen by default.
pub const MIN_DISK: u64 = 20_000_000_000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BootMode {
    Uefi,
    Bios,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SystemInfo {
    pub boot: Option<BootMode>,
    /// Bytes.
    pub memory: Option<u64>,
    pub disks: Vec<DiskInfo>,
    pub net: NetInfo,
}

/// Operating systems guessed from the file systems on a disk.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Detected {
    Windows,
    Linux,
    MacOs,
    Neurox,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Partition {
    pub name: String,
    pub size: u64,
    pub fstype: Option<String>,
    pub label: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DiskInfo {
    pub path: String,
    pub size: u64,
    pub model: String,
    /// Mounted (e.g. the installation medium): never offered.
    pub in_use: bool,
    pub partitions: Vec<Partition>,
    pub detected: Vec<Detected>,
}

impl DiskInfo {
    /// Can be chosen: not in use.
    pub fn usable(&self) -> bool {
        !self.in_use
    }
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Interface {
    pub name: String,
    pub up: bool,
    /// `address/prefix`, IPv4 first.
    pub addresses: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct NetInfo {
    pub interfaces: Vec<Interface>,
    pub gateway: Option<String>,
    pub dns: Vec<String>,
}

impl NetInfo {
    /// Addresses to show in `ssh user@ADDR` (without prefix), IPv4 first.
    pub fn addresses(&self) -> Vec<String> {
        let mut v4 = Vec::new();
        let mut v6 = Vec::new();
        for addr in self.interfaces.iter().flat_map(|i| &i.addresses) {
            let bare = addr.split('/').next().unwrap_or(addr).to_owned();
            if bare.contains(':') {
                v6.push(bare);
            } else {
                v4.push(bare);
            }
        }
        v4.extend(v6);
        v4
    }

    pub fn connected(&self) -> bool {
        !self.addresses().is_empty()
    }
}

/// `MemTotal` of `/proc/meminfo`, in bytes.
pub fn parse_meminfo(text: &str) -> Option<u64> {
    let line = text.lines().find(|l| l.starts_with("MemTotal:"))?;
    let kib: u64 = line.split_whitespace().nth(1)?.parse().ok()?;
    kib.checked_mul(1024)
}

#[derive(Debug, Deserialize)]
struct IpAddrEntry {
    ifname: String,
    #[serde(default)]
    operstate: String,
    #[serde(default)]
    flags: Vec<String>,
    #[serde(default)]
    addr_info: Vec<IpAddrInfo>,
}

#[derive(Debug, Deserialize)]
struct IpAddrInfo {
    #[serde(default)]
    family: String,
    #[serde(default)]
    local: String,
    #[serde(default)]
    prefixlen: u32,
    #[serde(default)]
    scope: String,
}

/// Interfaces of `ip -j addr` without loopback; only global addresses.
pub fn parse_ip_addr(json: &str) -> Result<Vec<Interface>, serde_json::Error> {
    let entries: Vec<IpAddrEntry> = serde_json::from_str(json)?;
    Ok(entries
        .into_iter()
        .filter(|e| e.ifname != "lo" && !e.flags.iter().any(|f| f == "LOOPBACK"))
        .map(|e| {
            let mut addresses: Vec<(bool, String)> = e
                .addr_info
                .iter()
                .filter(|a| a.scope == "global" && !a.local.is_empty())
                .map(|a| (a.family != "inet", format!("{}/{}", a.local, a.prefixlen)))
                .collect();
            addresses.sort_by_key(|(v6, _)| *v6);
            Interface {
                up: e.operstate == "UP" || e.flags.iter().any(|f| f == "LOWER_UP"),
                name: e.ifname,
                addresses: addresses.into_iter().map(|(_, a)| a).collect(),
            }
        })
        .collect())
}

#[derive(Debug, Deserialize)]
struct Route {
    #[serde(default)]
    dst: String,
    #[serde(default)]
    gateway: Option<String>,
}

/// The default gateway of `ip -j route`.
pub fn parse_default_route(json: &str) -> Result<Option<String>, serde_json::Error> {
    let routes: Vec<Route> = serde_json::from_str(json)?;
    Ok(routes
        .into_iter()
        .find(|r| r.dst == "default")
        .and_then(|r| r.gateway))
}

/// `nameserver` lines of `/etc/resolv.conf`.
pub fn parse_resolv_conf(text: &str) -> Vec<String> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("nameserver"))
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

/// `lsblk` arguments: the columns `neurox_provision::disks` reads plus the
/// file system type and label for detecting operating systems.
pub fn lsblk_args() -> Vec<String> {
    let mut args: Vec<String> = disks::LSBLK_ARGS.iter().map(|s| (*s).to_owned()).collect();
    if let Some(columns) = args.last_mut() {
        columns.push_str(",FSTYPE,LABEL");
    }
    args
}

#[derive(Debug, Deserialize)]
struct FsEntry {
    name: String,
    #[serde(default)]
    fstype: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    children: Vec<FsEntry>,
}

#[derive(Debug, Deserialize)]
struct FsList {
    blockdevices: Vec<FsEntry>,
}

fn collect_fs(entries: &[FsEntry], out: &mut HashMap<String, (Option<String>, Option<String>)>) {
    for e in entries {
        out.insert(e.name.clone(), (e.fstype.clone(), e.label.clone()));
        collect_fs(&e.children, out);
    }
}

/// Writable whole disks of `lsblk` JSON (from [`lsblk_args`]), in the order
/// of `lsblk`, with their partitions and the systems found on them.
pub fn parse_disks(json: &str) -> Result<Vec<DiskInfo>, serde_json::Error> {
    let found = disks::parse_lsblk(json)?;
    let fs: FsList = serde_json::from_str(json)?;
    let mut by_name = HashMap::new();
    collect_fs(&fs.blockdevices, &mut by_name);
    Ok(found
        .into_iter()
        .map(|d| {
            let partitions: Vec<Partition> = d
                .children
                .iter()
                .map(|p| {
                    let (fstype, label) = by_name.get(&p.name).cloned().unwrap_or_default();
                    Partition {
                        name: p.name.clone(),
                        size: p.size,
                        fstype,
                        label,
                    }
                })
                .collect();
            let mut detected = Vec::new();
            for p in &partitions {
                if let Some(os) = detect(p) {
                    if !detected.contains(&os) {
                        detected.push(os);
                    }
                }
            }
            DiskInfo {
                in_use: d.in_use(),
                path: d.path,
                size: d.size,
                model: d.model.unwrap_or_default().trim().to_owned(),
                partitions,
                detected,
            }
        })
        .collect())
}

fn detect(p: &Partition) -> Option<Detected> {
    let fstype = p.fstype.as_deref().unwrap_or("");
    let label = p.label.as_deref().unwrap_or("");
    match fstype {
        "ntfs" | "BitLocker" => Some(Detected::Windows),
        "apfs" | "hfsplus" | "hfs" => Some(Detected::MacOs),
        "btrfs" if label == disks::ROOT_LABEL => Some(Detected::Neurox),
        "ext2" | "ext3" | "ext4" | "btrfs" | "xfs" | "f2fs" | "LVM2_member" | "crypto_LUKS"
        | "swap" => Some(Detected::Linux),
        _ => None,
    }
}

/// The disk chosen by default: the first usable one of at least 20 GB,
/// else the first usable one.
pub fn default_disk(disks: &[DiskInfo]) -> Option<usize> {
    disks
        .iter()
        .position(|d| d.usable() && d.size >= MIN_DISK)
        .or_else(|| disks.iter().position(DiskInfo::usable))
}

fn run(program: &str, args: &[&str]) -> Option<String> {
    let out = Command::new(program).args(args).output().ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Reads the running system; missing parts stay empty.
pub fn gather() -> SystemInfo {
    let boot = Some(if Path::new("/sys/firmware/efi").exists() {
        BootMode::Uefi
    } else {
        BootMode::Bios
    });
    let memory = std::fs::read_to_string("/proc/meminfo")
        .ok()
        .and_then(|t| parse_meminfo(&t));
    let args = lsblk_args();
    let args: Vec<&str> = args.iter().map(String::as_str).collect();
    let disks = run("lsblk", &args)
        .and_then(|json| match parse_disks(&json) {
            Ok(d) => Some(d),
            Err(e) => {
                tracing::warn!(error = %e, "reading lsblk output");
                None
            }
        })
        .unwrap_or_default();
    SystemInfo {
        boot,
        memory,
        disks,
        net: gather_net(),
    }
}

pub fn gather_net() -> NetInfo {
    NetInfo {
        interfaces: run("ip", &["-j", "addr"])
            .and_then(|j| parse_ip_addr(&j).ok())
            .unwrap_or_default(),
        gateway: run("ip", &["-j", "route"])
            .and_then(|j| parse_default_route(&j).ok())
            .flatten(),
        dns: std::fs::read_to_string("/etc/resolv.conf")
            .map(|t| parse_resolv_conf(&t))
            .unwrap_or_default(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn meminfo() {
        let text = "MemTotal:        4029532 kB\nMemFree:          123 kB\n";
        assert_eq!(parse_meminfo(text), Some(4_029_532 * 1024));
        assert_eq!(parse_meminfo("nothing"), None);
    }

    const IP_ADDR: &str = r#"[
 {"ifindex":1,"ifname":"lo","flags":["LOOPBACK","UP","LOWER_UP"],"operstate":"UNKNOWN",
  "addr_info":[{"family":"inet","local":"127.0.0.1","prefixlen":8,"scope":"host"}]},
 {"ifindex":2,"ifname":"ens18","flags":["BROADCAST","MULTICAST","UP","LOWER_UP"],"operstate":"UP",
  "addr_info":[{"family":"inet6","local":"fd00::5","prefixlen":64,"scope":"global"},
               {"family":"inet","local":"192.168.1.20","prefixlen":24,"scope":"global","dynamic":true},
               {"family":"inet6","local":"fe80::1","prefixlen":64,"scope":"link"}]},
 {"ifindex":3,"ifname":"ens19","flags":["BROADCAST","MULTICAST"],"operstate":"DOWN","addr_info":[]}
]"#;

    #[test]
    fn ip_addr() -> Result<(), serde_json::Error> {
        let ifaces = parse_ip_addr(IP_ADDR)?;
        assert_eq!(ifaces.len(), 2);
        assert_eq!(ifaces[0].name, "ens18");
        assert!(ifaces[0].up);
        assert_eq!(ifaces[0].addresses, ["192.168.1.20/24", "fd00::5/64"]);
        assert!(!ifaces[1].up);
        let net = NetInfo {
            interfaces: ifaces,
            ..NetInfo::default()
        };
        assert_eq!(net.addresses(), ["192.168.1.20", "fd00::5"]);
        Ok(())
    }

    #[test]
    fn routes_and_dns() -> Result<(), serde_json::Error> {
        let json = r#"[{"dst":"192.168.1.0/24","dev":"ens18"},{"dst":"default","gateway":"192.168.1.1","dev":"ens18"}]"#;
        assert_eq!(parse_default_route(json)?, Some("192.168.1.1".into()));
        assert_eq!(parse_default_route("[]")?, None);
        assert_eq!(
            parse_resolv_conf("# x\nnameserver 1.1.1.1\nnameserver  9.9.9.9\nsearch lan\n"),
            ["1.1.1.1", "9.9.9.9"]
        );
        Ok(())
    }

    const LSBLK: &str = r#"{"blockdevices":[
 {"name":"sr0","path":"/dev/sr0","size":1073741824,"model":"QEMU DVD-ROM","type":"rom","ro":false,"rm":true,"mountpoints":["/iso"],"fstype":"iso9660","label":"neurox"},
 {"name":"sda","path":"/dev/sda","size":8589934592,"model":"small","type":"disk","ro":false,"rm":false,"mountpoints":[null],"fstype":null,"label":null},
 {"name":"sdb","path":"/dev/sdb","size":107374182400,"model":"QEMU HARDDISK   ","type":"disk","ro":false,"rm":false,"mountpoints":[null],"fstype":null,"label":null,
  "children":[
   {"name":"sdb1","path":"/dev/sdb1","size":104857600,"model":null,"type":"part","ro":false,"rm":false,"mountpoints":[null],"fstype":"vfat","label":"SYSTEM"},
   {"name":"sdb2","path":"/dev/sdb2","size":50000000000,"model":null,"type":"part","ro":false,"rm":false,"mountpoints":[null],"fstype":"ntfs","label":"Windows"},
   {"name":"sdb3","path":"/dev/sdb3","size":50000000000,"model":null,"type":"part","ro":false,"rm":false,"mountpoints":[null],"fstype":"ext4","label":null}]},
 {"name":"sdc","path":"/dev/sdc","size":64000000000,"model":"USB","type":"disk","ro":false,"rm":true,"mountpoints":[null],"fstype":null,"label":null,
  "children":[{"name":"sdc1","path":"/dev/sdc1","size":64000000000,"model":null,"type":"part","ro":false,"rm":true,"mountpoints":["/run/media"],"fstype":"vfat","label":"STICK"}]}
]}"#;

    #[test]
    fn disks_with_detected_systems() -> Result<(), serde_json::Error> {
        let disks = parse_disks(LSBLK)?;
        let paths: Vec<_> = disks.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, ["/dev/sda", "/dev/sdb", "/dev/sdc"]);
        assert_eq!(disks[1].model, "QEMU HARDDISK");
        assert_eq!(disks[1].partitions.len(), 3);
        assert_eq!(disks[1].detected, [Detected::Windows, Detected::Linux]);
        assert!(disks[2].in_use);
        // sda is too small, sdc is in use.
        assert_eq!(default_disk(&disks), Some(1));
        assert_eq!(default_disk(&disks[..1]), Some(0));
        assert_eq!(default_disk(&disks[2..]), None);
        Ok(())
    }

    #[test]
    fn lsblk_columns_extend_the_provision_ones() {
        let args = lsblk_args();
        assert!(args
            .last()
            .is_some_and(|c| c.ends_with("MOUNTPOINTS,FSTYPE,LABEL")));
    }
}
