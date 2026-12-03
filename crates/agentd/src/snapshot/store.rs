//! Snapshot metadata in SQLite (the `snapshots` table of `agentd.db`).
//!
//! The table is also created by `Db::open` (via [`super::SCHEMA`]); opening a
//! [`Store`] runs the same idempotent schema so the store works standalone.

use std::path::Path;
use std::time::Duration;

use neurox_core::api::SnapshotInfo;
use neurox_core::names::WtName;
use rusqlite::{params, Connection, OptionalExtension, Row};

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS snapshots (
    seq         INTEGER PRIMARY KEY AUTOINCREMENT,
    worktree    TEXT NOT NULL,
    id          TEXT NOT NULL,
    created_at  INTEGER NOT NULL,
    reason      TEXT NOT NULL,
    head        TEXT NOT NULL,
    head_ref    TEXT,
    branch      TEXT NOT NULL,
    auto        INTEGER NOT NULL,
    has_index   INTEGER NOT NULL,
    fingerprint TEXT,
    UNIQUE (worktree, id)
);
CREATE INDEX IF NOT EXISTS snapshots_by_worktree ON snapshots (worktree, seq);
";

/// Everything stored about one snapshot.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapshotRecord {
    pub info: SnapshotInfo,
    /// The worktree's branch (`WtInfo::branch`) at snapshot time.
    pub branch: String,
    /// What HEAD pointed to (`refs/heads/…`), `None` when detached.
    pub head_ref: Option<String>,
    /// Whether an index copy (`<snap-id>.index`) was saved.
    pub has_index: bool,
    /// Change fingerprint of the checkout, for deduplication.
    pub fingerprint: Option<String>,
}

pub struct Store {
    conn: Connection,
}

const COLUMNS: &str =
    "id, created_at, reason, head, head_ref, branch, auto, has_index, fingerprint";

fn row_to_record(name: &WtName, row: &Row<'_>) -> rusqlite::Result<SnapshotRecord> {
    Ok(SnapshotRecord {
        info: SnapshotInfo {
            id: row.get("id")?,
            worktree: name.clone(),
            created_at: row.get("created_at")?,
            reason: row.get("reason")?,
            head: row.get("head")?,
            auto: row.get("auto")?,
        },
        branch: row.get("branch")?,
        head_ref: row.get("head_ref")?,
        has_index: row.get("has_index")?,
        fingerprint: row.get("fingerprint")?,
    })
}

impl Store {
    pub fn open(path: &Path) -> rusqlite::Result<Self> {
        Self::init(Connection::open(path)?)
    }

    pub fn open_in_memory() -> rusqlite::Result<Self> {
        Self::init(Connection::open_in_memory()?)
    }

    fn init(conn: Connection) -> rusqlite::Result<Self> {
        conn.busy_timeout(Duration::from_secs(5))?;
        conn.execute_batch(SCHEMA)?;
        Ok(Self { conn })
    }

