//! `neurox.toml`: the system configuration a new machine is set up from
//! (docs/spec.md §13, docs/decisions/0012 "neurox.toml").
//!
//! Shared by the installer, the image builder and first boot. Parsing is
//! strict: unknown keys are errors (with line numbers), `[notify]` points at
//! ADR 0011, and anything that looks like a secret stops the tool with an
//! error naming the key. Values are never echoed in errors: a pasted API key
//! must not end up in a terminal log.

use std::fmt;

use serde::{Deserialize, Serialize};
use toml::de::{DeTable, DeValue};
use toml::Spanned;

use crate::api::Decision;

/// Where an installed system or a baked image keeps its `neurox.toml`.
pub const NEUROX_TOML_PATH: &str = "/etc/neurox/neurox.toml";
/// Read by first boot, in this order, before cloud-init sources.
pub const LOCAL_NEUROX_TOML_PATHS: &[&str] = &["/boot/neurox.toml", NEUROX_TOML_PATH];
/// Written by first boot once the configuration is applied.
pub const FIRSTBOOT_DONE_PATH: &str = "/var/lib/neurox/firstboot.done";
/// Agent credentials left by the installer (`<agent>.key`, root 0600);
/// agentd moves them into its encrypted store on start (ADR 0012).
pub const CREDENTIAL_IMPORT_DIR: &str = "/var/lib/neurox/import";
/// agentd settings first boot derives from `neurox.toml`, layered over the
/// NixOS-generated `/etc/neurox/agentd.toml`.
pub const AGENTD_LOCAL_CONFIG_PATH: &str = "/var/lib/neurox/agentd.local.toml";

/// The parsed and validated `neurox.toml`. Every field is optional: what is
/// missing keeps the system default (or is asked at the first SSH login).
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemConfig {
    #[serde(skip_serializing_if = "UserSection::is_empty")]
    pub user: UserSection,
    #[serde(skip_serializing_if = "AgentSection::is_empty")]
    pub agent: AgentSection,
    #[serde(skip_serializing_if = "NetworkSection::is_empty")]
    pub network: NetworkSection,
    #[serde(skip_serializing_if = "ResourcesSection::is_empty")]
    pub resources: ResourcesSection,
    #[serde(skip_serializing_if = "SystemSection::is_empty")]
    pub system: SystemSection,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct UserSection {
    /// Login name of the human user.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub name: Option<String>,
    /// OpenSSH public keys (`<type> <base64> [comment]`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub ssh_keys: Vec<String>,
    /// GitHub account whose public keys (`https://github.com/<id>.keys`)
    /// are added to `ssh_keys`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub github: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct AgentSection {
    /// The `agent.default` setting.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct NetworkSection {
    /// Host names added to the system allow list (exact or `*.suffix`).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// For hosts in no rule: `allow`, `ask` or `deny`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Decision>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct ResourcesSection {
    /// Memory limit per worktree (systemd size: `8G`, `512M`).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// CPU limit per worktree, in CPUs.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpus: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct SystemSection {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub hostname: Option<String>,
    /// IANA time zone, e.g. `Asia/Seoul`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub timezone: Option<String>,
    /// Flake `sys update` builds from (ADR 0012 "Updates").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub update_flake: Option<String>,
}

impl UserSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
impl AgentSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
impl NetworkSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
impl ResourcesSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}
impl SystemSection {
    fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

/// Why a key was taken for a secret.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SecretReason {
    /// The key name contains `key`, `token`, `secret` or `password`.
    KeyName,
    /// The value looks like an API key, token or private key.
    Value,
}

impl fmt::Display for SecretReason {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(match self {
            SecretReason::KeyName => "its name",
            SecretReason::Value => "its value",
        })
    }
}

