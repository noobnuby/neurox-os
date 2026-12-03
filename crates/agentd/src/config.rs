//! agentd configuration (`/etc/neurox/agentd.toml`, written by the NixOS
//! module). User-changeable settings live in the database (`neurox config`).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use neurox_core::system_config::AgentdLocalConfig;
use serde::Deserialize;

pub const DEFAULT_CONFIG_PATH: &str = "/etc/neurox/agentd.toml";
/// Settings first boot derived from `neurox.toml` (ADR 0012), layered over
/// [`DEFAULT_CONFIG_PATH`].
pub const DEFAULT_LOCAL_CONFIG_PATH: &str = neurox_core::system_config::AGENTD_LOCAL_CONFIG_PATH;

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
    /// Per-worktree agent sockets (ADR 0006); traversable by the human user.
    pub agent_dir: PathBuf,
    /// Per-session directories of `screen view` (ADR 0010); traversable by
    /// the human user.
    pub screen_dir: PathBuf,
    pub network: NetworkConfig,
    pub resources: ResourceConfig,
    /// USD per million tokens, keyed by model id prefix (longest match wins).
    pub pricing: BTreeMap<String, Price>,
    pub github: GitHubConfig,
    /// nixpkgs source used to resolve `[deps]` (ADR 0008); the NixOS module
    /// sets it to the system's own nixpkgs.
    pub nixpkgs: PathBuf,
    /// Where GC roots for project profiles go.
    pub gcroots_dir: PathBuf,
    /// The system skills layer (ADR 0009). Default: `share/neurox/skills/system`
    /// of the package that holds the agentd executable.
    pub skills_dir: Option<PathBuf>,
    /// A/B system updates (ADR 0012).
    pub update: crate::update::UpdateConfig,
    /// GPU queue (ADR 0012).
    pub gpu: GpuConfig,
    /// The file this configuration was read from (`sys backup` copies it).
    #[serde(skip)]
    pub source: Option<PathBuf>,
}

#[derive(Debug, Clone, Default, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GpuConfig {
    /// For tests: pretend this many GPUs (`fake0`, `fake1`, …) exist instead
    /// of asking `nvidia-smi`. No device nodes are created.
    pub fake_devices: u32,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct NetworkConfig {
    /// Host names reachable through the proxy: exact names or `*.suffix`.
    pub allow: Vec<String>,
    /// For hosts neither in a project rule nor the allow list (spec §8
    /// `ask = "*"`).
    pub default: neurox_core::api::Decision,
    /// How long a held connection waits for a human, in seconds.
    pub ask_timeout_secs: u64,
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
            agent_dir: PathBuf::from("/run/neurox-agent"),
            screen_dir: PathBuf::from("/run/neurox-screen"),
            network: NetworkConfig::default(),
            resources: ResourceConfig::default(),
            pricing: default_pricing(),
            github: GitHubConfig::default(),
            nixpkgs: PathBuf::from("/run/current-system/nixpkgs"),
            gcroots_dir: PathBuf::from("/nix/var/nix/gcroots/neurox"),
            skills_dir: None,
            gpu: GpuConfig::default(),
            source: None,
            update: crate::update::UpdateConfig::default(),
        }
    }
}

impl Default for NetworkConfig {
    fn default() -> Self {
        Self {
            allow: DEFAULT_ALLOW.iter().map(|s| (*s).to_owned()).collect(),
            default: neurox_core::api::Decision::Ask,
            ask_timeout_secs: 300,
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
    // Codex CLI (ADR 0009).
    "api.openai.com",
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

/// Where pull requests are opened (ADR 0007). Overridable for tests and
/// GitHub Enterprise.
#[derive(Debug, Clone, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct GitHubConfig {
    /// Host name in remote URLs, e.g. `github.com`.
    pub host: String,
    /// REST API base URL.
    pub api: String,
}

impl Default for GitHubConfig {
    fn default() -> Self {
        Self {
            host: "github.com".to_owned(),
            api: "https://api.github.com".to_owned(),
        }
    }
}

/// Model prices in USD per million tokens.
#[derive(Debug, Clone, Copy, PartialEq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Price {
    pub input: f64,
    pub output: f64,
    /// Default: 1.25 × input (5-minute cache writes).
    #[serde(default)]
    pub cache_write: Option<f64>,
    pub cache_read: f64,
}

impl Price {
    const fn new(input: f64, output: f64, cache_read: f64) -> Self {
        Self {
            input,
            output,
            cache_write: None,
            cache_read,
        }
    }

