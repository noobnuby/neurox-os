//! MCP gateway (spec §9, ADR 0009): agentd runs the project's external MCP
//! servers, each in its own sandbox, and is their only client. Agents reach
//! them only through `agent.mcp_tools` / `agent.mcp_call` on the agent
//! socket; [`ops`] applies the policy, approvals and the call log.
//!
//! This module holds the runtime: per worktree, the servers of the trusted
//! project.toml, started lazily on first use, kept running, started again
//! after they die, and stopped with the worktree.

pub mod approved;
pub mod client;
pub mod edit;
pub mod ops;
pub mod policy;
pub mod redact;
pub mod sandbox;

#[cfg(test)]
mod tests;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::future::Future;
use std::path::PathBuf;
use std::pin::Pin;
use std::sync::{Arc, Mutex, RwLock};
use std::time::{Duration, Instant};

use neurox_core::api::Secret;
use neurox_core::mcp::Tool;
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::project::lock::LockedMcp;
use client::McpClient;
use policy::ToolPolicy;
use redact::Redactor;

pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Starts allowed within [`RESTART_WINDOW`] before a crashing server is
/// given up on until the worktree restarts.
const MAX_STARTS: usize = 5;
const RESTART_WINDOW: Duration = Duration::from_secs(60);

/// One `[mcp.<name>]` of the **trusted** project.toml (base commit).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ServerConfig {
    pub name: String,
    /// e.g. `github-mcp@1.4`.
    pub package: String,
    /// Secret names given to this server's process only.
    pub secrets: Vec<String>,
    pub policy: ToolPolicy,
    /// The entry of the trusted project.lock, if it pins this package.
    pub locked: Option<LockedMcp>,
}

/// Everything needed to start one server process.
pub struct LaunchSpec {
    pub worktree: WtName,
    pub server: String,
    /// `neurox-mcp-<worktree id>-<server>.scope`.
    pub unit: String,
    pub bin: PathBuf,
    pub args: Vec<String>,
    /// Secret values: environment of the server process only.
    pub env: Vec<(String, Secret)>,
    /// The worktree's checkout (read-only inside).
    pub src_dir: PathBuf,
    /// The repository's common git directory (read-only inside).
    pub gitdir: PathBuf,
    /// Host directory with the worktree's proxy socket.
    pub proxy_dir: PathBuf,
}

/// Installs and starts servers: [`sandbox::SandboxLauncher`] in agentd,
/// [`sandbox::DirectLauncher`] in tests (no Nix, no bwrap).
pub trait Launcher: Send + Sync {
    /// The locked, realized package of a server (from the trusted lock, or
    /// resolved now when the trusted lock does not pin it).
    fn install<'a>(&'a self, cfg: &'a ServerConfig) -> BoxFuture<'a, Result<LockedMcp, RpcError>>;
    /// Starts the process with stdin, stdout and stderr piped.
    fn spawn(&self, spec: &LaunchSpec) -> std::io::Result<tokio::process::Child>;
    /// Stops whatever is left of a server (its scope).
    fn stop<'a>(&'a self, unit: &'a str) -> BoxFuture<'a, ()>;
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Timeouts {
    pub init: Duration,
    pub list: Duration,
    pub call: Duration,
}

impl Default for Timeouts {
    fn default() -> Self {
        Self {
            init: Duration::from_secs(60),
            list: Duration::from_secs(30),
            call: Duration::from_secs(300),
        }
    }
}

pub fn unit_name(worktree: &WtName, server: &str) -> String {
    format!("neurox-mcp-{}-{server}.scope", worktree.id())
}

#[derive(Default)]
struct SlotState {
    installed: Option<LockedMcp>,
    client: Option<Arc<McpClient>>,
    tools: Option<Vec<Tool>>,
    starts: VecDeque<Instant>,
}

/// One server of one worktree.
pub struct ServerSlot {
    pub config: ServerConfig,
    unit: String,
    state: tokio::sync::Mutex<SlotState>,
}

impl ServerSlot {
    /// The realized package, installed once per worktree run.
    pub async fn installed(&self, launcher: &dyn Launcher) -> Result<LockedMcp, RpcError> {
        let mut st = self.state.lock().await;
        if let Some(l) = &st.installed {
            return Ok(l.clone());
        }
        let l = launcher.install(&self.config).await?;
        st.installed = Some(l.clone());
        Ok(l)
    }