/// A `neurox.toml` problem. Never contains a value from the file.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SystemConfigError {
    #[error("line {line}: invalid TOML: {message}")]
    Syntax { line: usize, message: String },
    #[error(
        "line {line}: `{key}` looks like a secret ({reason}). API keys and tokens never go in \
         neurox.toml (docs/spec.md §13): enter them in the installer or run \
         `neurox agent login <agent>` after the first SSH login"
    )]
    Secret {
        line: usize,
        key: String,
        reason: SecretReason,
    },
    #[error(
        "line {line}: [notify] is not supported: Neurox has no notification integrations \
         (docs/decisions/0011-no-notifications.md); remove the section"
    )]
    Notify { line: usize },
    #[error("line {line}: unknown key `{key}`{hint}")]
    UnknownKey {
        line: usize,
        key: String,
        hint: String,
    },
    #[error("line {line}: `{key}`: {message}")]
    Invalid {
        line: usize,
        key: String,
        message: String,
    },
}

impl SystemConfigError {
    pub fn line(&self) -> usize {
        match self {
            Self::Syntax { line, .. }
            | Self::Secret { line, .. }
            | Self::Notify { line }
            | Self::UnknownKey { line, .. }
            | Self::Invalid { line, .. } => *line,
        }
    }
}

const SECTIONS: &[(&str, &[&str])] = &[
    ("user", &["name", "ssh_keys", "github"]),
    ("agent", &["default"]),
    ("network", &["allow", "default"]),
    ("resources", &["memory", "cpus"]),
    ("system", &["hostname", "timezone", "update_flake"]),
];

/// Schema keys whose names contain a secret word but hold public data.
const SECRET_NAME_EXCEPTIONS: &[&str] = &["user.ssh_keys"];
const SECRET_WORDS: &[&str] = &["key", "token", "secret", "password"];
const SECRET_PREFIXES: &[&str] = &["sk-", "ghp_", "github_pat_", "xox"];
/// OpenSSH key types; the security-key ones start with `sk-`.
const SSH_KEY_TYPES: &[&str] = &[
    "ssh-ed25519",
    "ssh-rsa",
    "ecdsa-sha2-nistp256",
    "ecdsa-sha2-nistp384",
    "ecdsa-sha2-nistp521",
    "sk-ssh-ed25519@openssh.com",
    "sk-ecdsa-sha2-nistp256@openssh.com",
];

impl SystemConfig {
    /// Parses and validates `neurox.toml`.
    pub fn parse(text: &str) -> Result<Self, SystemConfigError> {
        let lines = LineIndex::new(text);
        let doc = DeTable::parse(text).map_err(|e| SystemConfigError::Syntax {
            line: e.span().map_or(1, |s| lines.line(s.start)),
            // The message only, never the source snippet (it may hold a secret).
            message: e.message().trim().replace('\n', "; "),
        })?;
        // Secrets first: a secret anywhere, even in an unknown section, is
        // the more important thing to report.
        scan_secrets(doc.get_ref(), "", &lines)?;

        let mut config = SystemConfig::default();
        for (key, value) in doc.get_ref() {
            let name = key.get_ref().as_ref();
            let line = lines.line(key.span().start);
            if name == "notify" {
                return Err(SystemConfigError::Notify { line });
            }
            let Some((_, fields)) = SECTIONS.iter().find(|(s, _)| *s == name) else {
                return Err(SystemConfigError::UnknownKey {
                    line,
                    key: name.to_owned(),
                    hint: format!(
                        " (sections: {})",
                        SECTIONS
                            .iter()
                            .map(|(s, _)| format!("[{s}]"))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ),
                });
            };
            let DeValue::Table(table) = value.get_ref() else {
                return Err(invalid(line, name, "must be a table ([section])"));
            };
            for (field, value) in table {
                let field_name = field.get_ref().as_ref();
                let path = format!("{name}.{field_name}");
                let line = lines.line(field.span().start);
                if !fields.contains(&field_name) {
                    return Err(SystemConfigError::UnknownKey {
                        line,
                        key: path,
                        hint: format!(" (allowed in [{name}]: {})", fields.join(", ")),
                    });
                }
                let v = Field {
                    path: &path,
                    line,
                    value,
                };
                config.set(&v)?;
            }
        }
        Ok(config)
    }

