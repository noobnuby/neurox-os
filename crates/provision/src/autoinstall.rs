//! Autoinstall (ADR 0013 "Unattended install"): a second medium makes the
//! ISO install without questions, then reboot.
//!
//! Where the ISO looks (first match):
//! - a file system labelled `NEUROXCFG`, file `autoinstall.toml` at its
//!   root;
//! - a cloud-init NoCloud volume (`cidata` / `CIDATA`) whose `user-data`
//!   starts with the line `#neurox-autoinstall` (other user data there is
//!   for the installed system's first boot and is left alone).
//!
//! The file is a `neurox.toml` plus an `[install]` table:
//!
//! ```toml
//! #neurox-autoinstall
//! [install]
//! disk = "/dev/sda"        # or "auto": the only disk that can be used
//! finish = "reboot"        # "reboot" (default), "poweroff" or "none"
//! credential_file = "claude.key"   # optional, on the same medium
//! agent = "claude"         # whose credential (default: agent.default)
//!
//! [user]
//! ssh_keys = ["ssh-ed25519 AAAA… me@laptop"]
//! ```
//!
//! Secrets stay out of the file (as for every `neurox.toml`); the agent
//! credential is a separate file next to it.

use std::path::Path;

use neurox_core::system_config::{self as sc, SystemConfig};
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const HEADER: &str = "#neurox-autoinstall";
pub const LABEL: &str = "NEUROXCFG";
pub const FILE: &str = "autoinstall.toml";
pub const CIDATA_LABELS: [&str; 2] = ["cidata", "CIDATA"];
pub const CIDATA_FILE: &str = "user-data";
/// Largest autoinstall file or credential file read.
pub const MAX_SIZE: u64 = 256 * 1024;

/// Marker on the installed ESP: the digest of the autoinstall file that
/// installed it. A medium left in the machine does not install again when
/// the ISO boots once more (BIOS machines that boot the medium first).
pub const MARKER: &str = "neurox-autoinstall.sha256";

#[derive(Debug, thiserror::Error, PartialEq, Eq)]
pub enum AutoinstallError {
    #[error("{0}")]
    Invalid(String),
    #[error("{file}: line {line}: {message}")]
    Syntax {
        file: String,
        line: usize,
        message: String,
    },
}

/// What to do after a successful install.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Finish {
    /// Reboot into the installed system (`BootNext`, eject).
    #[default]
    Reboot,
    Poweroff,
    /// Stay in the live system (the console shows the result).
    None,
}

#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct InstallSection {
    /// Whole disk to erase, or `auto`.
    pub disk: String,
    #[serde(default)]
    pub finish: Finish,
    /// Credential file on the same medium (relative path).
    #[serde(default)]
    pub credential_file: Option<String>,
    /// Agent the credential is for (default: `agent.default`, else claude).
    #[serde(default)]
    pub agent: Option<String>,
}

/// A parsed autoinstall file.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Autoinstall {
    pub install: InstallSection,
    pub config: SystemConfig,
    /// SHA-256 of the file as read (hex), for [`MARKER`].
    pub digest: String,
}

impl Autoinstall {
    pub fn wants_auto_disk(&self) -> bool {
        self.install.disk == "auto"
    }

    /// The agent the credential file is for.
    pub fn credential_agent(&self) -> String {
        self.install
            .agent
            .clone()
            .or_else(|| self.config.agent.default.clone())
            .unwrap_or_else(|| "claude".to_owned())
    }
}

/// What a medium holds for us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Found {
    Autoinstall(String),
    /// A NoCloud volume whose user data is not an autoinstall file.
    NotOurs,
}

/// `cidata` user data: autoinstall only with the header line.
pub fn classify_user_data(text: &str) -> Found {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    match text.trim_start().lines().next() {
        Some(first) if first.trim_end() == HEADER => Found::Autoinstall(text.to_owned()),
        _ => Found::NotOurs,
    }
}

