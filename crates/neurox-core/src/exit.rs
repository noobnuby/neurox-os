//! Process exit codes shared by every `neurox` command (docs/spec.md §12).

/// Exit code of a `neurox` command.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum ExitCode {
    Success = 0,
    Failure = 1,
    Usage = 2,
    ApprovalDenied = 3,
    BudgetExceeded = 4,
    AgentdUnavailable = 5,
}

impl ExitCode {
    pub fn code(self) -> u8 {
        self as u8
    }
}

impl From<ExitCode> for std::process::ExitCode {
    fn from(code: ExitCode) -> Self {
        std::process::ExitCode::from(code.code())
    }
}

#[cfg(test)]
mod tests {
    use super::ExitCode;

    #[test]
    fn codes_match_spec() {
        assert_eq!(ExitCode::Success.code(), 0);
        assert_eq!(ExitCode::Failure.code(), 1);
        assert_eq!(ExitCode::Usage.code(), 2);
        assert_eq!(ExitCode::ApprovalDenied.code(), 3);
        assert_eq!(ExitCode::BudgetExceeded.code(), 4);
        assert_eq!(ExitCode::AgentdUnavailable.code(), 5);
    }
}
