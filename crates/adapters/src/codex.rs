//! Codex CLI adapter (ADR 0009).
//!
//! - Runs `codex --dangerously-bypass-approvals-and-sandbox`: the Neurox
//!   sandbox is the permission boundary (spec §11), and Codex's own sandbox
//!   (Landlock/seccomp) cannot nest inside it.
//! - Credential: an OpenAI API key in `OPENAI_API_KEY` (ADR 0004). The
//!   generated config selects a model provider that reads the key from that
//!   variable (`env_key`), so no `auth.json` with the key is ever written to
//!   the worktree and no login screen is shown.
//! - `$HOME` is the worktree home, so `CODEX_HOME` is its default
//!   `~/.codex`: `config.toml` registers the built-in MCP server and trusts
//!   the checkout; skills go to `~/.codex/skills/<name>/`, instructions to
//!   `~/.codex/AGENTS.md`.

use crate::{Adapter, HomeFile, Workspace, MCP_SERVER_NAME};

#[derive(Debug, Clone, Copy)]
pub struct Codex;

/// Model provider id of the generated config (custom ids may not reuse the
/// built-in `openai`).
const PROVIDER: &str = "neurox-openai";
const API_KEY_ENV: &str = "OPENAI_API_KEY";
const BYPASS: &str = "--dangerously-bypass-approvals-and-sandbox";

impl Codex {
    fn config(ws: Workspace<'_>) -> toml::Table {
        let (command, args) = crate::mcp_command(ws);
        let mut root = toml::Table::new();
        let put = |table: &mut toml::Table, key: &str, value: toml::Value| {
            table.insert(key.to_owned(), value);
        };
        // No update check or prompt on start (the package comes from Nix).
        put(
            &mut root,
            "check_for_update_on_startup",
            toml::Value::Boolean(false),
        );
        // Same as the command-line flag, so `codex resume` behaves alike.
        put(&mut root, "approval_policy", "never".into());
        put(&mut root, "sandbox_mode", "danger-full-access".into());
        put(&mut root, "model_provider", PROVIDER.into());

        let mut provider = toml::Table::new();
        put(&mut provider, "name", "OpenAI".into());
        put(
            &mut provider,
            "base_url",
            "https://api.openai.com/v1".into(),
        );
        put(&mut provider, "env_key", API_KEY_ENV.into());
        put(&mut provider, "wire_api", "responses".into());
        let mut providers = toml::Table::new();
        providers.insert(PROVIDER.to_owned(), provider.into());
        put(&mut root, "model_providers", providers.into());

        let mut trusted = toml::Table::new();
        put(&mut trusted, "trust_level", "trusted".into());
        let mut projects = toml::Table::new();
        projects.insert(ws.src.to_string_lossy().into_owned(), trusted.into());
        put(&mut root, "projects", projects.into());

        let mut notice = toml::Table::new();
        put(
            &mut notice,
            "hide_full_access_warning",
            toml::Value::Boolean(true),
        );
        put(&mut root, "notice", notice.into());

        let mut server = toml::Table::new();
        put(&mut server, "command", command.into());
        put(
            &mut server,
            "args",
            toml::Value::Array(args.into_iter().map(toml::Value::String).collect()),
        );
        let mut servers = toml::Table::new();
        servers.insert(MCP_SERVER_NAME.to_owned(), server.into());
        put(&mut root, "mcp_servers", servers.into());
        root
    }
}

impl Adapter for Codex {
    fn name(&self) -> &'static str {
        "codex"
    }

    fn description(&self) -> &'static str {
        "OpenAI Codex CLI"
    }

    fn needs_login(&self) -> bool {
        true
    }

    fn login_notice(&self) -> Option<&'static str> {
        Some(
            "Paste an OpenAI API key. Signing in with a ChatGPT account is not supported \
             (there is no browser in a worktree).",
        )
    }

    fn start_command(&self, prompt: Option<&str>) -> Vec<String> {
        let mut argv = vec!["codex".to_owned(), BYPASS.to_owned()];
        if let Some(prompt) = prompt {
            argv.push(prompt.to_owned());
        }
        argv
    }

    fn resume_command(&self) -> Vec<String> {
        vec![
            "codex".to_owned(),
            "resume".to_owned(),
            "--last".to_owned(),
            BYPASS.to_owned(),
        ]
    }

    fn credential_env(&self, credential: &str) -> Vec<(String, String)> {
        vec![(API_KEY_ENV.to_owned(), credential.to_owned())]
    }

    fn skills_dir(&self) -> &'static str {
        ".codex/skills"
    }

    fn instructions_file(&self) -> &'static str {
        ".codex/AGENTS.md"
    }

    fn mcp_config_file(&self) -> Option<&'static str> {
        Some(".codex/config.toml")
    }

    fn home_files(&self, ws: Workspace<'_>, _credential: Option<&str>) -> Vec<HomeFile> {
        vec![
            HomeFile {
                path: ".codex/config.toml".to_owned(),
                contents: Self::config(ws).to_string(),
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
    fn commands_bypass_codex_prompts() {
        let argv = Codex.start_command(Some("fix the login bug"));
        assert_eq!(argv[..2], ["codex", BYPASS]);
        assert_eq!(argv.last().map(String::as_str), Some("fix the login bug"));
        assert_eq!(Codex.start_command(None), ["codex", BYPASS]);
        assert_eq!(
            Codex.resume_command(),
            ["codex", "resume", "--last", BYPASS]
        );
    }

    #[test]
    fn credential_is_the_api_key_variable() {
        assert_eq!(
            Codex.credential_env("sk-proj-x"),
            [("OPENAI_API_KEY".to_owned(), "sk-proj-x".to_owned())]
        );
    }

    #[test]
    fn config_registers_mcp_server_and_trusts_checkout() -> Result<(), toml::de::Error> {
        let files = Codex.home_files(crate::test_workspace(), Some("sk-proj-secret"));
        assert_eq!(files[0].path, ".codex/config.toml");
        assert!(
            files.iter().all(|f| !f.contents.contains("sk-proj-secret")),
            "the key stays in the environment"
        );
        let config: toml::Table = files[0].contents.parse()?;
        let server = &config["mcp_servers"]["neurox"];
        assert_eq!(server["command"].as_str(), Some("/nix/store/x/bin/neurox"));
        let args: Vec<_> = server["args"]
            .as_array()
            .map(|a| a.iter().filter_map(toml::Value::as_str).collect())
            .unwrap_or_default();
        assert_eq!(args, ["mcp", "serve"]);
        assert_eq!(
            config["projects"]["/var/lib/neurox/worktrees/a/src"]["trust_level"].as_str(),
            Some("trusted")
        );
        assert_eq!(config["check_for_update_on_startup"].as_bool(), Some(false));
        let provider = config["model_provider"].as_str().unwrap_or_default();
        assert_eq!(
            config["model_providers"][provider]["env_key"].as_str(),
            Some("OPENAI_API_KEY")
        );
        assert_eq!(files[1].path, ".codex/AGENTS.md");
        assert!(files[1]
            .contents
            .contains("~/.codex/skills/neurox-basics/SKILL.md"));
        Ok(())
    }
}
