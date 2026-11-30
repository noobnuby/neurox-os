//! agentd: the Neurox OS daemon (docs/spec.md §6). Linux only.

pub mod agent_server;
pub mod approval;
pub mod changes;
pub mod collector;
pub mod config;
pub mod confine;
pub mod daemon;
pub mod github;
pub mod db;
pub mod hook;
pub mod listener;
pub mod netrules;
pub mod ops;
pub mod ops3;
pub mod proxy;
pub mod review;
pub mod sandbox;
pub mod secrets;
pub mod server;
pub mod shim;
pub mod snapshot;
pub mod usage;
pub mod util;
pub mod verify;
