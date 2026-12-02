//! M3 operations on [`Daemon`]: the approval gate, the network gate,
//! secrets, project network rules and external actions (ADR 0007).

use std::sync::Arc;
use std::time::Duration;

use neurox_core::agent_api::{ApprovalAnswer, ApprovalRequest, PrCreateParams};
use neurox_core::api::{
    error_code, Approval, ApprovalKind, ApprovalStatus, Decision, MergeResult, NetworkRule,
    PolicyEntry, PrInfo, ReviewMergeParams, ReviewPrParams, Secret, SecretInfo, WtStatus,
};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::approval::NewApproval;
use crate::daemon::{api_err, Daemon};
use crate::db::{StatusChange, WtRecord};
use crate::proxy::{self, NetworkGate};
use crate::util::{self, io_failed};

/// How long an agent's request waits for a human.
pub(crate) const AGENT_WAIT: Duration = Duration::from_secs(30 * 60);
/// How long an automatic push (`wt.auto_push`) waits for a human: nobody
/// is watching a finished worktree, so a day.
const AUTO_PUSH_WAIT: Duration = Duration::from_secs(24 * 3600);
/// Secret used for pushes and pull requests.
pub const GITHUB_TOKEN: &str = "GITHUB_TOKEN";

/// Closes a pending request whose requester stopped waiting.
struct PendingGuard {
    daemon: Arc<Daemon>,
    id: i64,
    worktree: Option<WtName>,
    armed: bool,
}

impl Drop for PendingGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        let note = Some("the requester stopped waiting".to_owned());
        if let Err(e) = self.daemon.approvals.decide(self.id, false, note) {
            tracing::debug!(id = self.id, error = %e.message, "closing abandoned request");
        }
        if let Some(name) = &self.worktree {
            self.daemon.set_waiting(name, false);
        }
    }
}

fn denied(a: &Approval) -> RpcError {
    let note = a
        .note
        .as_deref()
        .map(|n| format!(" ({n})"))
        .unwrap_or_default();
    let mut e = RpcError::new(
        error_code::APPROVAL_DENIED,
        format!("request #{} was {}{note}: {}", a.id, a.status, a.summary),
    );
    e.data = Some(serde_json::json!({ "id": a.id }));
    e
}

impl Daemon {
    // ------------------------------------------------------------ the gate

    /// Applies the policy for `req.kind`; for `ask`, queues the request,
    /// marks the worktree `waiting_approval` and waits for a human.
    /// `Err(APPROVAL_DENIED)` unless approved.
    pub(crate) async fn gate(
        self: &Arc<Self>,
        req: NewApproval,
        timeout: Duration,
    ) -> Result<Approval, RpcError> {
        match self.approvals.policy(req.kind)? {
            Decision::Allow => {
                self.approvals
                    .record(req, ApprovalStatus::Approved, Some("allowed by policy"))
            }
            Decision::Deny => {
                let a =
                    self.approvals
                        .record(req, ApprovalStatus::Denied, Some("denied by policy"))?;
                Err(denied(&a))
            }
            Decision::Ask => {
                let a = self.approvals.request(req)?;
                // If the waiting future is dropped (the proxy's client hung
                // up), close the request and leave `waiting_approval`.
                let mut guard = PendingGuard {
                    daemon: Arc::clone(self),
                    id: a.id,
                    worktree: a.worktree.clone(),
                    armed: true,
                };
                if let Some(name) = &a.worktree {
                    self.set_waiting(name, true);
                    let _ = self.db().map(|mut db| {
                        db.add_event(
                            name,
                            util::now(),
                            "approval",
                            &format!("waiting for approval #{}: {}", a.id, a.summary),
                        )
                    });
                }
                tracing::info!(id = a.id, kind = %a.kind, summary = %a.summary, "approval requested");
                let done = self.approvals.wait(a.id, timeout).await;
                guard.armed = false;
                if let Some(name) = &a.worktree {
                    self.set_waiting(name, false);
                }
                let done = done?;
                if done.status == ApprovalStatus::Approved {
                    Ok(done)
                } else {
                    Err(denied(&done))
                }
            }
        }
    }

    /// `running` ↔ `waiting_approval` while requests of the worktree pend.
    pub(crate) fn set_waiting(&self, name: &WtName, waiting: bool) {
        let Ok(rec) = self
            .db()
            .and_then(|db| db.get(name).map_err(RpcError::from))
        else {
            return;
        };
        let pending = self.approvals.pending_count(name).unwrap_or(0);
        let next = match (rec.info.status, waiting, pending) {
            (WtStatus::Running, true, _) => WtStatus::WaitingApproval,
            (WtStatus::WaitingApproval, false, 0) => WtStatus::Running,
            _ => return,
        };
        if let Ok(mut db) = self.db() {
            let _ = db.transition(name, next, util::now(), StatusChange::default());
        }
    }

