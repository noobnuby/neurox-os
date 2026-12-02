//! SQLite state (docs/spec.md §6 "상태 저장과 복구").
//!
//! Every state change is one transaction, so a crash leaves either the old or
//! the new state.

use std::path::{Path, PathBuf};

use neurox_core::api::{ConfigEntry, Event, WtInfo, WtStatus};
use neurox_core::names::WtName;
use rusqlite::{params, Connection, OptionalExtension, Row};

#[derive(Debug, thiserror::Error)]
pub enum DbError {
    #[error("database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("worktree {0} not found")]
    NotFound(WtName),
    #[error("worktree {0} already exists")]
    AlreadyExists(WtName),
    #[error("worktree {name} cannot go from {from} to {to}")]
    InvalidTransition {
        name: WtName,
        from: WtStatus,
        to: WtStatus,
    },
    #[error("corrupt row: {0}")]
    Corrupt(String),
    #[error("unknown setting {0:?}")]
    UnknownSetting(String),
    #[error("invalid value for {key}: {reason}")]
    InvalidSetting { key: String, reason: String },
}

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS worktrees (
    name        TEXT PRIMARY KEY,
    agent       TEXT NOT NULL,
    status      TEXT NOT NULL,
    repo        TEXT NOT NULL,
    gitdir      TEXT NOT NULL,
    branch      TEXT NOT NULL,
    base        TEXT NOT NULL,
    path        TEXT NOT NULL,
    prompt      TEXT,
    budget      TEXT,
    boot_id     TEXT,
    created_at  INTEGER NOT NULL,
    updated_at  INTEGER NOT NULL,
    finished_at INTEGER,
    exit_code   INTEGER,
    error       TEXT
);
CREATE TABLE IF NOT EXISTS events (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    worktree TEXT NOT NULL,
    ts       INTEGER NOT NULL,
    kind     TEXT NOT NULL,
    message  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS events_by_worktree ON events (worktree, id);
CREATE TABLE IF NOT EXISTS net_log (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    worktree   TEXT NOT NULL,
    ts         INTEGER NOT NULL,
    host       TEXT NOT NULL,
    port       INTEGER NOT NULL,
    allowed    INTEGER NOT NULL,
    reason     TEXT NOT NULL,
    bytes_up   INTEGER NOT NULL,
    bytes_down INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS settings (
    key   TEXT PRIMARY KEY,
    value TEXT NOT NULL
);
";

/// A stored worktree with the fields agentd needs beyond [`WtInfo`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WtRecord {
    pub info: WtInfo,
    /// Common git directory of the main repository.
    pub gitdir: PathBuf,
    pub prompt: Option<String>,
    /// Boot on which the agent was last started.
    pub boot_id: Option<String>,
}

/// One proxied (or refused) connection.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NetRecord {
    pub worktree: String,
    pub ts: i64,
    pub host: String,
    pub port: u16,
    pub allowed: bool,
    pub reason: String,
    pub bytes_up: u64,
    pub bytes_down: u64,
}

/// User settings changeable with `neurox config set`.
pub struct Setting {
    pub key: &'static str,
    pub default: &'static str,
    pub description: &'static str,
    pub validate: fn(&str) -> Result<(), String>,
}

