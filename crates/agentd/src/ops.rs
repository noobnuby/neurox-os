//! M2 operations on [`Daemon`]: system state, usage and budgets, snapshots,
//! review. The domain logic lives in the modules called here.

use std::sync::Arc;
use std::time::Duration;

use neurox_core::api::{
    error_code, ReviewCommentParams, ReviewDiff, Severity, SnapshotInfo, SysEvent, SysEventsParams,
    SysUsageParams, SystemStatus, UsageReport, UsageRow, WtInfo, WtStatus,
};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::daemon::{api_err, Daemon};
use crate::db::{StatusChange, WtRecord};
use crate::shim::Hello;
use crate::snapshot::CreateOptions;
use crate::usage::{self, BudgetState};
use crate::util;

/// How often budgets are checked.
const BUDGET_INTERVAL: Duration = Duration::from_secs(30);

impl Daemon {
    /// Starts event collection and the budget watch. Call once, inside the
    /// runtime, after recovery.
    pub fn start_background(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        let lister: crate::collector::UnitLister = Arc::new(move || {
            let Some(daemon) = weak.upgrade() else {
                return Vec::new();
            };
            daemon
                .db()
                .and_then(|db| db.list().map_err(RpcError::from))
                .map(|records| {
                    records
                        .into_iter()
                        .filter(|r| r.info.status.is_live())
                        .map(|r| {
                            let unit = r.info.name.unit();
                            (r.info.name, unit)
                        })
                        .collect()
                })
                .unwrap_or_default()
        });
        match self.approvals.expire_stale() {
            Ok(0) => {}
            Ok(n) => tracing::info!(
                count = n,
                "expired approval requests left from the previous run"
            ),
            Err(e) => tracing::warn!(error = %e.message, "expiring stale approval requests"),
        }
        self.collector.spawn(lister);
        self.spawn_budget_watch();
        self.spawn_auto_gc();
        self.spawn_gpu_queue();
    }

    // ------------------------------------------------------------- system

    pub fn sys_status(&self) -> Result<SystemStatus, RpcError> {
        let mut status = self.collector.status()?;
        self.gpus.annotate(&mut status);
        Ok(status)
    }

    pub fn sys_events(&self, params: &SysEventsParams) -> Result<Vec<SysEvent>, RpcError> {
        self.collector.events(params)
    }

    /// Records an agentd-level event (budget, retry limit) as a system event
    /// and a worktree event.
    pub(crate) fn raise(&self, name: &WtName, kind: &str, severity: Severity, message: &str) {
        if let Err(e) = self.collector.record(Some(name), kind, severity, message) {
            tracing::warn!(%name, kind, error = %e.message, "recording system event");
        }
        if let Ok(mut db) = self.db() {
            let _ = db.add_event(name, util::now(), kind, message);
        }
        tracing::warn!(%name, kind, "{message}");
    }

    // ---------------------------------------------------- usage and budget

    pub(crate) fn usage_rows(
        &self,
        since: Option<i64>,
        until: Option<i64>,
    ) -> Result<Vec<UsageRow>, RpcError> {
        let records = self.db()?.list()?;
        Ok(records
            .into_iter()
            .map(|rec| {
                let home = self.wt_dir(&rec.info.name).join("home");
                let usage =
                    usage::worktree_usage(&rec.info.agent, &home, &self.cfg.pricing, since, until);
                UsageRow {
                    budget_usd: rec
                        .info
                        .budget
                        .as_deref()
                        .and_then(|b| usage::parse_budget(b).ok()),
                    known: usage.is_some(),
                    usage: usage.unwrap_or_default(),
                    worktree: rec.info.name,
                    agent: rec.info.agent,
                }
            })
            .collect())
    }

    pub fn sys_usage(&self, params: &SysUsageParams) -> Result<UsageReport, RpcError> {
        Ok(usage::report(self.usage_rows(params.since, params.until)?))
    }

    /// Cost of each worktree including its children, for `wt list`.
    pub(crate) fn costs(&self) -> Vec<(WtName, Option<f64>)> {
        let Ok(rows) = self.usage_rows(None, None) else {
            return Vec::new();
        };
        rows.iter()
            .map(|r| {
                (
                    r.worktree.clone(),
                    usage::cost_with_children(&r.worktree, &rows),
                )
            })
            .collect()
    }

    /// Checks every budget once (docs/spec.md §14).
    pub async fn check_budgets(self: &Arc<Self>) {
        let Ok(rows) = self.usage_rows(None, None) else {
            return;
        };
        let Ok(records) = self.db().and_then(|db| db.list().map_err(RpcError::from)) else {
            return;
        };
        for rec in records.iter().filter(|r| r.info.status.is_live()) {
            let Some(budget) = rec
                .info
                .budget
                .as_deref()
                .and_then(|b| usage::parse_budget(b).ok())
            else {
                continue;
            };
            let Some(cost) = usage::cost_with_children(&rec.info.name, &rows) else {
                continue;
            };
            match usage::budget_state(cost, budget) {
                BudgetState::Ok => {}
                BudgetState::Warn => {
                    let already = self
                        .db()
                        .and_then(|db| db.events(&rec.info.name, 0).map_err(RpcError::from))
                        .map(|events| events.iter().any(|e| e.kind == "budget_warning"))
                        .unwrap_or(false);
                    if !already {
                        let message =
                            format!("cost ${cost:.2} reached 80% of the ${budget:.2} budget");
                        self.raise(
                            &rec.info.name,
                            "budget_warning",
                            Severity::Warning,
                            &message,
                        );
                    }
                }
                BudgetState::Exceeded => {
                    let message =
                        format!("cost ${cost:.2} reached the ${budget:.2} budget; agent stopped");
                    if let Err(e) = self
                        .stop_for(&rec.info.name, WtStatus::BudgetExceeded, &message)
                        .await
                    {
                        tracing::warn!(name = %rec.info.name, error = %e.message, "stopping over budget");
                    }
                    self.raise(&rec.info.name, "budget_exceeded", Severity::Error, &message);
                }
            }
        }
    }

