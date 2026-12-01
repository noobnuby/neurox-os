//! `project.toml`, `project.lock` and `project init` (docs/spec.md §8,
//! ADR 0008).

pub mod init;
pub mod lock;
pub mod manifest;

/// File names in the repository root.
pub const MANIFEST: &str = "project.toml";
pub const LOCKFILE: &str = "project.lock";
