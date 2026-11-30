//! agentd: the Neurox OS daemon (docs/spec.md §6).
//!
//! M0 scope: serve the agentd API over a Unix socket. Worktree management,
//! isolation and policy enforcement are added in later milestones.

#[cfg(unix)]
pub mod listener;
pub mod server;
