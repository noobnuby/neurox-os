//! Agent adapters (docs/spec.md §9 "에이전트별 설정 생성").
//!
//! An adapter describes how to start one kind of CLI agent inside a worktree
//! sandbox and how to configure it: where its skills, instruction file and
//! MCP configuration go (ADR 0009). Adding an agent means adding one
//! implementation of [`Adapter`] and listing it in [`all`].

mod claude;
mod codex;
mod shell;

use std::path::Path;

pub use claude::Claude;
pub use codex::Codex;
pub use shell::Shell;

/// Name of the built-in MCP server in every agent's MCP configuration.
pub const MCP_SERVER_NAME: &str = "neurox";

/// Arguments of the built-in MCP server command (`neurox mcp serve`).
pub const MCP_ARGS: [&str; 2] = ["mcp", "serve"];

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
    /// The `neurox` binary; `<mcp_command> mcp serve` is the built-in MCP
    /// server (ADR 0009). It sits next to `agentd`.
    pub mcp_command: &'a Path,
}

/// The built-in MCP server's command and arguments.
pub fn mcp_command(ws: Workspace<'_>) -> (String, Vec<String>) {
    (
        ws.mcp_command.to_string_lossy().into_owned(),
        MCP_ARGS.iter().map(|a| (*a).to_owned()).collect(),
    )
}

/// Instructions every agent gets about working on Neurox, written to the
/// agent's instruction file. The details live in the system skills
/// (`skills/system/`); this is the short version that is always loaded.
pub fn system_notes(ws: Workspace<'_>, skills_dir: &str) -> String {
    let hook = ws.hook.display();
    format!(
        "# Working on Neurox OS\n\n\
         You run inside an isolated worktree sandbox. Inside it you may change anything.\n\
         How to work here in detail: the `neurox-basics` skill\n\
         (`~/{skills_dir}/neurox-basics/SKILL.md`).\n\n\
         - Tools: the `neurox` MCP server answers in JSON: `system_state`,\n\
           `system_events`, `processes`, `snapshot_create`, `snapshot_list`,\n\
           `snapshot_rollback`, `wt_create`, `wt_status`, `request_approval`.\n\
           Project tools appear as `<server>__<tool>`; some wait for a human's approval.\n\
         - Checkpoint before risky changes with `snapshot_create`; files are also\n\
           checkpointed automatically before edits.\n\
         - When a command fails, look at the system state first (`system_state`, or\n\
           `{hook} hook context`): OOM kills, disk, recent kernel errors.\n\
         - \"Fixed\" means the verification passes: run `{hook} hook verify`\n\
           (the `[verify]` commands of project.toml). Do not claim success without it.\n\
         - Actions outside the worktree (push, PR, new hosts, MCP servers or skills)\n\
           need a human: use `request_approval`.\n\
         - Network: only allowed hosts are reachable, through the proxy in $HTTPS_PROXY.\n\
         - If the same error repeats 5 times, the worktree is stopped for a human.\n\
         - Prefer APIs and CLIs, then accessibility trees; screenshots only as a last resort.\n"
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

    /// Where skills go, relative to `$HOME`: one `<name>/SKILL.md` folder per
    /// skill (Agent Skills layout). agentd fills it when the worktree is
    /// created or resumed; adapters never write it themselves.
    fn skills_dir(&self) -> &'static str;

    /// The instruction (memory) file the agent always reads, relative to
    /// `$HOME`. It is one of [`Adapter::home_files`].
    fn instructions_file(&self) -> &'static str;

    /// The file that registers the built-in MCP server, relative to `$HOME`
    /// (`None` for agents without MCP support). It is one of
    /// [`Adapter::home_files`].
    fn mcp_config_file(&self) -> Option<&'static str> {
        None
    }

    /// Files to create in `$HOME` when the worktree is created: agent
    /// settings, the MCP configuration and the instruction file.
    fn home_files(&self, _ws: Workspace<'_>, _credential: Option<&str>) -> Vec<HomeFile> {
        Vec::new()
    }
}

static CLAUDE: Claude = Claude;
static CODEX: Codex = Codex;
static SHELL: Shell = Shell;

/// Every available adapter.
pub fn all() -> [&'static dyn Adapter; 3] {
    [&CLAUDE, &CODEX, &SHELL]
}

/// Looks up an adapter by name.
pub fn get(name: &str) -> Option<&'static dyn Adapter> {
    all().into_iter().find(|a| a.name() == name)
}

#[cfg(test)]
pub(crate) fn test_workspace() -> Workspace<'static> {
    Workspace {
        src: Path::new("/var/lib/neurox/worktrees/a/src"),
        home: Path::new("/var/lib/neurox/worktrees/a/home"),
        hook: Path::new("/nix/store/x/bin/agentd"),
        mcp_command: Path::new("/nix/store/x/bin/neurox"),
    }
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

    #[test]
    fn layouts_are_relative_and_instructions_are_written() {
        let ws = test_workspace();
        for a in all() {
            let skills = a.skills_dir();
            assert!(
                !skills.starts_with('/') && !skills.contains(".."),
                "{skills}"
            );
            let files = a.home_files(ws, None);
            let file = |path: &str| {
                files
                    .iter()
                    .find(|f| f.path == path)
                    .map(|f| f.contents.clone())
            };
            if let Some(mcp) = a.mcp_config_file() {
                let text = file(mcp).unwrap_or_default();
                assert!(text.contains("/nix/store/x/bin/neurox"), "{}", a.name());
            }
            // Skills are copied by agentd, never written as home files.
            assert!(files.iter().all(|f| !f.path.starts_with(skills)));
            let notes = file(a.instructions_file()).unwrap_or_default();
            assert!(notes.contains("/nix/store/x/bin/agentd hook verify"));
            assert!(notes.contains("system_state") && notes.contains("request_approval"));
            assert!(notes.contains(&format!("~/{skills}/neurox-basics/SKILL.md")));
        }
    }
}
