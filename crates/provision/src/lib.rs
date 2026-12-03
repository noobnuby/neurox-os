//! Installation and first-boot support for Neurox OS (docs/spec.md §13,
//! docs/decisions/0012 "Installation").
//!
//! The binaries (`neurox-firstboot`, `neurox-install`, `neurox-image`) are
//! front ends; this library holds the install engine (`install`, ADR 0013)
//! that every installer front end uses, autoinstall parsing, user-data
//! parsing, the metadata HTTP client, authorized_keys merging, disk listing
//! and the agentd client.

pub mod agentd;
pub mod autoinstall;
pub mod disks;
pub mod http;
pub mod install;
pub mod keys;
pub mod userdata;

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::Path;

/// Writes `content` to `path` atomically (temporary file, fsync, rename)
/// with `mode`. Returns `false` (and writes nothing) if the file already
/// holds exactly `content`.
pub fn write_if_changed(path: &Path, content: &[u8], mode: u32) -> std::io::Result<bool> {
    if std::fs::read(path).is_ok_and(|old| old == content) {
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(mode))?;
        return Ok(false);
    }
    let dir = path.parent().unwrap_or(Path::new("."));
    std::fs::create_dir_all(dir)?;
    let file_name = path.file_name().and_then(|n| n.to_str()).unwrap_or("file");
    let tmp = dir.join(format!(".{file_name}.{}.tmp", std::process::id()));
    let result = (|| {
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(mode)
            .open(&tmp)?;
        file.set_permissions(std::fs::Permissions::from_mode(mode))?;
        file.write_all(content)?;
        file.sync_all()?;
        std::fs::rename(&tmp, path)
    })();
    if result.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    result.map(|()| true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn write_if_changed_reports_changes() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("sub/file");
        assert!(write_if_changed(&path, b"a", 0o600)?);
        assert!(!write_if_changed(&path, b"a", 0o600)?);
        assert!(write_if_changed(&path, b"b", 0o644)?);
        assert_eq!(std::fs::read(&path)?, b"b");
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o644
        );
        Ok(())
    }
}
