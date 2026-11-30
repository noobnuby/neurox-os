//! Agent credentials, readable only by root (ADR 0004). Encryption at rest
//! arrives with the M3 secret store.

use std::io::Write;
use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use neurox_core::api::Secret;

pub struct SecretStore {
    dir: PathBuf,
}

impl SecretStore {
    pub fn new(secrets_dir: &Path) -> Self {
        Self {
            dir: secrets_dir.join("agents"),
        }
    }

    fn path(&self, agent: &str) -> PathBuf {
        self.dir.join(agent)
    }

    pub fn store(&self, agent: &str, secret: &Secret) -> std::io::Result<()> {
        std::fs::create_dir_all(&self.dir)?;
        std::fs::set_permissions(&self.dir, std::fs::Permissions::from_mode(0o700))?;
        let tmp = self.dir.join(format!(".{agent}.tmp"));
        let _ = std::fs::remove_file(&tmp);
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .open(&tmp)?;
        file.write_all(secret.expose().as_bytes())?;
        file.sync_all()?;
        std::fs::rename(&tmp, self.path(agent))
    }

    pub fn load(&self, agent: &str) -> std::io::Result<Option<Secret>> {
        match std::fs::read_to_string(self.path(agent)) {
            Ok(s) => Ok(Some(Secret::new(s.trim().to_owned()))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e),
        }
    }

    pub fn remove(&self, agent: &str) -> std::io::Result<bool> {
        match std::fs::remove_file(self.path(agent)) {
            Ok(()) => Ok(true),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }

    pub fn exists(&self, agent: &str) -> bool {
        self.path(agent).exists()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn store_load_remove_with_private_mode() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        assert!(store.load("claude")?.is_none());
        store.store("claude", &Secret::new("sk-ant-x"))?;
        assert_eq!(
            store.load("claude")?.as_ref().map(Secret::expose),
            Some("sk-ant-x")
        );
        let mode = std::fs::metadata(dir.path().join("agents/claude"))?
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
        store.store("claude", &Secret::new("sk-ant-y"))?;
        assert_eq!(
            store.load("claude")?.as_ref().map(Secret::expose),
            Some("sk-ant-y")
        );
        assert!(store.remove("claude")?);
        assert!(!store.remove("claude")?);
        Ok(())
    }
}
