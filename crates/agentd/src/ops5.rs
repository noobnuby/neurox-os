//! M5 operations on [`Daemon`]: the agent side of the built-in MCP tools
//! (`neurox mcp serve`, ADR 0009) and the MCP call log. Every method here
//! acts on the worktree the agent socket belongs to, never on one named in
//! the request.

use std::path::{Path, PathBuf};
use std::sync::Arc;

use neurox_core::agent_api::{
    AgentEventsParams, BuiltinCallReport, ChildCreateParams, ChildStatusParams, ProcessInfo,
};
use neurox_core::api::{
    error_code, Decision, McpCallRecord, McpCallsParams, SnapshotInfo, SysEvent, SystemStatus,
    WtCreateParams, WtInfo, WtSummary,
};
use neurox_core::mcp::BUILTIN_SERVER;
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::daemon::{api_err, Daemon};
use crate::mcplog::{self, NewCall};
use crate::usage;
use crate::util;

/// Longest snapshot reason an agent may give.
const MAX_REASON: usize = 200;

/// The built-in MCP server agents start from their MCP config: the `neurox`
/// binary next to agentd (both are in the package's `bin/` in the Nix
/// store, which the sandbox can read and execute, like `NEUROX_HOOK`).
pub fn mcp_server_command(agentd_exe: &Path) -> PathBuf {
    agentd_exe.with_file_name("neurox")
}

/// Arguments of [`mcp_server_command`].
pub const MCP_SERVER_ARGS: [&str; 2] = ["mcp", "serve"];

/// `<parent>/<name>`; `name` must be one segment.
pub(crate) fn child_name(parent: &WtName, name: &str) -> Result<WtName, RpcError> {
    if name.contains('/') {
        return Err(api_err(
            RpcError::INVALID_PARAMS,
            format!(
                "child name {name:?} must be one segment (no '/'); it is created under {parent}/"
            ),
        ));
    }
    WtName::parse(&format!("{parent}/{name}")).map_err(|e| {
        api_err(
            RpcError::INVALID_PARAMS,
            format!("child name {name:?}: {e}"),
        )
    })
}

/// Whether `parent` may get the child `child`: at most `max_depth` levels
/// below a top-level worktree and `max_children` direct children at once
/// (`existing` is every worktree there is).
pub(crate) fn check_child_limits(
    parent: &WtName,
    child: &WtName,
    existing: &[WtName],
    max_depth: u32,
    max_children: u32,
) -> Result<(), RpcError> {
    let depth = child.as_str().matches('/').count();
    if depth > max_depth as usize {
        return Err(api_err(
            error_code::INVALID_STATE,
            format!(
                "{child} would be {depth} levels below a top-level worktree; \
                 the limit is {max_depth} (setting wt.max_depth)"
            ),
        ));
    }
    let children = existing
        .iter()
        .filter(|w| w.parent().as_ref() == Some(parent))
        .count();
    if children >= max_children as usize {
        return Err(api_err(
            error_code::INVALID_STATE,
            format!(
                "{parent} already has {children} child worktrees; the limit is \
                 {max_children} (setting wt.max_children). Remove finished ones first"
            ),
        ));
    }
    Ok(())
}

