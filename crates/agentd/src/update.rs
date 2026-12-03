//! A/B system updates and rollback (docs/spec.md §14, ADR 0012).
//!
//! `sys update` installs a new NixOS generation as a **one-shot** systemd-boot
//! entry while the running generation stays the default. After the reboot
//! the boot check ([`check`], `neurox-boot-check.service`) makes the new
//! entry the default once agentd and SSH answer; if the new system panics,
//! hangs or fails the check, the next boot is the old default again.
//!
//! The outcome is kept in the database (one row) and reconciled with what
//! is observed after a reboot: which generation runs, and what the boot
//! check wrote ([`CheckResult`]).
//!
//! All external commands go through a [`crate::deps::Runner`], so the logic
//! is tested without systemd-boot or Nix.

pub mod boot;
pub mod check;
pub mod ops;
pub mod system;

use std::path::{Path, PathBuf};
use std::time::Duration;

use neurox_core::api::{error_code, UpdateInfo, UpdateState};
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection, OptionalExtension};
use serde::{Deserialize, Serialize};

use crate::util;

/// `[update]` in agentd.toml, written by the NixOS module (`neurox.update`).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields, default)]
pub struct UpdateConfig {
    /// Flake `sys update` builds from when the request names none
    /// (`[system] update_flake` in neurox.toml).
    pub flake: Option<String>,
    /// `nixosConfigurations.<host>` of that flake.
    pub host: String,
    /// The NixOS system profile.
    pub profile: PathBuf,
    /// Where read-only snapshots of the root subvolume go (same file system).
    pub snapshot_dir: PathBuf,
    /// Root snapshots kept; older ones are deleted.
    pub keep_snapshots: usize,
}

impl Default for UpdateConfig {
    fn default() -> Self {
        Self {
            flake: None,
            host: "neurox".to_owned(),
            profile: PathBuf::from("/nix/var/nix/profiles/system"),
            snapshot_dir: PathBuf::from("/.snapshots"),
            keep_snapshots: 3,
        }
    }
}

/// Directory with the files shared with the boot check:
/// `<state_dir>/update`.
pub fn update_dir(state_dir: &Path) -> PathBuf {
    state_dir.join("update")
}

/// Written by `sys update` before the reboot; read (and removed) by the boot
/// check on the next boot. Its presence starts `neurox-boot-check.service`.
pub const PENDING_FILE: &str = "pending.json";
/// Written by the boot check: the outcome of the last trial boot.
pub const CHECK_FILE: &str = "last-check.json";

/// The trial boot `sys update` prepared.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Pending {
    /// Boot entry of the new generation (the one-shot entry).
    pub entry: String,
    pub generation: u64,
    /// Default entry kept while the new one is tried.
    pub previous_entry: String,
    pub ts: i64,
}

/// What the boot check found on a trial boot.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CheckResult {
    pub boot_id: String,
    /// The entry that was tried.
    pub entry: String,
    pub ok: bool,
    pub message: String,
    pub ts: i64,
}

/// Reads a JSON file; `None` if it does not exist or does not parse.
pub fn read_json<T: for<'de> Deserialize<'de>>(path: &Path) -> Option<T> {
    let text = std::fs::read_to_string(path).ok()?;
    match serde_json::from_str(&text) {
        Ok(value) => Some(value),
        Err(e) => {
            tracing::warn!(path = %path.display(), error = %e, "ignoring unreadable file");
            None
        }
    }
}

/// Writes a JSON file atomically and durably (it must survive a reboot that
/// follows right after).
pub fn write_json<T: Serialize>(path: &Path, value: &T) -> std::io::Result<()> {
    use std::io::Write;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let data = serde_json::to_vec_pretty(value).map_err(std::io::Error::other)?;
    let tmp = path.with_extension("tmp");
    {
        let mut file = std::fs::File::create(&tmp)?;
        file.write_all(&data)?;
        file.sync_all()?;
    }
    std::fs::rename(&tmp, path)?;
    if let Some(dir) = path.parent() {
        std::fs::File::open(dir)?.sync_all()?;
    }
    Ok(())
}

// ------------------------------------------------------------ state

/// Whether an update record may go from `from` to `to`.
pub fn can_move(from: UpdateState, to: UpdateState) -> bool {
    use UpdateState::*;
    matches!(
        (from, to),
        // A new attempt (or "already up to date") after a finished one, or
        // replacing an installed one that was not booted yet.
        (Idle | Succeeded | RolledBack | Failed | ReadyToReboot, Waiting | Building | Idle)
            | (Waiting, Building | Failed)
            | (Building, ReadyToReboot | Failed | Idle)
            // Failed: cancelled by `sys rollback` before the reboot.
            | (ReadyToReboot, Trying | Succeeded | RolledBack | Failed)
            | (Trying, Succeeded | RolledBack)
    )
}

