//! `project.toml`: parsing, validation and formatting-preserving edits
//! (docs/spec.md §8, ADR 0008).
//!
//! OWNER: M4 subagent "manifest". The public items below are used by the
//! rest of agentd and must not change without updating the callers.

use std::collections::BTreeMap;

/// A parse or validation error, with a location when known.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("project.toml{}: {message}", .line.map(|l| format!(":{l}")).unwrap_or_default())]
pub struct ManifestError {
    /// 1-based line, when known.
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectSection {
    pub name: String,
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resources {
    /// e.g. `8G` (systemd MemoryMax syntax).
    pub memory: Option<String>,
    pub cpus: Option<u32>,
    pub gpu: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Budget {
    /// e.g. `5usd`.
    pub default: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Network {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServer {
    /// e.g. `github-mcp@1.4`.
    pub package: String,
    pub secrets: Vec<String>,
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skills {
    pub include: Vec<String>,
    pub local: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Memory {
    pub file: Option<String>,
}

/// Everything in `project.toml` (spec §8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub project: ProjectSection,
    /// name → version request (`3.11`, `16`, `*`).
    pub deps: BTreeMap<String, String>,
    /// `(name, command)` in file order.
    pub verify: Vec<(String, String)>,
    pub resources: Resources,
    pub budget: Budget,
    pub network: Network,
    pub mcp: BTreeMap<String, McpServer>,
    pub skills: Skills,
    pub memory: Memory,
}

fn not_implemented() -> ManifestError {
    ManifestError {
        line: None,
        message: "not implemented yet (M4)".to_owned(),
    }
}

/// Parses and validates; unknown keys are errors.
pub fn parse(_text: &str) -> Result<Manifest, ManifestError> {
    Err(not_implemented())
}

/// Adds or replaces `[deps] name = "version"`, keeping the rest of the text
/// (comments, order, formatting) as it was. Creates `[deps]` if missing.
pub fn add_dep(_text: &str, _name: &str, _version: &str) -> Result<String, ManifestError> {
    Err(not_implemented())
}

/// Removes `[deps] name`; error if it is not there.
pub fn remove_dep(_text: &str, _name: &str) -> Result<String, ManifestError> {
    Err(not_implemented())
}