    fn set(&mut self, v: &Field<'_, '_>) -> Result<(), SystemConfigError> {
        match v.path {
            "user.name" => {
                let s = v.string()?;
                check(
                    v,
                    valid_user_name(s),
                    "expected a Linux user name ([a-z_][a-z0-9_-]{0,31}), not root",
                )?;
                self.user.name = Some(s.to_owned());
            }
            "user.ssh_keys" => {
                let keys = v.strings()?;
                for (i, key) in keys.iter().enumerate() {
                    if let Err(e) = check_ssh_key(key) {
                        return Err(invalid(v.line, v.path, &format!("entry {}: {e}", i + 1)));
                    }
                }
                self.user.ssh_keys = keys.into_iter().map(|k| k.trim().to_owned()).collect();
            }
            "user.github" => {
                let s = v.string()?;
                check(v, valid_github_id(s), "expected a GitHub user name")?;
                self.user.github = Some(s.to_owned());
            }
            "agent.default" => {
                let s = v.string()?;
                check(
                    v,
                    valid_agent_name(s),
                    "expected an agent name such as `claude` or `codex`",
                )?;
                self.agent.default = Some(s.to_owned());
            }
            "network.allow" => {
                let hosts = v.strings()?;
                let mut out = Vec::with_capacity(hosts.len());
                for (i, host) in hosts.iter().enumerate() {
                    if !valid_host_pattern(host) {
                        return Err(invalid(
                            v.line,
                            v.path,
                            &format!("entry {}: expected a host name or `*.suffix`", i + 1),
                        ));
                    }
                    out.push(host.to_ascii_lowercase());
                }
                self.network.allow = out;
            }
            "network.default" => {
                let s = v.string()?;
                let d = Decision::parse(s);
                check(v, d.is_some(), "expected `allow`, `ask` or `deny`")?;
                self.network.default = d;
            }
            "resources.memory" => {
                let s = v.string()?;
                check(v, valid_memory(s), "expected a size such as `8G` or `512M`")?;
                self.resources.memory = Some(s.to_owned());
            }
            "resources.cpus" => {
                let DeValue::Integer(i) = v.value.get_ref() else {
                    return Err(invalid(v.line, v.path, "expected a whole number of CPUs"));
                };
                let n = i
                    .as_str()
                    .replace('_', "")
                    .parse::<u32>()
                    .ok()
                    .filter(|n| (1..=1024).contains(n));
                let Some(n) = n.filter(|_| i.radix() == 10) else {
                    return Err(invalid(v.line, v.path, "expected a number from 1 to 1024"));
                };
                self.resources.cpus = Some(n);
            }
            "system.hostname" => {
                let s = v.string()?;
                check(
                    v,
                    valid_hostname(s),
                    "expected a host name (letters, digits, `-`, `.`; at most 64)",
                )?;
                self.system.hostname = Some(s.to_owned());
            }
            "system.timezone" => {
                let s = v.string()?;
                check(
                    v,
                    valid_timezone(s),
                    "expected a time zone such as `UTC` or `Asia/Seoul`",
                )?;
                self.system.timezone = Some(s.to_owned());
            }
            "system.update_flake" => {
                let s = v.string()?;
                check(
                    v,
                    !s.is_empty() && !s.chars().any(|c| c.is_whitespace() || c.is_control()),
                    "expected a flake reference such as `github:owner/repo`",
                )?;
                self.system.update_flake = Some(s.to_owned());
            }
            _ => {}
        }
        Ok(())
    }

    /// The file as TOML (for the installer). Parses back to `self`.
    pub fn to_toml(&self) -> Result<String, toml::ser::Error> {
        toml::to_string(self)
    }

    /// The agentd settings this configuration implies.
    pub fn agentd_local(&self) -> AgentdLocalConfig {
        AgentdLocalConfig {
            user: self.user.name.clone(),
            network: LocalNetwork {
                allow: self.network.allow.clone(),
                default: self.network.default,
            },
            resources: LocalResources {
                memory: self.resources.memory.clone(),
                cpu_quota: self
                    .resources
                    .cpus
                    .map(|n| format!("{}%", u64::from(n) * 100)),
            },
        }
    }
}

