//! Interactive bash in a worktree. Used for manual work and by the VM tests.
//!
//! `~/.bashrc` installs a `PROMPT_COMMAND` hook (ADR 0006): after every
//! command, `agentd hook shell` reports the command and its exit code to
//! agentd and, when it failed, prints the system context (OOM kills, disk,
//! kernel errors) — which is what the agent reads.

use crate::{Adapter, HomeFile, Workspace};

#[derive(Debug, Clone, Copy)]
pub struct Shell;

/// The bash hook. `history 1` gives the number and text of the last
/// command; the number keeps an empty Enter from re-reporting it.
pub const BASHRC: &str = r#"# Neurox shell hook (docs/decisions/0006).
# NixOS /etc/bashrc runs set-environment, which replaces PATH and would drop
# the dependency profile (/run/neurox/profile/bin, ADR 0008): keep ours.
__neurox_path=$PATH
[ -f /etc/bashrc ] && . /etc/bashrc
PATH=$__neurox_path
HISTFILE="$HOME/.bash_history"
# Every command must reach history, even repeats (retry limit).
HISTCONTROL=
__neurox_last=""
__neurox_prompt() {
  local rc=$? num cmd
  read -r num cmd <<<"$(HISTTIMEFORMAT= builtin history 1)"
  if [ -n "$num" ] && [ "$num" != "$__neurox_last" ]; then
    __neurox_last=$num
    "$NEUROX_HOOK" hook shell --exit-code "$rc" --cwd "$PWD" -- "$cmd"
  fi
  return $rc
}
PROMPT_COMMAND=__neurox_prompt
neurox-verify() { "$NEUROX_HOOK" hook verify "$@"; }
neurox-context() { "$NEUROX_HOOK" hook context "$@"; }
"#;

impl Adapter for Shell {
    fn name(&self) -> &'static str {
        "shell"
    }

    fn description(&self) -> &'static str {
        "Interactive bash (no AI); the prompt is typed as the first command"
    }

    fn needs_login(&self) -> bool {
        false
    }

    fn start_command(&self, _prompt: Option<&str>) -> Vec<String> {
        vec!["bash".to_owned(), "-i".to_owned()]
    }

    fn resume_command(&self) -> Vec<String> {
        self.start_command(None)
    }

    fn initial_input(&self, prompt: Option<&str>) -> Option<String> {
        prompt.map(str::to_owned)
    }

    fn skills_dir(&self) -> &'static str {
        ".neurox/skills"
    }

    fn instructions_file(&self) -> &'static str {
        ".neurox/NOTES.md"
    }

    fn home_files(&self, ws: Workspace<'_>, _credential: Option<&str>) -> Vec<HomeFile> {
        vec![
            HomeFile {
                path: ".bashrc".to_owned(),
                contents: BASHRC.to_owned(),
            },
            HomeFile {
                path: self.instructions_file().to_owned(),
                contents: crate::system_notes(ws, self.skills_dir()),
            },
        ]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bashrc_reports_every_command() {
        assert!(BASHRC.contains("PROMPT_COMMAND=__neurox_prompt"));
        assert!(BASHRC.contains("hook shell --exit-code \"$rc\""));
        assert!(BASHRC.contains("HISTCONTROL=\n"));
        let source = BASHRC.find(". /etc/bashrc").unwrap_or(usize::MAX);
        let restore = BASHRC.find("PATH=$__neurox_path").unwrap_or(0);
        assert!(source < restore, "PATH must be restored after /etc/bashrc");
        let files = Shell.home_files(crate::test_workspace(), None);
        assert_eq!(files[0].path, ".bashrc");
        assert_eq!(files[0].contents, BASHRC);
        assert_eq!(files[1].path, ".neurox/NOTES.md");
        assert!(files[1]
            .contents
            .contains("/nix/store/x/bin/agentd hook verify"));
    }
}
