//! Typed agentd API methods.
//!
//! Each method is a zero-sized type implementing [`Method`], which ties the
//! wire name to its parameter and result types so the client and server can
//! never disagree about them.

use std::fmt;
use std::path::PathBuf;

use serde::de::DeserializeOwned;
use serde::{Deserialize, Serialize};

use crate::names::WtName;

/// An agentd API method.
pub trait Method {
    /// JSON-RPC method name, `<namespace>.<verb>`.
    const NAME: &'static str;
    /// Parameters. `()` means the method takes none (`params` absent or null).
    type Params: Serialize + DeserializeOwned;
    /// Result returned on success.
    type Result: Serialize + DeserializeOwned;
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

/// Application error codes carried in JSON-RPC errors (outside the range
/// reserved by JSON-RPC).
pub mod error_code {
    pub const NOT_FOUND: i32 = 1001;
    pub const ALREADY_EXISTS: i32 = 1002;
    pub const INVALID_STATE: i32 = 1003;
    pub const NOT_LOGGED_IN: i32 = 1004;
    pub const FAILED: i32 = 1005;
    /// A human denied the action (CLI exit code 3).
    pub const APPROVAL_DENIED: i32 = 1006;
    /// The worktree is over its budget (CLI exit code 4).
    pub const BUDGET_EXCEEDED: i32 = 1007;
}

// ---------------------------------------------------------------- agentd

method!(
    /// Version of the running daemon and its API.
    Version, "agentd.version", () => VersionInfo
);

/// Version information reported by a component.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct VersionInfo {
    pub version: String,
    pub api_version: u32,
}

impl VersionInfo {
    /// Version information of the binary this crate is linked into.
    pub fn current() -> Self {
        Self {
            version: crate::VERSION.to_owned(),
            api_version: crate::API_VERSION,
        }
    }
}

// ------------------------------------------------------------- worktrees

/// Worktree status (docs/spec.md §6).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum WtStatus {
    Creating,
    /// Waiting for a free GPU (M7, ADR 0012).
    Queued,
    Running,
    WaitingApproval,
    Paused,
    BudgetExceeded,
    Failed,
    Done,
}

impl WtStatus {
    pub const ALL: [WtStatus; 8] = [
        WtStatus::Creating,
        WtStatus::Queued,
        WtStatus::Running,
        WtStatus::WaitingApproval,
        WtStatus::Paused,
        WtStatus::BudgetExceeded,
        WtStatus::Failed,
        WtStatus::Done,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            WtStatus::Creating => "creating",
            WtStatus::Queued => "queued",
            WtStatus::Running => "running",
            WtStatus::WaitingApproval => "waiting_approval",
            WtStatus::Paused => "paused",
            WtStatus::BudgetExceeded => "budget_exceeded",
            WtStatus::Failed => "failed",
            WtStatus::Done => "done",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|status| status.as_str() == s)
    }

    /// Allowed transitions, from the state table in docs/spec.md §6.
    pub fn can_become(self, next: WtStatus) -> bool {
        use WtStatus::*;
        matches!(
            (self, next),
            (Creating, Queued | Running | Failed)
                | (Queued, Running | Paused | Failed)
                | (
                    Running,
                    WaitingApproval | Paused | Done | Failed | BudgetExceeded
                )
                | (WaitingApproval, Running | Paused)
                // Resuming a GPU worktree waits for a free GPU like creating
                // one does (ADR 0012).
                | (Paused, Running | Queued)
                | (BudgetExceeded, Running | Paused | Queued)
                | (Failed, Running | Queued)
        )
    }

    /// Whether an agent process is expected to exist.
    pub fn is_live(self) -> bool {
        matches!(self, WtStatus::Running | WtStatus::WaitingApproval)
    }
}