/// Settings first boot writes to [`AGENTD_LOCAL_CONFIG_PATH`]; agentd
/// layers them over its NixOS-generated configuration.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct AgentdLocalConfig {
    /// Replaces `user` (the human user agents run as).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub user: Option<String>,
    pub network: LocalNetwork,
    pub resources: LocalResources,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LocalNetwork {
    /// Added to the system allow list.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub allow: Vec<String>,
    /// Replaces `network.default`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default: Option<Decision>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct LocalResources {
    /// Replaces `resources.memory`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory: Option<String>,
    /// Replaces `resources.cpu_quota`.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub cpu_quota: Option<String>,
}

impl AgentdLocalConfig {
    pub fn is_empty(&self) -> bool {
        self == &Self::default()
    }
}

// ----------------------------------------------------------- internals

struct Field<'a, 'i> {
    path: &'a str,
    line: usize,
    value: &'a Spanned<DeValue<'i>>,
}

impl Field<'_, '_> {
    fn string(&self) -> Result<&str, SystemConfigError> {
        match self.value.get_ref() {
            DeValue::String(s) => Ok(s.as_ref()),
            _ => Err(invalid(self.line, self.path, "expected a string")),
        }
    }

    fn strings(&self) -> Result<Vec<&str>, SystemConfigError> {
        let DeValue::Array(items) = self.value.get_ref() else {
            return Err(invalid(self.line, self.path, "expected a list of strings"));
        };
        items
            .iter()
            .map(|item| match item.get_ref() {
                DeValue::String(s) => Ok(s.as_ref()),
                _ => Err(invalid(self.line, self.path, "expected a list of strings")),
            })
            .collect()
    }
}

fn invalid(line: usize, key: &str, message: &str) -> SystemConfigError {
    SystemConfigError::Invalid {
        line,
        key: key.to_owned(),
        message: message.to_owned(),
    }
}

fn check(v: &Field<'_, '_>, ok: bool, message: &str) -> Result<(), SystemConfigError> {
    if ok {
        Ok(())
    } else {
        Err(invalid(v.line, v.path, message))
    }
}

/// Byte offset → 1-based line number.
struct LineIndex {
    starts: Vec<usize>,
}

impl LineIndex {
    fn new(text: &str) -> Self {
        let mut starts = vec![0];
        starts.extend(text.match_indices('\n').map(|(i, _)| i + 1));
        Self { starts }
    }

    fn line(&self, offset: usize) -> usize {
        match self.starts.binary_search(&offset) {
            Ok(i) => i + 1,
            Err(i) => i,
        }
    }
}

fn scan_secrets(
    table: &DeTable<'_>,
    prefix: &str,
    lines: &LineIndex,
) -> Result<(), SystemConfigError> {
    for (key, value) in table {
        let name = key.get_ref().as_ref();
        let path = if prefix.is_empty() {
            name.to_owned()
        } else {
            format!("{prefix}.{name}")
        };
        if secret_name(name) && !SECRET_NAME_EXCEPTIONS.contains(&path.as_str()) {
            return Err(SystemConfigError::Secret {
                line: lines.line(key.span().start),
                key: path,
                reason: SecretReason::KeyName,
            });
        }
        scan_value(value, &path, lines)?;
    }
    Ok(())
}

fn scan_value(
    value: &Spanned<DeValue<'_>>,
    path: &str,
    lines: &LineIndex,
) -> Result<(), SystemConfigError> {
    match value.get_ref() {
        DeValue::String(s) => {
            if secret_value(s, path) {
                return Err(SystemConfigError::Secret {
                    line: lines.line(value.span().start),
                    key: path.to_owned(),
                    reason: SecretReason::Value,
                });
            }
        }
        DeValue::Array(items) => {
            for item in items {
                scan_value(item, path, lines)?;
            }
        }
        DeValue::Table(table) => scan_secrets(table, path, lines)?,
        _ => {}
    }
    Ok(())
}

fn secret_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    SECRET_WORDS.iter().any(|w| lower.contains(w))
}

