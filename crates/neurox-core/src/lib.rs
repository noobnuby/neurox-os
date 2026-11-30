//! Shared types and API definitions between `agentd` and the `neurox` CLI.
//!
//! Every type that crosses the agentd API boundary lives in this crate
//! (docs/spec.md §16). Changing the API requires bumping [`API_VERSION`].

pub mod api;
pub mod exit;
pub mod paths;
pub mod rpc;

/// Version of the Neurox software, shared by all crates in the workspace.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

/// Version of the agentd API. Bump on any incompatible API change.
pub const API_VERSION: u32 = 1;
