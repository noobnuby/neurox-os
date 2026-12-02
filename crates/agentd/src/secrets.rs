//! Encrypted secret store (spec §11 "비밀값", ADR 0007 "Secrets").
//!
//! Layout under the secrets directory (root only):
//!
//! ```text
//! secrets/            0700
//! ├── master.key      0400  32 random bytes
//! ├── agents/<agent>.enc    agent credentials (`agent login`, ADR 0004)
//! └── named/<NAME>.enc      named secrets (`neurox secret set`)
//! ```
//!
//! Each `.enc` file (0600) is `version (1) || nonce (24) || ciphertext+tag`,
//! sealed with XChaCha20-Poly1305. The associated data binds the namespace and
//! name, so a file renamed or copied over another one fails to decrypt instead
//! of yielding the wrong value. Values never appear in errors or logs.
//!
//! M1 stored agent credentials as plaintext `agents/<agent>`; those are
//! re-stored encrypted on first read and the plaintext file is overwritten
//! and removed.

use std::fs::{DirBuilder, File, OpenOptions, Permissions};
use std::io::{self, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

use chacha20poly1305::aead::{Aead, Payload};
use chacha20poly1305::{KeyInit, XChaCha20Poly1305, XNonce};
use neurox_core::api::{Secret, SecretInfo};
use zeroize::Zeroizing;

const KEY_FILE: &str = "master.key";
const KEY_LEN: usize = 32;
const NONCE_LEN: usize = 24;
const TAG_LEN: usize = 16;
const FORMAT_VERSION: u8 = 1;
const EXT: &str = "enc";

type Key = Zeroizing<[u8; KEY_LEN]>;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum Kind {
    Agent,
    Named,
}

impl Kind {
    fn dir(self) -> &'static str {
        match self {
            Kind::Agent => "agents",
            Kind::Named => "named",
        }
    }

    /// Associated data: binds a ciphertext to its namespace and name.
    fn aad(self, name: &str) -> Vec<u8> {
        format!("neurox-secret/v{FORMAT_VERSION}/{}/{name}", self.dir()).into_bytes()
    }
}

pub struct SecretStore {
    root: PathBuf,
}

impl SecretStore {
    pub fn new(secrets_dir: &Path) -> Self {
        Self {
            root: secrets_dir.to_path_buf(),
        }
    }

    // ------------------------------------------------- agent credentials

    pub fn store(&self, agent: &str, secret: &Secret) -> io::Result<()> {
        check_agent(agent)?;
        self.write_enc(Kind::Agent, agent, secret.expose())?;
        self.remove_plaintext(agent)?;
        Ok(())
    }

    pub fn load(&self, agent: &str) -> io::Result<Option<Secret>> {
        check_agent(agent)?;
        self.migrate_agent(agent)?;
        self.read_enc(Kind::Agent, agent)
    }

    pub fn remove(&self, agent: &str) -> io::Result<bool> {
        check_agent(agent)?;
        let enc = remove_if_exists(&self.enc_path(Kind::Agent, agent))?;
        let plain = self.remove_plaintext(agent)?;
        Ok(enc || plain)
    }

    pub fn exists(&self, agent: &str) -> bool {
        valid_agent(agent)
            && (self.enc_path(Kind::Agent, agent).is_file() || self.plaintext_path(agent).is_file())
    }

