//! Small helpers.

use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

/// Seconds since the Unix epoch.
pub fn now() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0)
}

/// Identifier of the current boot; changes on every reboot.
pub fn boot_id() -> String {
    std::fs::read_to_string("/proc/sys/kernel/random/boot_id")
        .map(|s| s.trim().to_owned())
        .unwrap_or_else(|_| "unknown".to_owned())
}

/// The human user agents and git run as.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HumanUser {
    pub name: String,
    pub uid: u32,
    pub gid: u32,
    pub home: PathBuf,
}

impl HumanUser {
    pub fn lookup(name: &str) -> anyhow::Result<Self> {
        let user = nix::unistd::User::from_name(name)?
            .ok_or_else(|| anyhow::anyhow!("user {name:?} does not exist"))?;
        Ok(Self {
            name: user.name,
            uid: user.uid.as_raw(),
            gid: user.gid.as_raw(),
            home: user.dir,
        })
    }
}

/// Last `max` bytes of a file, for error messages.
pub fn tail(path: &Path, max: usize) -> String {
    match std::fs::read(path) {
        Ok(bytes) => {
            let start = bytes.len().saturating_sub(max);
            String::from_utf8_lossy(&bytes[start..]).trim().to_owned()
        }
        Err(_) => String::new(),
    }
}

/// Error for a failed operation (`error_code::FAILED`).
pub fn failed(message: impl Into<String>) -> neurox_core::rpc::RpcError {
    neurox_core::rpc::RpcError::new(neurox_core::api::error_code::FAILED, message)
}

/// Maps an I/O error to [`failed`] with context.
pub fn io_failed(what: &str) -> impl Fn(std::io::Error) -> neurox_core::rpc::RpcError + '_ {
    move |e| failed(format!("{what}: {e}"))
}

/// Runs an external command; returns stdout, or stderr in the error.
pub async fn run(
    mut cmd: tokio::process::Command,
    what: &str,
) -> Result<String, neurox_core::rpc::RpcError> {
    cmd.stdin(std::process::Stdio::null()).kill_on_drop(true);
    let out = cmd
        .output()
        .await
        .map_err(|e| failed(format!("{what}: {e}")))?;
    if !out.status.success() {
        return Err(failed(format!(
            "{what} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs git as the human user, so repository files keep their owner.
#[derive(Debug, Clone)]
pub struct Git {
    pub human: HumanUser,
    pub path_env: String,
}

impl Git {
    pub fn cmd(&self, dir: &Path) -> tokio::process::Command {
        let mut cmd = tokio::process::Command::new("git");
        cmd.arg("-C")
            .arg(dir)
            .uid(self.human.uid)
            .gid(self.human.gid)
            .env_clear()
            .env("HOME", &self.human.home)
            .env("PATH", &self.path_env)
            .env("GIT_TERMINAL_PROMPT", "0");
        cmd
    }

    /// Runs `git -C dir args…` and returns trimmed stdout.
    pub async fn out(
        &self,
        dir: &Path,
        args: &[&str],
    ) -> Result<String, neurox_core::rpc::RpcError> {
        let mut cmd = self.cmd(dir);
        cmd.args(args);
        Ok(run(cmd, &format!("git {}", args.join(" ")))
            .await?
            .trim()
            .to_owned())
    }

    /// Like [`Git::out`] but keeps the output untrimmed (diffs).
    pub async fn raw(
        &self,
        dir: &Path,
        args: &[&str],
    ) -> Result<String, neurox_core::rpc::RpcError> {
        let mut cmd = self.cmd(dir);
        cmd.args(args);
        run(cmd, &format!("git {}", args.join(" "))).await
    }
}