impl fmt::Display for WtStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Stored state of a worktree.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtInfo {
    pub name: WtName,
    pub agent: String,
    pub status: WtStatus,
    /// Main repository (its working tree top level).
    pub repo: PathBuf,
    pub branch: String,
    /// Commit the worktree started from.
    pub base: String,
    /// Checked-out source inside the worktree subvolume.
    pub path: PathBuf,
    pub budget: Option<String>,
    pub created_at: i64,
    pub updated_at: i64,
    pub finished_at: Option<i64>,
    pub exit_code: Option<i32>,
    pub error: Option<String>,
}

/// Line changes relative to the base commit.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Changes {
    pub added: u64,
    pub removed: u64,
    /// Changed tracked files and new untracked files, repo-relative.
    pub files: Vec<String>,
}

/// A file also changed by other worktrees of the same repository.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Conflict {
    pub path: String,
    pub others: Vec<WtName>,
}

/// One row of `wt list`.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WtSummary {
    #[serde(flatten)]
    pub info: WtInfo,
    pub changes: Option<Changes>,
    pub conflicts: Vec<Conflict>,
    /// Cost in USD; `None` until cost tracking (M2) or when unknown.
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtCreateParams {
    pub name: WtName,
    pub prompt: Option<String>,
    /// Adapter name; defaults to the `agent.default` setting.
    pub agent: Option<String>,
    /// Starting point; defaults to the parent's branch or the repo's HEAD.
    pub from: Option<String>,
    pub budget: Option<String>,
    /// Any path inside the repository.
    pub repo: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtRef {
    pub name: WtName,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtSendParams {
    pub name: WtName,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtAttachParams {
    pub name: WtName,
    pub rows: u16,
    pub cols: u16,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtLogsParams {
    pub name: WtName,
    /// Return events with id greater than this.
    pub after_event: i64,
    /// Return transcript bytes from this offset; `None` skips the transcript.
    pub transcript_offset: Option<u64>,
}

/// A recorded worktree event.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Event {
    pub id: i64,
    pub ts: i64,
    pub kind: String,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtLogChunk {
    pub status: WtStatus,
    pub events: Vec<Event>,
    /// Raw terminal output (lossy UTF-8) starting at the requested offset.
    pub transcript: Option<String>,
    pub next_offset: u64,
}

method!(
    /// Create a worktree and start its agent.
    WtCreate, "wt.create", WtCreateParams => WtInfo
);
method!(
    /// List worktrees with changes and file-conflict warnings.
    WtList, "wt.list", () => Vec<WtSummary>
);
method!(
    /// Type a message into the agent's terminal.
    WtSend, "wt.send", WtSendParams => ()
);
method!(
    /// Events and transcript of a worktree.
    WtLogs, "wt.logs", WtLogsParams => WtLogChunk
);
method!(
    /// Stop the agent (`paused`).
    WtStop, "wt.stop", WtRef => WtInfo
);
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct WtResumeParams {
    pub name: WtName,
    /// New budget, e.g. `10usd` (needed to resume from `budget_exceeded`).
    #[serde(default)]
    pub budget: Option<String>,
}

method!(
    /// Restart the agent of a paused, failed or budget_exceeded worktree.
    WtResume, "wt.resume", WtResumeParams => WtInfo
);
method!(
    /// Delete a worktree; a final snapshot and the branch are kept.
    WtRm, "wt.rm", WtRef => ()
);
method!(
    /// Attach to the agent's terminal. On success the connection switches to
    /// [`crate::stream`] frames.
    WtAttach, "wt.attach", WtAttachParams => ()
);

// ---------------------------------------------------------------- agents

/// A credential. Never printed by `Debug`.
#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(transparent)]
pub struct Secret(String);

impl Secret {
    pub fn new(value: impl Into<String>) -> Self {
        Self(value.into())
    }
    pub fn expose(&self) -> &str {
        &self.0
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str("Secret(***)")
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentLoginParams {
    pub agent: String,
    pub credential: Secret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentRef {
    pub agent: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AgentInfo {
    pub name: String,
    pub description: String,
    pub needs_login: bool,
    pub logged_in: bool,
    pub is_default: bool,
}

method!(
    /// Store an agent credential (held only by agentd).
    AgentLogin, "agent.login", AgentLoginParams => AgentInfo
);
method!(
    AgentLogout, "agent.logout", AgentRef => AgentInfo
);
method!(
    AgentList, "agent.list", () => Vec<AgentInfo>
);

// ---------------------------------------------------------------- config

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigGetParams {
    /// `None` lists every key.
    pub key: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigEntry {
    pub key: String,
    pub value: String,
    pub description: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ConfigSetParams {
    pub key: String,
    pub value: String,
}

method!(
    ConfigGet, "config.get", ConfigGetParams => Vec<ConfigEntry>
);
method!(
    ConfigSet, "config.set", ConfigSetParams => ConfigEntry
);

// ---------------------------------------------------------------- system

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Severity {
    Info,
    Warning,
    Error,
}

/// Something that happened on the system (docs/spec.md §10 "상태 출처").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysEvent {
    pub id: i64,
    pub ts: i64,
    /// Worktree the event belongs to, if any.
    pub worktree: Option<WtName>,
    /// `oom_kill`, `disk`, `pressure`, `kernel`, `hardware`, `budget`, `retry_limit`, ...
    pub kind: String,
    pub severity: Severity,
    pub message: String,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct DiskUsage {
    pub mount: String,
    pub used_bytes: u64,
    pub total_bytes: u64,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct GpuStatus {
    pub name: String,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub utilization_percent: Option<f32>,
    /// Device index (`/dev/nvidia<N>`, `CUDA_VISIBLE_DEVICES`), M7.
    #[serde(default)]
    pub index: Option<u32>,
    /// Worktree the GPU queue assigned this GPU to (ADR 0012).
    #[serde(default)]
    pub worktree: Option<WtName>,
}

/// PSI `some avg10` values in percent.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Pressure {
    pub cpu: f32,
    pub memory: f32,
    pub io: f32,
}

/// `sys status`: resources and recent anomalies.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SystemStatus {
    pub cpu_percent: f32,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub disks: Vec<DiskUsage>,
    pub gpus: Vec<GpuStatus>,
    pub pressure: Pressure,
    /// Warnings and errors of the last 10 minutes.
    pub recent: Vec<SysEvent>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysEventsParams {
    /// Unix time; default: the last hour.
    pub since: Option<i64>,
    pub worktree: Option<WtName>,
    /// Default 200.
    pub limit: Option<u32>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysUsageParams {
    pub since: Option<i64>,
    pub until: Option<i64>,
}

/// Token usage; `cost_usd` is `None` when it cannot be computed.
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
    pub cache_write_tokens: u64,
    pub cache_read_tokens: u64,
    pub cost_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageRow {
    pub worktree: WtName,
    pub agent: String,
    /// `false` when the agent does not report usage ("알 수 없음").
    pub known: bool,
    pub usage: Usage,
    /// Budget in USD, if set.
    pub budget_usd: Option<f64>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct UsageReport {
    pub rows: Vec<UsageRow>,
    /// Per agent adapter.
    pub by_agent: Vec<(String, Usage)>,
    pub total: Usage,
}

method!(
    SysStatus, "sys.status", () => SystemStatus
);
method!(
    SysEvents, "sys.events", SysEventsParams => Vec<SysEvent>
);
method!(
    SysUsage, "sys.usage", SysUsageParams => UsageReport
);

// ------------------------------------------------- operations (M7, ADR 0012)

/// What to do with running worktrees before an update reboots.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RunningWorktrees {
    /// Wait until none is running (default).
    #[default]
    Wait,
    /// Stop them; they resume after the reboot when `wt.auto_resume` is on.
    Stop,
    /// Fail if any is running (the CLI asks the human, then retries).
    Refuse,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysUpdateParams {
    /// Flake to build the new system from; default `system.update_flake`.
    #[serde(default)]
    pub flake: Option<String>,
    /// A system already built (store path of a NixOS toplevel), for offline
    /// updates; skips building.
    #[serde(default)]
    pub system: Option<PathBuf>,
    #[serde(default)]
    pub running: RunningWorktrees,
    /// Give up waiting for running worktrees after this many seconds.
    #[serde(default)]
    pub timeout_secs: Option<u64>,
    /// Reboot into the new system as soon as it is installed.
    #[serde(default)]
    pub reboot: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum UpdateState {
    /// Nothing pending.
    Idle,
    /// Waiting for running worktrees.
    Waiting,
    Building,
    /// Installed as a one-shot boot entry; reboot to try it.
    ReadyToReboot,
    /// Booted into the new system; the health check has not passed yet.
    Trying,
    /// The new system passed the health check and is the default.
    Succeeded,
    /// The new system failed; the previous one is running again.
    RolledBack,
    Failed,
}

/// The last or current update.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateInfo {
    pub state: UpdateState,
    /// NixOS generation running now.
    pub current_generation: u64,
    /// Generation being tried or last tried.
    pub target_generation: Option<u64>,
    /// Store path of the target system.
    pub target_system: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub message: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysRollbackParams {
    /// Reboot right away (the CLI asks first unless `--yes`).
    #[serde(default)]
    pub reboot: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackInfo {
    pub from_generation: u64,
    pub to_generation: u64,
    pub reboot_required: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysGcParams {
    /// Only list what would be removed.
    #[serde(default)]
    pub dry_run: bool,
}

/// What `sys gc` removed (or would remove with `dry_run`).
#[derive(Debug, Clone, Default, PartialEq, Serialize, Deserialize)]
pub struct GcReport {
    pub dry_run: bool,
    /// `<worktree>/<snapshot id>`.
    pub snapshots: Vec<String>,
    /// Leftovers of removed worktrees.
    pub worktrees: Vec<String>,
    /// Dependency profiles no project references.
    pub profiles: Vec<String>,
    /// Bytes freed by the Nix store garbage collection.
    pub store_bytes_freed: u64,
    /// Root file system use before and after, in percent.
    pub disk_percent_before: f32,
    pub disk_percent_after: f32,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SysBackupParams {
    /// Directory to write the backup into (created if missing).
    pub to: PathBuf,
    /// Also export snapshots (`btrfs send`).
    #[serde(default)]
    pub snapshots: bool,
    /// Also copy the encrypted secret store (never the master key).
    #[serde(default)]
    pub include_secrets: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct BackupReport {
    /// The backup's own directory, `<to>/neurox-backup-<timestamp>`.
    pub path: PathBuf,
    /// Files written, relative to `path`.
    pub files: Vec<String>,
    pub bytes: u64,
    /// What was skipped and why (e.g. snapshots not on btrfs).
    #[serde(default)]
    pub warnings: Vec<String>,
}

method!(
    /// Build or take a new system, install it as a one-shot boot entry and
    /// (optionally) reboot into it; the old one stays the default until the
    /// new one passes its health check.
    SysUpdate, "sys.update", SysUpdateParams => UpdateInfo
);
method!(
    SysUpdateStatus, "sys.update_status", () => UpdateInfo
);
method!(
    /// Make the previous generation the default.
    SysRollback, "sys.rollback", SysRollbackParams => RollbackInfo
);
method!(
    SysGc, "sys.gc", SysGcParams => GcReport
);
method!(
    SysBackup, "sys.backup", SysBackupParams => BackupReport
);

// ------------------------------------------------------------- snapshots

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapshotInfo {
    /// `<unix-time>-<n>`, sortable.
    pub id: String,
    pub worktree: WtName,
    pub created_at: i64,
    pub reason: String,
    /// Commit checked out when the snapshot was taken.
    pub head: String,
    /// Taken automatically (hook, resume, review) rather than by request.
    pub auto: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapCreateParams {
    pub name: WtName,
    pub reason: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SnapRollbackParams {
    pub name: WtName,
    /// Snapshot id; default: the latest.
    pub snapshot: Option<String>,
}

method!(
    SnapList, "snap.list", WtRef => Vec<SnapshotInfo>
);
method!(
    SnapCreate, "snap.create", SnapCreateParams => SnapshotInfo
);
method!(
    /// Restore files, build outputs, HEAD and index to a snapshot.
    SnapRollback, "snap.rollback", SnapRollbackParams => SnapshotInfo
);

// ---------------------------------------------------------------- review

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewDiff {
    pub base: String,
    /// Unified diff: commits, uncommitted changes and untracked files.
    pub diff: String,
    pub changes: Changes,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewCommentParams {
    pub name: WtName,
    /// `path:line`, repository-relative.
    pub location: String,
    pub text: String,
}

method!(
    ReviewDiffGet, "review.diff", WtRef => ReviewDiff
);
method!(
    /// Send line-level feedback to the agent.
    ReviewComment, "review.comment", ReviewCommentParams => ()
);

// ------------------------------------------------------------- approvals

/// Kinds of outside-effect actions (docs/spec.md §11, ADR 0007).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    GitPush,
    PrCreate,
    Merge,
    Network,
    McpAdd,
    /// A call of an external MCP tool whose policy is `ask` (M5).
    McpCall,
    SkillChange,
    SystemChange,
    BudgetRaise,
}

impl ApprovalKind {
    pub const ALL: [ApprovalKind; 9] = [
        ApprovalKind::GitPush,
        ApprovalKind::PrCreate,
        ApprovalKind::Merge,
        ApprovalKind::Network,
        ApprovalKind::McpAdd,
        ApprovalKind::McpCall,
        ApprovalKind::SkillChange,
        ApprovalKind::SystemChange,
        ApprovalKind::BudgetRaise,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalKind::GitPush => "git_push",
            ApprovalKind::PrCreate => "pr_create",
            ApprovalKind::Merge => "merge",
            ApprovalKind::Network => "network",
            ApprovalKind::McpAdd => "mcp_add",
            ApprovalKind::McpCall => "mcp_call",
            ApprovalKind::SkillChange => "skill_change",
            ApprovalKind::SystemChange => "system_change",
            ApprovalKind::BudgetRaise => "budget_raise",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|k| k.as_str() == s)
    }
}

impl fmt::Display for ApprovalKind {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Policy for an action or a network host.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Decision {
    Allow,
    Ask,
    Deny,
}

impl Decision {
    pub fn as_str(self) -> &'static str {
        match self {
            Decision::Allow => "allow",
            Decision::Ask => "ask",
            Decision::Deny => "deny",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [Decision::Allow, Decision::Ask, Decision::Deny]
            .into_iter()
            .find(|d| d.as_str() == s)
    }
}

impl fmt::Display for Decision {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalStatus {
    Pending,
    Approved,
    Denied,
    Expired,
}

impl ApprovalStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            ApprovalStatus::Pending => "pending",
            ApprovalStatus::Approved => "approved",
            ApprovalStatus::Denied => "denied",
            ApprovalStatus::Expired => "expired",
        }
    }

    pub fn parse(s: &str) -> Option<Self> {
        [
            ApprovalStatus::Pending,
            ApprovalStatus::Approved,
            ApprovalStatus::Denied,
            ApprovalStatus::Expired,
        ]
        .into_iter()
        .find(|d| d.as_str() == s)
    }
}

impl fmt::Display for ApprovalStatus {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// An approval request (spec §11: what, why, with which permissions, diff).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Approval {
    pub id: i64,
    pub worktree: Option<WtName>,
    pub kind: ApprovalKind,
    /// What will happen, e.g. `push neurox/login-fix to origin`.
    pub summary: String,
    /// Why, in the words of whoever asked.
    pub reason: String,
    /// Which permissions or credentials the action uses, e.g. `GITHUB_TOKEN`.
    pub permissions: Vec<String>,
    /// Diff or other details; may be long.
    pub details: Option<String>,
    pub status: ApprovalStatus,
    /// `agent` or `user`.
    pub requested_by: String,
    pub created_at: i64,
    pub decided_at: Option<i64>,
    pub note: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApproveListParams {
    /// Include decided requests (default: pending only).
    #[serde(default)]
    pub all: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalRef {
    pub id: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ApprovalDecideParams {
    pub id: i64,
    pub note: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PolicyEntry {
    pub kind: ApprovalKind,
    pub decision: Decision,
}

method!(
    ApproveList, "approve.list", ApproveListParams => Vec<Approval>
);
method!(
    ApproveShow, "approve.show", ApprovalRef => Approval
);
method!(
    ApproveYes, "approve.yes", ApprovalDecideParams => Approval
);
method!(
    ApproveNo, "approve.no", ApprovalDecideParams => Approval
);
method!(
    ApprovePolicyGet, "approve.policy_get", () => Vec<PolicyEntry>
);
method!(
    ApprovePolicySet, "approve.policy_set", PolicyEntry => PolicyEntry
);

// --------------------------------------------------------------- network

/// A per-project network rule (ADR 0007; moves to project.toml in M4).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkRule {
    /// Repository top level.
    pub project: PathBuf,
    /// Exact host or `*.suffix`.
    pub pattern: String,
    pub decision: Decision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkRuleParams {
    /// Any path inside the repository.
    pub repo: PathBuf,
    pub pattern: String,
    pub decision: Decision,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct NetworkListParams {
    pub repo: PathBuf,
}

method!(
    ProjectNetworkSet, "project.network_set", NetworkRuleParams => NetworkRule
);
method!(
    ProjectNetworkList, "project.network_list", NetworkListParams => Vec<NetworkRule>
);

// --------------------------------------------------------------- secrets

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretSetParams {
    /// `[A-Z][A-Z0-9_]*`, e.g. `GITHUB_TOKEN`.
    pub name: String,
    pub value: Secret,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretRef {
    pub name: String,
}

/// Metadata only; values never leave agentd.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SecretInfo {
    pub name: String,
    pub updated_at: i64,
}

method!(
    SecretSet, "secret.set", SecretSetParams => SecretInfo
);
method!(
    SecretRm, "secret.rm", SecretRef => ()
);
method!(
    SecretList, "secret.list", () => Vec<SecretInfo>
);

// ------------------------------------------------------- external actions

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewPrParams {
    pub name: WtName,
    /// Default: the last commit subject of the branch.
    pub title: Option<String>,
    pub body: Option<String>,
    #[serde(default)]
    pub draft: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PrInfo {
    pub url: String,
    pub number: u64,
    pub branch: String,
    pub base: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ReviewMergeParams {
    pub name: WtName,
    /// On conflicts, ask the agent to resolve them instead of failing.
    #[serde(default)]
    pub resolve: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MergeResult {
    pub merged: bool,
    /// Merge commit, when merged.
    pub commit: Option<String>,
    /// Conflicting paths, when not merged.
    pub conflicts: Vec<String>,
    pub message: String,
}

method!(
    /// Push the branch and open a pull request (GitHub).
    ReviewPr, "review.pr", ReviewPrParams => PrInfo
);
method!(
    /// Merge the worktree branch into its base branch.
    ReviewMerge, "review.merge", ReviewMergeParams => MergeResult
);

// ------------------------------------------------------- project (M4)

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInitParams {
    /// Any path inside the repository.
    pub repo: PathBuf,
    /// Save the draft; without it the draft is only returned.
    #[serde(default)]
    pub write: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProjectInitResult {
    /// Where the file is (or would be) saved.
    pub path: PathBuf,
    /// The draft `project.toml`.
    pub content: String,
    /// What the repository looked like (e.g. `Cargo.toml → rust`).
    pub detected: Vec<String>,
    pub written: bool,
}

/// One locked package (docs/decisions/0008).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockedPackage {
    pub name: String,
    /// As written in `[deps]`, e.g. `3.11`.
    pub request: String,
    /// The exact version, e.g. `3.11.14`.
    pub version: String,
    /// The backend's identifier (a nixpkgs attribute).
    pub attr: String,
    /// The content-addressed location: the hash that makes the lock
    /// reproducible.
    pub store_path: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepInfo {
    pub name: String,
    pub request: String,
    /// `None` when `project.lock` does not cover this entry yet.
    pub locked: Option<LockedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepsAddParams {
    pub repo: PathBuf,
    pub name: String,
    /// Default `*` (any version).
    pub version: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepsRmParams {
    pub repo: PathBuf,
    pub name: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DepsRepoParams {
    pub repo: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct LockInfo {
    pub path: PathBuf,
    pub backend: String,
    pub source: String,
    pub packages: Vec<LockedPackage>,
    /// SHA-256 of the sorted store paths: equal locks give equal hashes.
    pub profile_hash: String,
}

method!(
    /// Draft a project.toml from the repository (saved only with `write`).
    ProjectInit, "project.init", ProjectInitParams => ProjectInitResult
);
method!(
    ProjectDepsAdd, "project.deps_add", DepsAddParams => Vec<DepInfo>
);
method!(
    ProjectDepsRm, "project.deps_rm", DepsRmParams => Vec<DepInfo>
);
method!(
    ProjectDepsList, "project.deps_list", DepsRepoParams => Vec<DepInfo>
);
method!(
    /// Resolve `[deps]` to exact versions and hashes; writes project.lock.
    ProjectDepsLock, "project.deps_lock", DepsRepoParams => LockInfo
);

// ------------------------------------------------------- mcp and skills (M5)

/// One `[mcp.<name>]` entry with its lock state.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpServerInfo {
    pub name: String,
    /// e.g. `github-mcp@1.4`.
    pub package: String,
    /// Secret names injected into this server's process only.
    pub secrets: Vec<String>,
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
    /// `None` when `project.lock` does not cover this entry yet.
    pub locked: Option<LockedPackage>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpAddParams {
    pub repo: PathBuf,
    pub name: String,
    pub package: String,
    #[serde(default)]
    pub secrets: Vec<String>,
    #[serde(default)]
    pub allow: Vec<String>,
    #[serde(default)]
    pub ask: Vec<String>,
    #[serde(default)]
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpRmParams {
    pub repo: PathBuf,
    pub name: String,
}

/// One recorded MCP tool call (spec §9 "모든 호출을 기록한다").
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallRecord {
    pub id: i64,
    pub ts: i64,
    pub worktree: WtName,
    /// [`crate::mcp::BUILTIN_SERVER`] for built-in tools.
    pub server: String,
    pub tool: String,
    /// Arguments, shortened; secret values never appear here.
    pub arguments: String,
    /// The policy decision.
    pub decision: Decision,
    pub approval_id: Option<i64>,
    /// `ok`, `error`, `denied` or `pending`.
    pub outcome: String,
    pub duration_ms: Option<i64>,
    /// Result, shortened.
    pub result: Option<String>,
    pub error: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct McpCallsParams {
    pub worktree: Option<WtName>,
    /// Default 200.
    pub limit: Option<u32>,
}

/// Where a skill comes from; later layers win on name clashes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum SkillLayer {
    System,
    User,
    Project,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillInfo {
    pub name: String,
    pub description: String,
    pub layer: SkillLayer,
    /// Directory containing `SKILL.md`.
    pub path: PathBuf,
    /// Hidden by a later layer with the same name.
    pub shadowed: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillAddParams {
    pub repo: PathBuf,
    /// A directory with a `SKILL.md`, copied into the project's skills.
    pub source: PathBuf,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SkillRmParams {
    pub repo: PathBuf,
    pub name: String,
}

method!(
    /// Add or replace `[mcp.<name>]` and lock its package.
    ProjectMcpAdd, "project.mcp_add", McpAddParams => Vec<McpServerInfo>
);
method!(
    ProjectMcpRm, "project.mcp_rm", McpRmParams => Vec<McpServerInfo>
);
method!(
    ProjectMcpList, "project.mcp_list", DepsRepoParams => Vec<McpServerInfo>
);
method!(
    /// Copy a skill into the project's local skills directory.
    ProjectSkillAdd, "project.skill_add", SkillAddParams => Vec<SkillInfo>
);
method!(
    ProjectSkillRm, "project.skill_rm", SkillRmParams => Vec<SkillInfo>
);
method!(
    /// Every skill an agent of this project gets, by layer.
    ProjectSkillList, "project.skill_list", DepsRepoParams => Vec<SkillInfo>
);
method!(
    /// The MCP call log, newest first.
    McpCalls, "mcp.calls", McpCallsParams => Vec<McpCallRecord>
);

// ----------------------------------------------------------- screen (M6)

/// A screenshot of a worktree's virtual display (docs/decisions/0010).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenImage {
    pub width: u32,
    pub height: u32,
    /// PNG, base64-encoded.
    pub png_base64: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenViewParams {
    pub name: WtName,
    /// Allow keyboard and mouse input (default: view only).
    #[serde(default)]
    pub control: bool,
}

/// Where the VNC relay listens on the host. It stays open while the
/// requesting connection stays open.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ScreenViewInfo {
    /// Always loopback; reach it over `ssh -L`.
    pub host: String,
    pub port: u16,
}

method!(
    /// Screenshot of the worktree's virtual display (for humans).
    ScreenCapture, "screen.capture", WtRef => ScreenImage
);
method!(
    /// Start a VNC relay to the worktree's display; it closes when this
    /// connection closes.
    ScreenView, "screen.view", ScreenViewParams => ScreenViewInfo
);

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn version_info_round_trips() -> Result<(), serde_json::Error> {
        let info = VersionInfo::current();
        let json = serde_json::to_value(&info)?;
        assert_eq!(json["version"], crate::VERSION);
        assert_eq!(json["api_version"], crate::API_VERSION);
        assert_eq!(serde_json::from_value::<VersionInfo>(json)?, info);
        Ok(())
    }

    #[test]
    fn unit_params_accept_null_only() {
        assert!(
            serde_json::from_value::<<Version as Method>::Params>(serde_json::Value::Null).is_ok()
        );
        assert!(
            serde_json::from_value::<<Version as Method>::Params>(serde_json::json!({"x": 1}))
                .is_err()
        );
    }

    #[test]
    fn status_strings_round_trip() -> Result<(), serde_json::Error> {
        for status in WtStatus::ALL {
            assert_eq!(WtStatus::parse(status.as_str()), Some(status));
            assert_eq!(serde_json::to_value(status)?, status.as_str());
        }
        Ok(())
    }

    #[test]
    fn transitions_follow_spec_table() {
        use WtStatus::*;
        assert!(Creating.can_become(Running));
        assert!(Running.can_become(Paused));
        assert!(Paused.can_become(Running));
        assert!(Failed.can_become(Running));
        assert!(!Done.can_become(Running));
        assert!(!Paused.can_become(Done));
        assert!(!Creating.can_become(Paused));
        assert!(!WaitingApproval.can_become(Done));
        assert!(Creating.can_become(Queued) && Queued.can_become(Running));
        assert!(Paused.can_become(Queued) && Queued.can_become(Paused));
        assert!(!Queued.can_become(Done) && !Running.can_become(Queued));
    }

    #[test]
    fn secrets_are_not_debug_printed() {
        let secret = Secret::new("sk-ant-very-secret");
        assert_eq!(format!("{secret:?}"), "Secret(***)");
        let params = AgentLoginParams {
            agent: "claude".into(),
            credential: secret,
        };
        assert!(!format!("{params:?}").contains("very-secret"));
    }
}
