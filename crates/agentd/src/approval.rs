//! Approval queue and policy (docs/spec.md §11, ADR 0007).
//!
//! OWNER: M3 subagent "approvals". The public signatures below are used by
//! the rest of agentd and must not change without updating the callers.
//!
//! Requests live in the `approvals` table of agentd's database. A requester
//! that waits for a human is woken in-process through a `watch` channel per
//! request id; the database stays the source of truth, so every state change
//! is a single `UPDATE … WHERE status = 'pending'` and only one decision can
//! win.

use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Mutex, MutexGuard};
use std::time::Duration;

use neurox_core::api::{error_code, Approval, ApprovalKind, ApprovalStatus, Decision, PolicyEntry};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection, OptionalExtension};
use tokio::sync::watch;

use crate::config::Config;
use crate::util::{self, failed};

/// Tables owned by this module; executed by `Db::open`.
///
/// `permissions` is a JSON array of strings. `approval_policy` holds only
/// kinds whose policy was set; missing kinds are `ask`.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS approvals (
    id           INTEGER PRIMARY KEY AUTOINCREMENT,
    worktree     TEXT,
    kind         TEXT NOT NULL,
    summary      TEXT NOT NULL,
    reason       TEXT NOT NULL,
    permissions  TEXT NOT NULL,
    details      TEXT,
    status       TEXT NOT NULL,
    requested_by TEXT NOT NULL,
    created_at   INTEGER NOT NULL,
    decided_at   INTEGER,
    note         TEXT
);
CREATE INDEX IF NOT EXISTS approvals_status ON approvals (status, worktree);
CREATE TABLE IF NOT EXISTS approval_policy (
    kind     TEXT PRIMARY KEY,
    decision TEXT NOT NULL
);
";

/// Most rows `list(all = true)` returns.
const LIST_LIMIT: i64 = 200;

const COLUMNS: &str = "id, worktree, kind, summary, reason, permissions, details, status, \
                       requested_by, created_at, decided_at, note";

/// A request before it is stored.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewApproval {
    pub worktree: Option<WtName>,
    pub kind: ApprovalKind,
    pub summary: String,
    pub reason: String,
    pub permissions: Vec<String>,
    pub details: Option<String>,
    /// `agent` or `user`.
    pub requested_by: String,
}

pub struct Approvals {
    db_path: PathBuf,
    /// Wakes waiters of a request when it leaves `pending`.
    waiters: Mutex<HashMap<i64, watch::Sender<ApprovalStatus>>>,
}

fn db_err(e: rusqlite::Error) -> RpcError {
    failed(format!("approvals database: {e}"))
}

fn not_found(id: i64) -> RpcError {
    RpcError::new(error_code::NOT_FOUND, format!("no approval request #{id}"))
}

/// A row as stored, before parsing the enum and JSON columns.
struct RawRow {
    id: i64,
    worktree: Option<String>,
    kind: String,
    summary: String,
    reason: String,
    permissions: String,
    details: Option<String>,
    status: String,
    requested_by: String,
    created_at: i64,
    decided_at: Option<i64>,
    note: Option<String>,
}

impl RawRow {
    fn from_row(row: &rusqlite::Row<'_>) -> rusqlite::Result<Self> {
        Ok(Self {
            id: row.get(0)?,
            worktree: row.get(1)?,
            kind: row.get(2)?,
            summary: row.get(3)?,
            reason: row.get(4)?,
            permissions: row.get(5)?,
            details: row.get(6)?,
            status: row.get(7)?,
            requested_by: row.get(8)?,
            created_at: row.get(9)?,
            decided_at: row.get(10)?,
            note: row.get(11)?,
        })
    }