    /// Moves credentials the installer left in `dir` (`<agent>.key`, owned
    /// by us, mode 0600 or stricter) into the store and removes the files
    /// (ADR 0012). A credential already in the store wins over the file.
    /// Files that are not safe to trust (symlinks, other owners, readable by
    /// others, unknown agents) are left in place with a warning. Returns the
    /// agents imported.
    pub fn import_credentials(
        &self,
        dir: &Path,
        accept: impl Fn(&str) -> bool,
    ) -> io::Result<Vec<String>> {
        use std::os::unix::fs::MetadataExt;
        let entries = match std::fs::read_dir(dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let euid = rustix::process::geteuid().as_raw();
        let mut imported = Vec::new();
        for entry in entries {
            let entry = entry?;
            let path = entry.path();
            let file_name = entry.file_name();
            let Some(agent) = file_name.to_str().and_then(|n| n.strip_suffix(".key")) else {
                continue;
            };
            if !valid_agent(agent) || !accept(agent) {
                tracing::warn!(path = %path.display(), "not importing credential: unknown agent or agent needs no login");
                continue;
            }
            let meta = std::fs::symlink_metadata(&path)?;
            if !meta.is_file() || meta.uid() != euid || meta.mode() & 0o077 != 0 {
                tracing::warn!(
                    path = %path.display(),
                    "not importing credential: must be a regular file owned by agentd's user with mode 0600"
                );
                continue;
            }
            if self.exists(agent) {
                tracing::info!(
                    agent,
                    "a credential is already stored; discarding the imported one"
                );
                shred(&path)?;
                continue;
            }
            let content = Zeroizing::new(std::fs::read(&path)?);
            let value = std::str::from_utf8(&content).map(str::trim).unwrap_or("");
            if value.is_empty() || value.chars().any(char::is_whitespace) {
                tracing::warn!(path = %path.display(), "not importing credential: empty, not UTF-8 or contains whitespace");
                continue;
            }
            self.store(agent, &Secret::new(value))?;
            shred(&path)?;
            tracing::info!(agent, "imported agent credential from the installer");
            imported.push(agent.to_owned());
        }
        // Gone once empty; a refused file keeps it.
        let _ = std::fs::remove_dir(dir);
        Ok(imported)
    }

    // ----------------------------------------------------- named secrets

    /// `[A-Z][A-Z0-9_]{0,63}`.
    pub fn validate_name(name: &str) -> Result<(), String> {
        let mut chars = name.chars();
        let ok = chars.next().is_some_and(|c| c.is_ascii_uppercase())
            && chars.all(|c| c.is_ascii_uppercase() || c.is_ascii_digit() || c == '_')
            && name.len() <= 64;
        if ok {
            Ok(())
        } else {
            Err(format!(
                "invalid secret name {name:?} (use e.g. GITHUB_TOKEN)"
            ))
        }
    }

    pub fn set(&self, name: &str, value: &Secret) -> io::Result<SecretInfo> {
        Self::validate_name(name).map_err(|e| io::Error::new(io::ErrorKind::InvalidInput, e))?;
        let path = self.write_enc(Kind::Named, name, value.expose())?;
        Ok(SecretInfo {
            name: name.to_owned(),
            updated_at: mtime(&std::fs::metadata(path)?),
        })
    }

    pub fn get(&self, name: &str) -> io::Result<Option<Secret>> {
        if Self::validate_name(name).is_err() {
            return Ok(None);
        }
        self.read_enc(Kind::Named, name)
    }

    /// `true` if it existed.
    pub fn delete(&self, name: &str) -> io::Result<bool> {
        if Self::validate_name(name).is_err() {
            return Ok(false);
        }
        remove_if_exists(&self.enc_path(Kind::Named, name))
    }

    /// Names and modification times, sorted by name. Never values.
    pub fn list(&self) -> io::Result<Vec<SecretInfo>> {
        let dir = self.root.join(Kind::Named.dir());
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
            Err(e) => return Err(e),
        };
        let mut out = Vec::new();
        for entry in entries {
            let entry = entry?;
            let file_name = entry.file_name();
            let Some(file_name) = file_name.to_str() else {
                continue;
            };
            let Some(name) = file_name.strip_suffix(".enc") else {
                continue;
            };
            if Self::validate_name(name).is_err() {
                continue;
            }
            let meta = entry.metadata()?;
            if !meta.is_file() {
                continue;
            }
            out.push(SecretInfo {
                name: name.to_owned(),
                updated_at: mtime(&meta),
            });
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    // ---------------------------------------------------------- internals

    fn enc_path(&self, kind: Kind, name: &str) -> PathBuf {
        self.root.join(kind.dir()).join(format!("{name}.{EXT}"))
    }

    /// M1 location of an agent credential (plaintext).
    fn plaintext_path(&self, agent: &str) -> PathBuf {
        self.root.join(Kind::Agent.dir()).join(agent)
    }

    /// Reads the master key, creating it on first use.
    fn key(&self) -> io::Result<Key> {
        let path = self.root.join(KEY_FILE);
        match std::fs::read(&path) {
            Ok(bytes) => key_from_bytes(bytes),
            Err(e) if e.kind() == io::ErrorKind::NotFound => self.create_key(&path),
            Err(e) => Err(e),
        }
    }

    fn create_key(&self, path: &Path) -> io::Result<Key> {
        // A new key cannot open what an old one sealed; refuse rather than
        // silently orphaning existing secrets.
        if self.has_encrypted_files()? {
            return Err(io::Error::new(
                io::ErrorKind::NotFound,
                format!(
                    "{} is missing but encrypted secrets exist in {}; restore the key or remove the secrets",
                    path.display(),
                    self.root.display()
                ),
            ));
        }
        private_dir(&self.root)?;
        let mut key: Key = Zeroizing::new([0u8; KEY_LEN]);
        random(&mut key[..])?;
        // Write a temporary file and hard-link it into place: the key file
        // appears complete or not at all, and a concurrent creator loses.
        let tmp = self.root.join(tmp_name(KEY_FILE)?);
        let result = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o400)
                .open(&tmp)?;
            file.write_all(&key[..])?;
            file.sync_all()?;
            std::fs::hard_link(&tmp, path)
        })();
        let _ = std::fs::remove_file(&tmp);
        match result {
            Ok(()) => {
                sync_dir(&self.root);
                tracing::info!(path = %path.display(), "created secret store master key");
                Ok(key)
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                key_from_bytes(std::fs::read(path)?)
            }
            Err(e) => Err(e),
        }
    }

    fn has_encrypted_files(&self) -> io::Result<bool> {
        for kind in [Kind::Agent, Kind::Named] {
            let entries = match std::fs::read_dir(self.root.join(kind.dir())) {
                Ok(entries) => entries,
                Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
                Err(e) => return Err(e),
            };
            for entry in entries {
                let entry = entry?;
                if entry
                    .file_name()
                    .to_str()
                    .is_some_and(|n| n.ends_with(".enc"))
                {
                    return Ok(true);
                }
            }
        }
        Ok(false)
    }

    /// Seals `value` into `<kind>/<name>.enc` atomically; returns the path.
    fn write_enc(&self, kind: Kind, name: &str, value: &str) -> io::Result<PathBuf> {
        let key = self.key()?;
        private_dir(&self.root)?;
        let dir = self.root.join(kind.dir());
        private_dir(&dir)?;
        let data = seal(&key, &kind.aad(name), value.as_bytes())?;
        let path = self.enc_path(kind, name);
        let tmp = dir.join(tmp_name(name)?);
        let result = (|| -> io::Result<()> {
            let mut file = OpenOptions::new()
                .write(true)
                .create_new(true)
                .mode(0o600)
                .open(&tmp)?;
            file.write_all(&data)?;
            file.sync_all()?;
            std::fs::rename(&tmp, &path)
        })();
        if result.is_err() {
            let _ = std::fs::remove_file(&tmp);
        }
        result?;
        sync_dir(&dir);
        Ok(path)
    }

    fn read_enc(&self, kind: Kind, name: &str) -> io::Result<Option<Secret>> {
        let data = match std::fs::read(self.enc_path(kind, name)) {
            Ok(data) => data,
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
            Err(e) => return Err(e),
        };
        let key = self.key()?;
        let plain = open(&key, &kind.aad(name), &data)
            .map_err(|e| invalid_data(format!("secret {}/{name}: {e}", kind.dir())))?;
        let text = std::str::from_utf8(&plain)
            .map_err(|_| invalid_data(format!("secret {}/{name} is not UTF-8", kind.dir())))?;
        Ok(Some(Secret::new(text)))
    }

    /// Moves an M1 plaintext credential into the encrypted store.
    fn migrate_agent(&self, agent: &str) -> io::Result<()> {
        let plain = self.plaintext_path(agent);
        match std::fs::symlink_metadata(&plain) {
            Ok(meta) if meta.is_file() => {}
            Ok(_) => return Ok(()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e),
        }
        let content = Zeroizing::new(std::fs::read(&plain)?);
        let text = std::str::from_utf8(&content)
            .map_err(|_| invalid_data(format!("plaintext credential of {agent} is not UTF-8")))?
            .trim();
        if !text.is_empty() {
            self.write_enc(Kind::Agent, agent, text)?;
        }
        shred(&plain)?;
        tracing::info!(
            agent,
            "moved plaintext agent credential into the encrypted store"
        );
        Ok(())
    }

    fn remove_plaintext(&self, agent: &str) -> io::Result<bool> {
        let plain = self.plaintext_path(agent);
        match std::fs::symlink_metadata(&plain) {
            Ok(meta) if meta.is_file() => {
                shred(&plain)?;
                Ok(true)
            }
            Ok(_) => Ok(false),
            Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
            Err(e) => Err(e),
        }
    }
}