    pub fn cache_write(&self) -> f64 {
        self.cache_write.unwrap_or(self.input * 1.25)
    }
}

/// Anthropic list prices as of 2026-11-03 (docs/decisions/0006). Cache-read
/// prices not listed there are taken as 10 % of input. Override in
/// `[pricing."<model>"]`.
pub fn default_pricing() -> BTreeMap<String, Price> {
    [
        ("claude-fable-5-2", Price::new(8.0, 40.0, 0.20)),
        ("claude-mythos-5-2", Price::new(8.0, 40.0, 0.20)),
        ("claude-fable-5-1", Price::new(10.0, 50.0, 1.0)),
        ("claude-mythos-5-1", Price::new(10.0, 50.0, 1.0)),
        ("claude-fable-5", Price::new(10.0, 50.0, 1.0)),
        ("claude-opus-5-5", Price::new(4.0, 20.0, 0.20)),
        ("claude-opus-5", Price::new(5.0, 25.0, 0.50)),
        ("claude-opus-4-8", Price::new(5.0, 25.0, 0.50)),
        ("claude-opus-4-7", Price::new(5.0, 25.0, 0.50)),
        ("claude-opus-4-6", Price::new(5.0, 25.0, 0.50)),
        ("claude-sonnet-5-5", Price::new(2.0, 10.0, 0.10)),
        ("claude-sonnet-5", Price::new(2.0, 10.0, 0.20)),
        ("claude-sonnet-4-6", Price::new(3.0, 15.0, 0.30)),
        ("claude-haiku-5-5", Price::new(0.10, 0.50, 0.01)),
        ("claude-haiku-4-5", Price::new(1.0, 5.0, 0.10)),
    ]
    .into_iter()
    .map(|(k, v)| (k.to_owned(), v))
    .collect()
}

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
    #[error("{path}: {message}")]
    Invalid { path: PathBuf, message: String },
}

