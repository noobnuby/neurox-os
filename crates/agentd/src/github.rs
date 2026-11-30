//! Push, pull requests and merges (docs/spec.md §12 `review pr/merge`,
//! ADR 0007). Callers have already passed the approval gate.
//!
//! OWNER: M3 subagent "github". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use neurox_core::api::{MergeResult, PrInfo, Secret};
use neurox_core::rpc::RpcError;

use crate::config::GitHubConfig;
use crate::db::WtRecord;
use crate::util::Git;

fn not_implemented() -> RpcError {
    crate::util::failed("not implemented yet (M3)")
}

/// `owner/repo` of a GitHub remote URL on `host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub owner: String,
    pub repo: String,
}

/// Parses `https://<host>/o/r(.git)`, `git@<host>:o/r(.git)`,
/// `ssh://git@<host>/o/r(.git)`.
pub fn parse_remote(_url: &str, _host: &str) -> Option<Remote> {
    None
}

/// The branch the worktree merges into: the parent's branch for a child
/// worktree, else the main repository's current branch.
pub async fn base_branch(_git: &Git, _rec: &WtRecord, _parent_branch: Option<&str>) -> Result<String, RpcError> {
    Err(not_implemented())
}

/// Pushes the worktree branch to `origin`. The token, when given, reaches
/// git only through its environment (never argv).
pub async fn push(_git: &Git, _rec: &WtRecord, _token: Option<&Secret>) -> Result<(), RpcError> {
    Err(not_implemented())
}

/// Pushes, then opens a pull request against `base` (GitHub REST API via
/// curl with the token on stdin).
pub async fn create_pr(
    _git: &Git,
    _gh: &GitHubConfig,
    _rec: &WtRecord,
    _token: &Secret,
    _base: &str,
    _title: Option<&str>,
    _body: Option<&str>,
    _draft: bool,
) -> Result<PrInfo, RpcError> {
    Err(not_implemented())
}

/// Merges the worktree branch into `base` in the main repository
/// (`--no-ff`). On conflicts the repository is left unchanged and the
/// conflicting paths are returned.
pub async fn merge(_git: &Git, _rec: &WtRecord, _base: &str) -> Result<MergeResult, RpcError> {
    Err(not_implemented())
}