    fn into_approval(self) -> Result<Approval, RpcError> {
        let bad = |what: &str, value: &str| {
            failed(format!(
                "approval #{}: bad {what} {value:?} in database",
                self.id
            ))
        };
        let worktree = match &self.worktree {
            Some(w) => Some(WtName::parse(w).map_err(|_| bad("worktree", w))?),
            None => None,
        };
        let kind = ApprovalKind::parse(&self.kind).ok_or_else(|| bad("kind", &self.kind))?;
        let status =
            ApprovalStatus::parse(&self.status).ok_or_else(|| bad("status", &self.status))?;
        let permissions: Vec<String> = serde_json::from_str(&self.permissions)
            .map_err(|_| bad("permissions", &self.permissions))?;
        Ok(Approval {
            id: self.id,
            worktree,
            kind,
            summary: self.summary,
            reason: self.reason,
            permissions,
            details: self.details,
            status,
            requested_by: self.requested_by,
            created_at: self.created_at,
            decided_at: self.decided_at,
            note: self.note,
        })
    }
}

impl Approvals {
    pub fn new(cfg: &Config) -> Self {
        Self {
            db_path: cfg.db_path(),
            waiters: Mutex::new(HashMap::new()),
        }
    }

    fn conn(&self) -> Result<Connection, RpcError> {
        let conn = Connection::open(&self.db_path).map_err(db_err)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
        conn.execute_batch(SCHEMA).map_err(db_err)?;
        Ok(conn)
    }

    fn waiters(&self) -> MutexGuard<'_, HashMap<i64, watch::Sender<ApprovalStatus>>> {
        // The map stays consistent even if a holder panicked.
        self.waiters
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    /// Tells waiters of `id` (if any) about its new status.
    fn notify(&self, id: i64, status: ApprovalStatus) {
        if let Some(tx) = self.waiters().get(&id) {
            tx.send_replace(status);
        }
    }

