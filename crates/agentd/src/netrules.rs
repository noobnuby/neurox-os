//! Per-project network rules and the host decision (ADR 0007).
//!
//! OWNER: M3 subagent "network". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use std::path::Path;

use neurox_core::api::{Decision, NetworkRule};
use neurox_core::rpc::RpcError;

use crate::config::Config;
use crate::proxy::Policy;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "";

fn not_implemented() -> RpcError {
    crate::util::failed("not implemented yet (M3)")
}

/// Normalizes and checks a pattern: an exact host name or `*.suffix`.
pub fn validate_pattern(pattern: &str) -> Result<String, String> {
    Ok(pattern.to_owned())
}

pub struct NetRules {
    _cfg: Config,
}

impl NetRules {
    pub fn new(cfg: &Config) -> Self {
        Self { _cfg: cfg.clone() }
    }

    /// Adds or replaces the rule for `pattern` in `project`.
    pub fn set(&self, _project: &Path, _pattern: &str, _decision: Decision) -> Result<NetworkRule, RpcError> {
        Err(not_implemented())
    }

    pub fn list(&self, _project: &Path) -> Result<Vec<NetworkRule>, RpcError> {
        Err(not_implemented())
    }

    /// The decision for `host`: the project's most specific rule (exact,
    /// then the longest `*.suffix`), then `allow` if the global allow list
    /// matches, else `default`.
    pub fn decide(&self, _project: &Path, host: &str, allow: &Policy, default: Decision) -> Decision {
        match allow.check(host) {
            crate::proxy::Decision::Allow(_) => Decision::Allow,
            crate::proxy::Decision::Deny(_) => default,
        }
    }
}
