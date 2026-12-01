//! The restricted API agents reach from inside their sandbox
//! (docs/decisions/0006). agentd identifies the worktree by the socket a
//! request arrives on, so no method takes a worktree name.

use serde::{Deserialize, Serialize};

use crate::api::Method;

/// Directory of the agent socket inside the sandbox.
pub const SANDBOX_AGENT_DIR: &str = "/run/neurox/agent";
/// Socket file name inside that directory.
pub const AGENT_SOCKET_NAME: &str = "agent.sock";

/// Path of the agent socket inside the sandbox.
pub fn sandbox_socket_path() -> String {
    format!("{SANDBOX_AGENT_DIR}/{AGENT_SOCKET_NAME}")
}

macro_rules! method {
    ($(#[$doc:meta])* $ty:ident, $name:literal, $params:ty => $result:ty) => {
        $(#[$doc])*
        #[derive(Debug, Clone, Copy)]
        pub struct $ty;
        impl Method for $ty {
            const NAME: &'static str = $name;
            type Params = $params;
            type Result = $result;
        }
    };
}

/// What the shell hook knows about the last command.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ShellInfo {
    pub cwd: String,
    pub last_cmd: String,
    pub exit_code: i32,
}

/// The short state summary given to an agent (docs/spec.md §10). Values are
/// preformatted strings, exactly as in the spec example; only anomalies are
/// listed in `events`.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentContext {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub shell: Option<ShellInfo>,
    pub system: SystemSummary,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub gpu: Option<GpuSummary>,
    /// e.g. `"00:48 OOM kill: rustc (pid 4312, worktree login-fix)"`.
    pub events: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SystemSummary {
    /// `"23%"`
    pub cpu: String,
    /// `"14.2/16 GB"`
    pub mem: String,
    /// `"/ 91%"`
    pub disk: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct GpuSummary {
    pub name: String,
    /// `"22.1/24 GB"`
    pub vram: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandFinished {
    pub command: String,
    pub exit_code: i32,
    pub cwd: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CommandAck {
    /// Present when the command failed: what to show the agent.
    pub context: Option<AgentContext>,
    /// The same failure repeated `wt.retry_limit` times; the agent is being
    /// stopped and a human is notified.
    pub retry_limit_reached: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointParams {
    pub reason: String,
    /// Skip deduplication and rate limiting.
    #[serde(default)]
    pub force: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckpointResult {
    /// The new snapshot, or `None` when skipped.
    pub snapshot: Option<String>,
    pub skipped_reason: Option<String>,
}

/// One `[verify]` entry of `project.toml`, in file order.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyStep {
    pub name: String,
    pub command: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifySpec {
    pub steps: Vec<VerifyStep>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyResult {
    pub name: String,
    pub command: String,
    pub exit_code: i32,
    /// Last lines of combined output.
    pub output_tail: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyReport {
    pub results: Vec<VerifyResult>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VerifyOutcome {
    pub passed: bool,
    pub retry_limit_reached: bool,
}

/// An agent asks a human for permission (ADR 0007).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRequest {
    pub kind: crate::api::ApprovalKind,
    /// What will happen.
    pub summary: String,
    /// Why the agent wants it.
    pub reason: String,
    #[serde(default)]
    pub details: Option<String>,
}

/// The human's answer. A denial is also returned as the error
/// `APPROVAL_DENIED` by actions that cannot proceed.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalAnswer {
    pub id: i64,
    pub status: crate::api::ApprovalStatus,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PushParams {
    /// Why the agent wants to push.
    pub reason: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrCreateParams {
    pub title: String,
    pub body: String,
    #[serde(default)]
    pub draft: bool,
}

method!(
    /// Ask a human; waits for the decision.
    RequestApproval, "agent.request_approval", ApprovalRequest => ApprovalAnswer
);
method!(
    /// Push this worktree's branch, after approval; agentd holds the token.
    Push, "agent.push", PushParams => ApprovalAnswer
);
method!(
    /// Push and open a pull request, after approval.
    PrCreate, "agent.pr_create", PrCreateParams => crate::api::PrInfo
);

method!(
    /// Fresh state summary for this worktree.
    Context, "agent.context", () => AgentContext
);
method!(
    /// Shell hook: a command finished.
    CommandFinishedNotify, "agent.command_finished", CommandFinished => CommandAck
);
method!(
    /// Take a checkpoint before changing files.
    Checkpoint, "agent.checkpoint", CheckpointParams => CheckpointResult
);
method!(
    /// The verification commands of this worktree.
    VerifySpecGet, "agent.verify_spec", () => VerifySpec
);
method!(
    /// Results of running the verification commands.
    VerifyReportSubmit, "agent.verify_report", VerifyReport => VerifyOutcome
);

// ------------------------------------- tools of the built-in MCP server (M5)
//
// `neurox mcp serve` runs inside the sandbox and turns each MCP tool call
// into one of these requests (docs/decisions/0009). Every call is recorded
// in the MCP call log by agentd.

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentEventsParams {
    /// Unix time; default: the last hour.
    #[serde(default)]
    pub since: Option<i64>,
    /// Default 100.
    #[serde(default)]
    pub limit: Option<u32>,
    /// Include events of other worktrees and the whole system (default:
    /// this worktree and system-wide events only).
    #[serde(default)]
    pub all: bool,
}

/// One process of this worktree (its cgroup).
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ProcessInfo {
    pub pid: u32,
    pub ppid: u32,
    /// `R`, `S`, `D`, `Z`, ...
    pub state: String,
    pub command: String,
    pub rss_bytes: u64,
    /// CPU time used so far.
    pub cpu_seconds: f64,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotCreateParams {
    #[serde(default)]
    pub reason: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotRollbackParams {
    /// Default: the latest snapshot.
    #[serde(default)]
    pub snapshot: Option<String>,
}

/// A child worktree `<self>/<name>` (spec §7: within the parent's budget
/// and network policy).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildCreateParams {
    /// Last component only; the full name is `<self>/<name>`.
    pub name: String,
    pub prompt: Option<String>,
    /// Default: the parent's adapter.
    #[serde(default)]
    pub agent: Option<String>,
    /// Default: what is left of the parent's budget.
    #[serde(default)]
    pub budget: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ChildStatusParams {
    /// A child's last component; default: this worktree and all children.
    #[serde(default)]
    pub name: Option<String>,
}

/// A tool of an external MCP server reachable through the gateway.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayTool {
    pub server: String,
    /// The tool as the server defines it; listed to the agent as
    /// `<server>__<name>` ([`crate::mcp::TOOL_SEPARATOR`]).
    pub tool: crate::mcp::Tool,
    /// Policy for this tool: allow, ask or deny. Denied tools are not
    /// listed.
    pub decision: crate::api::Decision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GatewayCallParams {
    pub server: String,
    pub tool: String,
    #[serde(default)]
    pub arguments: Option<serde_json::Value>,
}

/// Recorded call of a built-in tool (`neurox mcp serve` reports it so that
/// every call is in the log, spec §9).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BuiltinCallReport {
    pub tool: String,
    pub arguments: Option<serde_json::Value>,
    pub is_error: bool,
    pub result: String,
    pub duration_ms: i64,
}

method!(
    /// `system_state`: resources, GPU and recent anomalies.
    SystemState, "agent.system_state", () => crate::api::SystemStatus
);
method!(
    /// `system_events`: events over a period.
    SystemEventsGet, "agent.system_events", AgentEventsParams => Vec<crate::api::SysEvent>
);
method!(
    /// `processes`: processes of this worktree.
    Processes, "agent.processes", () => Vec<ProcessInfo>
);
method!(
    /// `snapshot_create`: an explicit checkpoint.
    SnapshotCreate, "agent.snapshot_create", SnapshotCreateParams => crate::api::SnapshotInfo
);
method!(
    /// Snapshots of this worktree, oldest first.
    SnapshotList, "agent.snapshot_list", () => Vec<crate::api::SnapshotInfo>
);
method!(
    /// `snapshot_rollback`: restore this worktree's files to a snapshot.
    SnapshotRollback, "agent.snapshot_rollback", SnapshotRollbackParams => crate::api::SnapshotInfo
);
method!(
    /// `wt_create`: start a child worktree.
    ChildCreate, "agent.wt_create", ChildCreateParams => crate::api::WtInfo
);
method!(
    /// `wt_status`: this worktree and its children.
    ChildStatus, "agent.wt_status", ChildStatusParams => Vec<crate::api::WtSummary>
);
method!(
    /// Tools of the project's external MCP servers.
    GatewayTools, "agent.mcp_tools", () => Vec<GatewayTool>
);
method!(
    /// Call an external tool; `ask` tools wait for approval first.
    GatewayCall, "agent.mcp_call", GatewayCallParams => crate::mcp::CallToolResult
);
method!(
    /// Record a built-in tool call in the MCP call log.
    BuiltinCallLog, "agent.mcp_log", BuiltinCallReport => ()
);

// ------------------------------------------- virtual display (M6, ADR 0010)

/// The worktree's display is up; agentd reaches its X server through this
/// process (as the sandbox sees it, the pid of Xvfb).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayInfo {
    /// Xvfb's pid inside the sandbox's pid namespace.
    pub pid: u32,
    /// X display number (always 0 today).
    pub display: u32,
}

method!(
    /// Report a started virtual display.
    DisplayStarted, "agent.display_started", DisplayInfo => ()
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn context_serializes_like_the_spec_example() -> Result<(), serde_json::Error> {
        let ctx = AgentContext {
            shell: Some(ShellInfo {
                cwd: "~/projects/myapp".into(),
                last_cmd: "cargo build".into(),
                exit_code: 137,
            }),
            system: SystemSummary {
                cpu: "23%".into(),
                mem: "14.2/16 GB".into(),
                disk: "/ 91%".into(),
            },
            gpu: None,
            events: vec!["00:48 OOM kill: rustc (pid 4312, worktree login-fix)".into()],
        };
        let json = serde_json::to_value(&ctx)?;
        assert_eq!(json["shell"]["exit_code"], 137);
        assert_eq!(json["system"]["mem"], "14.2/16 GB");
        assert!(json.get("gpu").is_none());
        assert_eq!(serde_json::from_value::<AgentContext>(json)?, ctx);
        Ok(())
    }
}
