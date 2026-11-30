//! agentd configuration (`/etc/neurox/agentd.toml`, written by the NixOS
//! module). User-changeable settings live in the database (`neurox config`).

use std::path::{Path, PathBuf};

use serde::Deserialize;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/neurox/agentd.toml";

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct Config {
    /// The human user. Agents run with this uid outside their user namespace
    /// (ADR 0004) and git runs as this user.
    pub user: String,
    /// Persistent state: database, worktrees, snapshots, secrets.
    pub state_dir: PathBuf,
    /// agentd runtime directory (root:neurox 0750): API and shim sockets.
    pub run_dir: PathBuf,
    /// Per-worktree proxy sockets; must be traversable by the human user.
    pub proxy_dir: PathBuf,
    pub network: NetworkConfig,
    pub resources: ResourceConfig,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NetworkConfig {
    /// Host names reachable through the proxy: exact names or `*.suffix`.
    pub allow: Vec<String>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct ResourceConfig {
    /// systemd `MemoryMax` per worktree.
    pub memory: String,
    /// systemd `TasksMax` per worktree.
    pub tasks: u32,
    /// systemd `CPUQuota` per worktree (e.g. `400%`); empty means no limit.
    pub cpu_quota: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            user: "neurox".to_owned(),
            state_dir: PathBuf::from("/var/lib/neurox"),
            run_dir: PathBuf::from("/run/agentd"),
            proxy_dir: PathBuf::from("/run/neurox-proxy"),
            network: NetworkConfig::default(),
            resources: ResourceConfig::default(),
        }
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            allow: DEFAULT_ALLOW.iter().map(|s| (*s).to_owned()).collect(),
        }
    }
}

impl Default for ResourceConfig {
    fn default() -> Self {
        Self {
            memory: "8G".to_owned(),
            tasks: 4096,
            cpu_quota: String::new(),
        }
    }
}

/// Package registries, git hosts and model APIs (docs/spec.md §11).
pub const DEFAULT_ALLOW: &[&str] = &[
    "api.anthropic.com",
    "statsig.anthropic.com",
    "console.anthropic.com",
    "claude.ai",
    "github.com",
    "api.github.com",
    "codeload.github.com",
    "*.githubusercontent.com",
    "gitlab.com",
    "crates.io",
    "index.crates.io",
    "static.crates.io",
    "registry.npmjs.org",
    "pypi.org",
    "files.pythonhosted.org",
    "cache.nixos.org",
];

#[derive(Debug, thiserror::Error)]
pub enum ConfigError {
    #[error("reading {path}: {source}")]
    Read {
        path: PathBuf,
        source: std::io::Error,
    },
    #[error("parsing {path}: {source}")]
    Parse {
        path: PathBuf,
        source: toml::de::Error,
    },
}

impl Config {
    /// Loads the file; a missing file means all defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text).map_err(|source| ConfigError::Parse {
                path: path.to_path_buf(),
                source,
            }),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(source) => Err(ConfigError::Read {
                path: path.to_path_buf(),
                source,
            }),
        }
    }

    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        toml::from_str(text)
    }

    pub fn db_path(&self) -> PathBuf {
        self.state_dir.join("agentd.db")
    }
    pub fn worktrees_dir(&self) -> PathBuf {
        self.state_dir.join("worktrees")
    }
    pub fn snapshots_dir(&self) -> PathBuf {
        self.state_dir.join("snapshots")
    }
    pub fn secrets_dir(&self) -> PathBuf {
        self.state_dir.join("secrets")
    }
    /// Root-only per-worktree state: shim spec, exit status, logs.
    pub fn wt_state_dir(&self, id: &str) -> PathBuf {
        self.state_dir.join("state").join(id)
    }
    pub fn shim_socket(&self, id: &str) -> PathBuf {
        self.run_dir.join("wt").join(format!("{id}.sock"))
    }
    pub fn wt_proxy_dir(&self, id: &str) -> PathBuf {
        self.proxy_dir.join(id)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn empty_file_gives_defaults() -> Result<(), toml::de::Error> {
        let config = Config::parse("")?;
        assert_eq!(config.user, "neurox");
        assert!(config.network.allow.contains(&"github.com".to_owned()));
        Ok(())
    }

    #[test]
    fn values_override_defaults() -> Result<(), toml::de::Error> {
        let config = Config::parse(
            "user = \"me\"\n[network]\nallow = [\"web\"]\n[resources]\nmemory = \"1G\"\n",
        )?;
        assert_eq!(config.user, "me");
        assert_eq!(config.network.allow, vec!["web".to_owned()]);
        assert_eq!(config.resources.memory, "1G");
        assert_eq!(config.resources.tasks, 4096);
        Ok(())
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Config::parse("usr = \"typo\"").is_err());
    }
}
