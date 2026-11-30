//! Checkpoints: btrfs snapshots of a worktree subvolume plus git state
//! (docs/spec.md §6 "체크포인트", ADR 0006).
//!
//! OWNER: M2 subagent "snapshots". The public signatures below are used by
//! the rest of agentd and must not change without updating the callers.

use std::path::Path;

use neurox_core::api::SnapshotInfo;
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::config::Config;
use crate::db::WtRecord;
use crate::util::Git;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreateOptions {
    /// Taken automatically (hook, resume, review) rather than requested.
    pub auto: bool,
    /// Skip when nothing changed since the last snapshot or the last one is
    /// younger than 30 s.
    pub dedup: bool,
}

pub struct Snapshots {
    _cfg: Config,
}

fn not_implemented() -> RpcError {
    crate::util::failed("not implemented yet (M2)")
}

impl Snapshots {
    pub fn new(cfg: &Config) -> Self {
        Self { _cfg: cfg.clone() }
    }

    /// Takes a snapshot of `worktree_dir` (the subvolume). Returns `None`
    /// when skipped by deduplication.
    pub async fn create(
        &self,
        _git: &Git,
        _rec: &WtRecord,
        _worktree_dir: &Path,
        _reason: &str,
        _opts: CreateOptions,
    ) -> Result<Option<SnapshotInfo>, RpcError> {
        Err(not_implemented())
    }

    /// Newest first.
    pub fn list(&self, _name: &WtName) -> Result<Vec<SnapshotInfo>, RpcError> {
        Err(not_implemented())
    }

    /// Restores files, build outputs, HEAD and the index. The subvolume is
    /// kept (the running sandbox has it mounted). `id = None` = latest.
    pub async fn rollback(
        &self,
        _git: &Git,
        _rec: &WtRecord,
        _worktree_dir: &Path,
        _id: Option<&str>,
    ) -> Result<SnapshotInfo, RpcError> {
        Err(not_implemented())
    }
}