    /// The running client; starts the server (again) if needed.
    /// `make_spec` is called only when a process is started.
    pub async fn client(
        &self,
        launcher: &dyn Launcher,
        timeouts: Timeouts,
        redactor: Arc<Redactor>,
        make_spec: impl FnOnce() -> Result<LaunchSpec, RpcError>,
    ) -> Result<Arc<McpClient>, RpcError> {
        let mut st = self.state.lock().await;
        if let Some(c) = &st.client {
            if c.is_alive() {
                return Ok(Arc::clone(c));
            }
            tracing::warn!(server = %self.config.name, unit = %self.unit, "MCP server exited; starting it again");
            c.kill();
            st.client = None;
            st.tools = None;
        }
        let now = Instant::now();
        while st
            .starts
            .front()
            .is_some_and(|t| now.duration_since(*t) > RESTART_WINDOW)
        {
            st.starts.pop_front();
        }
        if st.starts.len() >= MAX_STARTS {
            return Err(crate::util::failed(format!(
                "MCP server {} exited {MAX_STARTS} times within {}s; not starting it again \
                 until the worktree is resumed",
                self.config.name,
                RESTART_WINDOW.as_secs()
            )));
        }
        st.starts.push_back(now);
        let spec = make_spec()?;
        launcher.stop(&spec.unit).await;
        let child = launcher.spawn(&spec).map_err(|e| {
            crate::util::failed(format!("starting MCP server {}: {e}", self.config.name))
        })?;
        drop(spec);
        let (client, init) = McpClient::start(&self.config.name, child, redactor, timeouts.init)
            .await
            .map_err(|e| crate::util::failed(format!("MCP server {}: {e}", self.config.name)))?;
        tracing::info!(
            server = %self.config.name,
            unit = %self.unit,
            name = %init.server_info.name,
            version = %init.server_info.version,
            protocol = %init.protocol_version,
            "MCP server started"
        );
        let client = Arc::new(client);
        st.client = Some(Arc::clone(&client));
        st.tools = None;
        Ok(client)
    }

    /// The server's tools (cached until it restarts or announces a change).
    pub async fn tools(
        &self,
        client: &McpClient,
        timeout: Duration,
    ) -> Result<Vec<Tool>, RpcError> {
        let changed = client.take_tools_changed();
        if !changed {
            if let Some(t) = &self.state.lock().await.tools {
                return Ok(t.clone());
            }
        }
        let tools = client
            .list_tools(timeout)
            .await
            .map_err(|e| crate::util::failed(format!("MCP server {}: {e}", self.config.name)))?;
        self.state.lock().await.tools = Some(tools.clone());
        Ok(tools)
    }

    async fn shutdown(&self, launcher: &dyn Launcher) {
        let client = self.state.lock().await.client.take();
        if let Some(c) = client {
            c.kill();
        }
        launcher.stop(&self.unit).await;
    }
}

/// The servers of one worktree.
pub struct WorktreeServers {
    slots: BTreeMap<String, Arc<ServerSlot>>,
    /// Servers whose `mcp_add` approval was refused during this run.
    refused: Mutex<HashSet<String>>,
}

impl WorktreeServers {
    pub fn slot(&self, server: &str) -> Option<Arc<ServerSlot>> {
        self.slots.get(server).cloned()
    }

    pub fn slots(&self) -> Vec<Arc<ServerSlot>> {
        self.slots.values().cloned().collect()
    }