/// API keys (`sk-…`), GitHub tokens, Slack tokens, PEM private keys.
pub fn looks_like_secret(value: &str) -> bool {
    let v = value.trim_start();
    SECRET_PREFIXES.iter().any(|p| v.starts_with(p)) || value.contains("-----BEGIN")
}

fn secret_value(value: &str, path: &str) -> bool {
    // Security-key SSH public keys start with `sk-`; they are public.
    if path == "user.ssh_keys" && check_ssh_key(value).is_ok() {
        return value.contains("-----BEGIN");
    }
    looks_like_secret(value)
}

/// `[a-z_][a-z0-9_-]{0,31}`, and not `root`.
pub fn valid_user_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c == '_')
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-')
        && name.len() <= 32
        && name != "root"
}

/// `<type> <base64> [comment]` on one line.
pub fn check_ssh_key(key: &str) -> Result<(), &'static str> {
    if key.contains(['\n', '\r', '\0']) {
        return Err("an SSH public key must be on one line");
    }
    let mut parts = key.split_whitespace();
    let (Some(kind), Some(body)) = (parts.next(), parts.next()) else {
        return Err("expected `<type> <base64> [comment]`");
    };
    if !SSH_KEY_TYPES.contains(&kind) {
        return Err("unsupported SSH key type (options before the key are not supported)");
    }
    let base64 = body.len() >= 16
        && body
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '+' | '/' | '='));
    if !base64 {
        return Err("the key data is not base64");
    }
    Ok(())
}

/// GitHub user names: letters, digits and single `-`, at most 39.
pub fn valid_github_id(id: &str) -> bool {
    !id.is_empty()
        && id.len() <= 39
        && id.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !id.starts_with('-')
        && !id.ends_with('-')
        && !id.contains("--")
}

/// `[a-z0-9][a-z0-9_-]{0,63}` (adapter names).
pub fn valid_agent_name(name: &str) -> bool {
    let mut chars = name.chars();
    chars
        .next()
        .is_some_and(|c| c.is_ascii_lowercase() || c.is_ascii_digit())
        && chars.all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-' || c == '_')
        && name.len() <= 64
}

fn valid_label(label: &str) -> bool {
    !label.is_empty()
        && label.len() <= 63
        && label.chars().all(|c| c.is_ascii_alphanumeric() || c == '-')
        && !label.starts_with('-')
        && !label.ends_with('-')
}

/// A host name or `*.suffix` (as in agentd's allow list).
pub fn valid_host_pattern(host: &str) -> bool {
    let name = host.strip_prefix("*.").unwrap_or(host);
    name.len() <= 253 && name.split('.').all(valid_label)
}

pub fn valid_hostname(name: &str) -> bool {
    name.len() <= 64 && name.split('.').all(valid_label)
}

/// systemd sizes: digits with an optional K, M, G or T suffix, not zero.
pub fn valid_memory(size: &str) -> bool {
    let digits = size.strip_suffix(['K', 'M', 'G', 'T']).unwrap_or(size);
    !digits.is_empty()
        && digits.len() <= 12
        && digits.chars().all(|c| c.is_ascii_digit())
        && digits.chars().any(|c| c != '0')
}

/// `UTC`, `Area/City`, `Area/Sub/City`: no `..`, not absolute.
pub fn valid_timezone(tz: &str) -> bool {
    !tz.is_empty()
        && tz.len() <= 64
        && !tz.starts_with('/')
        && !tz.ends_with('/')
        && tz
            .split('/')
            .all(|p| !p.is_empty() && p != "." && p != "..")
        && tz
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '/' | '_' | '+' | '-'))
}

#[cfg(test)]
mod tests {
    use super::*;

    const ED25519: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKbYQ+GiZ4ULW8oS5UZfZcf0shmKlYBXGsU6SZY3V5r8 me@laptop";
    const SK_KEY: &str =
        "sk-ssh-ed25519@openssh.com AAAAGnNrLXNzaC1lZDI1NTE5QG9wZW5zc2guY29tAAAAIFrM me";

