//! The install engine (docs/decisions/0013 "Structure"): one plan in, an
//! installed system out. Every front end uses it: the TUI
//! (`neurox-installer`), the remote install session, the plain
//! `neurox-install` command and autoinstall.
//!
//! This file fixes the interface; the engine itself is filled in by the
//! "install engine" work of ADR 0013 (step A).

use std::path::PathBuf;

use neurox_core::system_config::SystemConfig;

/// Everything needed to install, as answered on the screens or read from
/// an autoinstall `neurox.toml`.
#[derive(Debug, Clone)]
pub struct InstallPlan {
    /// Whole disk to erase, e.g. `/dev/sda`.
    pub disk: String,
    /// What first boot applies on the installed system (user, SSH keys,
    /// agent, network, host name, time zone, …). Must hold at least one SSH
    /// key (ADR 0013 decision 1).
    pub config: SystemConfig,
    /// Credential for `config.agent.default`, imported by agentd at first
    /// start (root-only import file, ADR 0012); never written anywhere else.
    pub credential: Option<Credential>,
    /// System closure to install (default: the one shipped on the ISO).
    pub system: PathBuf,
}

/// An agent credential; its value never appears in `Debug` output or logs.
#[derive(Clone)]
pub struct Credential {
    pub agent: String,
    value: String,
}

impl Credential {
    pub fn new(agent: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            value: value.into(),
        }
    }

    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("agent", &self.agent)
            .field("value", &"***")
            .finish()
    }
}

/// Steps shown with a progress bar, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Partition,
    FileSystems,
    Copy,
    BootLoader,
    Settings,
}

impl Step {
    pub const ALL: [Step; 5] = [
        Step::Partition,
        Step::FileSystems,
        Step::Copy,
        Step::BootLoader,
        Step::Settings,
    ];
}

/// What the engine reports while it works.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    Started(Step),
    /// Fraction of the current step done, 0.0..=1.0, when known.
    Fraction(f32),
    /// One line for the log view (`Alt+F3`).
    Log(String),
    Finished(Step),
}

/// Receives progress; the TUI draws it, the plain command prints it.
pub trait Reporter {
    fn report(&mut self, progress: Progress);
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("{step:?}: {message}")]
    Step { step: Step, message: String },
    #[error("the plan is not valid: {0}")]
    Invalid(String),
}

/// Checks a plan before anything is erased: the disk exists and is not in
/// use, at least one SSH key, a valid configuration.
pub fn validate(plan: &InstallPlan) -> Result<(), InstallError> {
    if plan.config.user.ssh_keys.is_empty() {
        return Err(InstallError::Invalid(
            "at least one SSH key is needed: the installed system accepts SSH keys only".into(),
        ));
    }
    Err(InstallError::Invalid(format!(
        "installing on {} is not implemented yet (ADR 0013 step A)",
        plan.disk
    )))
}

/// Erases `plan.disk` and installs. Call [`validate`] first.
pub fn install(plan: &InstallPlan, report: &mut dyn Reporter) -> Result<(), InstallError> {
    report.report(Progress::Started(Step::Partition));
    Err(InstallError::Step {
        step: Step::Partition,
        message: format!(
            "installing on {} is not implemented yet (ADR 0013 step A)",
            plan.disk
        ),
    })
}

/// How to reach the live installer from another computer (ADR 0013
/// decision 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSession {
    /// Addresses of the live system, e.g. `192.168.1.20`.
    pub addresses: Vec<String>,
    /// Login name for `ssh <user>@<address>`.
    pub user: String,
    /// One-time password, valid until the reboot.
    pub password: String,
}

/// Turns on the remote install session: SSH into the *live installer* with
/// a fresh random password; it ends at the reboot.
pub fn enable_remote_session() -> Result<RemoteSession, InstallError> {
    Err(InstallError::Invalid(
        "the remote session is not implemented yet (ADR 0013 step C)".into(),
    ))
}

/// After a successful install: make the installed disk the next boot (UEFI
/// `BootNext`, or the BIOS boot order), eject the installation medium and
/// reboot.
pub fn reboot_into_installed(plan: &InstallPlan) -> Result<(), InstallError> {
    Err(InstallError::Invalid(format!(
        "rebooting into {} is not implemented yet (ADR 0013 step C)",
        plan.disk
    )))
}
