//! Shared types and API definitions between `agentd` and the `neurox` CLI.
//!
//! Every type that crosses the agentd API boundary lives in this crate
//! (docs/spec.md §16). Changing the API requires bumping [`API_VERSION`].

pub mod agent_api;
pub mod api;
pub mod exit;
pub mod mcp;
pub mod names;
pub mod paths;
pub mod rpc;
pub mod stream;
pub mod system_config;

/// Version of the Neurox software, shared by all crates in the workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Version of the agentd API. Bump on any incompatible API change.
/// 2: worktree, agent and config methods (M1).
/// 3: sys, snap and review methods; `wt.resume` takes a budget (M2).
/// 4: approvals, network rules, secrets, review pr/merge (M3).
/// 5: project init and dependencies (M4).
/// 6: MCP gateway, skills, agent tools for the built-in MCP server (M5).
/// 7: virtual display and screen (M6).
/// 8: updates, rollback, gc, backup; the `queued` status (M7).
pub const API_VERSION: u32 = 8;
