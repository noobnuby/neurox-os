//! Pieces of the remote install session and of the final reboot (ADR 0013
//! step C) that can be tested without a machine: the one-time password,
//! the live system's addresses, the firmware boot entries and the eject
//! hook.

use serde::Deserialize;

/// Alphabet of the one-time password: Crockford's base32 in lower case
/// (no `i`, `l`, `o`, `u`: nothing to confuse on a console font).
const ALPHABET: &[u8; 32] = b"0123456789abcdefghjkmnpqrstvwxyz";

/// Groups and their length: `xxxx-xxxx-xxxx-xxxx`, 80 bits.
pub const PASSWORD_GROUPS: usize = 4;
pub const PASSWORD_GROUP_LEN: usize = 4;

/// Bytes of randomness [`password_from`] uses.
pub const PASSWORD_RANDOM_BYTES: usize = PASSWORD_GROUPS * PASSWORD_GROUP_LEN;

/// The one-time password from `random` bytes (5 bits of each).
pub fn password_from(random: &[u8; PASSWORD_RANDOM_BYTES]) -> String {
    let mut out = String::with_capacity(PASSWORD_RANDOM_BYTES + PASSWORD_GROUPS);
    for (i, byte) in random.iter().enumerate() {
        if i > 0 && i % PASSWORD_GROUP_LEN == 0 {
            out.push('-');
        }
        out.push(char::from(ALPHABET[usize::from(byte & 31)]));
    }
    out
}

/// A fresh random one-time password.
pub fn generate_password() -> Result<String, String> {
    let mut random = [0u8; PASSWORD_RANDOM_BYTES];
    getrandom::fill(&mut random).map_err(|e| format!("no randomness: {e}"))?;
    Ok(password_from(&random))
}

#[derive(Debug, Deserialize)]
struct Link {
    ifname: String,
    #[serde(default)]
    addr_info: Vec<AddrInfo>,
}

#[derive(Debug, Deserialize)]
struct AddrInfo {
    family: String,
    local: Option<String>,
    #[serde(default)]
    scope: String,
    #[serde(default)]
    tentative: bool,
}

/// Global addresses from `ip -j addr`, IPv4 first (what `ssh` is given).
pub fn parse_ip_addresses(json: &str) -> Result<Vec<String>, serde_json::Error> {
    let links: Vec<Link> = serde_json::from_str(json)?;
    let mut v4 = Vec::new();
    let mut v6 = Vec::new();
    for link in links.iter().filter(|l| l.ifname != "lo") {
        for addr in &link.addr_info {
            let Some(local) = &addr.local else { continue };
            if addr.scope != "global" || addr.tentative {
                continue;
            }
            match addr.family.as_str() {
                "inet" => v4.push(local.clone()),
                "inet6" => v6.push(local.clone()),
                _ => {}
            }
        }
    }
    v4.extend(v6);
    Ok(v4)
}

/// The boot entry (`Boot####`) of `efibootmgr -v` output whose device path
/// is on the partition with GPT id `partuuid`.
pub fn find_boot_entry(efibootmgr: &str, partuuid: &str) -> Option<String> {
    let partuuid = partuuid.trim().to_ascii_lowercase();
    if partuuid.is_empty() {
        return None;
    }
    efibootmgr.lines().find_map(|line| {
        let rest = line.strip_prefix("Boot")?;
        let num = rest.get(..4)?;
        if !num.chars().all(|c| c.is_ascii_hexdigit()) {
            return None;
        }
        // `Boot0003*` (active) or `Boot0003 ` (inactive).
        if !matches!(rest.chars().nth(4), Some('*' | ' ')) {
            return None;
        }
        line.to_ascii_lowercase()
            .contains(&format!("gpt,{partuuid}"))
            .then(|| num.to_owned())
    })
}

/// The device mounted at `mountpoint` in `/proc/mounts` text.
pub fn mount_source(proc_mounts: &str, mountpoint: &str) -> Option<String> {
    proc_mounts.lines().find_map(|line| {
        let mut fields = line.split_whitespace();
        let source = fields.next()?;
        (fields.next()? == mountpoint).then(|| source.to_owned())
    })
}

/// Where systemd runs programs just before the final `reboot()`, after file
/// systems are unmounted (systemd-shutdown(8)).
pub const SHUTDOWN_HOOK_DIR: &str = "/run/systemd/system-shutdown";
pub const EJECT_HOOK: &str = "neurox-eject";

