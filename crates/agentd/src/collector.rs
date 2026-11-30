//! State collection (docs/spec.md §10 "상태 출처", ADR 0006): cgroup
//! `memory.events`, `/dev/kmsg`, PSI, `/proc`, disk usage, GPU.
//!
//! OWNER: M2 subagent "events". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use std::sync::Arc;

use neurox_core::agent_api::{AgentContext, ShellInfo};
use neurox_core::api::{Severity, SysEvent, SysEventsParams, SystemStatus};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::config::Config;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "";

/// Lists live worktrees and their systemd scope units.
pub type UnitLister = Arc<dyn Fn() -> Vec<(WtName, String)> + Send + Sync>;

pub struct Collector {
    _cfg: Config,
}

fn not_implemented() -> RpcError {
    crate::util::failed("not implemented yet (M2)")
}

impl Collector {
    pub fn new(cfg: &Config) -> Self {
        Self { _cfg: cfg.clone() }
    }

    /// Starts background sampling. Must be called inside the tokio runtime.
    pub fn spawn(self: &Arc<Self>, _units: UnitLister) {}

    /// Checks one worktree's cgroup right now (e.g. before answering an
    /// agent whose command just failed), so a fresh OOM kill is recorded.
    pub async fn scan_worktree(&self, _name: &WtName, _unit: &str) {}

    /// Records an event raised elsewhere in agentd (budget, retry limit...).
    pub fn record(
        &self,
        _worktree: Option<&WtName>,
        _kind: &str,
        _severity: Severity,
        _message: &str,
    ) -> Result<SysEvent, RpcError> {
        Err(not_implemented())
    }

    pub fn status(&self) -> Result<SystemStatus, RpcError> {
        Err(not_implemented())
    }

    pub fn events(&self, _params: &SysEventsParams) -> Result<Vec<SysEvent>, RpcError> {
        Err(not_implemented())
    }

    /// The spec §10 summary for one worktree: system numbers plus recent
    /// anomalies that concern it (its own events and system-wide ones).
    pub fn context(
        &self,
        _name: &WtName,
        _shell: Option<ShellInfo>,
    ) -> Result<AgentContext, RpcError> {
        Err(not_implemented())
    }
}
