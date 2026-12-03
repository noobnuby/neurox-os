//! Agents offered by the installer and the form of their credentials
//! (ADR 0013 screen 8). Values are only classified, never logged.

/// The default agent of the installed system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Agent {
    Claude,
    Codex,
    Shell,
}

impl Agent {
    pub const ALL: [Agent; 3] = [Agent::Claude, Agent::Codex, Agent::Shell];

    /// Adapter name in `neurox.toml` (`agent.default`).
    pub fn name(self) -> &'static str {
        match self {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Shell => "shell",
        }
    }

    pub fn needs_credential(self) -> bool {
        self != Agent::Shell
    }
}

/// What a credential looks like, from its prefix.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CredentialKind {
    /// `sk-ant-api…`
    AnthropicApiKey,
    /// `sk-ant-oat…`, from `claude setup-token` (Claude subscription).
    ClaudeToken,
    /// `sk-…` (OpenAI, also `sk-proj-…`).
    OpenAiApiKey,
    Unknown,
}

impl CredentialKind {
    pub fn of(value: &str) -> Self {
        if value.starts_with("sk-ant-api") {
            Self::AnthropicApiKey
        } else if value.starts_with("sk-ant-oat") {
            Self::ClaudeToken
        } else if value.starts_with("sk-ant-") {
            Self::Unknown
        } else if value.starts_with("sk-") {
            Self::OpenAiApiKey
        } else {
            Self::Unknown
        }
    }

    /// Whether this kind is what `agent` uses.
    pub fn fits(self, agent: Agent) -> bool {
        match self {
            Self::AnthropicApiKey | Self::ClaudeToken => agent == Agent::Claude,
            Self::OpenAiApiKey => agent == Agent::Codex,
            Self::Unknown => false,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, thiserror::Error)]
pub enum CredentialError {
    #[error("the credential contains spaces or control characters")]
    Whitespace,
    #[error("the credential is too short")]
    TooShort,
}

/// Checks the form; an empty value means "later" and is fine.
pub fn check(value: &str) -> Result<(), CredentialError> {
    if value.is_empty() {
        return Ok(());
    }
    if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
        return Err(CredentialError::Whitespace);
    }
    if value.len() < 20 {
        return Err(CredentialError::TooShort);
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kinds_from_prefixes() {
        assert_eq!(
            CredentialKind::of("sk-ant-api03-xxxx"),
            CredentialKind::AnthropicApiKey
        );
        assert_eq!(
            CredentialKind::of("sk-ant-oat01-xxxx"),
            CredentialKind::ClaudeToken
        );
        assert_eq!(
            CredentialKind::of("sk-proj-xxxx"),
            CredentialKind::OpenAiApiKey
        );
        assert_eq!(CredentialKind::of("hello"), CredentialKind::Unknown);
        assert!(CredentialKind::ClaudeToken.fits(Agent::Claude));
        assert!(!CredentialKind::ClaudeToken.fits(Agent::Codex));
        assert!(CredentialKind::OpenAiApiKey.fits(Agent::Codex));
    }

    #[test]
    fn form_checks() {
        assert_eq!(check(""), Ok(()));
        assert_eq!(check("sk-ant-api03-abcdefghijklmnop"), Ok(()));
        assert_eq!(
            check("sk-ant-api03 abcdefghijklmnop"),
            Err(CredentialError::Whitespace)
        );
        assert_eq!(check("sk-short"), Err(CredentialError::TooShort));
    }
}