/// The budget of a new child (docs/spec.md §7: within the parent's). With a
/// parent budget, the child gets at most what is left of it (the parent's
/// cost includes its children's), by default all of it, rounded down to
/// cents. Without one, the request stands (or the project default applies).
pub(crate) fn child_budget(
    parent_budget: Option<&str>,
    parent_cost: Option<f64>,
    requested: Option<&str>,
) -> Result<Option<String>, RpcError> {
    let requested_usd = requested
        .map(usage::parse_budget)
        .transpose()
        .map_err(|e| api_err(RpcError::INVALID_PARAMS, e))?;
    let Some(limit) = parent_budget.and_then(|b| usage::parse_budget(b).ok()) else {
        return Ok(requested.map(str::to_owned));
    };
    let remaining = limit - parent_cost.unwrap_or(0.0);
    let remaining_cents = (remaining * 100.0).floor() / 100.0;
    if remaining_cents <= 0.0 {
        return Err(api_err(
            error_code::BUDGET_EXCEEDED,
            format!("nothing is left of this worktree's ${limit:.2} budget for a child"),
        ));
    }
    match (requested, requested_usd) {
        (Some(text), Some(usd)) => {
            if usd > remaining + 1e-9 {
                return Err(api_err(
                    RpcError::INVALID_PARAMS,
                    format!(
                        "budget ${usd:.2} exceeds the ${remaining_cents:.2} left of this worktree's ${limit:.2} budget"
                    ),
                ));
            }
            Ok(Some(text.to_owned()))
        }
        _ => Ok(Some(format!("{remaining_cents:.2}usd"))),
    }
}

/// Whether `candidate` is `me` or one of its descendants.
fn in_family(me: &WtName, candidate: &WtName) -> bool {
    candidate == me
        || candidate
            .as_str()
            .strip_prefix(me.as_str())
            .is_some_and(|rest| rest.starts_with('/'))
}

impl Daemon {
    // ------------------------------------------------------------- system

    pub(crate) fn agent_system_state(&self, name: &WtName) -> Result<SystemStatus, RpcError> {
        self.collector.status_for(name)
    }

    pub(crate) fn agent_system_events(
        &self,
        name: &WtName,
        params: &AgentEventsParams,
    ) -> Result<Vec<SysEvent>, RpcError> {
        self.collector.agent_events(name, params)
    }

    pub(crate) async fn agent_processes(
        &self,
        name: &WtName,
    ) -> Result<Vec<ProcessInfo>, RpcError> {
        let collector = Arc::clone(&self.collector);
        let unit = name.unit();
        tokio::task::spawn_blocking(move || collector.processes(&unit))
            .await
            .map_err(|e| util::failed(format!("listing processes: {e}")))
    }

    // ---------------------------------------------------------- snapshots

    pub(crate) async fn agent_snapshot_create(
        &self,
        name: &WtName,
        reason: Option<String>,
    ) -> Result<SnapshotInfo, RpcError> {
        let reason = reason
            .map(|r| r.trim().chars().take(MAX_REASON).collect::<String>())
            .filter(|r| !r.is_empty())
            .unwrap_or_else(|| "agent checkpoint".to_owned());
        self.snap_create(name, Some(reason)).await
    }

    pub(crate) fn agent_snapshot_list(&self, name: &WtName) -> Result<Vec<SnapshotInfo>, RpcError> {
        let mut list = self.snap_list(name)?;
        // Newest first from the store; the tool lists oldest first.
        list.reverse();
        Ok(list)
    }

    /// Restores the checkout (not the agent's home) to a snapshot while the
    /// agent runs. The current state is checkpointed first, so the rollback
    /// itself can be undone.
    pub(crate) async fn agent_snapshot_rollback(
        &self,
        name: &WtName,
        id: Option<String>,
    ) -> Result<SnapshotInfo, RpcError> {
        let _guard = self.lifecycle.lock().await;
        let rec = self.db()?.get(name)?;
        // Resolve "latest" before the safety checkpoint becomes the latest.
        let target = self.snapshots.find(name, id.as_deref())?.info.id;
        let saved = self.auto_checkpoint(&rec, "before agent rollback").await;
        let snap = self
            .snapshots
            .rollback_checkout(&self.git, &rec, &self.wt_dir(name), Some(&target))
            .await?;
        let message = match saved {
            Some(s) => format!(
                "agent rolled back to snapshot {} ({}); previous state saved as {}",
                snap.id, snap.reason, s.id
            ),
            None => format!(
                "agent rolled back to snapshot {} ({})",
                snap.id, snap.reason
            ),
        };
        self.db()?
            .add_event(name, util::now(), "rollback", &message)?;
        Ok(snap)
    }

    // ----------------------------------------------------------- children