    fn full() -> String {
        format!(
            r#"
[user]
name = "me"
ssh_keys = ["{ED25519}", "{SK_KEY}"]
github = "octocat"

[agent]
default = "codex"

[network]
allow = ["Example.COM", "*.internal.example"]
default = "deny"

[resources]
memory = "4G"
cpus = 2

[system]
hostname = "box-1"
timezone = "Asia/Seoul"
update_flake = "github:owner/neurox"
"#
        )
    }

    fn err(text: &str) -> SystemConfigError {
        match SystemConfig::parse(text) {
            Ok(c) => panic!("expected an error, got {c:?}"),
            Err(e) => e,
        }
    }

    #[test]
    fn parses_every_section() -> Result<(), SystemConfigError> {
        let c = SystemConfig::parse(&full())?;
        assert_eq!(c.user.name.as_deref(), Some("me"));
        assert_eq!(c.user.ssh_keys, vec![ED25519.to_owned(), SK_KEY.to_owned()]);
        assert_eq!(c.user.github.as_deref(), Some("octocat"));
        assert_eq!(c.agent.default.as_deref(), Some("codex"));
        assert_eq!(c.network.allow, vec!["example.com", "*.internal.example"]);
        assert_eq!(c.network.default, Some(Decision::Deny));
        assert_eq!(c.resources.memory.as_deref(), Some("4G"));
        assert_eq!(c.resources.cpus, Some(2));
        assert_eq!(c.system.hostname.as_deref(), Some("box-1"));
        assert_eq!(c.system.timezone.as_deref(), Some("Asia/Seoul"));
        assert_eq!(
            c.system.update_flake.as_deref(),
            Some("github:owner/neurox")
        );
        Ok(())
    }

    #[test]
    fn empty_file_is_all_defaults() -> Result<(), SystemConfigError> {
        assert_eq!(SystemConfig::parse("")?, SystemConfig::default());
        assert_eq!(
            SystemConfig::parse("# nothing\n[user]\n")?,
            SystemConfig::default()
        );
        Ok(())
    }

    #[test]
    fn the_spec_example_without_notify_parses() -> Result<(), SystemConfigError> {
        let c = SystemConfig::parse(&format!(
            "[user]\nname = \"me\"\nssh_keys = [\"{ED25519}\"]\n\n[agent]\ndefault = \"claude\"\n"
        ))?;
        assert_eq!(c.agent.default.as_deref(), Some("claude"));
        Ok(())
    }

    #[test]
    fn notify_points_at_adr_0011() {
        let e = err("[user]\nname = \"me\"\n\n[notify]\nslack = false\n");
        assert_eq!(e, SystemConfigError::Notify { line: 4 });
        assert!(e.to_string().contains("0011"), "{e}");
    }

    #[test]
    fn unknown_keys_have_line_numbers() {
        let e = err("[user]\nname = \"me\"\nshell = \"zsh\"\n");
        assert!(
            matches!(&e, SystemConfigError::UnknownKey { line: 3, key, .. } if key == "user.shell"),
            "{e:?}"
        );
        assert!(
            e.to_string()
                .starts_with("line 3: unknown key `user.shell`"),
            "{e}"
        );
        let e = err("\n\n[gpu]\nenable = true\n");
        assert!(
            matches!(&e, SystemConfigError::UnknownKey { line: 3, key, .. } if key == "gpu"),
            "{e:?}"
        );
        let e = err("[system]\nhostname = \"a\"\n[system.extra]\nx = 1\n");
        assert!(
            matches!(e, SystemConfigError::UnknownKey { line: 3, .. }),
            "{e:?}"
        );
        let e = err("hostname = \"top-level\"\n");
        assert!(
            matches!(e, SystemConfigError::UnknownKey { line: 1, .. }),
            "{e:?}"
        );
    }

    #[test]
    fn dotted_and_inline_tables_work() -> Result<(), SystemConfigError> {
        let c = SystemConfig::parse("user.name = \"me\"\nagent = { default = \"shell\" }\n")?;
        assert_eq!(c.user.name.as_deref(), Some("me"));
        assert_eq!(c.agent.default.as_deref(), Some("shell"));
        Ok(())
    }

