//! `review diff` and `review comment` (docs/spec.md §12).
//!
//! OWNER: M2 subagent "review". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use neurox_core::api::ReviewDiff;
use neurox_core::rpc::RpcError;

use crate::db::WtRecord;
use crate::util::Git;

fn not_implemented() -> RpcError {
    crate::util::failed("not implemented yet (M2)")
}

/// Unified diff of the worktree against its base commit: commits,
/// uncommitted changes and untracked files.
pub async fn diff(_git: &Git, _rec: &WtRecord) -> Result<ReviewDiff, RpcError> {
    Err(not_implemented())
}

/// Splits `path:line`; rejects absolute paths and `..`.
pub fn parse_location(_location: &str) -> Result<(String, u32), String> {
    Err("not implemented yet (M2)".to_owned())
}

/// The message typed to the agent for a review comment, quoting the line.
pub async fn comment_message(
    _git: &Git,
    _rec: &WtRecord,
    _location: &str,
    _text: &str,
) -> Result<String, RpcError> {
    Err(not_implemented())
}
