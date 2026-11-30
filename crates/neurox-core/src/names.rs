//! Worktree names (docs/spec.md §7).
//!
//! A name is one or more `/`-separated segments of `[a-z0-9-]`;
//! `login-fix/tests` is a child of `login-fix`. The id replaces `/` with `_`
//! (which names cannot contain) and is used for paths, systemd units and git
//! branches (docs/decisions/0004).

use std::fmt;

use serde::{Deserialize, Serialize};

pub const MAX_NAME_LEN: usize = 64;

#[derive(Debug, Clone, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(try_from = "String", into = "String")]
pub struct WtName(String);

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum NameError {
    #[error("worktree name is empty")]
    Empty,
    #[error("worktree name is longer than {MAX_NAME_LEN} characters")]
    TooLong,
    #[error("worktree name has an empty segment (leading, trailing or double '/')")]
    EmptySegment,
    #[error("worktree name may only contain a-z, 0-9, '-' and '/' (found {0:?})")]
    InvalidChar(char),
    #[error("worktree name segments may not start or end with '-'")]
    DashEdge,
}

impl WtName {
    pub fn parse(s: &str) -> Result<Self, NameError> {
        if s.is_empty() {
            return Err(NameError::Empty);
        }
        if s.len() > MAX_NAME_LEN {
            return Err(NameError::TooLong);
        }
        for segment in s.split('/') {
            if segment.is_empty() {
                return Err(NameError::EmptySegment);
            }
            if let Some(c) = segment
                .chars()
                .find(|c| !(c.is_ascii_lowercase() || c.is_ascii_digit() || *c == '-'))
            {
                return Err(NameError::InvalidChar(c));
            }
            if segment.starts_with('-') || segment.ends_with('-') {
                return Err(NameError::DashEdge);
            }
        }
        Ok(Self(s.to_owned()))
    }

    pub fn as_str(&self) -> &str {
        &self.0
    }

    /// Path- and unit-safe identifier.
    pub fn id(&self) -> String {
        self.0.replace('/', "_")
    }

    /// The parent worktree, for nested names.
    pub fn parent(&self) -> Option<WtName> {
        self.0
            .rsplit_once('/')
            .map(|(parent, _)| WtName(parent.to_owned()))
    }

    /// Git branch of this worktree.
    pub fn branch(&self) -> String {
        format!("neurox/{}", self.id())
    }

    /// systemd scope unit running this worktree's agent.
    pub fn unit(&self) -> String {
        format!("neurox-wt-{}.scope", self.id())
    }
}

impl fmt::Display for WtName {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(&self.0)
    }
}

impl TryFrom<String> for WtName {
    type Error = NameError;
    fn try_from(value: String) -> Result<Self, Self::Error> {
        Self::parse(&value)
    }
}

impl From<WtName> for String {
    fn from(name: WtName) -> Self {
        name.0
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn accepts_valid_names() -> Result<(), NameError> {
        for name in ["a", "login-fix", "login-fix/tests", "a1/b2/c3"] {
            WtName::parse(name)?;
        }
        Ok(())
    }

    #[test]
    fn rejects_invalid_names() {
        assert_eq!(WtName::parse(""), Err(NameError::Empty));
        assert_eq!(WtName::parse("a//b"), Err(NameError::EmptySegment));
        assert_eq!(WtName::parse("/a"), Err(NameError::EmptySegment));
        assert_eq!(WtName::parse("a/"), Err(NameError::EmptySegment));
        assert_eq!(WtName::parse("A"), Err(NameError::InvalidChar('A')));
        assert_eq!(WtName::parse("a_b"), Err(NameError::InvalidChar('_')));
        assert_eq!(WtName::parse("a.b"), Err(NameError::InvalidChar('.')));
        assert_eq!(WtName::parse("../x"), Err(NameError::InvalidChar('.')));
        assert_eq!(WtName::parse("-a"), Err(NameError::DashEdge));
        assert_eq!(WtName::parse(&"a".repeat(65)), Err(NameError::TooLong));
    }

    #[test]
    fn derived_identifiers() -> Result<(), NameError> {
        let name = WtName::parse("login-fix/tests")?;
        assert_eq!(name.id(), "login-fix_tests");
        assert_eq!(name.branch(), "neurox/login-fix_tests");
        assert_eq!(name.unit(), "neurox-wt-login-fix_tests.scope");
        assert_eq!(name.parent(), Some(WtName::parse("login-fix")?));
        assert_eq!(WtName::parse("a")?.parent(), None);
        Ok(())
    }

    #[test]
    fn serde_validates() {
        assert!(serde_json::from_str::<WtName>("\"ok-name\"").is_ok());
        assert!(serde_json::from_str::<WtName>("\"Bad\"").is_err());
    }
}