/// Parses an autoinstall file (`name` is for messages). Errors name lines
/// but never repeat values (they could be secrets).
pub fn parse(name: &str, text: &str) -> Result<Autoinstall, AutoinstallError> {
    let digest = hex(&Sha256::digest(text.as_bytes()));
    let body = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut doc: toml_edit::DocumentMut =
        body.parse()
            .map_err(|e: toml_edit::TomlError| AutoinstallError::Syntax {
                file: name.to_owned(),
                line: e.span().map_or(1, |s| {
                    body[..s.start.min(body.len())].lines().count().max(1)
                }),
                message: e.message().trim().replace('\n', "; "),
            })?;
    let invalid = |m: String| AutoinstallError::Invalid(format!("{name}: {m}"));
    let install = doc.remove("install").ok_or_else(|| {
        invalid("the [install] table is missing (it needs at least `disk`)".into())
    })?;
    let install = install
        .into_table()
        .map_err(|_| invalid("`install` must be a table".into()))?;
    for (key, value) in install.iter() {
        if value.as_str().is_some_and(sc::looks_like_secret) {
            return Err(invalid(format!(
                "install.{key} looks like a secret; put credentials in `credential_file`"
            )));
        }
    }
    let install: InstallSection = toml::from_str(&install.to_string()).map_err(|e| {
        invalid(format!(
            "[install]: {}",
            e.message().trim().replace('\n', "; ")
        ))
    })?;
    if install.disk != "auto" && !install.disk.starts_with("/dev/") {
        return Err(invalid(
            "install.disk must be a device path like /dev/sda, or \"auto\"".into(),
        ));
    }
    if let Some(file) = &install.credential_file {
        if !relative_file(file) {
            return Err(invalid(
                "install.credential_file must be a relative path on the medium".into(),
            ));
        }
    }
    if let Some(agent) = &install.agent {
        if !sc::valid_agent_name(agent) {
            return Err(invalid(format!("invalid install.agent {agent:?}")));
        }
    }
    let config = SystemConfig::parse(&doc.to_string()).map_err(|e| {
        invalid(format!(
            "{e} (line numbers count without the [install] table)"
        ))
    })?;
    Ok(Autoinstall {
        install,
        config,
        digest,
    })
}

fn relative_file(path: &str) -> bool {
    !path.is_empty()
        && !path.starts_with('/')
        && Path::new(path)
            .components()
            .all(|c| matches!(c, std::path::Component::Normal(_)))
}

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

/// Reads a credential file: one line, no spaces.
pub fn read_credential(path: &Path) -> Result<String, AutoinstallError> {
    let invalid = |m: String| AutoinstallError::Invalid(m);
    let meta = std::fs::metadata(path)
        .map_err(|e| invalid(format!("credential file {}: {e}", path.display())))?;
    if !meta.is_file() || meta.len() > MAX_SIZE {
        return Err(invalid(format!(
            "credential file {} is not a small regular file",
            path.display()
        )));
    }
    let text = std::fs::read_to_string(path)
        .map_err(|e| invalid(format!("credential file {}: {e}", path.display())))?;
    let value = text.trim();
    if value.is_empty() || value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(invalid(format!(
            "credential file {} must hold one value on one line",
            path.display()
        )));
    }
    Ok(value.to_owned())
}

/// The marker's content for `digest`.
pub fn marker_text(digest: &str) -> String {
    format!("{digest}\n")
}

