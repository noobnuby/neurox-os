//! Verification (`[verify]` in project.toml) and the retry limit
//! (docs/spec.md §6 "자율 해결 루프", ADR 0006).
//!
//! OWNER: M2 subagent "review". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use std::path::Path;

use neurox_core::agent_api::{VerifyResult, VerifySpec};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "";

/// Reads `[verify]` from `<src>/project.toml`, keeping file order. A missing
/// file or table means no steps.
pub fn read_spec(_src: &Path) -> Result<VerifySpec, String> {
    Ok(VerifySpec::default())
}

/// Signature of a failed verify step: step, exit code and the normalized
/// last lines of output (numbers, hex ids and temp paths removed).
pub fn verify_signature(_result: &VerifyResult) -> String {
    String::new()
}

/// Signature of a failed shell command.
pub fn command_signature(_command: &str, _exit_code: i32) -> String {
    String::new()
}

/// Counts repeated failures per worktree (persisted in SQLite).
pub struct RetryTracker {
    _db_path: std::path::PathBuf,
}

impl RetryTracker {
    pub fn new(db_path: &Path) -> Self {
        Self {
            _db_path: db_path.to_path_buf(),
        }
    }

    /// Records a failure and returns how many times this signature has
    /// failed in a row for this worktree.
    pub fn record_failure(
        &self,
        _name: &WtName,
        _signature: &str,
        _ts: i64,
    ) -> Result<u32, RpcError> {
        Ok(1)
    }

    /// Forgets failures after a success (verify passed).
    pub fn clear(&self, _name: &WtName) -> Result<(), RpcError> {
        Ok(())
    }
}