    pub fn insert(&self, rec: &SnapshotRecord) -> rusqlite::Result<()> {
        self.conn.execute(
            "INSERT INTO snapshots (worktree, id, created_at, reason, head, head_ref, branch,
                                    auto, has_index, fingerprint)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10)",
            params![
                rec.info.worktree.as_str(),
                rec.info.id,
                rec.info.created_at,
                rec.info.reason,
                rec.info.head,
                rec.head_ref,
                rec.branch,
                rec.info.auto,
                rec.has_index,
                rec.fingerprint,
            ],
        )?;
        Ok(())
    }

    /// Snapshots of `name`, newest (last inserted) first.
    pub fn list(&self, name: &WtName) -> rusqlite::Result<Vec<SnapshotRecord>> {
        let mut stmt = self.conn.prepare(&format!(
            "SELECT {COLUMNS} FROM snapshots WHERE worktree = ?1 ORDER BY seq DESC"
        ))?;
        let rows = stmt.query_map(params![name.as_str()], |row| row_to_record(name, row))?;
        rows.collect()
    }

    pub fn latest(&self, name: &WtName) -> rusqlite::Result<Option<SnapshotRecord>> {
        self.conn
            .query_row(
                &format!(
                    "SELECT {COLUMNS} FROM snapshots WHERE worktree = ?1
                     ORDER BY seq DESC LIMIT 1"
                ),
                params![name.as_str()],
                |row| row_to_record(name, row),
            )
            .optional()
    }

    pub fn get(&self, name: &WtName, id: &str) -> rusqlite::Result<Option<SnapshotRecord>> {
        self.conn
            .query_row(
                &format!("SELECT {COLUMNS} FROM snapshots WHERE worktree = ?1 AND id = ?2"),
                params![name.as_str(), id],
                |row| row_to_record(name, row),
            )
            .optional()
    }

    /// Whether `id` is already used by a snapshot of `name`.
    pub fn id_taken(&self, name: &WtName, id: &str) -> rusqlite::Result<bool> {
        Ok(self
            .conn
            .query_row(
                "SELECT 1 FROM snapshots WHERE worktree = ?1 AND id = ?2",
                params![name.as_str(), id],
                |_| Ok(()),
            )
            .optional()?
            .is_some())
    }

    /// Deletes the metadata of all snapshots of `name` (files are kept).
    /// Returns the number of rows removed.
    pub fn forget(&self, name: &WtName) -> rusqlite::Result<usize> {
        self.conn.execute(
            "DELETE FROM snapshots WHERE worktree = ?1",
            params![name.as_str()],
        )
    }

    /// Deletes the metadata of one snapshot (`sys gc`, ADR 0012). Returns
    /// whether a row was removed.
    pub fn delete(&self, name: &WtName, id: &str) -> rusqlite::Result<bool> {
        Ok(self.conn.execute(
            "DELETE FROM snapshots WHERE worktree = ?1 AND id = ?2",
            params![name.as_str(), id],
        )? > 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn name(s: &str) -> Result<WtName, Box<dyn std::error::Error>> {
        Ok(WtName::parse(s)?)
    }

    fn rec(wt: &WtName, id: &str, ts: i64) -> SnapshotRecord {
        SnapshotRecord {
            info: SnapshotInfo {
                id: id.to_owned(),
                worktree: wt.clone(),
                created_at: ts,
                reason: format!("reason {id}"),
                head: "0123456789abcdef0123456789abcdef01234567".to_owned(),
                auto: ts % 2 == 0,
            },
            branch: "neurox/a".to_owned(),
            head_ref: Some("refs/heads/neurox/a".to_owned()),
            has_index: true,
            fingerprint: Some("fp".to_owned()),
        }
    }

    #[test]
    fn round_trip_and_order() -> Result<(), Box<dyn std::error::Error>> {
        let store = Store::open_in_memory()?;
        let a = name("a")?;
        let b = name("a/b")?;
        let r1 = rec(&a, "100-1", 100);
        let mut r2 = rec(&a, "100-2", 100);
        r2.head_ref = None;
        r2.fingerprint = None;
        r2.has_index = false;
        let r3 = rec(&b, "101-1", 101);
        store.insert(&r1)?;
        store.insert(&r2)?;
        store.insert(&r3)?;

        assert_eq!(store.list(&a)?, vec![r2.clone(), r1.clone()]);
        assert_eq!(store.list(&b)?, vec![r3.clone()]);
        assert_eq!(store.latest(&a)?, Some(r2.clone()));
        assert_eq!(store.get(&a, "100-1")?, Some(r1));
        assert_eq!(store.get(&a, "101-1")?, None);
        assert!(store.id_taken(&a, "100-2")?);
        assert!(!store.id_taken(&b, "100-2")?);
        assert_eq!(store.latest(&name("c")?)?, None);

        // Duplicate ids are rejected.
        assert!(store.insert(&r2).is_err());

        assert!(store.delete(&b, "101-1")?);
        assert!(!store.delete(&b, "101-1")?);
        assert!(store.list(&b)?.is_empty());
        store.insert(&r3)?;

        assert_eq!(store.forget(&a)?, 2);
        assert!(store.list(&a)?.is_empty());
        assert_eq!(store.list(&b)?.len(), 1);
        Ok(())
    }

    #[test]
    fn works_with_the_daemon_database() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("agentd.db");
        let _db = crate::db::Db::open(&path)?;
        let store = Store::open(&path)?;
        let a = name("a")?;
        store.insert(&rec(&a, "5-1", 5))?;
        drop(store);
        let store = Store::open(&path)?;
        assert_eq!(store.list(&a)?.len(), 1);
        Ok(())
    }
}