    pub fn spawn_budget_watch(self: &Arc<Self>) {
        let daemon = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(BUDGET_INTERVAL);
            loop {
                tick.tick().await;
                daemon.check_budgets().await;
            }
        });
    }

    /// Stops a live agent and records why (budget, retry limit).
    pub(crate) async fn stop_for(
        self: &Arc<Self>,
        name: &WtName,
        status: WtStatus,
        why: &str,
    ) -> Result<WtInfo, RpcError> {
        let _guard = self.lifecycle.lock().await;
        let rec = self.db()?.get(name)?;
        if !rec.info.status.is_live() {
            return Ok(rec.info);
        }
        let change = StatusChange {
            error: Some(why.to_owned()),
            ..Default::default()
        };
        let info = self
            .db()?
            .transition(name, status, util::now(), change)?
            .info;
        self.stop_tasks(name);
        let _ = self.systemctl(&["stop", &name.unit()]).await;
        self.gpus.release(name);
        Ok(info)
    }

    /// `wt resume [--budget]`: a new budget is required to leave
    /// `budget_exceeded`, and must be above the current cost.
    pub async fn resume_with_budget(
        self: &Arc<Self>,
        name: &WtName,
        budget: Option<String>,
    ) -> Result<WtInfo, RpcError> {
        let _guard = self.lifecycle.lock().await;
        let rec = self.db()?.get(name)?;
        if let Some(budget) = &budget {
            let usd =
                usage::parse_budget(budget).map_err(|e| api_err(RpcError::INVALID_PARAMS, e))?;
            let rows = self.usage_rows(None, None)?;
            if let Some(cost) = usage::cost_with_children(name, &rows) {
                if cost >= usd {
                    return Err(api_err(
                        RpcError::INVALID_PARAMS,
                        format!("budget ${usd:.2} is not above the current cost ${cost:.2}"),
                    ));
                }
            }
            self.db()?.set_budget(name, Some(budget), util::now())?;
        } else if rec.info.status == WtStatus::BudgetExceeded {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!("{name} is over budget; resume with --budget <higher amount>"),
            ));
        }
        self.auto_checkpoint(&rec, "before resume").await;
        self.resume_locked(name).await
    }

    // ---------------------------------------------------------- snapshots

    /// Best-effort automatic checkpoint; failures are logged, not returned.
    pub(crate) async fn auto_checkpoint(
        &self,
        rec: &WtRecord,
        reason: &str,
    ) -> Option<SnapshotInfo> {
        let dir = self.wt_dir(&rec.info.name);
        if !dir.exists() {
            return None;
        }
        let opts = CreateOptions {
            auto: true,
            dedup: true,
        };
        match self
            .snapshots
            .create(&self.git, rec, &dir, reason, opts)
            .await
        {
            Ok(snap) => snap,
            Err(e) => {
                tracing::warn!(name = %rec.info.name, error = %e.message, "automatic checkpoint failed");
                None
            }
        }
    }

    pub fn snap_list(&self, name: &WtName) -> Result<Vec<SnapshotInfo>, RpcError> {
        self.db()?.get(name)?;
        self.snapshots.list(name)
    }

    pub async fn snap_create(
        &self,
        name: &WtName,
        reason: Option<String>,
    ) -> Result<SnapshotInfo, RpcError> {
        let rec = self.db()?.get(name)?;
        let reason = reason.unwrap_or_else(|| "manual".to_owned());
        let opts = CreateOptions {
            auto: false,
            dedup: false,
        };
        self.snapshots
            .create(&self.git, &rec, &self.wt_dir(name), &reason, opts)
            .await?
            .ok_or_else(|| util::failed("snapshot was skipped"))
    }

    pub async fn snap_rollback(
        &self,
        name: &WtName,
        id: Option<String>,
    ) -> Result<SnapshotInfo, RpcError> {
        let _guard = self.lifecycle.lock().await;
        let rec = self.db()?.get(name)?;
        let snap = self
            .snapshots
            .rollback(&self.git, &rec, &self.wt_dir(name), id.as_deref())
            .await?;
        let message = format!("rolled back to snapshot {} ({})", snap.id, snap.reason);
        self.db()?
            .add_event(name, util::now(), "rollback", &message)?;
        Ok(snap)
    }

    // -------------------------------------------------------------- review

    pub async fn review_diff(&self, name: &WtName) -> Result<ReviewDiff, RpcError> {
        let rec = self.db()?.get(name)?;
        crate::review::diff(&self.git, &rec).await
    }

    pub async fn review_comment(&self, p: ReviewCommentParams) -> Result<(), RpcError> {
        let rec = self.require_live(&p.name)?;
        crate::review::parse_location(&p.location)
            .map_err(|e| api_err(RpcError::INVALID_PARAMS, e))?;
        let message = crate::review::comment_message(&self.git, &rec, &p.location, &p.text).await?;
        self.auto_checkpoint(&rec, "before review comment").await;
        let mut stream = self
            .shim_connect(
                &p.name,
                &Hello::Send {
                    data: message,
                    submit: true,
                },
            )
            .await?;
        let mut sink = Vec::new();
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut sink),
        )
        .await;
        self.db()?.add_event(
            &p.name,
            util::now(),
            "review",
            &format!("comment on {}", p.location),
        )?;
        Ok(())
    }
}