/// States in which another update or a rollback must wait.
pub fn is_busy(state: UpdateState) -> bool {
    matches!(
        state,
        UpdateState::Waiting | UpdateState::Building | UpdateState::Trying
    )
}

/// The last or current update, as stored.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct UpdateRecord {
    pub state: UpdateState,
    /// Generation running when the update started.
    pub from_generation: Option<u64>,
    pub target_generation: Option<u64>,
    pub target_system: Option<String>,
    pub target_entry: Option<String>,
    pub previous_entry: Option<String>,
    pub started_at: Option<i64>,
    pub finished_at: Option<i64>,
    pub message: Option<String>,
    /// Boot on which the record last changed before a reboot was expected.
    pub boot_id: Option<String>,
    /// Worktrees `--stop` stopped; resumed after the reboot when
    /// `wt.auto_resume` is on, or right away if the update fails.
    #[serde(default)]
    pub stopped: Vec<String>,
}

impl Default for UpdateRecord {
    fn default() -> Self {
        Self {
            state: UpdateState::Idle,
            from_generation: None,
            target_generation: None,
            target_system: None,
            target_entry: None,
            previous_entry: None,
            started_at: None,
            finished_at: None,
            message: None,
            boot_id: None,
            stopped: Vec::new(),
        }
    }
}

impl UpdateRecord {
    /// Moves to `to`, checking the transition.
    pub fn move_to(&mut self, to: UpdateState, now: i64) -> Result<(), RpcError> {
        if !can_move(self.state, to) {
            return Err(RpcError::new(
                error_code::INVALID_STATE,
                format!(
                    "the update is {}; it cannot become {}",
                    state_name(self.state),
                    state_name(to)
                ),
            ));
        }
        self.state = to;
        if matches!(
            to,
            UpdateState::Idle
                | UpdateState::Succeeded
                | UpdateState::RolledBack
                | UpdateState::Failed
        ) {
            self.finished_at = Some(now);
        }
        Ok(())
    }

    /// A fresh attempt that starts now, keeping nothing of the last one.
    pub fn start(from: &UpdateRecord, state: UpdateState, now: i64) -> Result<Self, RpcError> {
        let mut next = from.clone();
        next.move_to(state, now)?;
        Ok(Self {
            state: next.state,
            started_at: Some(now),
            ..Self::default()
        })
    }

    pub fn info(&self, current_generation: Option<u64>) -> UpdateInfo {
        UpdateInfo {
            state: self.state,
            current_generation: current_generation.unwrap_or(0),
            target_generation: self.target_generation,
            target_system: self.target_system.clone(),
            started_at: self.started_at,
            finished_at: self.finished_at,
            message: self.message.clone(),
        }
    }
}

/// `ready_to_reboot` etc., as in the API.
pub fn state_name(state: UpdateState) -> String {
    serde_json::to_value(state)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_else(|| format!("{state:?}"))
}

/// What is observed now, to reconcile a stored record with.
#[derive(Debug, Clone, Copy)]
pub struct Observed<'a> {
    pub current_generation: Option<u64>,
    pub boot_id: &'a str,
    pub last_check: Option<&'a CheckResult>,
}

/// The record after what happened since it was written (a reboot, a boot
/// check), or `None` if nothing changed.
pub fn reconcile(rec: &UpdateRecord, obs: &Observed<'_>, now: i64) -> Option<UpdateRecord> {
    let target = rec.target_generation?;
    let rebooted = rec.boot_id.as_deref() != Some(obs.boot_id);
    let check = obs.last_check.filter(|c| {
        Some(c.entry.as_str()) == rec.target_entry.as_deref()
            && rec.started_at.is_none_or(|started| c.ts >= started)
    });
    let mut next = rec.clone();
    match rec.state {
        UpdateState::ReadyToReboot if !rebooted => return None,
        UpdateState::ReadyToReboot | UpdateState::Trying => {
            if obs.current_generation == Some(target) {
                match check {
                    Some(c) if c.ok => {
                        next.state = UpdateState::Succeeded;
                        next.finished_at = Some(now);
                        next.message = Some(format!(
                            "generation {target} passed its boot check and is the default"
                        ));
                    }
                    _ if rec.state == UpdateState::Trying => return None,
                    _ => {
                        next.state = UpdateState::Trying;
                        next.message = Some(format!(
                            "booted generation {target}; waiting for the boot check"
                        ));
                    }
                }
            } else {
                let running = obs
                    .current_generation
                    .map_or_else(|| "an unknown generation".to_owned(), |g| g.to_string());
                let why = match check {
                    Some(c) if !c.ok => format!("it failed its boot check: {}", c.message),
                    _ => "it did not finish booting (kernel panic, hang or power loss)".to_owned(),
                };
                next.state = UpdateState::RolledBack;
                next.finished_at = Some(now);
                next.message = Some(format!(
                    "generation {target} was not kept: {why}; generation {running} is running"
                ));
            }
        }
        _ => return None,
    }
    (next != *rec).then_some(next)
}