// --------------------------------------------------------------- crypto

/// Why a ciphertext could not be opened. Carries no secret material.
#[derive(Debug, thiserror::Error)]
enum OpenError {
    #[error("file is too short")]
    TooShort,
    #[error("unsupported format version {0}")]
    Version(u8),
    #[error("cannot be decrypted (wrong master key, or the file was modified or moved)")]
    Auth,
}

fn cipher(key: &Key) -> io::Result<XChaCha20Poly1305> {
    XChaCha20Poly1305::new_from_slice(&key[..])
        .map_err(|_| invalid_data("master key has the wrong length"))
}

fn seal(key: &Key, aad: &[u8], plaintext: &[u8]) -> io::Result<Vec<u8>> {
    let mut nonce = [0u8; NONCE_LEN];
    random(&mut nonce)?;
    let ciphertext = cipher(key)?
        .encrypt(
            XNonce::from_slice(&nonce),
            Payload {
                msg: plaintext,
                aad,
            },
        )
        .map_err(|_| io::Error::other("encryption failed"))?;
    let mut out = Vec::with_capacity(1 + NONCE_LEN + ciphertext.len());
    out.push(FORMAT_VERSION);
    out.extend_from_slice(&nonce);
    out.extend_from_slice(&ciphertext);
    Ok(out)
}

