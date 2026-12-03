//! Everything the screens do to the machine, behind one trait so the
//! state machine can be tested with a fake. [`Live`] is the real one: it
//! calls the install engine (`neurox_provision::install`) and a few
//! commands (`curl`, `lsblk`, `mount`).

use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::Command;

use neurox_provision::install::{self, InstallError, InstallPlan, RemoteSession, Reporter};
use neurox_provision::keys;
use serde::Deserialize;

use crate::sysinfo::{self, SystemInfo};

/// The installation log: every engine log line, also what `Alt+F3` and
/// "save the log to a USB stick" use.
pub const LOG_FILE: &str = "/tmp/neurox-install.log";
/// Where the ISO records the system closure to install (as `neurox-install`).
pub const SYSTEM_FILE: &str = "/etc/neurox/install-system";

/// A FAT file system on a removable device, for saving the log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LogDevice {
    pub path: String,
    pub label: Option<String>,
    pub size: u64,
}

/// The machine as the installer sees it.
pub trait Platform: Send + Sync {
    fn system_info(&self) -> SystemInfo;
    /// `Area/City` names, sorted.
    fn time_zones(&self) -> Vec<String>;
    /// Public keys of `https://github.com/<id>.keys`.
    fn github_keys(&self, id: &str) -> Result<Vec<String>, String>;
    fn enable_remote_session(&self) -> Result<RemoteSession, String>;
    /// System closure shipped on the medium.
    fn default_system(&self) -> PathBuf;
    fn validate(&self, plan: &InstallPlan) -> Result<(), String>;
    /// Runs on a worker thread.
    fn install(&self, plan: &InstallPlan, report: &mut dyn Reporter) -> Result<(), InstallError>;
    /// Appends a (redacted) line to the installation log.
    fn log_line(&self, line: &str);
    /// Removable FAT file systems, not on `exclude_disk`.
    fn log_devices(&self, exclude_disk: &str) -> Result<Vec<LogDevice>, String>;
    /// Copies the log to `device`; returns the file name written.
    fn save_log(&self, device: &LogDevice) -> Result<String, String>;
    fn reboot_into_installed(&self, plan: &InstallPlan) -> Result<(), String>;
}

/// The running live system.
#[derive(Debug, Default)]
pub struct Live;

/// Curated fallback when `/etc/zoneinfo` cannot be read.
const FALLBACK_ZONES: &[&str] = &[
    "America/Chicago",
    "America/Los_Angeles",
    "America/New_York",
    "America/Sao_Paulo",
    "Asia/Seoul",
    "Asia/Shanghai",
    "Asia/Singapore",
    "Asia/Tokyo",
    "Australia/Sydney",
    "Europe/Berlin",
    "Europe/London",
    "Europe/Paris",
    "UTC",
];

const ZONE_AREAS: &[&str] = &[
    "Africa",
    "America",
    "Antarctica",
    "Arctic",
    "Asia",
    "Atlantic",
    "Australia",
    "Europe",
    "Indian",
    "Pacific",
];

fn walk_zones(dir: &Path, prefix: &str, out: &mut Vec<String>) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let name = entry.file_name().to_string_lossy().into_owned();
        let full = format!("{prefix}/{name}");
        let path = entry.path();
        if path.is_dir() {
            walk_zones(&path, &full, out);
        } else if neurox_core::system_config::valid_timezone(&full) {
            out.push(full);
        }
    }
}

/// Zones under `root` (normally `/etc/zoneinfo`) in the usual areas.
pub fn read_time_zones(root: &Path) -> Vec<String> {
    let mut zones = Vec::new();
    for area in ZONE_AREAS {
        walk_zones(&root.join(area), area, &mut zones);
    }
    if root.join("UTC").exists() {
        zones.push("UTC".to_owned());
    }
    zones.sort();
    zones.dedup();
    zones
}

#[derive(Debug, Deserialize)]
struct UsbList {
    blockdevices: Vec<UsbEntry>,
}

#[derive(Debug, Deserialize)]
struct UsbEntry {
    path: String,
    #[serde(default)]
    fstype: Option<String>,
    #[serde(default)]
    label: Option<String>,
    #[serde(default)]
    size: u64,
    #[serde(default)]
    rm: bool,
    #[serde(default)]
    hotplug: bool,
    #[serde(default)]
    tran: Option<String>,
    #[serde(default)]
    children: Vec<UsbEntry>,
}

pub const USB_LSBLK_ARGS: &[&str] = &[
    "--json",
    "--bytes",
    "--output",
    "PATH,FSTYPE,LABEL,SIZE,RM,HOTPLUG,TRAN",
];

/// FAT file systems on removable disks in `lsblk` JSON, not on `exclude`.
pub fn parse_log_devices(json: &str, exclude: &str) -> Result<Vec<LogDevice>, serde_json::Error> {
    fn visit(e: &UsbEntry, removable: bool, exclude: &str, out: &mut Vec<LogDevice>) {
        if !exclude.is_empty() && e.path == exclude {
            return;
        }
        let removable = removable || e.rm || e.hotplug || e.tran.as_deref() == Some("usb");
        if removable && e.fstype.as_deref() == Some("vfat") {
            out.push(LogDevice {
                path: e.path.clone(),
                label: e.label.clone(),
                size: e.size,
            });
        }
        for c in &e.children {
            visit(c, removable, exclude, out);
        }
    }
    let list: UsbList = serde_json::from_str(json)?;
    let mut out = Vec::new();
    for e in &list.blockdevices {
        visit(e, false, exclude, &mut out);
    }
    Ok(out)
}