    #[test]
    fn secret_key_names_are_refused() {
        for (text, key, line) in [
            ("[agent]\napi_key = \"abc\"\n", "agent.api_key", 2),
            (
                "[user]\nname = \"me\"\npassword = \"hunter2\"\n",
                "user.password",
                3,
            ),
            (
                "[agent]\nANTHROPIC_TOKEN = \"x\"\n",
                "agent.ANTHROPIC_TOKEN",
                2,
            ),
            ("client_secret = \"x\"\n", "client_secret", 1),
            // Even inside sections that are rejected anyway.
            ("[notify]\nslack_token = \"x\"\n", "notify.slack_token", 2),
            ("[keys]\nx = 1\n", "keys", 1),
        ] {
            let e = err(text);
            assert_eq!(
                e,
                SystemConfigError::Secret {
                    line,
                    key: key.to_owned(),
                    reason: SecretReason::KeyName
                },
                "{text}"
            );
        }
    }

    #[test]
    fn secret_values_are_refused_without_echoing_them() {
        for value in [
            "sk-ant-api03-SECRETSECRET",
            "ghp_SECRETSECRETSECRET",
            "github_pat_11SECRETSECRET",
            "xoxb-1234-SECRETSECRET",
            "-----BEGIN OPENSSH PRIVATE KEY-----",
            "  sk-proj-SECRETSECRET",
        ] {
            let text = format!("[system]\nhostname = \"box\"\ntimezone = \"{value}\"\n");
            let e = err(&text);
            assert_eq!(
                e,
                SystemConfigError::Secret {
                    line: 3,
                    key: "system.timezone".to_owned(),
                    reason: SecretReason::Value
                },
                "{value}"
            );
            let shown = format!("{e} {e:?}");
            assert!(!shown.contains("SECRET"), "value echoed: {shown}");
            assert!(!shown.contains("PRIVATE"), "value echoed: {shown}");
        }
    }

    #[test]
    fn secrets_in_lists_and_unknown_sections_are_found() {
        let e = err("[network]\nallow = [\"ok.example\", \"ghp_abcdef\"]\n");
        assert!(
            matches!(&e, SystemConfigError::Secret { key, reason: SecretReason::Value, line: 2 } if key == "network.allow"),
            "{e:?}"
        );
        // A secret is reported before the unknown section.
        let e = err("[cloud]\nregion = \"sk-abc\"\n");
        assert!(matches!(e, SystemConfigError::Secret { .. }), "{e:?}");
    }

    #[test]
    fn security_key_ssh_keys_are_not_secrets_but_private_keys_are() {
        assert!(SystemConfig::parse(&format!("[user]\nssh_keys = [\"{SK_KEY}\"]\n")).is_ok());
        let e = err("[user]\nssh_keys = [\"-----BEGIN OPENSSH PRIVATE KEY-----\"]\n");
        assert!(
            matches!(
                e,
                SystemConfigError::Secret {
                    reason: SecretReason::Value,
                    ..
                }
            ),
            "{e:?}"
        );
        // `sk-` that is not an SSH key stays a secret, also in ssh_keys.
        let e = err("[user]\nssh_keys = [\"sk-ant-api03-xyz\"]\n");
        assert!(matches!(e, SystemConfigError::Secret { .. }), "{e:?}");
    }

    #[test]
    fn syntax_errors_do_not_echo_the_line() {
        let e = err("[agent]\ndefault = sk-ant-SECRETSECRET\n");
        assert!(
            matches!(e, SystemConfigError::Syntax { line: 2, .. }),
            "{e:?}"
        );
        assert!(!e.to_string().contains("SECRET"), "{e}");
    }