fn open(key: &Key, aad: &[u8], data: &[u8]) -> Result<Zeroizing<Vec<u8>>, OpenError> {
    let Some((&version, rest)) = data.split_first() else {
        return Err(OpenError::TooShort);
    };
    if version != FORMAT_VERSION {
        return Err(OpenError::Version(version));
    }
    if rest.len() < NONCE_LEN + TAG_LEN {
        return Err(OpenError::TooShort);
    }
    let (nonce, ciphertext) = rest.split_at(NONCE_LEN);
    let cipher = cipher(key).map_err(|_| OpenError::Auth)?;
    cipher
        .decrypt(
            XNonce::from_slice(nonce),
            Payload {
                msg: ciphertext,
                aad,
            },
        )
        .map(Zeroizing::new)
        .map_err(|_| OpenError::Auth)
}

fn key_from_bytes(bytes: Vec<u8>) -> io::Result<Key> {
    let bytes = Zeroizing::new(bytes);
    if bytes.len() != KEY_LEN {
        return Err(invalid_data(format!(
            "master key has {} bytes, expected {KEY_LEN}",
            bytes.len()
        )));
    }
    let mut key: Key = Zeroizing::new([0u8; KEY_LEN]);
    key.copy_from_slice(&bytes);
    Ok(key)
}

fn random(buf: &mut [u8]) -> io::Result<()> {
    getrandom::fill(buf).map_err(|e| io::Error::other(format!("no system randomness: {e}")))
}

// ---------------------------------------------------------- filesystem

/// Agent adapter names: `[a-z0-9][a-z0-9_-]{0,63}` (no path separators).
fn valid_agent(agent: &str) -> bool {
    let mut chars = agent.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && agent.len() <= 64
}

fn check_agent(agent: &str) -> io::Result<()> {
    if valid_agent(agent) {
        Ok(())
    } else {
        Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            format!("invalid agent name {agent:?}"),
        ))
    }
}

