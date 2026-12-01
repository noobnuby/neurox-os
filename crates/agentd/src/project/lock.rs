//! `project.lock` (ADR 0008).
//!
//! OWNER: M4 subagent "manifest". The public items below are used by the
//! rest of agentd and must not change without updating the callers.

use std::collections::BTreeMap;

use neurox_core::api::LockedPackage;

pub const LOCK_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub version: u32,
    /// `nix`.
    pub backend: String,
    /// Identity of the package source, e.g. `nixpkgs/<narHash>`.
    pub source: String,
    /// Sorted by name.
    pub packages: Vec<LockedPackage>,
}

pub fn parse(_text: &str) -> Result<Lock, String> {
    Err("not implemented yet (M4)".to_owned())
}

/// Stable text: the same lock always renders to the same bytes.
pub fn render(_lock: &Lock) -> String {
    String::new()
}

/// SHA-256 (hex) of the sorted store paths, one per line.
pub fn profile_hash(_lock: &Lock) -> String {
    String::new()
}

/// Whether every `[deps]` entry is locked with the same request and the
/// lock has nothing else.
pub fn covers(_lock: &Lock, _deps: &BTreeMap<String, String>) -> bool {
    false
}
