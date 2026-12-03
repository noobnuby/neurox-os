//! `sys.update`, `sys.update_status` and `sys.rollback` on [`Daemon`].

use std::sync::Arc;
use std::time::Duration;

use neurox_core::api::{
    error_code, RollbackInfo, RunningWorktrees, SysRollbackParams, SysUpdateParams, UpdateInfo,
    UpdateState, WtStatus,
};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use super::system::{Source, SystemPaths, Updater};
use super::{
    is_busy, read_json, reconcile, state_name, CheckResult, Observed, UpdateRecord, UpdateStore,
};
use crate::daemon::{api_err, Daemon};
use crate::deps::SystemRunner;
use crate::util::{self, failed};

/// One update or rollback at a time.
static LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

/// How often `--wait` looks at the running worktrees.
const WAIT_POLL: Duration = Duration::from_secs(5);
/// After a reboot, how long agentd watches for the boot check's result.
const WATCH_FOR: Duration = Duration::from_secs(15 * 60);
const WATCH_POLL: Duration = Duration::from_secs(5);

/// The error `--refuse` gives; `data.running` lists the worktrees.
pub fn running_error(names: &[String]) -> RpcError {
    RpcError {
        code: error_code::INVALID_STATE,
        message: format!(
            "worktrees are running: {}; stop them (--stop) or wait for them (--wait)",
            names.join(", ")
        ),
        data: Some(serde_json::json!({ "running": names })),
    }
}

impl Daemon {
    pub(crate) fn updater(&self) -> Updater {
        Updater::new(
            Arc::new(SystemRunner),
            self.cfg.update.clone(),
            SystemPaths::new(&self.cfg.state_dir),
        )
    }

    fn update_store(&self) -> UpdateStore {
        UpdateStore::new(&self.cfg.db_path())
    }

    /// The stored record after what happened since (reboots, boot check);
    /// saved if it changed. After a fallback the profile is pointed back at
    /// the running generation, so `nixos-rebuild` and the next update start
    /// from it.
    async fn update_reconciled(
        &self,
        up: &Updater,
    ) -> Result<(UpdateRecord, Option<u64>), RpcError> {
        let store = self.update_store();
        let rec = store.load()?;
        let current = up.current_generation();
        let check: Option<CheckResult> = read_json(&up.paths.last_check());
        let observed = Observed {
            current_generation: current,
            boot_id: &self.boot_id,
            last_check: check.as_ref(),
        };
        let Some(next) = reconcile(&rec, &observed, util::now()) else {
            return Ok((rec, current));
        };
        tracing::info!(
            from = %state_name(rec.state),
            to = %state_name(next.state),
            message = next.message.as_deref().unwrap_or(""),
            "update state"
        );
        store.save(&next)?;
        if next.state == UpdateState::RolledBack {
            if let Some(current) = current {
                if let Err(e) = up.switch_profile(current).await {
                    tracing::warn!(error = %e.message, "cannot point the profile back after the fallback");
                }
            }
        }
        Ok((next, current))
    }

    /// Worktrees with an agent running (or starting).
    fn running_worktrees(&self) -> Result<Vec<String>, RpcError> {
        Ok(self
            .db()?
            .list()?
            .into_iter()
            .filter(|r| r.info.status.is_live() || r.info.status == WtStatus::Creating)
            .map(|r| r.info.name.to_string())
            .collect())
    }

    pub async fn sys_update_status(&self) -> Result<UpdateInfo, RpcError> {
        let up = self.updater();
        let (rec, current) = self.update_reconciled(&up).await?;
        Ok(rec.info(current))
    }

    pub async fn sys_update(self: &Arc<Self>, p: SysUpdateParams) -> Result<UpdateInfo, RpcError> {
        // In its own task: a client that goes away does not stop a build or
        // leave the boot entries half changed.
        let this = self.clone();
        tokio::spawn(async move { this.update_task(p).await })
            .await
            .map_err(|e| failed(format!("update task: {e}")))?
    }