/// Creates `dir` (parents with default permissions) and makes it 0700.
fn private_dir(dir: &Path) -> io::Result<()> {
    if let Some(parent) = dir.parent() {
        std::fs::create_dir_all(parent)?;
    }
    match DirBuilder::new().mode(0o700).create(dir) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {}
        Err(e) => return Err(e),
    }
    std::fs::set_permissions(dir, Permissions::from_mode(0o700))
}

/// `.<name>.<random>.tmp`: hidden, never matches `*.enc`, unique per write.
fn tmp_name(name: &str) -> io::Result<String> {
    let mut suffix = [0u8; 8];
    random(&mut suffix)?;
    Ok(format!(".{name}.{:016x}.tmp", u64::from_le_bytes(suffix)))
}

fn remove_if_exists(path: &Path) -> io::Result<bool> {
    match std::fs::remove_file(path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(e),
    }
}

/// Best-effort overwrite with zeros, then unlink. (On copy-on-write file
/// systems such as btrfs the old blocks may survive; the unlink is what
/// matters for the running system.)
fn shred(path: &Path) -> io::Result<()> {
    let overwrite = || -> io::Result<()> {
        let len = std::fs::metadata(path)?.len();
        let mut file = OpenOptions::new().write(true).open(path)?;
        let zeros = vec![0u8; usize::try_from(len).unwrap_or(0)];
        file.write_all(&zeros)?;
        file.sync_all()
    };
    if let Err(e) = overwrite() {
        tracing::warn!(path = %path.display(), error = %e, "could not overwrite plaintext secret before removing it");
    }
    std::fs::remove_file(path)
}

fn sync_dir(dir: &Path) {
    if let Err(e) = File::open(dir).and_then(|d| d.sync_all()) {
        tracing::debug!(dir = %dir.display(), error = %e, "fsync of secrets directory failed");
    }
}

fn mtime(meta: &std::fs::Metadata) -> i64 {
    meta.modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .and_then(|d| i64::try_from(d.as_secs()).ok())
        .unwrap_or(0)
}