// ------------------------------------------------------------ store

/// Table owned by this module (one row).
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS system_update (
    id     INTEGER PRIMARY KEY CHECK (id = 1),
    record TEXT NOT NULL
);
";

fn db_err(e: impl std::fmt::Display) -> RpcError {
    util::failed(format!("update state: {e}"))
}

/// The update record in agentd's database (own connection, like the other
/// tables kept outside [`crate::db::Db`]).
#[derive(Debug, Clone)]
pub struct UpdateStore {
    db_path: PathBuf,
}

impl UpdateStore {
    pub fn new(db_path: &Path) -> Self {
        Self {
            db_path: db_path.to_path_buf(),
        }
    }

    fn open(&self) -> Result<Connection, RpcError> {
        let conn = Connection::open(&self.db_path).map_err(db_err)?;
        conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
        conn.execute_batch(SCHEMA).map_err(db_err)?;
        Ok(conn)
    }

    /// The stored record, or an idle one.
    pub fn load(&self) -> Result<UpdateRecord, RpcError> {
        let conn = self.open()?;
        let text: Option<String> = conn
            .query_row("SELECT record FROM system_update WHERE id = 1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(db_err)?;
        match text {
            None => Ok(UpdateRecord::default()),
            Some(text) => serde_json::from_str(&text).map_err(db_err),
        }
    }

    pub fn save(&self, rec: &UpdateRecord) -> Result<(), RpcError> {
        let text = serde_json::to_string(rec).map_err(db_err)?;
        self.open()?
            .execute(
                "INSERT INTO system_update (id, record) VALUES (1, ?1)
                 ON CONFLICT (id) DO UPDATE SET record = excluded.record",
                params![text],
            )
            .map_err(db_err)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use UpdateState::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn transitions() {
        for from in [Idle, Succeeded, RolledBack, Failed, ReadyToReboot] {
            assert!(can_move(from, Building), "{from:?}");
            assert!(can_move(from, Waiting), "{from:?}");
        }
        for from in [Waiting, Building, Trying] {
            assert!(!can_move(from, Waiting), "{from:?}");
            assert!(is_busy(from));
        }
        assert!(can_move(Waiting, Building));
        assert!(can_move(Building, ReadyToReboot));
        assert!(can_move(ReadyToReboot, Trying));
        assert!(can_move(Trying, Succeeded));
        assert!(can_move(Trying, RolledBack));
        assert!(!can_move(Trying, Failed));
        assert!(!can_move(Succeeded, Trying));
        assert!(!can_move(Idle, ReadyToReboot));
        assert!(!is_busy(ReadyToReboot));
    }

    #[test]
    fn move_to_sets_finished_and_rejects_jumps() -> TestResult {
        let mut rec = UpdateRecord::default();
        assert!(rec.move_to(Succeeded, 5).is_err());
        rec.move_to(Building, 5)?;
        assert_eq!(rec.finished_at, None);
        rec.move_to(Failed, 9)?;
        assert_eq!(rec.finished_at, Some(9));
        let next = UpdateRecord::start(&rec, Waiting, 10)?;
        assert_eq!(
            (next.state, next.started_at, next.finished_at),
            (Waiting, Some(10), None)
        );
        assert_eq!(state_name(ReadyToReboot), "ready_to_reboot");
        Ok(())
    }

    fn ready(boot: &str) -> UpdateRecord {
        UpdateRecord {
            state: ReadyToReboot,
            from_generation: Some(2),
            target_generation: Some(3),
            target_system: Some("/nix/store/x-nixos".into()),
            target_entry: Some("nixos-generation-3.conf".into()),
            previous_entry: Some("nixos-generation-2.conf".into()),
            started_at: Some(100),
            boot_id: Some(boot.into()),
            ..UpdateRecord::default()
        }
    }

    fn check(ok: bool, ts: i64) -> CheckResult {
        CheckResult {
            boot_id: "b2".into(),
            entry: "nixos-generation-3.conf".into(),
            ok,
            message: if ok {
                "ok".into()
            } else {
                "agentd did not answer".into()
            },
            ts,
        }
    }

    fn observe<'a>(generation: u64, boot: &'a str, c: Option<&'a CheckResult>) -> Observed<'a> {
        Observed {
            current_generation: Some(generation),
            boot_id: boot,
            last_check: c,
        }
    }

    #[test]
    fn nothing_changes_before_the_reboot() {
        assert_eq!(reconcile(&ready("b1"), &observe(2, "b1", None), 200), None);
        assert_eq!(
            reconcile(&UpdateRecord::default(), &observe(2, "b1", None), 200),
            None
        );
    }

    #[test]
    fn new_generation_is_tried_then_succeeds() -> TestResult {
        let rec = ready("b1");
        let trying = reconcile(&rec, &observe(3, "b2", None), 200).ok_or("expected a change")?;
        assert_eq!(trying.state, Trying);
        assert_eq!(trying.finished_at, None);
        // Still waiting for the check: no change.
        assert_eq!(reconcile(&trying, &observe(3, "b2", None), 210), None);
        // A failed check on the trial boot: the machine reboots by itself.
        let failed = check(false, 220);
        assert_eq!(
            reconcile(&trying, &observe(3, "b2", Some(&failed)), 220),
            None
        );
        let ok = check(true, 230);
        let done = reconcile(&trying, &observe(3, "b2", Some(&ok)), 230).ok_or("change")?;
        assert_eq!(done.state, Succeeded);
        assert_eq!(done.finished_at, Some(230));
        // Directly from ReadyToReboot when the check is already there.
        let done = reconcile(&rec, &observe(3, "b2", Some(&ok)), 240).ok_or("change")?;
        assert_eq!(done.state, Succeeded);
        Ok(())
    }

    #[test]
    fn stale_or_foreign_checks_are_ignored() -> TestResult {
        let rec = ready("b1");
        let old = check(true, 50); // before this update started
        let next = reconcile(&rec, &observe(3, "b2", Some(&old)), 200).ok_or("change")?;
        assert_eq!(next.state, Trying);
        let mut other = check(true, 150);
        other.entry = "nixos-generation-9.conf".into();
        let next = reconcile(&rec, &observe(3, "b2", Some(&other)), 200).ok_or("change")?;
        assert_eq!(next.state, Trying);
        Ok(())
    }

    #[test]
    fn falling_back_is_rolled_back_with_the_reason() -> TestResult {
        let rec = ready("b1");
        let failed = check(false, 150);
        let next = reconcile(&rec, &observe(2, "b3", Some(&failed)), 300).ok_or("change")?;
        assert_eq!(next.state, RolledBack);
        assert_eq!(next.finished_at, Some(300));
        let msg = next.message.unwrap_or_default();
        assert!(
            msg.contains("failed its boot check: agentd did not answer"),
            "{msg}"
        );
        assert!(msg.contains("generation 2 is running"), "{msg}");

        let next = reconcile(&rec, &observe(2, "b3", None), 300).ok_or("change")?;
        assert_eq!(next.state, RolledBack);
        assert!(next
            .message
            .unwrap_or_default()
            .contains("did not finish booting"));

        // Trying (agentd saw the trial boot) and then the old system again.
        let mut trying = rec.clone();
        trying.state = Trying;
        let next = reconcile(&trying, &observe(2, "b3", None), 300).ok_or("change")?;
        assert_eq!(next.state, RolledBack);
        Ok(())
    }

    #[test]
    fn store_round_trips() -> TestResult {
        let dir = tempfile::tempdir()?;
        let store = UpdateStore::new(&dir.path().join("agentd.db"));
        assert_eq!(store.load()?, UpdateRecord::default());
        let mut rec = ready("b1");
        rec.stopped = vec!["a".into(), "b/c".into()];
        store.save(&rec)?;
        assert_eq!(store.load()?, rec);
        rec.state = Succeeded;
        store.save(&rec)?;
        assert_eq!(
            UpdateStore::new(&dir.path().join("agentd.db"))
                .load()?
                .state,
            Succeeded
        );
        Ok(())
    }

    #[test]
    fn json_files_round_trip() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = update_dir(dir.path()).join(PENDING_FILE);
        let pending = Pending {
            entry: "nixos-generation-3.conf".into(),
            generation: 3,
            previous_entry: "nixos-generation-2.conf".into(),
            ts: 7,
        };
        write_json(&path, &pending)?;
        assert_eq!(read_json::<Pending>(&path), Some(pending));
        std::fs::write(&path, "not json")?;
        assert_eq!(read_json::<Pending>(&path), None);
        assert_eq!(read_json::<Pending>(&dir.path().join("missing")), None);
        Ok(())
    }

    #[test]
    fn config_section_parses() -> Result<(), toml::de::Error> {
        let cfg = crate::config::Config::parse(
            "[update]\nflake = \"github:me/os\"\nhost = \"box\"\nkeep_snapshots = 5\n",
        )?;
        assert_eq!(cfg.update.flake.as_deref(), Some("github:me/os"));
        assert_eq!(cfg.update.host, "box");
        assert_eq!(cfg.update.keep_snapshots, 5);
        assert_eq!(
            cfg.update.profile,
            Path::new("/nix/var/nix/profiles/system")
        );
        assert_eq!(
            crate::config::Config::parse("")?.update,
            UpdateConfig::default()
        );
        Ok(())
    }
}