    /// `wt_create`: a child `<self>/<name>` in the same repository, from this
    /// worktree's branch, with this worktree's agent by default and within
    /// what is left of its budget. The network policy is the project's, so
    /// the child has the same one.
    pub(crate) async fn agent_wt_create(
        self: &Arc<Self>,
        name: &WtName,
        p: ChildCreateParams,
    ) -> Result<WtInfo, RpcError> {
        let child = child_name(name, &p.name)?;
        // The database handle is not Send: use it in a block, before any await.
        let parent = {
            let db = self.db()?;
            let limit = |key: &str, default: u32| {
                db.setting(key)
                    .ok()
                    .and_then(|e| e.value.parse().ok())
                    .unwrap_or(default)
            };
            let max_depth = limit("wt.max_depth", 3);
            let max_children = limit("wt.max_children", 10);
            let existing: Vec<WtName> = db.list()?.into_iter().map(|r| r.info.name).collect();
            check_child_limits(name, &child, &existing, max_depth, max_children)?;
            db.get(name)?
        };
        let rows = self.usage_rows(None, None)?;
        let cost = usage::cost_with_children(name, &rows);
        let budget = child_budget(parent.info.budget.as_deref(), cost, p.budget.as_deref())?;
        let info = self
            .create(WtCreateParams {
                name: child.clone(),
                prompt: p.prompt,
                agent: Some(p.agent.unwrap_or(parent.info.agent)),
                from: Some(parent.info.branch),
                budget,
                repo: parent.info.repo,
            })
            .await?;
        if let Ok(mut db) = self.db() {
            let _ = db.add_event(
                name,
                util::now(),
                "child_created",
                &format!("created child worktree {child}"),
            );
        }
        Ok(info)
    }

    /// `wt_status`: this worktree and its descendants, or one child.
    pub(crate) async fn agent_wt_status(
        &self,
        name: &WtName,
        p: ChildStatusParams,
    ) -> Result<Vec<WtSummary>, RpcError> {
        let only = p.name.as_deref().map(|n| child_name(name, n)).transpose()?;
        let rows: Vec<WtSummary> = self
            .list()
            .await?
            .into_iter()
            .filter(|s| match &only {
                Some(child) => s.info.name == *child,
                None => in_family(name, &s.info.name),
            })
            .collect();
        if let (Some(child), true) = (&only, rows.is_empty()) {
            return Err(api_err(
                error_code::NOT_FOUND,
                format!("child worktree {child} does not exist"),
            ));
        }
        Ok(rows)
    }

    // ------------------------------------------------------------ the log

    /// Records a built-in tool call reported by `neurox mcp serve`.
    pub(crate) fn agent_mcp_log(
        &self,
        name: &WtName,
        report: BuiltinCallReport,
    ) -> Result<(), RpcError> {
        let outcome = if report.is_error {
            mcplog::OUTCOME_ERROR
        } else {
            mcplog::OUTCOME_OK
        };
        let arguments = mcplog::summarize(
            report
                .arguments
                .as_ref()
                .unwrap_or(&serde_json::Value::Null),
            mcplog::SUMMARY_LEN,
        );
        let conn = mcplog::open(&self.cfg.db_path())?;
        let id = mcplog::insert(
            &conn,
            &NewCall {
                worktree: name.clone(),
                server: BUILTIN_SERVER.to_owned(),
                tool: report.tool,
                arguments,
                decision: Decision::Allow,
                approval_id: None,
                outcome: outcome.to_owned(),
            },
        )?;
        let (result, error) = if report.is_error {
            (None, Some(report.result.as_str()))
        } else {
            (Some(report.result.as_str()), None)
        };
        mcplog::finish(&conn, id, outcome, report.duration_ms.max(0), result, error)
    }

    /// `mcp.calls` (control API): the log, newest first.
    pub fn mcp_calls(&self, params: &McpCallsParams) -> Result<Vec<McpCallRecord>, RpcError> {
        let conn = mcplog::open(&self.cfg.db_path())?;
        mcplog::list(&conn, params)
    }