    async fn update_task(self: Arc<Self>, p: SysUpdateParams) -> Result<UpdateInfo, RpcError> {
        let up = self.updater();
        let source = match (&p.system, &p.flake, &self.cfg.update.flake) {
            (Some(_), Some(_), _) => {
                return Err(api_err(
                    RpcError::INVALID_PARAMS,
                    "give either a flake or a system, not both",
                ))
            }
            (Some(system), None, _) => Source::System(up.validate_system(system)?),
            (None, Some(flake), _) | (None, None, Some(flake)) => {
                super::system::validate_flake(flake)?;
                Source::Flake(flake.clone())
            }
            (None, None, None) => {
                return Err(api_err(
                    RpcError::INVALID_PARAMS,
                    "no flake to update from: pass --flake or --system, or set update_flake in neurox.toml",
                ))
            }
        };
        let _guard = LOCK.try_lock().map_err(|_| {
            api_err(
                error_code::INVALID_STATE,
                "another update or rollback is in progress",
            )
        })?;
        let (rec, _) = self.update_reconciled(&up).await?;
        if is_busy(rec.state) {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!(
                    "the last update is {}; wait until it finishes (`neurox sys update --status`)",
                    state_name(rec.state)
                ),
            ));
        }
        up.check_supported().await?;
        let (running_system, current) = up.current()?;
        let current = current.ok_or_else(|| {
            failed("the running system is not a generation of the system profile")
        })?;
        let now = util::now();
        if let Source::System(system) = &source {
            if *system == running_system {
                return self.up_to_date(&rec, current, now);
            }
        }

        let running = self.running_worktrees()?;
        let mut stopped = Vec::new();
        let mut rec = if running.is_empty() {
            UpdateRecord::start(&rec, UpdateState::Building, now)?
        } else {
            match p.running {
                RunningWorktrees::Refuse => return Err(running_error(&running)),
                RunningWorktrees::Stop => {
                    for name in &running {
                        let Ok(wt) = WtName::parse(name) else {
                            continue;
                        };
                        match self.stop(&wt).await {
                            Ok(_) => stopped.push(name.clone()),
                            // Finished meanwhile.
                            Err(e) if e.code == error_code::INVALID_STATE => {}
                            Err(e) => {
                                self.resume_stopped(&stopped).await;
                                return Err(e);
                            }
                        }
                    }
                    tracing::info!(worktrees = ?stopped, "stopped for the update");
                    UpdateRecord::start(&rec, UpdateState::Building, now)?
                }
                RunningWorktrees::Wait => {
                    let mut waiting = UpdateRecord::start(&rec, UpdateState::Waiting, now)?;
                    waiting.message = Some(format!("waiting for {}", running.join(", ")));
                    self.update_store().save(&waiting)?;
                    if let Err(e) = self.wait_for_worktrees(p.timeout_secs).await {
                        waiting.move_to(UpdateState::Failed, util::now())?;
                        waiting.message = Some(e.message.clone());
                        self.update_store().save(&waiting)?;
                        return Err(e);
                    }
                    waiting.move_to(UpdateState::Building, util::now())?;
                    waiting.message = None;
                    waiting
                }
            }
        };
        rec.from_generation = Some(current);
        rec.stopped = stopped;
        rec.boot_id = Some(self.boot_id.clone());
        self.update_store().save(&rec)?;

        match self
            .install_update(&up, &source, &running_system, current, &mut rec)
            .await
        {
            Ok(()) => {}
            Err(e) => {
                rec.move_to(UpdateState::Failed, util::now())?;
                rec.message = Some(e.message.clone());
                let stopped = std::mem::take(&mut rec.stopped);
                self.update_store().save(&rec)?;
                self.resume_stopped(&stopped).await;
                return Err(e);
            }
        }
        if p.reboot {
            up.reboot_soon();
        }
        Ok(rec.info(Some(current)))
    }

    /// Building through installing; `rec` ends in `ReadyToReboot` (or `Idle`
    /// when the build is the running system).
    async fn install_update(
        &self,
        up: &Updater,
        source: &Source,
        running_system: &std::path::Path,
        current: u64,
        rec: &mut UpdateRecord,
    ) -> Result<(), RpcError> {
        let system = up.resolve(source).await?;
        rec.target_system = Some(system.to_string_lossy().into_owned());
        if system == running_system {
            rec.move_to(UpdateState::Idle, util::now())?;
            rec.message = Some(format!("already up to date (generation {current})"));
            self.update_store().save(rec)?;
            return Ok(());
        }
        self.update_store().save(rec)?;
        let installed = up.install(&system, current, util::now()).await?;
        rec.target_generation = Some(installed.generation);
        rec.target_entry = Some(installed.entry.clone());
        rec.previous_entry = Some(installed.previous_entry.clone());
        rec.boot_id = Some(self.boot_id.clone());
        rec.move_to(UpdateState::ReadyToReboot, util::now())?;
        let snapshot = match &installed.snapshot {
            Some(name) => format!("root snapshot {name}"),
            None => "no root snapshot (/ is not btrfs)".to_owned(),
        };
        rec.message = Some(format!(
            "generation {} boots once on the next reboot ({}); generation {current} stays the default until it passes its boot check; {snapshot}",
            installed.generation, installed.entry
        ));
        self.update_store().save(rec)?;
        tracing::info!(generation = installed.generation, entry = %installed.entry, "update ready to reboot");
        Ok(())
    }

    fn up_to_date(
        &self,
        rec: &UpdateRecord,
        current: u64,
        now: i64,
    ) -> Result<UpdateInfo, RpcError> {
        let mut next = UpdateRecord::start(rec, UpdateState::Idle, now)?;
        next.finished_at = Some(now);
        next.message = Some(format!("already up to date (generation {current})"));
        self.update_store().save(&next)?;
        Ok(next.info(Some(current)))
    }

    async fn wait_for_worktrees(&self, timeout_secs: Option<u64>) -> Result<(), RpcError> {
        let deadline = timeout_secs.map(|s| tokio::time::Instant::now() + Duration::from_secs(s));
        loop {
            let running = self.running_worktrees()?;
            if running.is_empty() {
                return Ok(());
            }
            if deadline.is_some_and(|d| tokio::time::Instant::now() >= d) {
                return Err(api_err(
                    error_code::FAILED,
                    format!(
                        "gave up waiting after {}s; still running: {}",
                        timeout_secs.unwrap_or(0),
                        running.join(", ")
                    ),
                ));
            }
            tokio::time::sleep(WAIT_POLL).await;
        }
    }

    async fn resume_stopped(self: &Arc<Self>, names: &[String]) {
        for name in names {
            let Ok(wt) = WtName::parse(name) else {
                continue;
            };
            if let Err(e) = self.resume(&wt).await {
                tracing::warn!(%name, error = %e.message, "cannot resume after the update");
            }
        }
    }

    pub async fn sys_rollback(&self, p: SysRollbackParams) -> Result<RollbackInfo, RpcError> {
        let _guard = LOCK.try_lock().map_err(|_| {
            api_err(
                error_code::INVALID_STATE,
                "an update or rollback is in progress",
            )
        })?;
        let up = self.updater();
        let (mut rec, _) = self.update_reconciled(&up).await?;
        if matches!(rec.state, UpdateState::Waiting | UpdateState::Building) {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!(
                    "an update is {}; try again when it is done",
                    state_name(rec.state)
                ),
            ));
        }
        let (mut info, entry) = up.rollback().await?;
        if rec.state == UpdateState::ReadyToReboot {
            rec.move_to(UpdateState::Failed, util::now())?;
            rec.message = Some("cancelled by `sys rollback` before the reboot".to_owned());
            self.update_store().save(&rec)?;
        }
        tracing::info!(
            from = info.from_generation,
            to = info.to_generation,
            %entry,
            "rollback: previous generation is the default"
        );
        if p.reboot {
            info.reboot_required = false;
            up.reboot_soon();
        }
        Ok(info)
    }

    /// After a start: settle the update record (the boot check finishes a
    /// little after agentd starts), resume worktrees `--stop` stopped, and
    /// point the profile back after a fallback.
    pub fn start_update_watch(self: &Arc<Self>) {
        let this = self.clone();
        tokio::spawn(async move {
            let up = this.updater();
            let deadline = tokio::time::Instant::now() + WATCH_FOR;
            let mut resumed = false;
            loop {
                let rec = match this.update_reconciled(&up).await {
                    Ok((rec, _)) => rec,
                    Err(e) => {
                        tracing::warn!(error = %e.message, "update state");
                        return;
                    }
                };
                let settled =
                    !matches!(rec.state, UpdateState::Trying | UpdateState::ReadyToReboot);
                if !resumed && rec.boot_id.as_deref() != Some(this.boot_id.as_str()) {
                    resumed = true;
                    this.resume_after_reboot(rec).await;
                }
                if settled || tokio::time::Instant::now() >= deadline {
                    return;
                }
                tokio::time::sleep(WATCH_POLL).await;
            }
        });
    }

    async fn resume_after_reboot(self: &Arc<Self>, mut rec: UpdateRecord) {
        if rec.stopped.is_empty()
            || matches!(rec.state, UpdateState::Waiting | UpdateState::Building)
        {
            return;
        }
        let stopped = std::mem::take(&mut rec.stopped);
        if let Err(e) = self.update_store().save(&rec) {
            tracing::warn!(error = %e.message, "update state");
            return;
        }
        let auto = self
            .db()
            .and_then(|db| db.setting("wt.auto_resume").map_err(RpcError::from))
            .map(|s| s.value == "true")
            .unwrap_or(false);
        if !auto {
            tracing::info!(worktrees = ?stopped, "stopped for the update; wt.auto_resume is off");
            return;
        }
        self.resume_stopped(&stopped).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn daemon(dir: &std::path::Path) -> Arc<Daemon> {
        let cfg = crate::config::Config {
            state_dir: dir.join("state"),
            run_dir: dir.join("run"),
            proxy_dir: dir.join("proxy"),
            ..Default::default()
        };
        let db = match crate::db::Db::open_in_memory() {
            Ok(db) => db,
            Err(e) => panic!("db: {e}"),
        };
        let human = crate::util::HumanUser {
            name: "test".into(),
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            home: dir.to_path_buf(),
        };
        Arc::new(Daemon::new(cfg, db, human, "/bin/false".into()))
    }

    #[test]
    fn refuse_error_lists_the_worktrees() {
        let e = running_error(&["a".into(), "b/c".into()]);
        assert_eq!(e.code, error_code::INVALID_STATE);
        assert!(e.message.contains("a, b/c"));
        assert_eq!(e.data, Some(serde_json::json!({"running": ["a", "b/c"]})));
    }

    #[tokio::test]
    async fn status_starts_idle() -> TestResult {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("state"))?;
        let d = daemon(dir.path());
        let info = d.sys_update_status().await?;
        assert_eq!(info.state, UpdateState::Idle);
        assert_eq!(info.target_generation, None);
        Ok(())
    }

    #[tokio::test]
    async fn update_needs_a_source_and_rejects_bad_ones() -> TestResult {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("state"))?;
        let d = daemon(dir.path());
        let err = d
            .sys_update(SysUpdateParams::default())
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, RpcError::INVALID_PARAMS);
        assert!(err.message.contains("--flake"), "{}", err.message);
        let err = d
            .sys_update(SysUpdateParams {
                system: Some("/etc".into()),
                ..Default::default()
            })
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, RpcError::INVALID_PARAMS);
        let err = d
            .sys_update(SysUpdateParams {
                flake: Some("--impure".into()),
                ..Default::default()
            })
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, RpcError::INVALID_PARAMS);
        Ok(())
    }

    #[tokio::test]
    async fn busy_states_block_updates_and_rollbacks() -> TestResult {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("state"))?;
        let d = daemon(dir.path());
        let rec = UpdateRecord {
            state: UpdateState::Building,
            ..UpdateRecord::default()
        };
        d.update_store().save(&rec)?;
        let err = d
            .sys_update(SysUpdateParams {
                flake: Some("github:me/os".into()),
                ..Default::default()
            })
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, error_code::INVALID_STATE);
        let err = d
            .sys_rollback(SysRollbackParams::default())
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, error_code::INVALID_STATE);
        assert_eq!(d.sys_update_status().await?.state, UpdateState::Building);
        Ok(())
    }
}