pub const SETTINGS: &[Setting] = &[
    Setting {
        key: "agent.default",
        default: "claude",
        description: "Agent used by `wt create` without --agent",
        validate: |v| {
            neurox_adapters::get(v)
                .map(|_| ())
                .ok_or_else(|| format!("unknown agent {v:?}"))
        },
    },
    Setting {
        key: "wt.retry_limit",
        default: "5",
        description: "Stop a worktree after the same failure this many times in a row",
        validate: |v| match v.parse::<u32>() {
            Ok(1..=100) => Ok(()),
            _ => Err("expected a number from 1 to 100".to_owned()),
        },
    },
    Setting {
        key: "wt.max_depth",
        default: "3",
        description: "Levels of child worktrees an agent may create below a top-level worktree",
        validate: |v| match v.parse::<u32>() {
            Ok(0..=10) => Ok(()),
            _ => Err("expected a number from 0 to 10".to_owned()),
        },
    },
    Setting {
        key: "wt.max_children",
        default: "10",
        description: "Child worktrees an agent may have at once (direct children only)",
        validate: |v| match v.parse::<u32>() {
            Ok(0..=100) => Ok(()),
            _ => Err("expected a number from 0 to 100".to_owned()),
        },
    },
    Setting {
        key: "wt.auto_resume",
        default: "false",
        description: "Resume worktrees that were running before a reboot",
        validate: |v| match v {
            "true" | "false" => Ok(()),
            _ => Err("expected true or false".to_owned()),
        },
    },
    Setting {
        key: "wt.auto_push",
        default: "false",
        description: "Push a worktree's branch when it finishes (through the approval policy)",
        validate: |v| match v {
            "true" | "false" => Ok(()),
            _ => Err("expected true or false".to_owned()),
        },
    },
    Setting {
        key: "snap.retention_days",
        default: "14",
        description:
            "`sys gc` removes snapshots older than this (0: all but the newest per worktree)",
        validate: |v| match v.parse::<u32>() {
            Ok(0..=3650) => Ok(()),
            _ => Err("expected a number of days from 0 to 3650".to_owned()),
        },
    },
];

pub struct Db {
    conn: Connection,
}

fn path_to_sql(path: &Path) -> String {
    path.to_string_lossy().into_owned()
}

impl Db {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> Result<Self, DbError> {
        conn.pragma_update(None, "journal_mode", "WAL")?;
        conn.pragma_update(None, "synchronous", "FULL")?;
        conn.execute_batch(SCHEMA)?;
        for schema in [
            crate::collector::SCHEMA,
            crate::snapshot::SCHEMA,
            crate::verify::SCHEMA,
            crate::approval::SCHEMA,
            crate::netrules::SCHEMA,
            crate::mcplog::SCHEMA,
            crate::gateway::approved::SCHEMA,
            crate::gpu::SCHEMA,
        ] {
            if !schema.is_empty() {
                conn.execute_batch(schema)?;
            }
        }
        Ok(Self { conn })
    }

    fn row_to_record(row: &Row<'_>) -> rusqlite::Result<Result<WtRecord, DbError>> {
        let name: String = row.get("name")?;
        let status: String = row.get("status")?;
        let Ok(name) = WtName::parse(&name) else {
            return Ok(Err(DbError::Corrupt(format!("worktree name {name:?}"))));
        };
        let Some(status) = WtStatus::parse(&status) else {
            return Ok(Err(DbError::Corrupt(format!("status {status:?}"))));
        };
        Ok(Ok(WtRecord {
            info: WtInfo {
                name,
                agent: row.get("agent")?,
                status,
                repo: PathBuf::from(row.get::<_, String>("repo")?),
                branch: row.get("branch")?,
                base: row.get("base")?,
                path: PathBuf::from(row.get::<_, String>("path")?),
                budget: row.get("budget")?,
                created_at: row.get("created_at")?,
                updated_at: row.get("updated_at")?,
                finished_at: row.get("finished_at")?,
                exit_code: row.get("exit_code")?,
                error: row.get("error")?,
            },
            gitdir: PathBuf::from(row.get::<_, String>("gitdir")?),
            prompt: row.get("prompt")?,
            boot_id: row.get("boot_id")?,
        }))
    }