    /// Policy for a kind (default `ask` for every kind).
    pub fn policy(&self, kind: ApprovalKind) -> Result<Decision, RpcError> {
        let stored: Option<String> = self
            .conn()?
            .query_row(
                "SELECT decision FROM approval_policy WHERE kind = ?1",
                params![kind.as_str()],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        match stored {
            None => Ok(Decision::Ask),
            Some(s) => Decision::parse(&s)
                .ok_or_else(|| failed(format!("bad policy {s:?} for {kind} in database"))),
        }
    }

    /// Every kind with its policy, in `ApprovalKind::ALL` order.
    pub fn policies(&self) -> Result<Vec<PolicyEntry>, RpcError> {
        ApprovalKind::ALL
            .into_iter()
            .map(|kind| {
                Ok(PolicyEntry {
                    kind,
                    decision: self.policy(kind)?,
                })
            })
            .collect()
    }

    pub fn set_policy(
        &self,
        kind: ApprovalKind,
        decision: Decision,
    ) -> Result<PolicyEntry, RpcError> {
        self.conn()?
            .execute(
                "INSERT INTO approval_policy (kind, decision) VALUES (?1, ?2)
                 ON CONFLICT (kind) DO UPDATE SET decision = excluded.decision",
                params![kind.as_str(), decision.as_str()],
            )
            .map_err(db_err)?;
        tracing::info!(%kind, %decision, "approval policy set");
        Ok(PolicyEntry { kind, decision })
    }

    fn insert(
        &self,
        req: NewApproval,
        status: ApprovalStatus,
        note: Option<&str>,
    ) -> Result<Approval, RpcError> {
        let permissions = serde_json::to_string(&req.permissions)
            .map_err(|e| failed(format!("encoding permissions: {e}")))?;
        let now = util::now();
        let decided_at = (status != ApprovalStatus::Pending).then_some(now);
        let conn = self.conn()?;
        conn.execute(
            "INSERT INTO approvals (worktree, kind, summary, reason, permissions, details, status,
                                    requested_by, created_at, decided_at, note)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11)",
            params![
                req.worktree.as_ref().map(WtName::as_str),
                req.kind.as_str(),
                req.summary,
                req.reason,
                permissions,
                req.details,
                status.as_str(),
                req.requested_by,
                now,
                decided_at,
                note,
            ],
        )
        .map_err(db_err)?;
        let id = conn.last_insert_rowid();
        Ok(Approval {
            id,
            worktree: req.worktree,
            kind: req.kind,
            summary: req.summary,
            reason: req.reason,
            permissions: req.permissions,
            details: req.details,
            status,
            requested_by: req.requested_by,
            created_at: now,
            decided_at,
            note: note.map(str::to_owned),
        })
    }

    /// Stores a request that is already decided (by policy or by the user).
    pub fn record(
        &self,
        req: NewApproval,
        status: ApprovalStatus,
        note: Option<&str>,
    ) -> Result<Approval, RpcError> {
        if status == ApprovalStatus::Pending {
            return Err(failed(
                "record() needs a decided status; use request() for pending ones",
            ));
        }
        let a = self.insert(req, status, note)?;
        tracing::info!(id = a.id, kind = %a.kind, status = %a.status, "approval recorded");
        Ok(a)
    }

    /// Stores a pending request.
    pub fn request(&self, req: NewApproval) -> Result<Approval, RpcError> {
        self.insert(req, ApprovalStatus::Pending, None)
    }

    /// Waits for a decision; marks the request `expired` after `timeout`.
    /// Returns the request in its final state.
    pub async fn wait(&self, id: i64, timeout: Duration) -> Result<Approval, RpcError> {
        // Subscribe before reading the database: a decision made after the
        // read still reaches us through the channel.
        let mut rx = {
            let mut waiters = self.waiters();
            waiters
                .entry(id)
                .or_insert_with(|| watch::channel(ApprovalStatus::Pending).0)
                .subscribe()
        };
        let result = self.wait_inner(id, timeout, &mut rx).await;
        drop(rx);
        {
            let mut waiters = self.waiters();
            if waiters.get(&id).is_some_and(|tx| tx.receiver_count() == 0) {
                waiters.remove(&id);
            }
        }
        result
    }

    async fn wait_inner(
        &self,
        id: i64,
        timeout: Duration,
        rx: &mut watch::Receiver<ApprovalStatus>,
    ) -> Result<Approval, RpcError> {
        let current = self.get(id)?;
        if current.status != ApprovalStatus::Pending {
            return Ok(current);
        }
        let decided = tokio::time::timeout(timeout, async {
            loop {
                if rx.changed().await.is_err() {
                    // The sender lives in the map while we hold a receiver;
                    // fall back to the database if it ever goes away.
                    return;
                }
                if *rx.borrow_and_update() != ApprovalStatus::Pending {
                    return;
                }
            }
        })
        .await;
        if decided.is_err() {
            let note = format!("no decision within {}s", timeout.as_secs());
            let changed = self
                .conn()?
                .execute(
                    "UPDATE approvals SET status = ?1, decided_at = ?2, note = ?3
                     WHERE id = ?4 AND status = 'pending'",
                    params![ApprovalStatus::Expired.as_str(), util::now(), note, id],
                )
                .map_err(db_err)?;
            if changed > 0 {
                tracing::info!(id, "approval request expired");
                self.notify(id, ApprovalStatus::Expired);
            }
        }
        self.get(id)
    }

    /// A human decides. Fails for unknown or already decided requests.
    pub fn decide(
        &self,
        id: i64,
        approve: bool,
        note: Option<String>,
    ) -> Result<Approval, RpcError> {
        let status = if approve {
            ApprovalStatus::Approved
        } else {
            ApprovalStatus::Denied
        };
        let changed = self
            .conn()?
            .execute(
                "UPDATE approvals SET status = ?1, decided_at = ?2, note = ?3
                 WHERE id = ?4 AND status = 'pending'",
                params![status.as_str(), util::now(), note, id],
            )
            .map_err(db_err)?;
        if changed == 0 {
            // Unknown ids fail with NOT_FOUND here.
            let current = self.get(id)?;
            return Err(RpcError::new(
                error_code::INVALID_STATE,
                format!(
                    "request #{id} is already {}; only pending requests can be decided",
                    current.status
                ),
            ));
        }
        self.notify(id, status);
        self.get(id)
    }

    pub fn get(&self, id: i64) -> Result<Approval, RpcError> {
        let raw = self
            .conn()?
            .query_row(
                &format!("SELECT {COLUMNS} FROM approvals WHERE id = ?1"),
                params![id],
                RawRow::from_row,
            )
            .optional()
            .map_err(db_err)?;
        raw.ok_or_else(|| not_found(id))?.into_approval()
    }

    /// Pending requests (or all, newest first).
    pub fn list(&self, all: bool) -> Result<Vec<Approval>, RpcError> {
        let conn = self.conn()?;
        let raws: Vec<RawRow> = if all {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {COLUMNS} FROM approvals ORDER BY created_at DESC, id DESC LIMIT ?1"
                ))
                .map_err(db_err)?;
            let rows = stmt
                .query_map(params![LIST_LIMIT], RawRow::from_row)
                .map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)?
        } else {
            let mut stmt = conn
                .prepare(&format!(
                    "SELECT {COLUMNS} FROM approvals WHERE status = 'pending' ORDER BY created_at, id"
                ))
                .map_err(db_err)?;
            let rows = stmt.query_map([], RawRow::from_row).map_err(db_err)?;
            rows.collect::<rusqlite::Result<_>>().map_err(db_err)?
        };
        raws.into_iter().map(RawRow::into_approval).collect()
    }

    /// Pending requests of one worktree.
    pub fn pending_count(&self, worktree: &WtName) -> Result<usize, RpcError> {
        let n: i64 = self
            .conn()?
            .query_row(
                "SELECT COUNT(*) FROM approvals WHERE worktree = ?1 AND status = 'pending'",
                params![worktree.as_str()],
                |row| row.get(0),
            )
            .map_err(db_err)?;
        Ok(usize::try_from(n).unwrap_or(0))
    }

    /// Marks every pending request `expired`. Called once at agentd start:
    /// nobody waits for requests of a previous run any more. Returns how
    /// many were expired.
    pub fn expire_stale(&self) -> Result<usize, RpcError> {
        let changed = self
            .conn()?
            .execute(
                "UPDATE approvals SET status = ?1, decided_at = ?2, note = ?3
                 WHERE status = 'pending'",
                params![
                    ApprovalStatus::Expired.as_str(),
                    util::now(),
                    "agentd restarted"
                ],
            )
            .map_err(db_err)?;
        if changed > 0 {
            tracing::info!(
                count = changed,
                "expired approval requests of a previous run"
            );
        }
        Ok(changed)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn approvals(dir: &tempfile::TempDir) -> Approvals {
        let cfg = Config {
            state_dir: dir.path().to_path_buf(),
            ..Config::default()
        };
        Approvals::new(&cfg)
    }

    fn req(
        wt: Option<&str>,
        kind: ApprovalKind,
        summary: &str,
    ) -> Result<NewApproval, Box<dyn std::error::Error>> {
        Ok(NewApproval {
            worktree: wt.map(WtName::parse).transpose()?,
            kind,
            summary: summary.to_owned(),
            reason: "because".to_owned(),
            permissions: vec!["GITHUB_TOKEN".to_owned()],
            details: Some("diff --git a/x b/x\n".to_owned()),
            requested_by: "agent".to_owned(),
        })
    }

    #[test]
    fn request_and_get_round_trip() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let new = req(Some("login-fix"), ApprovalKind::GitPush, "push")?;
        let stored = a.request(new.clone())?;
        assert_eq!(stored.status, ApprovalStatus::Pending);
        assert_eq!(stored.decided_at, None);
        let got = a.get(stored.id)?;
        assert_eq!(got, stored);
        assert_eq!(got.worktree, new.worktree);
        assert_eq!(got.permissions, vec!["GITHUB_TOKEN".to_owned()]);
        assert_eq!(got.details.as_deref(), Some("diff --git a/x b/x\n"));
        Ok(())
    }

    #[test]
    fn get_unknown_is_not_found() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let err = a.get(42).err().ok_or("expected an error")?;
        assert_eq!(err.code, error_code::NOT_FOUND);
        let err = a.decide(42, true, None).err().ok_or("expected an error")?;
        assert_eq!(err.code, error_code::NOT_FOUND);
        Ok(())
    }

    #[test]
    fn record_is_decided() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let r = a.record(
            req(None, ApprovalKind::Merge, "merge")?,
            ApprovalStatus::Approved,
            Some("started by the user"),
        )?;
        assert_eq!(r.status, ApprovalStatus::Approved);
        assert!(r.decided_at.is_some());
        assert_eq!(r.note.as_deref(), Some("started by the user"));
        assert_eq!(a.get(r.id)?, r);
        assert!(a.list(false)?.is_empty());
        assert!(a
            .record(
                req(None, ApprovalKind::Merge, "m")?,
                ApprovalStatus::Pending,
                None
            )
            .is_err());
        Ok(())
    }

    #[tokio::test]
    async fn decision_from_another_task_wakes_the_waiter() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = Arc::new(approvals(&dir));
        let r = a.request(req(Some("w"), ApprovalKind::GitPush, "push")?)?;
        let decider = {
            let a = Arc::clone(&a);
            let id = r.id;
            tokio::spawn(async move {
                tokio::time::sleep(Duration::from_millis(50)).await;
                a.decide(id, true, Some("ok".to_owned()))
            })
        };
        let done = a.wait(r.id, Duration::from_secs(10)).await?;
        assert_eq!(done.status, ApprovalStatus::Approved);
        assert_eq!(done.note.as_deref(), Some("ok"));
        assert!(done.decided_at.is_some());
        let decided = decider.await??;
        assert_eq!(decided.status, ApprovalStatus::Approved);
        assert!(a.waiters().is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn wait_returns_at_once_when_already_decided() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let r = a.request(req(None, ApprovalKind::Network, "connect")?)?;
        a.decide(r.id, false, None)?;
        let done = a.wait(r.id, Duration::from_secs(10)).await?;
        assert_eq!(done.status, ApprovalStatus::Denied);
        Ok(())
    }

    #[tokio::test]
    async fn timeout_expires_the_request() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let r = a.request(req(Some("w"), ApprovalKind::Network, "connect")?)?;
        let done = a.wait(r.id, Duration::from_millis(50)).await?;
        assert_eq!(done.status, ApprovalStatus::Expired);
        assert!(done.decided_at.is_some());
        assert!(done.note.is_some());
        let err = a
            .decide(r.id, true, None)
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, error_code::INVALID_STATE);
        assert_eq!(a.pending_count(&WtName::parse("w")?)?, 0);
        Ok(())
    }

    #[test]
    fn second_decision_fails() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let r = a.request(req(None, ApprovalKind::McpAdd, "add mcp")?)?;
        let first = a.decide(r.id, false, Some("no".to_owned()))?;
        assert_eq!(first.status, ApprovalStatus::Denied);
        let err = a
            .decide(r.id, true, None)
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, error_code::INVALID_STATE);
        assert!(err.message.contains("denied"), "{}", err.message);
        // The first decision stands.
        let now = a.get(r.id)?;
        assert_eq!(now.status, ApprovalStatus::Denied);
        assert_eq!(now.note.as_deref(), Some("no"));
        Ok(())
    }

    #[test]
    fn policy_defaults_to_ask_and_can_be_set() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        for kind in ApprovalKind::ALL {
            assert_eq!(a.policy(kind)?, Decision::Ask);
        }
        let entry = a.set_policy(ApprovalKind::Network, Decision::Allow)?;
        assert_eq!(
            entry,
            PolicyEntry {
                kind: ApprovalKind::Network,
                decision: Decision::Allow
            }
        );
        a.set_policy(ApprovalKind::Merge, Decision::Deny)?;
        a.set_policy(ApprovalKind::Merge, Decision::Ask)?;
        a.set_policy(ApprovalKind::GitPush, Decision::Deny)?;
        assert_eq!(a.policy(ApprovalKind::Network)?, Decision::Allow);
        let all = a.policies()?;
        let kinds: Vec<_> = all.iter().map(|e| e.kind).collect();
        assert_eq!(kinds, ApprovalKind::ALL.to_vec());
        let decisions: Vec<_> = all.iter().map(|e| e.decision).collect();
        assert_eq!(
            decisions,
            [
                Decision::Deny,  // git_push
                Decision::Ask,   // pr_create
                Decision::Ask,   // merge
                Decision::Allow, // network
                Decision::Ask,   // mcp_add
                Decision::Ask,   // mcp_call
                Decision::Ask,   // skill_change
                Decision::Ask,   // system_change
                Decision::Ask,   // budget_raise
            ]
        );
        // Persisted for a new instance on the same database.
        assert_eq!(
            approvals(&dir).policy(ApprovalKind::GitPush)?,
            Decision::Deny
        );
        Ok(())
    }

    #[test]
    fn list_orders_pending_oldest_first_and_all_newest_first() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let first = a.request(req(Some("w"), ApprovalKind::GitPush, "one")?)?;
        let second = a.request(req(Some("w"), ApprovalKind::PrCreate, "two")?)?;
        let decided = a.record(
            req(None, ApprovalKind::Merge, "three")?,
            ApprovalStatus::Approved,
            None,
        )?;
        let third = a.request(req(Some("v"), ApprovalKind::Network, "four")?)?;

        let pending: Vec<_> = a.list(false)?.into_iter().map(|x| x.id).collect();
        assert_eq!(pending, [first.id, second.id, third.id]);

        let all: Vec<_> = a.list(true)?.into_iter().map(|x| x.id).collect();
        assert_eq!(all, [third.id, decided.id, second.id, first.id]);

        assert_eq!(a.pending_count(&WtName::parse("w")?)?, 2);
        assert_eq!(a.pending_count(&WtName::parse("v")?)?, 1);
        assert_eq!(a.pending_count(&WtName::parse("x")?)?, 0);
        Ok(())
    }

    #[test]
    fn expire_stale_expires_only_pending() -> TestResult {
        let dir = tempfile::tempdir()?;
        let a = approvals(&dir);
        let p1 = a.request(req(Some("w"), ApprovalKind::GitPush, "one")?)?;
        let p2 = a.request(req(None, ApprovalKind::SystemChange, "two")?)?;
        let done = a.record(
            req(None, ApprovalKind::Merge, "three")?,
            ApprovalStatus::Denied,
            Some("x"),
        )?;
        // A new instance, as after an agentd restart.
        let restarted = approvals(&dir);
        assert_eq!(restarted.expire_stale()?, 2);
        assert!(restarted.list(false)?.is_empty());
        assert_eq!(restarted.get(p1.id)?.status, ApprovalStatus::Expired);
        assert_eq!(restarted.get(p2.id)?.status, ApprovalStatus::Expired);
        assert_eq!(restarted.get(done.id)?, done);
        assert_eq!(restarted.expire_stale()?, 0);
        Ok(())
    }

    #[test]
    fn shares_the_daemon_database() -> TestResult {
        let dir = tempfile::tempdir()?;
        let _db = crate::db::Db::open(&dir.path().join("agentd.db"))?;
        let a = approvals(&dir);
        let r = a.request(req(None, ApprovalKind::BudgetRaise, "raise")?)?;
        assert_eq!(a.get(r.id)?.kind, ApprovalKind::BudgetRaise);
        Ok(())
    }
}