    /// Path of the built-in MCP server for this agentd.
    pub fn mcp_command(&self) -> PathBuf {
        mcp_server_command(&self.exe)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn mcp_server_is_next_to_agentd() {
        assert_eq!(
            mcp_server_command(Path::new("/nix/store/x-neurox/bin/agentd")),
            PathBuf::from("/nix/store/x-neurox/bin/neurox")
        );
    }

    #[test]
    fn child_limits() -> TestResult {
        let n = |s: &str| WtName::parse(s);
        let existing = vec![n("a")?, n("a/x")?, n("a/y")?, n("a/x/z")?, n("b")?];
        // Depth: a/b/c/d is 3 levels below `a`.
        assert!(check_child_limits(&n("a/b/c")?, &n("a/b/c/d")?, &existing, 3, 10).is_ok());
        let deep = check_child_limits(&n("a/b/c/d")?, &n("a/b/c/d/e")?, &existing, 3, 10);
        assert_eq!(deep.err().map(|e| e.code), Some(error_code::INVALID_STATE));
        // Only direct children count: `a` has x and y, not x/z.
        assert!(check_child_limits(&n("a")?, &n("a/w")?, &existing, 3, 3).is_ok());
        let full = check_child_limits(&n("a")?, &n("a/w")?, &existing, 3, 2);
        assert_eq!(full.err().map(|e| e.code), Some(error_code::INVALID_STATE));
        // A limit of 0 means agents cannot create children at all.
        assert!(check_child_limits(&n("b")?, &n("b/c")?, &existing, 0, 10).is_err());
        Ok(())
    }

    #[test]
    fn child_names() -> TestResult {
        let parent = WtName::parse("login-fix")?;
        assert_eq!(child_name(&parent, "tests")?.as_str(), "login-fix/tests");
        assert_eq!(
            child_name(&parent, "a/b").err().map(|e| e.code),
            Some(RpcError::INVALID_PARAMS)
        );
        assert!(child_name(&parent, "Bad").is_err());
        assert!(child_name(&parent, "").is_err());
        assert!(child_name(&parent, &"a".repeat(60)).is_err());
        Ok(())
    }

    #[test]
    fn child_budgets_stay_within_the_parent() -> TestResult {
        // No parent budget: the request stands.
        assert_eq!(child_budget(None, None, None)?, None);
        assert_eq!(
            child_budget(None, Some(3.0), Some("2usd"))?,
            Some("2usd".into())
        );
        // Default: what is left, rounded down to cents.
        assert_eq!(
            child_budget(Some("5usd"), Some(1.2345), None)?,
            Some("3.76usd".into())
        );
        assert_eq!(
            child_budget(Some("5usd"), None, None)?,
            Some("5.00usd".into())
        );
        assert_eq!(
            child_budget(Some("5usd"), Some(1.0), Some("4usd"))?,
            Some("4usd".into())
        );
        let over = child_budget(Some("5usd"), Some(1.0), Some("4.5usd"));
        assert_eq!(over.err().map(|e| e.code), Some(RpcError::INVALID_PARAMS));
        let spent = child_budget(Some("5usd"), Some(5.0), None);
        assert_eq!(
            spent.err().map(|e| e.code),
            Some(error_code::BUDGET_EXCEEDED)
        );
        let bad = child_budget(Some("5usd"), None, Some("five"));
        assert_eq!(bad.err().map(|e| e.code), Some(RpcError::INVALID_PARAMS));
        Ok(())
    }

    #[test]
    fn family_membership() -> TestResult {
        let me = WtName::parse("a")?;
        assert!(in_family(&me, &WtName::parse("a")?));
        assert!(in_family(&me, &WtName::parse("a/b")?));
        assert!(in_family(&me, &WtName::parse("a/b/c")?));
        assert!(!in_family(&me, &WtName::parse("ab")?));
        assert!(!in_family(&me, &WtName::parse("b/a")?));
        Ok(())
    }
}
