//! External MCP servers a human approved (spec §9 "새 외부 MCP 서버 추가는
//! 항상 승인 대상"), so each is asked once.
//!
//! The key is what decides what runs with which credentials: project,
//! server name, package, the locked store path (the exact program) and the
//! secret names. Changing any of them needs a new approval.

use std::path::{Path, PathBuf};
use std::time::Duration;

use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection, OptionalExtension};

use crate::util::failed;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mcp_servers_approved (
    project     TEXT NOT NULL,
    server      TEXT NOT NULL,
    package     TEXT NOT NULL,
    store_path  TEXT NOT NULL,
    secrets     TEXT NOT NULL,
    approval_id INTEGER,
    approved_at INTEGER NOT NULL,
    PRIMARY KEY (project, server, package, store_path, secrets)
);
";

#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub struct ServerKey {
    pub project: PathBuf,
    pub server: String,
    pub package: String,
    pub store_path: String,
    /// Sorted, deduplicated.
    pub secrets: Vec<String>,
}

impl ServerKey {
    pub fn new(
        project: &Path,
        server: &str,
        package: &str,
        store_path: &str,
        secrets: &[String],
    ) -> Self {
        let mut secrets = secrets.to_vec();
        secrets.sort();
        secrets.dedup();
        Self {
            project: project.to_path_buf(),
            server: server.to_owned(),
            package: package.to_owned(),
            store_path: store_path.to_owned(),
            secrets,
        }
    }

    fn secrets_text(&self) -> String {
        self.secrets.join(",")
    }
}

fn db_err(e: rusqlite::Error) -> RpcError {
    failed(format!("approved MCP servers: {e}"))
}

fn conn(db_path: &Path) -> Result<Connection, RpcError> {
    let conn = Connection::open(db_path).map_err(db_err)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
    conn.execute_batch(SCHEMA).map_err(db_err)?;
    Ok(conn)
}

pub fn is_approved(db_path: &Path, key: &ServerKey) -> Result<bool, RpcError> {
    let found: Option<i64> = conn(db_path)?
        .query_row(
            "SELECT 1 FROM mcp_servers_approved
             WHERE project = ?1 AND server = ?2 AND package = ?3 AND store_path = ?4 AND secrets = ?5",
            params![
                key.project.to_string_lossy(),
                key.server,
                key.package,
                key.store_path,
                key.secrets_text()
            ],
            |row| row.get(0),
        )
        .optional()
        .map_err(db_err)?;
    Ok(found.is_some())
}

pub fn remember(db_path: &Path, key: &ServerKey, approval_id: Option<i64>) -> Result<(), RpcError> {
    conn(db_path)?
        .execute(
            "INSERT INTO mcp_servers_approved
                 (project, server, package, store_path, secrets, approval_id, approved_at)
             VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)
             ON CONFLICT DO UPDATE SET approval_id = excluded.approval_id,
                                       approved_at = excluded.approved_at",
            params![
                key.project.to_string_lossy(),
                key.server,
                key.package,
                key.store_path,
                key.secrets_text(),
                approval_id,
                crate::util::now()
            ],
        )
        .map_err(db_err)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn remembered_per_exact_key() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let db = dir.path().join("a.db");
        let key = ServerKey::new(
            Path::new("/r"),
            "github",
            "github-mcp@1.4",
            "/nix/store/a-x",
            &["B".into(), "A".into(), "A".into()],
        );
        assert!(!is_approved(&db, &key)?);
        remember(&db, &key, Some(3))?;
        remember(&db, &key, Some(4))?;
        assert!(is_approved(&db, &key)?);
        let same = ServerKey::new(
            Path::new("/r"),
            "github",
            "github-mcp@1.4",
            "/nix/store/a-x",
            &["A".into(), "B".into()],
        );
        assert!(is_approved(&db, &same)?);
        for other in [
            ServerKey::new(
                Path::new("/r2"),
                "github",
                "github-mcp@1.4",
                "/nix/store/a-x",
                &same.secrets,
            ),
            ServerKey::new(
                Path::new("/r"),
                "gh",
                "github-mcp@1.4",
                "/nix/store/a-x",
                &same.secrets,
            ),
            ServerKey::new(
                Path::new("/r"),
                "github",
                "github-mcp@1.5",
                "/nix/store/a-x",
                &same.secrets,
            ),
            ServerKey::new(
                Path::new("/r"),
                "github",
                "github-mcp@1.4",
                "/nix/store/b-x",
                &same.secrets,
            ),
            ServerKey::new(
                Path::new("/r"),
                "github",
                "github-mcp@1.4",
                "/nix/store/a-x",
                &["A".into()],
            ),
        ] {
            assert!(!is_approved(&db, &other)?, "{other:?}");
        }
        Ok(())
    }
}