    pub fn is_refused(&self, server: &str) -> bool {
        lock(&self.refused).contains(server)
    }

    pub fn refuse(&self, server: &str) {
        lock(&self.refused).insert(server.to_owned());
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

pub struct Gateway {
    launcher: RwLock<Arc<dyn Launcher>>,
    timeouts: RwLock<Timeouts>,
    worktrees: Mutex<HashMap<String, Arc<WorktreeServers>>>,
    /// Pending `mcp_add` approvals by server key, so one is asked at a time.
    pending_adds: Mutex<HashMap<approved::ServerKey, i64>>,
}

impl Gateway {
    pub fn new(launcher: Arc<dyn Launcher>) -> Self {
        Self {
            launcher: RwLock::new(launcher),
            timeouts: RwLock::new(Timeouts::default()),
            worktrees: Mutex::new(HashMap::new()),
            pending_adds: Mutex::new(HashMap::new()),
        }
    }

    /// For tests: another launcher.
    pub fn set_launcher(&self, launcher: Arc<dyn Launcher>) {
        *self
            .launcher
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = launcher;
    }

    pub fn set_timeouts(&self, t: Timeouts) {
        *self
            .timeouts
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = t;
    }

    pub fn launcher(&self) -> Arc<dyn Launcher> {
        Arc::clone(
            &self
                .launcher
                .read()
                .unwrap_or_else(std::sync::PoisonError::into_inner),
        )
    }

    pub fn timeouts(&self) -> Timeouts {
        *self
            .timeouts
            .read()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn servers(&self, worktree: &WtName) -> Option<Arc<WorktreeServers>> {
        lock(&self.worktrees).get(&worktree.id()).cloned()
    }

    /// Registers the servers of a worktree (first one wins if two callers
    /// race).
    pub fn set_servers(
        &self,
        worktree: &WtName,
        configs: Vec<ServerConfig>,
    ) -> Arc<WorktreeServers> {
        let entry = Arc::new(WorktreeServers {
            slots: configs
                .into_iter()
                .map(|c| {
                    let slot = ServerSlot {
                        unit: unit_name(worktree, &c.name),
                        config: c,
                        state: tokio::sync::Mutex::new(SlotState::default()),
                    };
                    (slot.config.name.clone(), Arc::new(slot))
                })
                .collect(),
            refused: Mutex::new(HashSet::new()),
        });
        Arc::clone(lock(&self.worktrees).entry(worktree.id()).or_insert(entry))
    }

    /// Stops every server of a worktree (stop, rm, agent exit). Must be
    /// called inside the tokio runtime.
    pub fn stop_worktree(&self, worktree: &WtName) {
        let Some(entry) = lock(&self.worktrees).remove(&worktree.id()) else {
            return;
        };
        let launcher = self.launcher();
        let name = worktree.clone();
        tokio::spawn(async move {
            for slot in entry.slots.values() {
                slot.shutdown(launcher.as_ref()).await;
            }
            if !entry.slots.is_empty() {
                tracing::info!(worktree = %name, "MCP servers stopped");
            }
        });
    }

    pub(crate) fn pending_add(&self, key: &approved::ServerKey) -> Option<i64> {
        lock(&self.pending_adds).get(key).copied()
    }

    /// Runs `create` (which opens the approval request) unless a request for
    /// `key` is already pending; returns the pending request's id.
    pub(crate) fn pending_add_or(
        &self,
        key: &approved::ServerKey,
        create: impl FnOnce() -> Result<i64, RpcError>,
    ) -> Result<(i64, bool), RpcError> {
        let mut map = lock(&self.pending_adds);
        if let Some(id) = map.get(key) {
            return Ok((*id, false));
        }
        let id = create()?;
        map.insert(key.clone(), id);
        Ok((id, true))
    }

    pub(crate) fn pending_add_done(&self, key: &approved::ServerKey) {
        lock(&self.pending_adds).remove(key);
    }
}
