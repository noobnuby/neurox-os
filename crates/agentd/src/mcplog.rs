//! The MCP call log (spec §9 "모든 호출을 기록한다", ADR 0009).
//!
//! MINIMAL STUB written by M5 part B (gateway); part A owns this module and
//! its full version (listing, `mcp.calls`) replaces this one. Only the
//! names below are used by the gateway.

use std::path::Path;
use std::time::Duration;

use neurox_core::api::Decision;
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection};

use crate::util::failed;

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS mcp_calls (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    ts          INTEGER NOT NULL,
    worktree    TEXT NOT NULL,
    server      TEXT NOT NULL,
    tool        TEXT NOT NULL,
    arguments   TEXT NOT NULL,
    decision    TEXT NOT NULL,
    approval_id INTEGER,
    outcome     TEXT NOT NULL,
    duration_ms INTEGER,
    result      TEXT,
    error       TEXT
);
CREATE INDEX IF NOT EXISTS mcp_calls_by_worktree ON mcp_calls (worktree, id);
";

/// A call as it starts (or is refused).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCall {
    pub worktree: WtName,
    pub server: String,
    pub tool: String,
    /// Already shortened and free of secret values.
    pub arguments: String,
    pub decision: Decision,
    pub approval_id: Option<i64>,
    /// `ok`, `error`, `denied` or `pending`.
    pub outcome: String,
}

fn db_err(e: rusqlite::Error) -> RpcError {
    failed(format!("mcp call log: {e}"))
}

fn conn(db_path: &Path) -> Result<Connection, RpcError> {
    let conn = Connection::open(db_path).map_err(db_err)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
    conn.execute_batch(SCHEMA).map_err(db_err)?;
    Ok(conn)
}

/// Records a call; returns its id.
pub fn insert(db_path: &Path, call: &NewCall) -> Result<i64, RpcError> {
    let conn = conn(db_path)?;
    conn.execute(
        "INSERT INTO mcp_calls (ts, worktree, server, tool, arguments, decision, approval_id, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            crate::util::now(),
            call.worktree.as_str(),
            call.server,
            call.tool,
            call.arguments,
            call.decision.as_str(),
            call.approval_id,
            call.outcome,
        ],
    )
    .map_err(db_err)?;
    Ok(conn.last_insert_rowid())
}

/// Completes a call's row.
pub fn finish(
    db_path: &Path,
    id: i64,
    outcome: &str,
    duration_ms: i64,
    result: Option<&str>,
    error: Option<&str>,
) -> Result<(), RpcError> {
    conn(db_path)?
        .execute(
            "UPDATE mcp_calls SET outcome = ?1, duration_ms = ?2, result = ?3, error = ?4
             WHERE id = ?5",
            params![outcome, duration_ms, result, error, id],
        )
        .map_err(db_err)?;
    Ok(())
}

/// Compact JSON of `value`, cut to `max_len` characters (with `…`).
pub fn summarize(value: &serde_json::Value, max_len: usize) -> String {
    let text = value.to_string();
    if text.chars().count() <= max_len {
        return text;
    }
    let mut out: String = text.chars().take(max_len.saturating_sub(1)).collect();
    out.push('…');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn summaries_are_cut() {
        let v = serde_json::json!({"a": "x".repeat(100)});
        assert_eq!(summarize(&v, 10).chars().count(), 10);
        assert_eq!(summarize(&serde_json::json!(1), 10), "1");
    }
}