fn command(program: &str, args: &[&str]) -> Result<String, String> {
    let out = Command::new(program)
        .args(args)
        .output()
        .map_err(|e| format!("{program}: {e}"))?;
    if out.status.success() {
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    } else {
        Err(format!(
            "{program}: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

impl Platform for Live {
    fn system_info(&self) -> SystemInfo {
        sysinfo::gather()
    }

    fn time_zones(&self) -> Vec<String> {
        let zones = read_time_zones(Path::new("/etc/zoneinfo"));
        if zones.is_empty() {
            FALLBACK_ZONES.iter().map(|z| (*z).to_owned()).collect()
        } else {
            zones
        }
    }

    fn github_keys(&self, id: &str) -> Result<Vec<String>, String> {
        if !neurox_core::system_config::valid_github_id(id) {
            return Err(format!("{id:?} is not a GitHub user name"));
        }
        let url = format!("https://github.com/{id}.keys");
        let text = command(
            "curl",
            &[
                "--fail",
                "--silent",
                "--show-error",
                "--location",
                "--max-time",
                "15",
                "--proto",
                "=https",
                &url,
            ],
        )?;
        Ok(keys::parse_github_keys(&text))
    }

    fn enable_remote_session(&self) -> Result<RemoteSession, String> {
        install::enable_remote_session().map_err(|e| e.to_string())
    }

    fn default_system(&self) -> PathBuf {
        std::fs::read_to_string(SYSTEM_FILE)
            .map(|s| PathBuf::from(s.trim()))
            .unwrap_or_default()
    }

    fn validate(&self, plan: &InstallPlan) -> Result<(), String> {
        install::validate(plan).map_err(|e| e.to_string())
    }

    fn install(&self, plan: &InstallPlan, report: &mut dyn Reporter) -> Result<(), InstallError> {
        install::install(plan, report)
    }

    fn log_line(&self, line: &str) {
        let file = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(LOG_FILE);
        if let Ok(mut file) = file {
            let _ = writeln!(file, "{line}");
        }
    }

    fn log_devices(&self, exclude_disk: &str) -> Result<Vec<LogDevice>, String> {
        let json = command("lsblk", USB_LSBLK_ARGS)?;
        parse_log_devices(&json, exclude_disk).map_err(|e| e.to_string())
    }

    fn save_log(&self, device: &LogDevice) -> Result<String, String> {
        let dir = Path::new("/run/neurox-installer/usb");
        std::fs::create_dir_all(dir).map_err(|e| e.to_string())?;
        let dir_str = dir.to_string_lossy();
        command("mount", &["-t", "vfat", &device.path, &dir_str])?;
        let secs = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let name = format!("neurox-install-{secs}.log");
        let copied =
            std::fs::copy(LOG_FILE, dir.join(&name)).map_err(|e| format!("{LOG_FILE}: {e}"));
        let _ = command("sync", &[]);
        let unmounted = command("umount", &[&dir_str]);
        copied?;
        unmounted?;
        Ok(name)
    }

    fn reboot_into_installed(&self, plan: &InstallPlan) -> Result<(), String> {
        install::reboot_into_installed(plan).map_err(|e| e.to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn usb_sticks_with_fat() -> Result<(), serde_json::Error> {
        let json = r#"{"blockdevices":[
 {"path":"/dev/sda","fstype":null,"label":null,"size":100,"rm":false,"hotplug":false,"tran":"sata",
  "children":[{"path":"/dev/sda1","fstype":"vfat","label":"BOOT","size":10,"rm":false,"hotplug":false,"tran":null}]},
 {"path":"/dev/sdb","fstype":null,"label":null,"size":100,"rm":true,"hotplug":true,"tran":"usb",
  "children":[{"path":"/dev/sdb1","fstype":"vfat","label":"STICK","size":90,"rm":true,"hotplug":true,"tran":null}]},
 {"path":"/dev/sdc","fstype":"vfat","label":null,"size":100,"rm":false,"hotplug":false,"tran":"usb"},
 {"path":"/dev/sr0","fstype":"iso9660","label":"neurox","size":100,"rm":true,"hotplug":false,"tran":"sata"}
]}"#;
        let found = parse_log_devices(json, "/dev/sda")?;
        let paths: Vec<_> = found.iter().map(|d| d.path.as_str()).collect();
        assert_eq!(paths, ["/dev/sdb1", "/dev/sdc"]);
        assert_eq!(found[0].label.as_deref(), Some("STICK"));
        // The installation target is never offered, even when removable.
        let found = parse_log_devices(json, "/dev/sdb")?;
        assert_eq!(found.len(), 1);
        Ok(())
    }

    #[test]
    fn zones_from_a_directory() -> std::io::Result<()> {
        let root = std::env::temp_dir().join(format!("neurox-tz-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&root);
        std::fs::create_dir_all(root.join("Asia"))?;
        std::fs::create_dir_all(root.join("America/Argentina"))?;
        std::fs::create_dir_all(root.join("posix/Asia"))?;
        for f in [
            "Asia/Seoul",
            "America/Argentina/Salta",
            "posix/Asia/Seoul",
            "UTC",
            "zone.tab",
        ] {
            std::fs::write(root.join(f), b"TZif")?;
        }
        let zones = read_time_zones(&root);
        std::fs::remove_dir_all(&root)?;
        assert_eq!(zones, ["America/Argentina/Salta", "Asia/Seoul", "UTC"]);
        Ok(())
    }
}