    pub fn insert(&mut self, rec: &WtRecord) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        let exists: Option<i64> = tx
            .query_row(
                "SELECT 1 FROM worktrees WHERE name = ?1",
                params![rec.info.name.as_str()],
                |r| r.get(0),
            )
            .optional()?;
        if exists.is_some() {
            return Err(DbError::AlreadyExists(rec.info.name.clone()));
        }
        let i = &rec.info;
        tx.execute(
            "INSERT INTO worktrees (name, agent, status, repo, gitdir, branch, base, path,
                 prompt, budget, boot_id, created_at, updated_at, finished_at, exit_code, error)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                i.name.as_str(),
                i.agent,
                i.status.as_str(),
                path_to_sql(&i.repo),
                path_to_sql(&rec.gitdir),
                i.branch,
                i.base,
                path_to_sql(&i.path),
                rec.prompt,
                i.budget,
                rec.boot_id,
                i.created_at,
                i.updated_at,
                i.finished_at,
                i.exit_code,
                i.error,
            ],
        )?;
        Self::event_tx(&tx, &i.name, i.created_at, "created", "worktree created")?;
        tx.commit()?;
        Ok(())
    }

    pub fn get(&self, name: &WtName) -> Result<WtRecord, DbError> {
        self.conn
            .query_row(
                "SELECT * FROM worktrees WHERE name = ?1",
                params![name.as_str()],
                Self::row_to_record,
            )
            .optional()?
            .ok_or_else(|| DbError::NotFound(name.clone()))?
    }

    pub fn list(&self) -> Result<Vec<WtRecord>, DbError> {
        let mut stmt = self.conn.prepare("SELECT * FROM worktrees ORDER BY name")?;
        let rows = stmt.query_map([], Self::row_to_record)?;
        let mut out = Vec::new();
        for row in rows {
            out.push(row??);
        }
        Ok(out)
    }

    /// Changes the status if the spec's state table allows it, and records an
    /// event. Setting the current status again only records the event.
    pub fn transition(
        &mut self,
        name: &WtName,
        to: WtStatus,
        now: i64,
        change: StatusChange,
    ) -> Result<WtRecord, DbError> {
        let tx = self.conn.transaction()?;
        let from: String = tx
            .query_row(
                "SELECT status FROM worktrees WHERE name = ?1",
                params![name.as_str()],
                |r| r.get(0),
            )
            .optional()?
            .ok_or_else(|| DbError::NotFound(name.clone()))?;
        let from = WtStatus::parse(&from).ok_or_else(|| DbError::Corrupt(from.clone()))?;
        if from != to && !from.can_become(to) {
            return Err(DbError::InvalidTransition {
                name: name.clone(),
                from,
                to,
            });
        }
        let finished = matches!(to, WtStatus::Done | WtStatus::Failed).then_some(now);
        tx.execute(
            "UPDATE worktrees SET status = ?2, updated_at = ?3, finished_at = ?4,
                 exit_code = ?5, error = ?6, boot_id = COALESCE(?7, boot_id)
             WHERE name = ?1",
            params![
                name.as_str(),
                to.as_str(),
                now,
                finished,
                change.exit_code,
                change.error,
                change.boot_id,
            ],
        )?;
        let message = match (&change.error, change.exit_code) {
            (Some(error), _) => format!("{from} -> {to}: {error}"),
            (None, Some(code)) => format!("{from} -> {to} (exit code {code})"),
            (None, None) => format!("{from} -> {to}"),
        };
        Self::event_tx(&tx, name, now, "status", &message)?;
        tx.commit()?;
        self.get(name)
    }

    pub fn set_budget(
        &mut self,
        name: &WtName,
        budget: Option<&str>,
        now: i64,
    ) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        let n = tx.execute(
            "UPDATE worktrees SET budget = ?2, updated_at = ?3 WHERE name = ?1",
            params![name.as_str(), budget, now],
        )?;
        if n == 0 {
            return Err(DbError::NotFound(name.clone()));
        }
        let message = format!("budget set to {}", budget.unwrap_or("none"));
        Self::event_tx(&tx, name, now, "budget", &message)?;
        tx.commit()?;
        Ok(())
    }

    pub fn delete(&mut self, name: &WtName, now: i64) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        let n = tx.execute(
            "DELETE FROM worktrees WHERE name = ?1",
            params![name.as_str()],
        )?;
        if n == 0 {
            return Err(DbError::NotFound(name.clone()));
        }
        // Events stay for the audit trail (docs/spec.md §6 "기록").
        Self::event_tx(&tx, name, now, "removed", "worktree removed")?;
        tx.commit()?;
        Ok(())
    }

    fn event_tx(
        tx: &rusqlite::Transaction<'_>,
        name: &WtName,
        ts: i64,
        kind: &str,
        message: &str,
    ) -> Result<(), DbError> {
        tx.execute(
            "INSERT INTO events (worktree, ts, kind, message) VALUES (?1, ?2, ?3, ?4)",
            params![name.as_str(), ts, kind, message],
        )?;
        Ok(())
    }

    pub fn add_event(
        &mut self,
        name: &WtName,
        ts: i64,
        kind: &str,
        message: &str,
    ) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        Self::event_tx(&tx, name, ts, kind, message)?;
        tx.commit()?;
        Ok(())
    }

    pub fn events(&self, name: &WtName, after: i64) -> Result<Vec<Event>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, ts, kind, message FROM events
             WHERE worktree = ?1 AND id > ?2 ORDER BY id LIMIT 1000",
        )?;
        let rows = stmt.query_map(params![name.as_str(), after], |r| {
            Ok(Event {
                id: r.get(0)?,
                ts: r.get(1)?,
                kind: r.get(2)?,
                message: r.get(3)?,
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    pub fn log_net(&mut self, rec: &NetRecord) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO net_log (worktree, ts, host, port, allowed, reason, bytes_up, bytes_down)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
            params![
                rec.worktree,
                rec.ts,
                rec.host,
                rec.port,
                rec.allowed,
                rec.reason,
                i64::try_from(rec.bytes_up).unwrap_or(i64::MAX),
                i64::try_from(rec.bytes_down).unwrap_or(i64::MAX),
            ],
        )?;
        Ok(())
    }

    pub fn net_log(&self, worktree: &str) -> Result<Vec<NetRecord>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT worktree, ts, host, port, allowed, reason, bytes_up, bytes_down
             FROM net_log WHERE worktree = ?1 ORDER BY id",
        )?;
        let rows = stmt.query_map(params![worktree], |r| {
            Ok(NetRecord {
                worktree: r.get(0)?,
                ts: r.get(1)?,
                host: r.get(2)?,
                port: r.get(3)?,
                allowed: r.get(4)?,
                reason: r.get(5)?,
                bytes_up: u64::try_from(r.get::<_, i64>(6)?).unwrap_or(0),
                bytes_down: u64::try_from(r.get::<_, i64>(7)?).unwrap_or(0),
            })
        })?;
        Ok(rows.collect::<Result<_, _>>()?)
    }

    fn setting_def(key: &str) -> Result<&'static Setting, DbError> {
        SETTINGS
            .iter()
            .find(|s| s.key == key)
            .ok_or_else(|| DbError::UnknownSetting(key.to_owned()))
    }

    pub fn setting(&self, key: &str) -> Result<ConfigEntry, DbError> {
        let def = Self::setting_def(key)?;
        let value: Option<String> = self
            .conn
            .query_row(
                "SELECT value FROM settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()?;
        Ok(ConfigEntry {
            key: def.key.to_owned(),
            value: value.unwrap_or_else(|| def.default.to_owned()),
            description: def.description.to_owned(),
        })
    }

    pub fn settings(&self) -> Result<Vec<ConfigEntry>, DbError> {
        SETTINGS.iter().map(|s| self.setting(s.key)).collect()
    }

    pub fn set_setting(&mut self, key: &str, value: &str) -> Result<ConfigEntry, DbError> {
        let def = Self::setting_def(key)?;
        (def.validate)(value).map_err(|reason| DbError::InvalidSetting {
            key: key.to_owned(),
            reason,
        })?;
        self.conn.execute(
            "INSERT INTO settings (key, value) VALUES (?1, ?2)
             ON CONFLICT (key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        self.setting(key)
    }
}

/// Extra data recorded with a status change.
#[derive(Debug, Clone, Default)]
pub struct StatusChange {
    pub exit_code: Option<i32>,
    pub error: Option<String>,
    pub boot_id: Option<String>,
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record(name: &str) -> Result<WtRecord, Box<dyn std::error::Error>> {
        let name = WtName::parse(name)?;
        Ok(WtRecord {
            info: WtInfo {
                branch: name.branch(),
                name,
                agent: "shell".into(),
                status: WtStatus::Creating,
                repo: "/home/u/repo".into(),
                base: "abc".into(),
                path: "/var/lib/neurox/worktrees/a/src".into(),
                budget: None,
                created_at: 10,
                updated_at: 10,
                finished_at: None,
                exit_code: None,
                error: None,
            },
            gitdir: "/home/u/repo/.git".into(),
            prompt: Some("hi".into()),
            boot_id: None,
        })
    }

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn insert_get_list_delete() -> TestResult {
        let mut db = Db::open_in_memory()?;
        let rec = record("a")?;
        db.insert(&rec)?;
        assert_eq!(db.get(&rec.info.name)?, rec);
        assert!(matches!(db.insert(&rec), Err(DbError::AlreadyExists(_))));
        db.insert(&record("b/c")?)?;
        let names: Vec<_> = db
            .list()?
            .into_iter()
            .map(|r| r.info.name.to_string())
            .collect();
        assert_eq!(names, ["a", "b/c"]);
        db.delete(&rec.info.name, 20)?;
        assert!(matches!(db.get(&rec.info.name), Err(DbError::NotFound(_))));
        // The audit trail survives deletion.
        assert_eq!(db.events(&rec.info.name, 0)?.len(), 2);
        Ok(())
    }

    #[test]
    fn transitions_are_checked_and_logged() -> TestResult {
        let mut db = Db::open_in_memory()?;
        let rec = record("a")?;
        let name = rec.info.name.clone();
        db.insert(&rec)?;
        let change = StatusChange {
            boot_id: Some("boot1".into()),
            ..Default::default()
        };
        let running = db.transition(&name, WtStatus::Running, 11, change)?;
        assert_eq!(running.info.status, WtStatus::Running);
        assert_eq!(running.boot_id.as_deref(), Some("boot1"));
        assert!(matches!(
            db.transition(&name, WtStatus::Creating, 12, StatusChange::default()),
            Err(DbError::InvalidTransition { .. })
        ));
        let done = db.transition(
            &name,
            WtStatus::Done,
            13,
            StatusChange {
                exit_code: Some(0),
                ..Default::default()
            },
        )?;
        assert_eq!(done.info.finished_at, Some(13));
        assert_eq!(done.info.exit_code, Some(0));
        assert_eq!(done.boot_id.as_deref(), Some("boot1"));
        let events = db.events(&name, 0)?;
        assert_eq!(
            events.last().map(|e| e.message.as_str()),
            Some("running -> done (exit code 0)")
        );
        assert_eq!(db.events(&name, events[0].id)?.len(), events.len() - 1);
        Ok(())
    }

    #[test]
    fn settings_have_defaults_and_validation() -> TestResult {
        let mut db = Db::open_in_memory()?;
        assert_eq!(db.setting("agent.default")?.value, "claude");
        assert_eq!(db.set_setting("agent.default", "shell")?.value, "shell");
        assert_eq!(db.setting("agent.default")?.value, "shell");
        assert!(matches!(
            db.set_setting("agent.default", "nope"),
            Err(DbError::InvalidSetting { .. })
        ));
        assert!(matches!(
            db.setting("nope"),
            Err(DbError::UnknownSetting(_))
        ));
        assert_eq!(db.settings()?.len(), SETTINGS.len());
        Ok(())
    }

    #[test]
    fn net_log_round_trips() -> TestResult {
        let mut db = Db::open_in_memory()?;
        let rec = NetRecord {
            worktree: "a".into(),
            ts: 1,
            host: "github.com".into(),
            port: 443,
            allowed: true,
            reason: "allow list".into(),
            bytes_up: 10,
            bytes_down: 20,
        };
        db.log_net(&rec)?;
        assert_eq!(db.net_log("a")?, vec![rec]);
        Ok(())
    }

    #[test]
    fn state_survives_reopen() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("agentd.db");
        let rec = record("a")?;
        Db::open(&path)?.insert(&rec)?;
        assert_eq!(Db::open(&path)?.get(&rec.info.name)?, rec);
        Ok(())
    }
}
