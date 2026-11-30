//! Approval queue and policy (docs/spec.md §11, ADR 0007).
//!
//! OWNER: M3 subagent "approvals". The public signatures below are used by
//! the rest of agentd and must not change without updating the callers.

use std::time::Duration;

use neurox_core::api::{Approval, ApprovalKind, ApprovalStatus, Decision, PolicyEntry};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::config::Config;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "";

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
    _cfg: Config,
}

fn not_implemented() -> RpcError {
    crate::util::failed("not implemented yet (M3)")
}

impl Approvals {
    pub fn new(cfg: &Config) -> Self {
        Self { _cfg: cfg.clone() }
    }

    /// Policy for a kind (default `ask` for every kind).
    pub fn policy(&self, _kind: ApprovalKind) -> Result<Decision, RpcError> {
        Ok(Decision::Ask)
    }

    /// Every kind with its policy, in `ApprovalKind::ALL` order.
    pub fn policies(&self) -> Result<Vec<PolicyEntry>, RpcError> {
        Err(not_implemented())
    }

    pub fn set_policy(&self, _kind: ApprovalKind, _decision: Decision) -> Result<PolicyEntry, RpcError> {
        Err(not_implemented())
    }

    /// Stores a request that is already decided (by policy or by the user).
    pub fn record(
        &self,
        _req: NewApproval,
        _status: ApprovalStatus,
        _note: Option<&str>,
    ) -> Result<Approval, RpcError> {
        Err(not_implemented())
    }

    /// Stores a pending request.
    pub fn request(&self, _req: NewApproval) -> Result<Approval, RpcError> {
        Err(not_implemented())
    }

    /// Waits for a decision; marks the request `expired` after `timeout`.
    /// Returns the request in its final state.
    pub async fn wait(&self, _id: i64, _timeout: Duration) -> Result<Approval, RpcError> {
        Err(not_implemented())
    }

    /// A human decides. Fails for unknown or already decided requests.
    pub fn decide(&self, _id: i64, _approve: bool, _note: Option<String>) -> Result<Approval, RpcError> {
        Err(not_implemented())
    }

    pub fn get(&self, _id: i64) -> Result<Approval, RpcError> {
        Err(not_implemented())
    }

    /// Pending requests (or all, newest first).
    pub fn list(&self, _all: bool) -> Result<Vec<Approval>, RpcError> {
        Err(not_implemented())
    }

    /// Pending requests of one worktree.
    pub fn pending_count(&self, _worktree: &WtName) -> Result<usize, RpcError> {
        Ok(0)
    }
}
