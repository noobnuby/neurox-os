//! The boot health check (`agentd boot-check`, run by
//! `neurox-boot-check.service` when an update left [`super::PENDING_FILE`]).
//!
//! On the trial boot of a new generation it waits until agentd answers
//! (`neurox --version --json` reports it) and the required units (sshd) are
//! active. Passed: the booted entry becomes the default. Failed: it reboots;
//! the one-shot entry is used up, so the old default boots. On any other
//! boot (the fallback after a panic or hang) it only cleans up.
//!
//! The pending file is removed before anything else, so a check can never
//! cause a second reboot.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::Duration;

use neurox_core::rpc::RpcError;

use super::boot;
use super::system::SystemPaths;
use super::{read_json, write_json, CheckResult, Pending};
use crate::deps::Runner;
use crate::util;

/// What the check did.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Outcome {
    /// No update was pending: nothing to do.
    NoTrial,
    /// This is not the boot of the pending update (it fell back).
    FellBack {
        booted: Option<String>,
        wanted: String,
    },
    /// The new entry is the default now.
    Passed { entry: String },
    /// The new system is unhealthy; a reboot was requested.
    Failed { entry: String, message: String },
}

pub struct BootCheck {
    pub runner: Arc<dyn Runner>,
    pub paths: SystemPaths,
    /// The `neurox` CLI.
    pub neurox: PathBuf,
    /// Units that must be active (e.g. `sshd.service`).
    pub units: Vec<String>,
    pub timeout: Duration,
    pub poll: Duration,
    pub boot_id: String,
}

