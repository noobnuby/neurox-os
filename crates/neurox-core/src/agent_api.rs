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
