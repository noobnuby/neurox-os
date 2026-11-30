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
    Running,
    WaitingApproval,
    Paused,
    BudgetExceeded,
    Failed,
    Done,
}

impl WtStatus {
    pub const ALL: [WtStatus; 7] = [
        WtStatus::Creating,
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
            (Creating, Running | Failed)
                | (
                    Running,
                    WaitingApproval | Paused | Done | Failed | BudgetExceeded
                )
                | (WaitingApproval, Running | Paused)
                | (Paused, Running)
                | (BudgetExceeded, Running | Paused)
                | (Failed, Running)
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
method!(
    /// Restart the agent of a paused or failed worktree.
    WtResume, "wt.resume", WtRef => WtInfo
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