impl Config {
    /// Loads the file; a missing file means all defaults.
    pub fn load(path: &Path) -> Result<Self, ConfigError> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::parse(&text)
                .map(|mut config| {
                    config.source = Some(path.to_path_buf());
                    config
                })
                .map_err(|source| ConfigError::Parse {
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

    /// Loads `path`, then layers the local settings file over it (a missing
    /// file means none).
    pub fn load_layered(path: &Path, local: &Path) -> Result<Self, ConfigError> {
        let mut config = Self::load(path)?;
        let text = match std::fs::read_to_string(local) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(config),
            Err(source) => {
                return Err(ConfigError::Read {
                    path: local.to_path_buf(),
                    source,
                })
            }
        };
        let layer: AgentdLocalConfig =
            toml::from_str(&text).map_err(|source| ConfigError::Parse {
                path: local.to_path_buf(),
                source,
            })?;
        config
            .apply_local(layer)
            .map_err(|message| ConfigError::Invalid {
                path: local.to_path_buf(),
                message,
            })?;
        Ok(config)
    }

    /// Applies first-boot settings: `user`, `network.default` and the
    /// resource limits replace; `network.allow` adds to the list.
    pub fn apply_local(&mut self, local: AgentdLocalConfig) -> Result<(), String> {
        use neurox_core::system_config as sc;
        if let Some(user) = local.user {
            if !sc::valid_user_name(&user) {
                return Err("invalid user name".to_owned());
            }
            self.user = user;
        }
        for host in local.network.allow {
            if !sc::valid_host_pattern(&host) {
                return Err(format!("invalid host pattern {host:?} in network.allow"));
            }
            if !self.network.allow.contains(&host) {
                self.network.allow.push(host);
            }
        }
        if let Some(default) = local.network.default {
            self.network.default = default;
        }
        if let Some(memory) = local.resources.memory {
            if !sc::valid_memory(&memory) {
                return Err(format!("invalid resources.memory {memory:?}"));
            }
            self.resources.memory = memory;
        }
        if let Some(quota) = local.resources.cpu_quota {
            let ok = quota
                .strip_suffix('%')
                .is_some_and(|n| !n.is_empty() && n.chars().all(|c| c.is_ascii_digit()));
            if !ok {
                return Err(format!("invalid resources.cpu_quota {quota:?}"));
            }
            self.resources.cpu_quota = quota;
        }
        Ok(())
    }

    pub fn parse(text: &str) -> Result<Self, toml::de::Error> {
        let mut config: Self = toml::from_str(text)?;
        // Entries in the file override defaults; unlisted models keep theirs.
        for (model, price) in default_pricing() {
            config.pricing.entry(model).or_insert(price);
        }
        Ok(config)
    }

    /// The system skills: `skills_dir`, else `<exe>/../../share/neurox/skills/system`
    /// (`$out/bin/agentd` → `$out/share/…`).
    pub fn system_skills_dir(&self, exe: &Path) -> PathBuf {
        match &self.skills_dir {
            Some(dir) => dir.clone(),
            None => exe
                .parent()
                .and_then(Path::parent)
                .unwrap_or(Path::new("/"))
                .join("share/neurox/skills/system"),
        }
    }

    pub fn db_path(&self) -> PathBuf {
        self.state_dir.join("agentd.db")
    }
    pub fn worktrees_dir(&self) -> PathBuf {
        self.state_dir.join("worktrees")
    }
    /// Project profiles (ADR 0008).
    pub fn profiles_dir(&self) -> PathBuf {
        self.state_dir.join("profiles")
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
    pub fn wt_agent_dir(&self, id: &str) -> PathBuf {
        self.agent_dir.join(id)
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
    fn system_skills_default_to_the_package_share() -> Result<(), toml::de::Error> {
        let exe = Path::new("/nix/store/abc-neurox/bin/agentd");
        assert_eq!(
            Config::parse("")?.system_skills_dir(exe),
            Path::new("/nix/store/abc-neurox/share/neurox/skills/system")
        );
        assert_eq!(
            Config::parse("skills_dir = \"/opt/skills\"")?.system_skills_dir(exe),
            Path::new("/opt/skills")
        );
        Ok(())
    }

    #[test]
    fn local_settings_layer_over_the_system_file() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let base = dir.path().join("agentd.toml");
        let local = dir.path().join("agentd.local.toml");
        std::fs::write(
            &base,
            "user = \"neurox\"\n[network]\nallow = [\"github.com\"]\n",
        )?;
        // No local file: the system file alone.
        assert_eq!(Config::load_layered(&base, &local)?.user, "neurox");

        std::fs::write(
            &local,
            "user = \"me\"\n[network]\nallow = [\"example.com\", \"github.com\"]\n\
             default = \"deny\"\n[resources]\nmemory = \"2G\"\ncpu_quota = \"300%\"\n",
        )?;
        let config = Config::load_layered(&base, &local)?;
        assert_eq!(config.user, "me");
        assert_eq!(config.network.allow, vec!["github.com", "example.com"]);
        assert_eq!(config.network.default, neurox_core::api::Decision::Deny);
        assert_eq!(config.resources.memory, "2G");
        assert_eq!(config.resources.cpu_quota, "300%");
        assert_eq!(config.resources.tasks, 4096);

        std::fs::write(&local, "[resources]\ncpu_quota = \"lots\"\n")?;
        assert!(matches!(
            Config::load_layered(&base, &local),
            Err(ConfigError::Invalid { .. })
        ));
        // Only the first-boot keys are accepted here.
        std::fs::write(&local, "state_dir = \"/tmp\"\n")?;
        assert!(matches!(
            Config::load_layered(&base, &local),
            Err(ConfigError::Parse { .. })
        ));
        Ok(())
    }

    #[test]
    fn unknown_keys_are_rejected() {
        assert!(Config::parse("usr = \"typo\"").is_err());
    }
}
