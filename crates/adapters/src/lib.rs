//! Agent adapters (docs/spec.md §9 "에이전트별 설정 생성").
//!
//! An adapter describes how to start one kind of CLI agent inside a worktree
//! sandbox. Adding an agent means adding one implementation of [`Adapter`]
//! and listing it in [`all`].

mod claude;
mod shell;

use std::path::Path;

pub use claude::Claude;
pub use shell::Shell;

/// Paths of a worktree as seen inside the sandbox.
#[derive(Debug, Clone, Copy)]
pub struct Workspace<'a> {
    /// Checked-out source; the agent's working directory.
    pub src: &'a Path,
    /// The agent's `$HOME`.
    pub home: &'a Path,
    /// The `agentd` binary; `<hook> hook <kind>` talks to the agent socket
    /// (ADR 0006). Also exported as `$NEUROX_HOOK`.
    pub hook: &'a Path,
}

/// Instructions every agent gets about working on Neurox (a precursor of
/// the M5 system skill).
pub fn system_notes(hook: &Path) -> String {
    let hook = hook.display();
    format!(
        "# Working on Neurox OS\n\n\
         You run inside an isolated worktree sandbox. Inside it you may change anything.\n\n\
         - Network: only allowed hosts are reachable, through the proxy in $HTTPS_PROXY.\n\
         - Checkpoints are taken automatically before you edit files; a human can roll back.\n\
         - When a command fails, first look at the system state: `{hook} hook context`\n\
           (memory/OOM kills, disk, recent kernel errors). It is also shown automatically.\n\
         - \"Fixed\" means the verification passes: run `{hook} hook verify`\n\
           (the `[verify]` commands of project.toml). Do not claim success without it.\n\
         - If the same error repeats 5 times, the worktree is stopped for a human.\n\
         - Prefer APIs and CLIs over screens.\n"
    )
}

/// A file the adapter wants in the agent's home before the first start.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HomeFile {
    /// Path relative to `$HOME`.
    pub path: String,
    pub contents: String,
}

pub trait Adapter: Send + Sync {
    /// Name used on the command line (`--agent <name>`).
    fn name(&self) -> &'static str;

    fn description(&self) -> &'static str;

    /// Whether `neurox agent login <name>` is required before use.
    fn needs_login(&self) -> bool;

    /// Shown by `agent login` (e.g. terms of service of subscription plans).
    fn login_notice(&self) -> Option<&'static str> {
        None
    }

    /// argv of a new session. `prompt` is the initial task, if any.
    fn start_command(&self, prompt: Option<&str>) -> Vec<String>;

    /// argv that continues the previous session (after stop or reboot).
    fn resume_command(&self) -> Vec<String>;

    /// Text typed into the terminal right after start, for agents that take
    /// the task as input rather than as an argument.
    fn initial_input(&self, _prompt: Option<&str>) -> Option<String> {
        None
    }

    /// Environment variables (non-secret).
    fn env(&self) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Environment variables that carry the stored credential. This is the
    /// documented exception of docs/spec.md §11 (see ADR 0004).
    fn credential_env(&self, _credential: &str) -> Vec<(String, String)> {
        Vec::new()
    }

    /// Files to create in `$HOME` when the worktree is created.
    fn home_files(&self, _ws: Workspace<'_>, _credential: Option<&str>) -> Vec<HomeFile> {
        Vec::new()
    }
}

static CLAUDE: Claude = Claude;
static SHELL: Shell = Shell;

/// Every available adapter.
pub fn all() -> [&'static dyn Adapter; 2] {
    [&CLAUDE, &SHELL]
}

/// Looks up an adapter by name.
pub fn get(name: &str) -> Option<&'static dyn Adapter> {
    all().into_iter().find(|a| a.name() == name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn names_are_unique_and_found() {
        let names: Vec<_> = all().iter().map(|a| a.name()).collect();
        let mut sorted = names.clone();
        sorted.sort_unstable();
        sorted.dedup();
        assert_eq!(sorted.len(), names.len());
        for name in names {
            assert_eq!(get(name).map(|a| a.name()), Some(name));
        }
        assert!(get("nope").is_none());
    }
}
