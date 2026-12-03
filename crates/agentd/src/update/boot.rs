//! systemd-boot entries, NixOS generations and root snapshots: parsing and
//! selection, no side effects.

use std::path::{Path, PathBuf};

use serde::Deserialize;

/// Vendor GUID of the systemd-boot EFI variables (`LoaderEntry*`).
pub const LOADER_GUID: &str = "4a67b082-0a4c-41cf-b6c7-440b29bb8c4f";

/// One entry of `bootctl list --json=short`.
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
pub struct BootEntry {
    pub id: String,
    #[serde(default, rename = "isDefault")]
    pub is_default: bool,
    #[serde(default, rename = "isSelected")]
    pub is_selected: bool,
}

/// Parses `bootctl list --json=short` (a JSON array of entries).
pub fn parse_entries(json: &str) -> Result<Vec<BootEntry>, serde_json::Error> {
    let json = json.trim();
    if json.is_empty() {
        return Ok(Vec::new());
    }
    serde_json::from_str(json)
}

/// The NixOS system generation (and specialisation) of a boot entry id such
/// as `nixos-generation-12.conf` or
/// `nixos-generation-12-specialisation-gpu.conf`. A boot-counting suffix
/// (`+3`, `+2-1`) is ignored. Entries of other profiles and other loaders
/// give `None`.
pub fn entry_generation(id: &str) -> Option<(u64, Option<&str>)> {
    let id = id.strip_suffix(".conf").unwrap_or(id);
    let id = match id.rfind('+') {
        Some(i)
            if i + 1 < id.len() && id[i + 1..].bytes().all(|b| b.is_ascii_digit() || b == b'-') =>
        {
            &id[..i]
        }
        _ => id,
    };
    let rest = id.strip_prefix("nixos-generation-")?;
    let (number, specialisation) = match rest.split_once("-specialisation-") {
        Some((n, s)) if !s.is_empty() => (n, Some(s)),
        Some(_) => return None,
        None => (rest, None),
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((number.parse().ok()?, specialisation))
}

/// The boot entry of `generation`: `prefer` (the booted entry, which may be
/// a specialisation) if it belongs to that generation, else the plain one.
pub fn entry_for_generation(
    entries: &[BootEntry],
    generation: u64,
    prefer: Option<&str>,
) -> Option<String> {
    if let Some(prefer) = prefer {
        if entries.iter().any(|e| e.id == prefer)
            && entry_generation(prefer).map(|(g, _)| g) == Some(generation)
        {
            return Some(prefer.to_owned());
        }
    }
    entries
        .iter()
        .find(|e| entry_generation(&e.id) == Some((generation, None)))
        .map(|e| e.id.clone())
}

/// The entry systemd-boot booted, from the `LoaderEntrySelected` variable if
/// it was read, else from `bootctl list`.
pub fn selected_entry(entries: &[BootEntry], efi_var: Option<String>) -> Option<String> {
    efi_var
        .filter(|s| !s.is_empty())
        .or_else(|| entries.iter().find(|e| e.is_selected).map(|e| e.id.clone()))
}

/// Decodes an EFI string variable as read from efivarfs: four bytes of
/// attributes, then NUL-terminated UTF-16LE.
pub fn parse_efi_string(bytes: &[u8]) -> Option<String> {
    let data = bytes.get(4..)?;
    let units: Vec<u16> = data
        .chunks_exact(2)
        .map(|c| u16::from_le_bytes([c[0], c[1]]))
        .take_while(|&u| u != 0)
        .collect();
    let s = String::from_utf16(&units).ok()?;
    (!s.is_empty()).then_some(s)
}

/// Path of a systemd-boot variable in efivarfs.
pub fn loader_var(efivars: &Path, name: &str) -> PathBuf {
    efivars.join(format!("{name}-{LOADER_GUID}"))
}

// -------------------------------------------------------- generations

/// A generation of the system profile.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Generation {
    pub number: u64,
    /// The system (store path) it points to.
    pub system: PathBuf,
}