    /// Records an action a human started (their command is the approval).
    pub(crate) fn user_approved(&self, req: NewApproval) -> Result<Approval, RpcError> {
        self.approvals
            .record(req, ApprovalStatus::Approved, Some("started by the user"))
    }

    /// The proxy's decision for one worktree (ADR 0007 "Network ask flow").
    pub fn network_gate(self: &Arc<Self>, name: &WtName) -> NetworkGate {
        let weak = Arc::downgrade(self);
        let name = name.clone();
        Arc::new(move |host: String, port: u16| {
            let weak = weak.clone();
            let name = name.clone();
            Box::pin(async move {
                let Some(daemon) = weak.upgrade() else {
                    return proxy::Decision::Deny("agentd is shutting down".to_owned());
                };
                daemon.network_decision(&name, &host, port).await
            })
        })
    }

    async fn network_decision(
        self: &Arc<Self>,
        name: &WtName,
        host: &str,
        port: u16,
    ) -> proxy::Decision {
        let project = match self
            .db()
            .and_then(|db| db.get(name).map_err(RpcError::from))
        {
            Ok(rec) => rec.info.repo,
            Err(e) => return proxy::Decision::Deny(e.message),
        };
        match self
            .netrules
            .decide(&project, host, &self.policy, self.cfg.network.default)
        {
            Decision::Allow => proxy::Decision::Allow(format!("{host} is allowed")),
            Decision::Deny => {
                proxy::Decision::Deny(format!("{host} is denied by the network policy"))
            }
            Decision::Ask => {
                let req = NewApproval {
                    worktree: Some(name.clone()),
                    kind: ApprovalKind::Network,
                    summary: format!("connect to {host}:{port}"),
                    reason: "a program in the worktree opened a connection".to_owned(),
                    permissions: vec!["network".to_owned()],
                    details: None,
                    requested_by: "agent".to_owned(),
                };
                let timeout = Duration::from_secs(self.cfg.network.ask_timeout_secs);
                match self.gate(req, timeout).await {
                    Ok(a) => {
                        let _ = self.netrules.set(&project, host, Decision::Allow);
                        proxy::Decision::Allow(format!("{host} approved (#{})", a.id))
                    }
                    Err(e) => {
                        // Remember explicit denials so the agent is not asked again.
                        if e.message.contains(" was denied") {
                            let _ = self.netrules.set(&project, host, Decision::Deny);
                        }
                        proxy::Decision::Deny(e.message)
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------- approve

    pub fn approve_list(&self, all: bool) -> Result<Vec<Approval>, RpcError> {
        self.approvals.list(all)
    }

    pub fn approve_show(&self, id: i64) -> Result<Approval, RpcError> {
        self.approvals.get(id)
    }

    pub fn approve_decide(
        &self,
        id: i64,
        approve: bool,
        note: Option<String>,
    ) -> Result<Approval, RpcError> {
        let a = self.approvals.decide(id, approve, note)?;
        tracing::info!(id, status = %a.status, "approval decided");
        Ok(a)
    }

    pub fn policy_get(&self) -> Result<Vec<PolicyEntry>, RpcError> {
        self.approvals.policies()
    }

    pub fn policy_set(&self, entry: PolicyEntry) -> Result<PolicyEntry, RpcError> {
        self.approvals.set_policy(entry.kind, entry.decision)
    }

    // ------------------------------------------------------------- secrets

    pub fn secret_set(&self, name: &str, value: &Secret) -> Result<SecretInfo, RpcError> {
        crate::secrets::SecretStore::validate_name(name)
            .map_err(|e| api_err(RpcError::INVALID_PARAMS, e))?;
        if value.expose().is_empty() {
            return Err(api_err(RpcError::INVALID_PARAMS, "empty secret"));
        }
        let info = self
            .secrets
            .set(name, value)
            .map_err(io_failed("storing secret"))?;
        tracing::info!(name, "secret stored");
        Ok(info)
    }

    pub fn secret_rm(&self, name: &str) -> Result<(), RpcError> {
        if self
            .secrets
            .delete(name)
            .map_err(io_failed("removing secret"))?
        {
            Ok(())
        } else {
            Err(api_err(
                error_code::NOT_FOUND,
                format!("no secret named {name}"),
            ))
        }
    }

    pub fn secret_list(&self) -> Result<Vec<SecretInfo>, RpcError> {
        self.secrets.list().map_err(io_failed("listing secrets"))
    }

    // ---------------------------------------------------- project network

    async fn project_root(&self, repo: &std::path::Path) -> Result<std::path::PathBuf, RpcError> {
        Ok(self
            .git
            .out(repo, &["rev-parse", "--show-toplevel"])
            .await?
            .into())
    }

    pub async fn project_network_set(
        &self,
        repo: &std::path::Path,
        pattern: &str,
        decision: Decision,
    ) -> Result<NetworkRule, RpcError> {
        let pattern = crate::netrules::validate_pattern(pattern)
            .map_err(|e| api_err(RpcError::INVALID_PARAMS, e))?;
        let project = self.project_root(repo).await?;
        self.netrules.set(&project, &pattern, decision)
    }

    pub async fn project_network_list(
        &self,
        repo: &std::path::Path,
    ) -> Result<Vec<NetworkRule>, RpcError> {
        let project = self.project_root(repo).await?;
        self.netrules.list(&project)
    }

    // ---------------------------------------------------- external actions

    fn github_token(&self) -> Result<Secret, RpcError> {
        self.secrets
            .get(GITHUB_TOKEN)
            .map_err(io_failed("reading GITHUB_TOKEN"))?
            .ok_or_else(|| {
                api_err(
                    error_code::INVALID_STATE,
                    "no GITHUB_TOKEN; store one with `neurox secret set GITHUB_TOKEN`",
                )
            })
    }

    async fn base_branch(&self, rec: &WtRecord) -> Result<String, RpcError> {
        let parent_branch = rec
            .info
            .name
            .parent()
            .and_then(|p| self.db().ok().and_then(|db| db.get(&p).ok()))
            .map(|p| p.info.branch);
        crate::github::base_branch(&self.git, rec, parent_branch.as_deref()).await
    }

    async fn diff_summary(&self, rec: &WtRecord) -> Option<String> {
        crate::review::diff(&self.git, rec)
            .await
            .ok()
            .map(|d| d.diff)
    }

    pub async fn review_pr(self: &Arc<Self>, p: ReviewPrParams) -> Result<PrInfo, RpcError> {
        let rec = self.db()?.get(&p.name)?;
        let token = self.github_token()?;
        let base = self.base_branch(&rec).await?;
        self.user_approved(NewApproval {
            worktree: Some(p.name.clone()),
            kind: ApprovalKind::PrCreate,
            summary: format!(
                "push {} and open a pull request into {base}",
                rec.info.branch
            ),
            reason: "neurox review pr".to_owned(),
            permissions: vec![GITHUB_TOKEN.to_owned()],
            details: self.diff_summary(&rec).await,
            requested_by: "user".to_owned(),
        })?;
        let pr = crate::github::create_pr(
            &self.git,
            &self.cfg.github,
            &rec,
            &token,
            &base,
            p.title.as_deref(),
            p.body.as_deref(),
            p.draft,
        )
        .await?;
        self.db()?.add_event(
            &p.name,
            util::now(),
            "pr",
            &format!("pull request {}", pr.url),
        )?;
        Ok(pr)
    }

    pub async fn review_merge(
        self: &Arc<Self>,
        p: ReviewMergeParams,
    ) -> Result<MergeResult, RpcError> {
        let rec = self.db()?.get(&p.name)?;
        let base = self.base_branch(&rec).await?;
        self.user_approved(NewApproval {
            worktree: Some(p.name.clone()),
            kind: ApprovalKind::Merge,
            summary: format!("merge {} into {base}", rec.info.branch),
            reason: "neurox review merge".to_owned(),
            permissions: vec![],
            details: self.diff_summary(&rec).await,
            requested_by: "user".to_owned(),
        })?;
        let mut result = crate::github::merge(&self.git, &rec, &base).await?;
        if !result.merged && p.resolve && rec.info.status.is_live() {
            let message = format!(
                "Merging your branch into {base} conflicts in: {}. Merge {base} into your branch, resolve the conflicts, run the verification, and say when done.",
                result.conflicts.join(", ")
            );
            self.send(&p.name, message).await?;
            result.message = format!(
                "{} — asked the agent to resolve the conflicts",
                result.message
            );
        }
        let event = if result.merged {
            "merged"
        } else {
            "merge_conflict"
        };
        self.db()?
            .add_event(&p.name, util::now(), event, &result.message)?;
        Ok(result)
    }

    // ------------------------------------------------------- agent requests

    pub(crate) async fn agent_request_approval(
        self: &Arc<Self>,
        name: &WtName,
        req: ApprovalRequest,
    ) -> Result<ApprovalAnswer, RpcError> {
        // `mcp_call` approvals belong to one gateway call and are created by
        // the gateway only (ADR 0009); an agent cannot open one itself.
        if req.kind == ApprovalKind::McpCall {
            return Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "mcp_call approvals are requested by calling the tool itself",
            ));
        }
        let new = NewApproval {
            worktree: Some(name.clone()),
            kind: req.kind,
            summary: req.summary,
            reason: req.reason,
            permissions: vec![],
            details: req.details,
            requested_by: "agent".to_owned(),
        };
        let a = match self.gate(new, AGENT_WAIT).await {
            Ok(a) => a,
            Err(e) if e.code == error_code::APPROVAL_DENIED => {
                // An answer, not a failure: report the final state.
                let id = e.data.as_ref().and_then(|d| d["id"].as_i64());
                let Some(a) = id.and_then(|id| self.approvals.get(id).ok()) else {
                    return Err(e);
                };
                return Ok(ApprovalAnswer {
                    id: a.id,
                    status: a.status,
                    note: a.note,
                });
            }
            Err(e) => return Err(e),
        };
        Ok(ApprovalAnswer {
            id: a.id,
            status: a.status,
            note: a.note,
        })
    }

    pub(crate) async fn agent_push(
        self: &Arc<Self>,
        name: &WtName,
        reason: String,
    ) -> Result<ApprovalAnswer, RpcError> {
        self.push_with_approval(name, reason, "agent", AGENT_WAIT)
            .await
    }

    /// `wt.auto_push` (ADR 0012): after a worktree finished, push its branch
    /// through the same approval gate as an agent's push. Runs in the
    /// background; the outcome is recorded as a worktree event.
    pub(crate) fn auto_push(self: &Arc<Self>, name: &WtName) {
        let enabled = self
            .db()
            .and_then(|db| db.setting("wt.auto_push").map_err(RpcError::from))
            .is_ok_and(|s| s.value == "true");
        if !enabled {
            return;
        }
        let daemon = Arc::clone(self);
        let name = name.clone();
        tokio::spawn(async move {
            let reason = "the worktree finished and wt.auto_push is on".to_owned();
            let result = daemon
                .push_with_approval(&name, reason, "agentd", AUTO_PUSH_WAIT)
                .await;
            let message = match &result {
                Ok(_) => "automatic push done".to_owned(),
                Err(e) => format!("automatic push not done: {}", e.message),
            };
            tracing::info!(%name, "{message}");
            if let Ok(mut db) = daemon.db() {
                let _ = db.add_event(&name, util::now(), "push", &message);
            }
        });
    }

    async fn push_with_approval(
        self: &Arc<Self>,
        name: &WtName,
        reason: String,
        requested_by: &str,
        wait: Duration,
    ) -> Result<ApprovalAnswer, RpcError> {
        let rec = self.db()?.get(name)?;
        let a = self
            .gate(
                NewApproval {
                    worktree: Some(name.clone()),
                    kind: ApprovalKind::GitPush,
                    summary: format!("push {} to origin", rec.info.branch),
                    reason,
                    permissions: vec![GITHUB_TOKEN.to_owned()],
                    details: self.diff_summary(&rec).await,
                    requested_by: requested_by.to_owned(),
                },
                wait,
            )
            .await?;
        let token = self
            .secrets
            .get(GITHUB_TOKEN)
            .map_err(io_failed("reading GITHUB_TOKEN"))?;
        crate::github::push(&self.git, &rec, token.as_ref()).await?;
        self.db()?
            .add_event(name, util::now(), "push", &a.summary)?;
        Ok(ApprovalAnswer {
            id: a.id,
            status: a.status,
            note: a.note,
        })
    }

    pub(crate) async fn agent_pr_create(
        self: &Arc<Self>,
        name: &WtName,
        p: PrCreateParams,
    ) -> Result<PrInfo, RpcError> {
        let rec = self.db()?.get(name)?;
        let token = self.github_token()?;
        let base = self.base_branch(&rec).await?;
        self.gate(
            NewApproval {
                worktree: Some(name.clone()),
                kind: ApprovalKind::PrCreate,
                summary: format!(
                    "open a pull request \"{}\" from {} into {base}",
                    p.title, rec.info.branch
                ),
                reason: p.body.chars().take(2000).collect(),
                permissions: vec![GITHUB_TOKEN.to_owned()],
                details: self.diff_summary(&rec).await,
                requested_by: "agent".to_owned(),
            },
            AGENT_WAIT,
        )
        .await?;
        let pr = crate::github::create_pr(
            &self.git,
            &self.cfg.github,
            &rec,
            &token,
            &base,
            Some(&p.title),
            Some(&p.body),
            p.draft,
        )
        .await?;
        self.db()?
            .add_event(name, util::now(), "pr", &format!("pull request {}", pr.url))?;
        Ok(pr)
    }
}