/// The marker on an ESP matches this file.
pub fn marker_matches(marker: &str, digest: &str) -> bool {
    marker.trim() == digest
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKbYQ+GiZ4ULW8oS5UZfZcf0shmKlYBXGsU6SZY3V5r8 me";

    fn file(install: &str) -> String {
        format!(
            "#neurox-autoinstall\n{install}\n[user]\nname = \"alice\"\nssh_keys = [\"{KEY}\"]\n"
        )
    }

    #[test]
    fn parses_install_and_config() -> Result<(), AutoinstallError> {
        let a = parse(
            "autoinstall.toml",
            &file("[install]\ndisk = \"/dev/sda\"\n"),
        )?;
        assert_eq!(a.install.disk, "/dev/sda");
        assert_eq!(a.install.finish, Finish::Reboot);
        assert_eq!(a.config.user.name.as_deref(), Some("alice"));
        assert_eq!(a.config.user.ssh_keys, [KEY]);
        assert_eq!(a.digest.len(), 64);
        assert_eq!(a.credential_agent(), "claude");

        let a = parse(
            "x",
            &file(
                "[install]\ndisk = \"auto\"\nfinish = \"poweroff\"\n\
                 credential_file = \"keys/codex.key\"\nagent = \"codex\"\n",
            ),
        )?;
        assert!(a.wants_auto_disk());
        assert_eq!(a.install.finish, Finish::Poweroff);
        assert_eq!(a.install.credential_file.as_deref(), Some("keys/codex.key"));
        assert_eq!(a.credential_agent(), "codex");
        Ok(())
    }

    #[test]
    fn install_table_may_come_last() -> Result<(), AutoinstallError> {
        let text = format!(
            "[agent]\ndefault = \"codex\"\n[user]\nssh_keys = [\"{KEY}\"]\n\
             [install]\ndisk = \"/dev/vda\"\nfinish = \"none\"\n"
        );
        let a = parse("x", &text)?;
        assert_eq!(a.install.disk, "/dev/vda");
        assert_eq!(a.install.finish, Finish::None);
        assert_eq!(a.credential_agent(), "codex");
        Ok(())
    }

    fn err(text: &str) -> String {
        parse("auto.toml", text)
            .err()
            .map(|e| e.to_string())
            .unwrap_or_default()
    }

    #[test]
    fn mistakes_are_reported() {
        assert!(err(&file("")).contains("[install] table is missing"));
        assert!(err(&file("[install]\nfinish = \"reboot\"\n")).contains("missing field `disk`"));
        assert!(err(&file("[install]\ndisk = \"sda\"\n")).contains("device path"));
        assert!(err(&file(
            "[install]\ndisk = \"/dev/sda\"\nfinish = \"later\"\n"
        ))
        .contains("[install]"));
        assert!(err(&file("[install]\ndisk = \"/dev/sda\"\nwipe = true\n"))
            .contains("unknown field `wipe`"));
        assert!(err(&file(
            "[install]\ndisk = \"/dev/sda\"\ncredential_file = \"../etc/shadow\"\n"
        ))
        .contains("relative path"));
        assert!(
            err(&file("[install]\ndisk = \"/dev/sda\"\nagent = \"A B\"\n"))
                .contains("invalid install.agent")
        );
        // neurox.toml rules apply to the rest.
        assert!(err(&file("[install]\ndisk = \"/dev/sda\"\n[notify]\n")).contains("auto.toml"));
        let syntax = err("[install\ndisk = 1\n");
        assert!(syntax.starts_with("auto.toml: line 1:"), "{syntax}");
    }

    #[test]
    fn secrets_are_refused_without_repeating_them() {
        let e = err(&file(
            "[install]\ndisk = \"/dev/sda\"\napi_key = \"sk-ant-api03-SECRETVALUE\"\n",
        ));
        assert!(e.contains("looks like a secret"), "{e}");
        assert!(!e.contains("SECRETVALUE"), "{e}");
        let e = err(&format!(
            "{}[agent]\ntoken = \"ghp_SECRETVALUE\"\n",
            file("[install]\ndisk = \"/dev/sda\"\n")
        ));
        assert!(!e.is_empty());
        assert!(!e.contains("SECRETVALUE"), "{e}");
    }

    #[test]
    fn user_data_needs_the_header() {
        assert!(matches!(
            classify_user_data("\n#neurox-autoinstall\n[install]\n"),
            Found::Autoinstall(_)
        ));
        assert_eq!(
            classify_user_data("#neurox-config\n[user]\n"),
            Found::NotOurs
        );
        assert_eq!(classify_user_data("#cloud-config\n"), Found::NotOurs);
        assert_eq!(classify_user_data(""), Found::NotOurs);
    }

    #[test]
    fn credential_files() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let p = dir.path().join("k");
        std::fs::write(&p, "sk-ant-oat01-abc\n")?;
        assert_eq!(
            read_credential(&p).ok().as_deref(),
            Some("sk-ant-oat01-abc")
        );
        std::fs::write(&p, "two\nlines\n")?;
        assert!(read_credential(&p).is_err());
        std::fs::write(&p, "\n")?;
        assert!(read_credential(&p).is_err());
        assert!(read_credential(&dir.path().join("missing")).is_err());
        Ok(())
    }

    #[test]
    fn marker() -> Result<(), AutoinstallError> {
        let a = parse("x", &file("[install]\ndisk = \"/dev/sda\"\n"))?;
        assert!(marker_matches(&marker_text(&a.digest), &a.digest));
        let b = parse("x", &file("[install]\ndisk = \"/dev/sdb\"\n"))?;
        assert!(!marker_matches(&marker_text(&a.digest), &b.digest));
        Ok(())
    }
}