fn invalid_data(msg: impl Into<String>) -> io::Error {
    io::Error::new(io::ErrorKind::InvalidData, msg.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn mode(path: &Path) -> std::io::Result<u32> {
        Ok(std::fs::metadata(path)?.permissions().mode() & 0o777)
    }

    fn exposed(s: Option<Secret>) -> Option<String> {
        s.map(|s| s.expose().to_owned())
    }

    #[test]
    fn store_load_remove_with_private_mode() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        assert!(store.load("claude")?.is_none());
        assert!(!store.exists("claude"));
        store.store("claude", &Secret::new("sk-ant-x"))?;
        assert!(store.exists("claude"));
        assert_eq!(exposed(store.load("claude")?).as_deref(), Some("sk-ant-x"));
        assert_eq!(mode(&dir.path().join("agents/claude.enc"))?, 0o600);
        store.store("claude", &Secret::new("sk-ant-y"))?;
        assert_eq!(exposed(store.load("claude")?).as_deref(), Some("sk-ant-y"));
        assert!(store.remove("claude")?);
        assert!(!store.remove("claude")?);
        assert!(!store.exists("claude"));
        Ok(())
    }

    fn write_mode(path: &Path, content: &str, mode: u32) -> std::io::Result<()> {
        std::fs::write(path, content)?;
        std::fs::set_permissions(path, Permissions::from_mode(mode))
    }

    #[test]
    fn imports_installer_credentials_and_removes_the_files() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(&dir.path().join("secrets"));
        let import = dir.path().join("import");
        std::fs::create_dir(&import)?;
        write_mode(&import.join("claude.key"), "sk-ant-imported\n", 0o600)?;
        let only_claude = |a: &str| a == "claude";

        assert_eq!(
            store.import_credentials(&import, only_claude)?,
            vec!["claude"]
        );
        assert_eq!(
            exposed(store.load("claude")?).as_deref(),
            Some("sk-ant-imported")
        );
        assert!(!import.join("claude.key").exists());
        assert!(!import.exists(), "empty import directory is removed");
        // Nothing left: a second start imports nothing.
        assert!(store.import_credentials(&import, only_claude)?.is_empty());
        Ok(())
    }

    #[test]
    fn refuses_unsafe_or_unknown_import_files() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(&dir.path().join("secrets"));
        let import = dir.path().join("import");
        std::fs::create_dir(&import)?;
        // Readable by others: may have leaked; left for a human.
        write_mode(&import.join("claude.key"), "sk-ant-x", 0o644)?;
        // Unknown agent.
        write_mode(&import.join("other.key"), "sk-x", 0o600)?;
        // Symlink to a file we may not mean to read.
        write_mode(&dir.path().join("target"), "sk-y", 0o600)?;
        std::os::unix::fs::symlink(dir.path().join("target"), import.join("codex.key"))?;
        // Whitespace inside.
        write_mode(&import.join("gpt.key"), "two words", 0o600)?;

        let accept = |a: &str| a != "other";
        assert!(store.import_credentials(&import, accept)?.is_empty());
        for agent in ["claude", "other", "codex", "gpt"] {
            assert!(!store.exists(agent), "{agent}");
        }
        assert!(import.join("claude.key").exists());
        assert!(import.join("other.key").exists());
        Ok(())
    }

    #[test]
    fn a_stored_credential_wins_over_an_import() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(&dir.path().join("secrets"));
        store.store("claude", &Secret::new("sk-ant-current"))?;
        let import = dir.path().join("import");
        std::fs::create_dir(&import)?;
        write_mode(&import.join("claude.key"), "sk-ant-old", 0o400)?;
        assert!(store.import_credentials(&import, |_| true)?.is_empty());
        assert_eq!(
            exposed(store.load("claude")?).as_deref(),
            Some("sk-ant-current")
        );
        assert!(!import.join("claude.key").exists());
        Ok(())
    }

    #[test]
    fn named_round_trip_and_delete() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        assert!(store.get("GITHUB_TOKEN")?.is_none());
        let info = store.set("GITHUB_TOKEN", &Secret::new("ghp_abc"))?;
        assert_eq!(info.name, "GITHUB_TOKEN");
        assert!(info.updated_at > 0);
        assert_eq!(
            exposed(store.get("GITHUB_TOKEN")?).as_deref(),
            Some("ghp_abc")
        );
        store.set("GITHUB_TOKEN", &Secret::new("ghp_def"))?;
        assert_eq!(
            exposed(store.get("GITHUB_TOKEN")?).as_deref(),
            Some("ghp_def")
        );
        // Agent and named namespaces are separate.
        assert!(store.load("claude")?.is_none());
        assert!(store.delete("GITHUB_TOKEN")?);
        assert!(!store.delete("GITHUB_TOKEN")?);
        assert!(store.get("GITHUB_TOKEN")?.is_none());
        Ok(())
    }

    #[test]
    fn files_are_private_and_hold_no_plaintext() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        store.set("API_KEY", &Secret::new("plain-value-123"))?;
        store.store("claude", &Secret::new("sk-ant-plain"))?;
        assert_eq!(mode(dir.path())?, 0o700);
        assert_eq!(mode(&dir.path().join("master.key"))?, 0o400);
        assert_eq!(std::fs::read(dir.path().join("master.key"))?.len(), KEY_LEN);
        assert_eq!(mode(&dir.path().join("named"))?, 0o700);
        assert_eq!(mode(&dir.path().join("agents"))?, 0o700);
        let named = std::fs::read(dir.path().join("named/API_KEY.enc"))?;
        assert_eq!(mode(&dir.path().join("named/API_KEY.enc"))?, 0o600);
        assert_eq!(named.first(), Some(&FORMAT_VERSION));
        assert!(!named
            .windows(b"plain-value".len())
            .any(|w| w == b"plain-value"));
        let agent = std::fs::read(dir.path().join("agents/claude.enc"))?;
        assert!(!agent.windows(b"sk-ant".len()).any(|w| w == b"sk-ant"));
        // No temporary files are left behind.
        for sub in ["", "named", "agents"] {
            for entry in std::fs::read_dir(dir.path().join(sub))? {
                let name = entry?.file_name();
                assert!(!name.to_string_lossy().ends_with(".tmp"), "{name:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn same_value_encrypts_differently() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        store.set("A", &Secret::new("same"))?;
        let first = std::fs::read(dir.path().join("named/A.enc"))?;
        store.set("A", &Secret::new("same"))?;
        let second = std::fs::read(dir.path().join("named/A.enc"))?;
        assert_ne!(first, second);
        Ok(())
    }

    #[test]
    fn key_is_reused_across_instances() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        SecretStore::new(dir.path()).set("A", &Secret::new("one"))?;
        let key = std::fs::read(dir.path().join("master.key"))?;
        let store = SecretStore::new(dir.path());
        assert_eq!(exposed(store.get("A")?).as_deref(), Some("one"));
        store.set("B", &Secret::new("two"))?;
        assert_eq!(std::fs::read(dir.path().join("master.key"))?, key);
        Ok(())
    }

    #[test]
    fn list_has_names_and_times_only() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        assert!(store.list()?.is_empty());
        store.set("ZED", &Secret::new("value-zed-xyz"))?;
        store.set("ALPHA", &Secret::new("value-alpha-xyz"))?;
        store.store("claude", &Secret::new("sk-ant-agent"))?;
        // Stray files are ignored.
        std::fs::write(dir.path().join("named/.ALPHA.0000.tmp"), b"x")?;
        std::fs::write(dir.path().join("named/notes.txt"), b"x")?;
        let list = store.list()?;
        let names: Vec<_> = list.iter().map(|i| i.name.as_str()).collect();
        assert_eq!(names, ["ALPHA", "ZED"]);
        assert!(list.iter().all(|i| i.updated_at > 0));
        let json = serde_json::to_string(&list)?;
        assert!(!json.contains("xyz"), "{json}");
        assert!(!json.contains("sk-ant"), "{json}");
        Ok(())
    }

    #[test]
    fn wrong_key_is_an_error() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        store.set("TOKEN", &Secret::new("v"))?;
        store.store("claude", &Secret::new("c"))?;
        let key_path = dir.path().join("master.key");
        std::fs::remove_file(&key_path)?;
        std::fs::write(&key_path, [7u8; KEY_LEN])?;
        let err = store.get("TOKEN").err().map(|e| e.kind());
        assert_eq!(err, Some(io::ErrorKind::InvalidData));
        let err = store.load("claude").err().map(|e| e.kind());
        assert_eq!(err, Some(io::ErrorKind::InvalidData));
        Ok(())
    }

    #[test]
    fn missing_key_with_existing_secrets_is_refused() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        store.set("TOKEN", &Secret::new("v"))?;
        std::fs::remove_file(dir.path().join("master.key"))?;
        assert!(store.get("TOKEN").is_err());
        assert!(store.set("OTHER", &Secret::new("w")).is_err());
        assert!(!dir.path().join("master.key").exists());
        Ok(())
    }

    #[test]
    fn bad_key_length_is_an_error() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(dir.path().join("master.key"), [1u8; 16])?;
        let store = SecretStore::new(dir.path());
        assert!(store.set("TOKEN", &Secret::new("v")).is_err());
        Ok(())
    }

    #[test]
    fn tampered_file_is_an_error() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        store.set("TOKEN", &Secret::new("value"))?;
        let path = dir.path().join("named/TOKEN.enc");
        let original = std::fs::read(&path)?;
        // Flip a bit in the ciphertext, the nonce, and the version byte; and truncate.
        for index in [original.len() - 1, 1 + NONCE_LEN, 1, 0] {
            let mut data = original.clone();
            data[index] ^= 0x01;
            std::fs::write(&path, &data)?;
            assert_eq!(
                store.get("TOKEN").err().map(|e| e.kind()),
                Some(io::ErrorKind::InvalidData),
                "byte {index}"
            );
        }
        std::fs::write(&path, &original[..1 + NONCE_LEN])?;
        assert!(store.get("TOKEN").is_err());
        std::fs::write(&path, &original)?;
        assert_eq!(exposed(store.get("TOKEN")?).as_deref(), Some("value"));
        Ok(())
    }

    #[test]
    fn swapped_files_are_an_error() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        store.set("PROD_TOKEN", &Secret::new("prod"))?;
        store.set("TEST_TOKEN", &Secret::new("test"))?;
        store.store("claude", &Secret::new("agent"))?;
        let named = dir.path().join("named");
        std::fs::copy(named.join("TEST_TOKEN.enc"), named.join("PROD_TOKEN.enc"))?;
        assert!(store.get("PROD_TOKEN").is_err());
        // Across namespaces too.
        std::fs::copy(
            dir.path().join("agents/claude.enc"),
            named.join("CLAUDE.enc"),
        )?;
        assert!(store.get("CLAUDE").is_err());
        assert_eq!(exposed(store.get("TEST_TOKEN")?).as_deref(), Some("test"));
        Ok(())
    }

    #[test]
    fn errors_do_not_contain_values() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        store.set("TOKEN", &Secret::new("very-secret-value"))?;
        let path = dir.path().join("named/TOKEN.enc");
        let mut data = std::fs::read(&path)?;
        if let Some(last) = data.last_mut() {
            *last ^= 0xff;
        }
        std::fs::write(&path, &data)?;
        let msg = store
            .get("TOKEN")
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default();
        assert!(msg.contains("TOKEN"), "{msg}");
        assert!(!msg.contains("very-secret"), "{msg}");
        Ok(())
    }

    #[test]
    fn migrates_plaintext_agent_credential() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let agents = dir.path().join("agents");
        std::fs::create_dir_all(&agents)?;
        std::fs::write(agents.join("claude"), "sk-ant-old\n")?;
        let store = SecretStore::new(dir.path());
        assert!(store.exists("claude"));
        assert_eq!(
            exposed(store.load("claude")?).as_deref(),
            Some("sk-ant-old")
        );
        assert!(!agents.join("claude").exists());
        assert!(agents.join("claude.enc").is_file());
        assert_eq!(mode(&agents)?, 0o700);
        // Read again from the encrypted copy.
        assert_eq!(
            exposed(store.load("claude")?).as_deref(),
            Some("sk-ant-old")
        );
        Ok(())
    }

    #[test]
    fn store_and_remove_clear_plaintext_leftovers() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let agents = dir.path().join("agents");
        std::fs::create_dir_all(&agents)?;
        std::fs::write(agents.join("claude"), "sk-ant-old")?;
        let store = SecretStore::new(dir.path());
        store.store("claude", &Secret::new("sk-ant-new"))?;
        assert!(!agents.join("claude").exists());
        assert_eq!(
            exposed(store.load("claude")?).as_deref(),
            Some("sk-ant-new")
        );

        std::fs::write(agents.join("codex"), "old")?;
        assert!(store.remove("codex")?);
        assert!(!agents.join("codex").exists());
        assert!(!store.exists("codex"));
        Ok(())
    }

    #[test]
    fn names_are_validated() -> std::io::Result<()> {
        let longest = "A".repeat(64);
        let too_long = "A".repeat(65);
        for ok in ["A", "GITHUB_TOKEN", "X1_2", longest.as_str()] {
            assert!(SecretStore::validate_name(ok).is_ok(), "{ok}");
        }
        for bad in [
            "",
            "a",
            "github_token",
            "1ABC",
            "_A",
            "A-B",
            "A/B",
            "../A",
            "A.enc",
            too_long.as_str(),
        ] {
            assert!(SecretStore::validate_name(bad).is_err(), "{bad}");
        }
        let dir = tempfile::tempdir()?;
        let store = SecretStore::new(dir.path());
        let err = store
            .set("../ESCAPE", &Secret::new("v"))
            .err()
            .map(|e| e.kind());
        assert_eq!(err, Some(io::ErrorKind::InvalidInput));
        assert!(store.get("../ESCAPE")?.is_none());
        assert!(!store.delete("../ESCAPE")?);

        for bad in ["", "../x", "a/b", "Claude", ".hidden", "-x"] {
            assert!(!valid_agent(bad), "{bad}");
            assert!(store.store(bad, &Secret::new("v")).is_err(), "{bad}");
            assert!(store.load(bad).is_err(), "{bad}");
            assert!(!store.exists(bad), "{bad}");
        }
        for ok in ["claude", "codex", "shell", "claude-code"] {
            assert!(valid_agent(ok), "{ok}");
        }
        assert!(!dir.path().join("x").exists());
        Ok(())
    }
}
