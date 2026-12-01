//! Dependency backend: Nix (ADR 0008). `resolve` turns `[deps]` into a
//! lock; `realize` builds a profile from a lock without evaluating nixpkgs.
//!
//! OWNER: M4 subagent "nix". The public items below are used by the rest of
//! agentd and must not change without updating the callers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use neurox_core::rpc::RpcError;

use crate::config::Config;
use crate::project::lock::Lock;

fn not_implemented() -> RpcError {
    crate::util::failed("not implemented yet (M4)")
}

pub struct NixBackend {
    _cfg: Config,
}

impl NixBackend {
    pub fn new(cfg: &Config) -> Self {
        Self { _cfg: cfg.clone() }
    }

    /// Evaluates nixpkgs once per dependency and returns the lock.
    pub async fn resolve(&self, _deps: &BTreeMap<String, String>) -> Result<Lock, RpcError> {
        Err(not_implemented())
    }

    /// Makes sure every store path exists (`nix-store --realise`, fetching
    /// by hash), builds the profile directory and its GC roots, and returns
    /// the profile directory. Idempotent.
    pub async fn realize(&self, _lock: &Lock) -> Result<PathBuf, RpcError> {
        Err(not_implemented())
    }

    /// Makes `profile` the current generation of `project` (atomic).
    pub fn switch(&self, _project: &Path, _profile: &Path) -> Result<(), RpcError> {
        Err(not_implemented())
    }

    /// Points `project` back at its previous generation; returns it.
    pub fn rollback(&self, _project: &Path) -> Result<PathBuf, RpcError> {
        Err(not_implemented())
    }
}