impl BootCheck {
    async fn run(&self, program: &str, args: &[&str]) -> Result<String, RpcError> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.runner.run(program, &args).await
    }

    /// Takes the pending update, if any (the file is removed either way).
    fn take_pending(&self) -> Option<Pending> {
        let path = self.paths.pending();
        let pending = read_json::<Pending>(&path);
        match std::fs::remove_file(&path) {
            Ok(()) => {}
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => tracing::warn!(path = %path.display(), error = %e, "cannot remove"),
        }
        pending
    }

    async fn booted_entry(&self) -> Option<String> {
        let var = std::fs::read(boot::loader_var(&self.paths.efivars, "LoaderEntrySelected"))
            .ok()
            .and_then(|b| boot::parse_efi_string(&b));
        if var.is_some() {
            return var;
        }
        let entries = match self
            .run("bootctl", &["list", "--json=short", "--no-pager"])
            .await
        {
            Ok(out) => boot::parse_entries(&out).unwrap_or_default(),
            Err(_) => Vec::new(),
        };
        boot::selected_entry(&entries, None)
    }

    /// `None` if healthy, else what is wrong.
    async fn problem(&self) -> Option<String> {
        for unit in &self.units {
            if self
                .run("systemctl", &["is-active", "--quiet", unit])
                .await
                .is_err()
            {
                return Some(format!("{unit} is not active"));
            }
        }
        let neurox = self.neurox.to_string_lossy().into_owned();
        match self.run(&neurox, &["--version", "--json"]).await {
            Ok(out) => match serde_json::from_str::<serde_json::Value>(&out) {
                Ok(v) if v.get("agentd").is_some_and(|a| !a.is_null()) => None,
                _ => Some("agentd does not answer".to_owned()),
            },
            Err(e) => Some(format!("neurox --version failed: {}", e.message)),
        }
    }

    fn record(&self, entry: &str, ok: bool, message: &str) {
        let result = CheckResult {
            boot_id: self.boot_id.clone(),
            entry: entry.to_owned(),
            ok,
            message: message.to_owned(),
            ts: util::now(),
        };
        if let Err(e) = write_json(&self.paths.last_check(), &result) {
            tracing::error!(error = %e, "cannot record the boot check result");
        }
    }

    pub async fn check(&self) -> Outcome {
        let Some(pending) = self.take_pending() else {
            tracing::info!("no update pending");
            return Outcome::NoTrial;
        };
        let booted = self.booted_entry().await;
        if booted.as_deref() != Some(pending.entry.as_str()) {
            tracing::warn!(
                booted = booted.as_deref().unwrap_or("unknown"),
                wanted = %pending.entry,
                "this is not the boot of the pending update; it fell back"
            );
            return Outcome::FellBack {
                booted,
                wanted: pending.entry,
            };
        }
        let entry = pending.entry;
        let deadline = tokio::time::Instant::now() + self.timeout;
        let message = loop {
            match self.problem().await {
                None => break None,
                Some(problem) if tokio::time::Instant::now() >= deadline => break Some(problem),
                Some(_) => tokio::time::sleep(self.poll).await,
            }
        };
        match message {
            None => match self.run("bootctl", &["set-default", &entry]).await {
                Ok(_) => {
                    tracing::info!(%entry, "boot check passed; the new system is the default");
                    self.record(&entry, true, "agentd and the required units are up");
                    Outcome::Passed { entry }
                }
                Err(e) => {
                    let message = format!("cannot make {entry} the default: {}", e.message);
                    self.fail(entry, message).await
                }
            },
            Some(problem) => {
                let message = format!("{problem} after {}s", self.timeout.as_secs());
                self.fail(entry, message).await
            }
        }
    }

    async fn fail(&self, entry: String, message: String) -> Outcome {
        tracing::error!(%entry, %message, "boot check failed; rebooting into the previous default");
        self.record(&entry, false, &message);
        if let Err(e) = self.run("systemctl", &["reboot"]).await {
            tracing::error!(error = %e.message, "reboot failed");
        }
        Outcome::Failed { entry, message }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::deps::RunFuture;
    use std::sync::Mutex;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Fake {
        calls: Mutex<Vec<String>>,
        /// Answers of `neurox --version --json`, in order (last repeats).
        versions: Mutex<Vec<&'static str>>,
        sshd_up: bool,
    }

    impl Runner for Fake {
        fn run(&self, program: &str, args: &[String]) -> RunFuture {
            let call = std::iter::once(program.to_owned())
                .chain(args.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ");
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(call.clone());
            }
            let result = if call.starts_with("systemctl is-active") {
                if self.sshd_up {
                    Ok(String::new())
                } else {
                    Err(util::failed("inactive"))
                }
            } else if call.ends_with("--version --json") {
                let mut versions = self.versions.lock().map_err(|_| util::failed("lock"));
                match &mut versions {
                    Ok(v) if v.len() > 1 => Ok(v.remove(0).to_owned()),
                    Ok(v) => Ok(v.first().copied().unwrap_or("{}").to_owned()),
                    Err(e) => Err(e.clone()),
                }
            } else {
                Ok(String::new())
            };
            Box::pin(async move { result })
        }
    }

    const UP: &str =
        r#"{"neurox":{"version":"0.1.0"},"agentd":{"version":"0.1.0","api_version":8}}"#;
    const DOWN: &str = r#"{"neurox":{"version":"0.1.0"},"agentd":null}"#;

    fn setup(
        booted: Option<&str>,
        pending: bool,
        versions: Vec<&'static str>,
        sshd_up: bool,
    ) -> Result<(tempfile::TempDir, Arc<Fake>, BootCheck), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let efivars = dir.path().join("efivars");
        std::fs::create_dir_all(&efivars)?;
        if let Some(booted) = booted {
            let mut var = vec![6, 0, 0, 0];
            for u in booted.encode_utf16().chain([0]) {
                var.extend_from_slice(&u.to_le_bytes());
            }
            std::fs::write(boot::loader_var(&efivars, "LoaderEntrySelected"), var)?;
        }
        let mut paths = SystemPaths::new(&dir.path().join("state"));
        paths.efivars = efivars;
        if pending {
            write_json(
                &paths.pending(),
                &Pending {
                    entry: "nixos-generation-3.conf".into(),
                    generation: 3,
                    previous_entry: "nixos-generation-2.conf".into(),
                    ts: 1,
                },
            )?;
        }
        let fake = Arc::new(Fake {
            calls: Mutex::new(Vec::new()),
            versions: Mutex::new(versions),
            sshd_up,
        });
        let check = BootCheck {
            runner: fake.clone(),
            paths,
            neurox: PathBuf::from("/pkg/bin/neurox"),
            units: vec!["sshd.service".into()],
            timeout: Duration::from_millis(50),
            poll: Duration::from_millis(5),
            boot_id: "boot-2".into(),
        };
        Ok((dir, fake, check))
    }

    fn calls(fake: &Fake) -> Vec<String> {
        fake.calls.lock().map(|c| c.clone()).unwrap_or_default()
    }

    #[tokio::test]
    async fn nothing_pending_does_nothing() -> TestResult {
        let (_dir, fake, check) = setup(Some("nixos-generation-2.conf"), false, vec![UP], true)?;
        assert_eq!(check.check().await, Outcome::NoTrial);
        assert!(calls(&fake).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn passes_and_makes_the_entry_default() -> TestResult {
        let (_dir, fake, check) = setup(
            Some("nixos-generation-3.conf"),
            true,
            vec![DOWN, DOWN, UP],
            true,
        )?;
        assert_eq!(
            check.check().await,
            Outcome::Passed {
                entry: "nixos-generation-3.conf".into()
            }
        );
        let calls = calls(&fake);
        assert!(calls.contains(&"bootctl set-default nixos-generation-3.conf".to_owned()));
        assert!(!calls.iter().any(|c| c.contains("reboot")));
        assert!(!check.paths.pending().exists());
        let result: CheckResult = read_json(&check.paths.last_check()).ok_or("no result")?;
        assert!(result.ok);
        assert_eq!(result.entry, "nixos-generation-3.conf");
        assert_eq!(result.boot_id, "boot-2");
        Ok(())
    }

    #[tokio::test]
    async fn fails_and_reboots_when_agentd_stays_down() -> TestResult {
        let (_dir, fake, check) = setup(Some("nixos-generation-3.conf"), true, vec![DOWN], true)?;
        let Outcome::Failed { entry, message } = check.check().await else {
            return Err("expected failure".into());
        };
        assert_eq!(entry, "nixos-generation-3.conf");
        assert!(message.contains("agentd does not answer"), "{message}");
        let calls = calls(&fake);
        assert_eq!(calls.last().map(String::as_str), Some("systemctl reboot"));
        assert!(!calls.iter().any(|c| c.starts_with("bootctl set-default")));
        assert!(
            !check.paths.pending().exists(),
            "a second boot must not check again"
        );
        let result: CheckResult = read_json(&check.paths.last_check()).ok_or("no result")?;
        assert!(!result.ok);
        Ok(())
    }

    #[tokio::test]
    async fn fails_when_sshd_is_down() -> TestResult {
        let (_dir, _fake, check) = setup(Some("nixos-generation-3.conf"), true, vec![UP], false)?;
        let Outcome::Failed { message, .. } = check.check().await else {
            return Err("expected failure".into());
        };
        assert!(message.contains("sshd.service is not active"), "{message}");
        Ok(())
    }

    #[tokio::test]
    async fn fallback_boot_only_cleans_up() -> TestResult {
        let (_dir, fake, check) = setup(Some("nixos-generation-2.conf"), true, vec![UP], true)?;
        assert_eq!(
            check.check().await,
            Outcome::FellBack {
                booted: Some("nixos-generation-2.conf".into()),
                wanted: "nixos-generation-3.conf".into()
            }
        );
        assert!(!calls(&fake)
            .iter()
            .any(|c| c.contains("reboot") || c.contains("set-default")));
        assert!(!check.paths.pending().exists());
        assert!(!check.paths.last_check().exists());
        Ok(())
    }

    #[tokio::test]
    async fn unreadable_pending_file_is_dropped() -> TestResult {
        let (_dir, fake, check) = setup(Some("nixos-generation-3.conf"), false, vec![UP], true)?;
        std::fs::create_dir_all(&check.paths.update_dir)?;
        std::fs::write(check.paths.pending(), "garbage")?;
        assert_eq!(check.check().await, Outcome::NoTrial);
        assert!(!check.paths.pending().exists());
        assert!(calls(&fake).is_empty());
        Ok(())
    }

    #[tokio::test]
    async fn without_the_efi_variable_bootctl_tells_the_booted_entry() -> TestResult {
        let (_dir, fake, check) = setup(None, true, vec![UP], true)?;
        // The fake bootctl lists nothing: unknown booted entry, so no trial.
        let outcome = check.check().await;
        assert!(
            matches!(outcome, Outcome::FellBack { booted: None, .. }),
            "{outcome:?}"
        );
        assert!(calls(&fake).iter().any(|c| c.starts_with("bootctl list")));
        Ok(())
    }
}