/// Generations of `profile` (`<profile>-<N>-link` next to it), oldest first.
pub fn list_generations(profile: &Path) -> std::io::Result<Vec<Generation>> {
    let (Some(dir), Some(name)) = (profile.parent(), profile.file_name()) else {
        return Ok(Vec::new());
    };
    let prefix = format!("{}-", name.to_string_lossy());
    let mut out = Vec::new();
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(out),
        Err(e) => return Err(e),
    };
    for entry in entries {
        let entry = entry?;
        let file = entry.file_name();
        let file = file.to_string_lossy();
        let Some(number) = file
            .strip_prefix(&prefix)
            .and_then(|s| s.strip_suffix("-link"))
            .filter(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
            .and_then(|n| n.parse::<u64>().ok())
        else {
            continue;
        };
        let Ok(target) = std::fs::read_link(entry.path()) else {
            continue;
        };
        out.push(Generation {
            number,
            system: dir.join(target),
        });
    }
    out.sort_by_key(|g| g.number);
    Ok(out)
}

/// The generation that points to `system` (the newest if several do).
pub fn generation_of(generations: &[Generation], system: &Path) -> Option<u64> {
    generations
        .iter()
        .filter(|g| g.system == system)
        .map(|g| g.number)
        .max()
}

/// The newest generation older than `current`.
pub fn previous_generation(generations: &[Generation], current: u64) -> Option<u64> {
    generations
        .iter()
        .map(|g| g.number)
        .filter(|&n| n < current)
        .max()
}

// ---------------------------------------------------------- snapshots

/// Name of a root snapshot taken while `generation` was running.
pub fn snapshot_name(generation: u64, ts: i64) -> String {
    format!("system-{generation}-{ts}")
}

/// `(generation, time)` of a snapshot name.
pub fn parse_snapshot_name(name: &str) -> Option<(u64, i64)> {
    let (generation, ts) = name.strip_prefix("system-")?.split_once('-')?;
    Some((generation.parse().ok()?, ts.parse().ok()?))
}

