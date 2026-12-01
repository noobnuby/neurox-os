//! Claude Code adapter.
//!
//! - Runs `claude --dangerously-skip-permissions`: the sandbox is the
//!   permission boundary, actions inside a worktree are allowed (spec §11).
//!   The agent is uid 0 inside its user namespace, so `IS_SANDBOX=1` tells
//!   Claude Code that this is intended.
//! - Credential: an API key (`ANTHROPIC_API_KEY`) or a long-lived OAuth
//!   token from `claude setup-token` (`CLAUDE_CODE_OAUTH_TOKEN`), passed as an
//!   environment variable (ADR 0004).
//! - `~/.claude.json` is pre-seeded so no first-run dialog blocks a headless
//!   start, and registers the built-in MCP server (user scope, ADR 0009).
//! - Skills: `~/.claude/skills/<name>/`; instructions: `~/.claude/CLAUDE.md`
//!   (user memory, read in every session).

use crate::{Adapter, HomeFile, Workspace, MCP_SERVER_NAME};

#[derive(Debug, Clone, Copy)]
pub struct Claude;

const OAUTH_TOKEN_PREFIX: &str = "sk-ant-oat";

impl Claude {
    fn is_oauth_token(credential: &str) -> bool {
        credential.starts_with(OAUTH_TOKEN_PREFIX)
    }
}

impl Adapter for Claude {
    fn name(&self) -> &'static str {
        "claude"
    }

    fn description(&self) -> &'static str {
        "Claude Code"
    }

    fn needs_login(&self) -> bool {
        true
    }

    fn login_notice(&self) -> Option<&'static str> {
        Some(
            "Paste an Anthropic API key, or an OAuth token created with `claude setup-token`.\n\
             If you use a Claude subscription, check that its terms allow this use.",
        )
    }

    fn start_command(&self, prompt: Option<&str>) -> Vec<String> {
        let mut argv = vec![
            "claude".to_owned(),
            "--dangerously-skip-permissions".to_owned(),
        ];
        if let Some(prompt) = prompt {
            argv.push(prompt.to_owned());
        }
        argv
    }

    fn resume_command(&self) -> Vec<String> {
        vec![
            "claude".to_owned(),
            "--dangerously-skip-permissions".to_owned(),
            "--continue".to_owned(),
        ]
    }

    fn env(&self) -> Vec<(String, String)> {
        vec![
            ("IS_SANDBOX".to_owned(), "1".to_owned()),
            ("DISABLE_AUTOUPDATER".to_owned(), "1".to_owned()),
        ]
    }

    fn credential_env(&self, credential: &str) -> Vec<(String, String)> {
        let var = if Self::is_oauth_token(credential) {
            "CLAUDE_CODE_OAUTH_TOKEN"
        } else {
            "ANTHROPIC_API_KEY"
        };
        vec![(var.to_owned(), credential.to_owned())]
    }

    fn skills_dir(&self) -> &'static str {
        ".claude/skills"
    }

    fn instructions_file(&self) -> &'static str {
        ".claude/CLAUDE.md"
    }

    fn mcp_config_file(&self) -> Option<&'static str> {
        Some(".claude.json")
    }

    fn home_files(&self, ws: Workspace<'_>, credential: Option<&str>) -> Vec<HomeFile> {
        let (command, args) = crate::mcp_command(ws);
        let mut config = serde_json::json!({
            "hasCompletedOnboarding": true,
            "projects": {
                ws.src.to_string_lossy(): { "hasTrustDialogAccepted": true }
            },
            "mcpServers": {
                MCP_SERVER_NAME: { "type": "stdio", "command": command, "args": args, "env": {} }
            }
        });
        // Claude Code asks once before using an API key from the environment;
        // it remembers the answer by the key's last 20 characters.
        if let Some(key) = credential.filter(|c| !Self::is_oauth_token(c)) {
            let start = key.len().saturating_sub(20);
            let tail = key.get(start..).unwrap_or(key);
            config["customApiKeyResponses"] =
                serde_json::json!({ "approved": [tail], "rejected": [] });
        }
        let hook = ws.hook.display();
        // Hooks (ADR 0006): checkpoint before edits and commands; after a
        // Bash call, add the system context when something went wrong.
        let settings = serde_json::json!({
            "hooks": {
                "PreToolUse": [{
                    "matcher": "Edit|Write|MultiEdit|NotebookEdit|Bash",
                    "hooks": [{ "type": "command", "command": format!("{hook} hook claude-pre-tool"), "timeout": 120 }]
                }],
                "PostToolUse": [{
                    "matcher": "Bash",
                    "hooks": [{ "type": "command", "command": format!("{hook} hook claude-post-tool"), "timeout": 30 }]
                }]
            }
        });
        vec![
            HomeFile {
                path: ".claude.json".to_owned(),
                contents: config.to_string(),
            },
            HomeFile {
                path: ".claude/settings.json".to_owned(),
                contents: settings.to_string(),
            },
            // User-level memory: read by Claude Code in every session.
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
    fn prompt_is_passed_as_argument() {
        let argv = Claude.start_command(Some("fix the login bug"));
        assert_eq!(argv.last().map(String::as_str), Some("fix the login bug"));
        assert!(argv.contains(&"--dangerously-skip-permissions".to_owned()));
        assert!(Claude.resume_command().contains(&"--continue".to_owned()));
    }

    #[test]
    fn credential_kind_selects_variable() {
        assert_eq!(
            Claude.credential_env("sk-ant-api03-x")[0].0,
            "ANTHROPIC_API_KEY"
        );
        assert_eq!(
            Claude.credential_env("sk-ant-oat01-x")[0].0,
            "CLAUDE_CODE_OAUTH_TOKEN"
        );
    }

    #[test]
    fn home_config_trusts_the_worktree() -> Result<(), serde_json::Error> {
        let ws = crate::test_workspace();
        let files = Claude.home_files(ws, Some("sk-ant-api03-0123456789abcdefghijKLMN"));
        let settings: serde_json::Value = serde_json::from_str(&files[1].contents)?;
        assert_eq!(
            settings["hooks"]["PreToolUse"][0]["hooks"][0]["command"],
            "/nix/store/x/bin/agentd hook claude-pre-tool"
        );
        assert_eq!(settings["hooks"]["PostToolUse"][0]["matcher"], "Bash");
        assert_eq!(files[2].path, ".claude/CLAUDE.md");
        assert!(files[2]
            .contents
            .contains("/nix/store/x/bin/agentd hook verify"));
        assert!(files[2].contents.contains("snapshot_create"));
        assert!(files[2]
            .contents
            .contains("~/.claude/skills/neurox-basics/SKILL.md"));
        let config: serde_json::Value = serde_json::from_str(&files[0].contents)?;
        assert_eq!(
            config["mcpServers"]["neurox"],
            serde_json::json!({
                "type": "stdio",
                "command": "/nix/store/x/bin/neurox",
                "args": ["mcp", "serve"],
                "env": {}
            })
        );
        assert_eq!(
            config["projects"]["/var/lib/neurox/worktrees/a/src"]["hasTrustDialogAccepted"],
            true
        );
        assert_eq!(
            config["customApiKeyResponses"]["approved"][0],
            "0123456789abcdefghijKLMN"[4..]
        );
        Ok(())
    }
}
