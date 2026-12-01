//! `project init`: draft a project.toml from what the repository contains
//! (docs/spec.md §8).
//!
//! OWNER: M4 subagent "init". The public items below are used by the rest
//! of agentd and must not change without updating the callers.

use std::path::Path;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// Human-readable findings, e.g. `Cargo.toml → rust`.
    pub detected: Vec<String>,
    /// The draft file; must parse with `manifest::parse`.
    pub text: String,
}

/// Looks at the repository's files (read-only) and drafts a manifest.
pub fn draft(repo: &Path) -> Draft {
    let name = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_else(|| "project".to_owned());
    Draft {
        detected: Vec::new(),
        text: format!("[project]\nname = \"{name}\"\n"),
    }
}