/// Snapshots to delete so that the newest `keep` remain. Other names are
/// never touched.
pub fn snapshots_to_delete(names: &[String], keep: usize) -> Vec<String> {
    let mut ours: Vec<(i64, u64, &String)> = names
        .iter()
        .filter_map(|n| parse_snapshot_name(n).map(|(g, ts)| (ts, g, n)))
        .collect();
    ours.sort_by(|a, b| b.cmp(a));
    ours.into_iter()
        .skip(keep)
        .map(|(_, _, n)| n.clone())
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// Shape of `bootctl list --json=short` (systemd 25x), trimmed.
    const LIST: &str = r#"[
      {"type":"type1","source":"esp","id":"nixos-generation-1.conf","path":"/boot/loader/entries/nixos-generation-1.conf","root":"/boot","title":"NixOS","showTitle":"NixOS (Generation 1 NixOS Xantusia 26.05, Linux Kernel 6.12.60, Built on 2026-12-01)","sortKey":"nixos","version":"Generation 1","options":"init=/nix/store/a-nixos-system/init loglevel=4","linux":"/boot//EFI/nixos/k.efi","initrd":["/boot//EFI/nixos/i.efi"],"isReported":true,"isDefault":false,"isSelected":true,"addons":[],"cmdline":"init=..."},
      {"type":"type1","source":"esp","id":"nixos-generation-2.conf","isReported":true,"isDefault":true,"isSelected":false},
      {"type":"type1","source":"esp","id":"nixos-generation-2-specialisation-gpu.conf","isReported":true,"isDefault":false,"isSelected":false},
      {"type":"loader","source":"esp","id":"auto-reboot-to-firmware-setup","title":"Reboot Into Firmware Interface","isReported":true,"isDefault":false,"isSelected":false}
    ]"#;

    #[test]
    fn parses_bootctl_list() -> TestResult {
        let entries = parse_entries(LIST)?;
        assert_eq!(entries.len(), 4);
        assert!(entries[0].is_selected && !entries[0].is_default);
        assert!(entries[1].is_default);
        // Older bootctl without the flags.
        let entries = parse_entries(r#"[{"id":"nixos-generation-7.conf"}]"#)?;
        assert!(!entries[0].is_default && !entries[0].is_selected);
        assert!(parse_entries("")?.is_empty());
        assert!(parse_entries("{").is_err());
        Ok(())
    }

    #[test]
    fn entry_ids_map_to_generations() {
        assert_eq!(entry_generation("nixos-generation-1.conf"), Some((1, None)));
        assert_eq!(entry_generation("nixos-generation-42"), Some((42, None)));
        assert_eq!(
            entry_generation("nixos-generation-2-specialisation-gpu.conf"),
            Some((2, Some("gpu")))
        );
        assert_eq!(
            entry_generation("nixos-generation-3+2-1.conf"),
            Some((3, None))
        );
        assert_eq!(
            entry_generation("nixos-generation-3+3.conf"),
            Some((3, None))
        );
        assert_eq!(entry_generation("nixos-other-generation-3.conf"), None);
        assert_eq!(entry_generation("auto-reboot-to-firmware-setup"), None);
        assert_eq!(entry_generation("nixos-generation-.conf"), None);
        assert_eq!(entry_generation("nixos-generation-x1.conf"), None);
        assert_eq!(
            entry_generation("nixos-generation-2-specialisation-.conf"),
            None
        );
    }

    #[test]
    fn picks_entries_for_generations() -> TestResult {
        let entries = parse_entries(LIST)?;
        assert_eq!(
            entry_for_generation(&entries, 2, None).as_deref(),
            Some("nixos-generation-2.conf")
        );
        // The booted specialisation is kept.
        assert_eq!(
            entry_for_generation(
                &entries,
                2,
                Some("nixos-generation-2-specialisation-gpu.conf")
            )
            .as_deref(),
            Some("nixos-generation-2-specialisation-gpu.conf")
        );
        // A preferred entry of another generation is not.
        assert_eq!(
            entry_for_generation(&entries, 2, Some("nixos-generation-1.conf")).as_deref(),
            Some("nixos-generation-2.conf")
        );
        assert_eq!(entry_for_generation(&entries, 9, None), None);
        assert_eq!(
            selected_entry(&entries, None).as_deref(),
            Some("nixos-generation-1.conf")
        );
        assert_eq!(
            selected_entry(&entries, Some("nixos-generation-2.conf".into())).as_deref(),
            Some("nixos-generation-2.conf")
        );
        Ok(())
    }

    #[test]
    fn decodes_efi_strings() {
        let mut bytes = vec![7, 0, 0, 0];
        for u in "nixos-generation-3.conf".encode_utf16().chain([0]) {
            bytes.extend_from_slice(&u.to_le_bytes());
        }
        assert_eq!(
            parse_efi_string(&bytes).as_deref(),
            Some("nixos-generation-3.conf")
        );
        assert_eq!(parse_efi_string(&[7, 0, 0]), None);
        assert_eq!(parse_efi_string(&[7, 0, 0, 0, 0, 0]), None);
    }

    #[test]
    fn lists_generations() -> TestResult {
        let dir = tempfile::tempdir()?;
        let profiles = dir.path();
        for (n, target) in [
            (1, "/nix/store/a-sys"),
            (2, "/nix/store/b-sys"),
            (10, "/nix/store/a-sys"),
        ] {
            std::os::unix::fs::symlink(target, profiles.join(format!("system-{n}-link")))?;
        }
        std::os::unix::fs::symlink("system-10-link", profiles.join("system"))?;
        std::os::unix::fs::symlink("/x", profiles.join("system-x-link"))?;
        std::os::unix::fs::symlink("/x", profiles.join("other-3-link"))?;
        let gens = list_generations(&profiles.join("system"))?;
        assert_eq!(
            gens.iter().map(|g| g.number).collect::<Vec<_>>(),
            [1, 2, 10]
        );
        assert_eq!(gens[1].system, Path::new("/nix/store/b-sys"));
        assert_eq!(
            generation_of(&gens, Path::new("/nix/store/a-sys")),
            Some(10)
        );
        assert_eq!(generation_of(&gens, Path::new("/nix/store/c-sys")), None);
        assert_eq!(previous_generation(&gens, 10), Some(2));
        assert_eq!(previous_generation(&gens, 2), Some(1));
        assert_eq!(previous_generation(&gens, 1), None);
        assert!(list_generations(&profiles.join("missing/system"))?.is_empty());
        Ok(())
    }

    #[test]
    fn rotates_snapshots() {
        assert_eq!(snapshot_name(4, 1700), "system-4-1700");
        assert_eq!(parse_snapshot_name("system-4-1700"), Some((4, 1700)));
        assert_eq!(parse_snapshot_name("system-4"), None);
        assert_eq!(parse_snapshot_name("home-4-1700"), None);
        let names: Vec<String> = [
            "system-1-100",
            "system-2-300",
            "keep-me",
            "system-3-200",
            "system-4-400",
            "system-5-500",
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
        assert_eq!(
            snapshots_to_delete(&names, 3),
            ["system-3-200", "system-1-100"]
        );
        assert!(snapshots_to_delete(&names, 5).is_empty());
        assert_eq!(snapshots_to_delete(&names, 0).len(), 5);
    }
}