    #[test]
    fn values_are_validated() {
        for (text, key) in [
            ("[user]\nname = \"root\"\n", "user.name"),
            ("[user]\nname = \"Bad Name\"\n", "user.name"),
            ("[user]\nname = 3\n", "user.name"),
            ("[user]\nssh_keys = \"ssh-ed25519 AAAA\"\n", "user.ssh_keys"),
            ("[user]\nssh_keys = [\"not a key\"]\n", "user.ssh_keys"),
            (
                "[user]\nssh_keys = [\"ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA\\nssh-rsa x\"]\n",
                "user.ssh_keys",
            ),
            ("[user]\ngithub = \"no/slash\"\n", "user.github"),
            ("[agent]\ndefault = \"Claude Code\"\n", "agent.default"),
            ("[network]\nallow = [\"http://x.com\"]\n", "network.allow"),
            ("[network]\ndefault = \"maybe\"\n", "network.default"),
            ("[resources]\nmemory = \"lots\"\n", "resources.memory"),
            ("[resources]\nmemory = \"0G\"\n", "resources.memory"),
            ("[resources]\ncpus = 0\n", "resources.cpus"),
            ("[resources]\ncpus = 2.5\n", "resources.cpus"),
            ("[resources]\ncpus = 0x10\n", "resources.cpus"),
            ("[system]\nhostname = \"-bad\"\n", "system.hostname"),
            (
                "[system]\ntimezone = \"../../etc/passwd\"\n",
                "system.timezone",
            ),
            (
                "[system]\nupdate_flake = \"two words\"\n",
                "system.update_flake",
            ),
            ("user = \"me\"\n", "user"),
        ] {
            let e = err(text);
            assert!(
                matches!(&e, SystemConfigError::Invalid { key: k, .. } if k == key),
                "{text}: {e:?}"
            );
        }
    }

    #[test]
    fn round_trips_through_to_toml() -> Result<(), Box<dyn std::error::Error>> {
        let c = SystemConfig::parse(&full())?;
        let text = c.to_toml()?;
        assert_eq!(SystemConfig::parse(&text)?, c);
        assert_eq!(SystemConfig::default().to_toml()?.trim(), "");
        Ok(())
    }

    #[test]
    fn agentd_local_settings() -> Result<(), Box<dyn std::error::Error>> {
        let local = SystemConfig::parse(&full())?.agentd_local();
        assert_eq!(local.user.as_deref(), Some("me"));
        assert_eq!(
            local.network.allow,
            vec!["example.com", "*.internal.example"]
        );
        assert_eq!(local.network.default, Some(Decision::Deny));
        assert_eq!(local.resources.memory.as_deref(), Some("4G"));
        assert_eq!(local.resources.cpu_quota.as_deref(), Some("200%"));
        let text = toml::to_string(&local)?;
        let back: AgentdLocalConfig = toml::from_str(&text)?;
        assert_eq!(back, local);
        assert!(SystemConfig::default().agentd_local().is_empty());
        assert!(toml::from_str::<AgentdLocalConfig>("bogus = 1").is_err());
        Ok(())
    }

    #[test]
    fn line_index() {
        let idx = LineIndex::new("a\nbc\n\nd");
        assert_eq!(idx.line(0), 1);
        assert_eq!(idx.line(1), 1);
        assert_eq!(idx.line(2), 2);
        assert_eq!(idx.line(5), 3);
        assert_eq!(idx.line(6), 4);
    }

    #[test]
    fn validators() {
        assert!(valid_timezone("UTC"));
        assert!(valid_timezone("America/Argentina/Buenos_Aires"));
        assert!(valid_timezone("Etc/GMT+9"));
        assert!(!valid_timezone("/etc/localtime"));
        assert!(valid_host_pattern("*.example.com"));
        assert!(!valid_host_pattern("*"));
        assert!(!valid_host_pattern("a..b"));
        assert!(valid_memory("512M"));
        assert!(valid_memory("1024"));
        assert!(!valid_memory("G"));
        assert!(valid_github_id("octo-cat"));
        assert!(!valid_github_id("-octo"));
        assert!(check_ssh_key(ED25519).is_ok());
        assert!(check_ssh_key("from=\"x\" ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAA").is_err());
        assert!(looks_like_secret("sk-abc"));
        assert!(!looks_like_secret("claude"));
    }
}