/// A system-shutdown hook that ejects `device` at the very last moment of
/// a reboot: the live system runs from the medium until then, so ejecting
/// it earlier floods the console with SQUASHFS errors (ADR 0013 "Why").
/// `--no-unmount` because the medium is still mounted under the root; the
/// SCSI method also unlocks the drive door the mount holds.
pub fn eject_hook_script(eject: &str, device: &str) -> String {
    format!(
        "#!/bin/sh\n\
         # Written by the Neurox installer: eject the installation medium\n\
         # at the end of the reboot into the installed system (ADR 0013).\n\
         [ \"$1\" = reboot ] || exit 0\n\
         if {eject} --no-unmount {device} 2>/dev/null || {eject} --no-unmount --scsi {device}; then\n\
         \techo \"neurox: ejected {device}\"\n\
         fi\n\
         exit 0\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn password_format() {
        let pw = password_from(&[0; PASSWORD_RANDOM_BYTES]);
        assert_eq!(pw, "0000-0000-0000-0000");
        let bytes: [u8; PASSWORD_RANDOM_BYTES] =
            std::array::from_fn(|i| (i as u8).wrapping_mul(37));
        let pw = password_from(&bytes);
        assert_eq!(pw.len(), 19);
        let groups: Vec<&str> = pw.split('-').collect();
        assert_eq!(groups.len(), 4);
        assert!(groups.iter().all(|g| g.len() == 4));
        assert!(pw
            .chars()
            .all(|c| c == '-' || ALPHABET.contains(&(c as u8))));
        assert!(!pw.contains(['i', 'l', 'o', 'u']));
        // 0xff & 31 = 31 → 'z'.
        assert_eq!(
            password_from(&[0xff; PASSWORD_RANDOM_BYTES]),
            "zzzz-zzzz-zzzz-zzzz"
        );
    }

    #[test]
    fn generated_passwords_differ() -> Result<(), String> {
        let a = generate_password()?;
        let b = generate_password()?;
        assert_ne!(a, b);
        assert_eq!(a.len(), 19);
        Ok(())
    }

    const IP_ADDR: &str = r#"[
      {"ifindex":1,"ifname":"lo","flags":["LOOPBACK","UP"],"addr_info":[
        {"family":"inet","local":"127.0.0.1","prefixlen":8,"scope":"host"},
        {"family":"inet6","local":"::1","prefixlen":128,"scope":"host"}]},
      {"ifindex":2,"ifname":"ens18","flags":["UP"],"addr_info":[
        {"family":"inet6","local":"2001:db8::5","prefixlen":64,"scope":"global","dynamic":true},
        {"family":"inet","local":"192.168.1.20","prefixlen":24,"broadcast":"192.168.1.255","scope":"global","dynamic":true},
        {"family":"inet6","local":"fe80::1","prefixlen":64,"scope":"link"},
        {"family":"inet6","local":"2001:db8::6","prefixlen":64,"scope":"global","tentative":true}]},
      {"ifindex":3,"ifname":"ens19","flags":["NO-CARRIER"],"addr_info":[]}
    ]"#;

    #[test]
    fn addresses_from_ip_json() -> Result<(), serde_json::Error> {
        assert_eq!(
            parse_ip_addresses(IP_ADDR)?,
            ["192.168.1.20", "2001:db8::5"]
        );
        assert!(parse_ip_addresses("[]")?.is_empty());
        assert!(parse_ip_addresses("not json").is_err());
        Ok(())
    }

    #[test]
    fn boot_entry_of_the_installed_esp() {
        // efibootmgr 18 (paths shown by default) and 17 with -v.
        let v18 = "BootCurrent: 0001\nTimeout: 0 seconds\nBootOrder: 0003,0001,0000\n\
            Boot0000* UiApp\tFvVol(7cb8bdc9-f8eb-4f34-aaea-3ee4af6516a1)/FvFile(462caa21-7614-4503-836e-8ab6f4662331)\n\
            Boot0001* UEFI QEMU DVD-ROM QM00003 \tPciRoot(0x0)/Pci(0x1,0x1)/Ata(Secondary,Master,0x0){auto_created_boot_option}\n\
            Boot0002* UEFI QEMU HARDDISK\tPciRoot(0x0)/Pci(0x3,0x0)/Scsi(0x0,0x0){auto_created_boot_option}\n\
            Boot0003* Linux Boot Manager\tHD(2,GPT,2d2f2fd5-4ae4-4b5e-8b4e-0d0b2a3a6f3e,0x1000,0x100000)/File(\\EFI\\systemd\\systemd-bootx64.efi)\n";
        assert_eq!(
            find_boot_entry(v18, "2D2F2FD5-4AE4-4B5E-8B4E-0D0B2A3A6F3E\n").as_deref(),
            Some("0003")
        );
        let v17 = "BootCurrent: 0001\nBootOrder: 000A,0001\n\
            Boot000A  Linux Boot Manager\tHD(2,GPT,2d2f2fd5-4ae4-4b5e-8b4e-0d0b2a3a6f3e,0x1000,0x100000)/File(\\EFI\\systemd\\systemd-bootx64.efi)\n";
        assert_eq!(
            find_boot_entry(v17, "2d2f2fd5-4ae4-4b5e-8b4e-0d0b2a3a6f3e").as_deref(),
            Some("000A")
        );
        assert_eq!(
            find_boot_entry(v18, "11111111-2222-3333-4444-555555555555"),
            None
        );
        assert_eq!(find_boot_entry(v18, ""), None);
        assert_eq!(find_boot_entry("BootOrder: 0003\n", "2d2f2fd5"), None);
    }

    #[test]
    fn medium_from_proc_mounts() {
        let mounts = "/dev/root / ext4 rw 0 0\n/dev/sr0 /iso iso9660 ro,relatime 0 0\n\
                      /iso/nix-store.squashfs /nix/.ro-store squashfs ro 0 0\n";
        assert_eq!(mount_source(mounts, "/iso").as_deref(), Some("/dev/sr0"));
        assert_eq!(mount_source(mounts, "/isox"), None);
    }

    #[test]
    fn eject_hook_runs_only_on_reboot() {
        let script = eject_hook_script("/nix/store/x-util-linux/bin/eject", "/dev/sr0");
        assert!(script.starts_with("#!/bin/sh\n"));
        assert!(script.contains("[ \"$1\" = reboot ] || exit 0\n"));
        assert!(script.contains("/nix/store/x-util-linux/bin/eject --no-unmount --scsi /dev/sr0"));
        assert!(script.contains("echo \"neurox: ejected /dev/sr0\""));
    }
}
