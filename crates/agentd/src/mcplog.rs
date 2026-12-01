//! The MCP call log (spec §9 "모든 호출을 기록한다", ADR 0009).
//!
//! One row per tool call, built-in or through the gateway: worktree, server,
//! tool, a shortened copy of the arguments and of the result, the policy
//! decision, the approval (if one was needed), the outcome and the duration.
//! Shared by the built-in tools (`agent.mcp_log`) and the gateway
//! (`agent.mcp_call`), which records a call as `pending` before it runs and
//! [`finish`]es it afterwards.
//!
//! Secrets never reach this table: agents do not hold them, and external
//! servers get theirs as environment variables, never as arguments.

use std::path::Path;
use std::time::Duration;

use neurox_core::api::{Decision, McpCallRecord, McpCallsParams};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection, Row};
use serde_json::Value;

use crate::util;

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

/// Longest stored arguments, result or error text (characters).
pub const SUMMARY_LEN: usize = 500;
/// Longest stored server or tool name.
const NAME_LEN: usize = 128;
const DEFAULT_LIMIT: u32 = 200;
const MAX_LIMIT: u32 = 5000;

/// Outcomes of a call.
pub const OUTCOME_OK: &str = "ok";
pub const OUTCOME_ERROR: &str = "error";
pub const OUTCOME_DENIED: &str = "denied";
pub const OUTCOME_PENDING: &str = "pending";

/// A call about to be recorded.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewCall {
    pub worktree: WtName,
    /// [`neurox_core::mcp::BUILTIN_SERVER`] for built-in tools.
    pub server: String,
    pub tool: String,
    /// Already shortened with [`summarize`]; shortened again if longer.
    pub arguments: String,
    pub decision: Decision,
    pub approval_id: Option<i64>,
    /// `ok`, `error`, `denied` or `pending`.
    pub outcome: String,
}

fn db_err(e: rusqlite::Error) -> RpcError {
    util::failed(format!("mcp call log: {e}"))
}

/// Opens the log on the main database (own connection, like the other
/// tables kept outside [`crate::db::Db`]).
pub fn open(db_path: &Path) -> Result<Connection, RpcError> {
    let conn = Connection::open(db_path).map_err(db_err)?;
    conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
    conn.execute_batch(SCHEMA).map_err(db_err)?;
    Ok(conn)
}

/// Cuts `text` to at most `max_len` characters, marking the cut with `…`.
pub fn shorten(text: &str, max_len: usize) -> String {
    if text.chars().count() <= max_len {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max_len.saturating_sub(1)).collect();
    out.push('…');
    out
}

/// Compact JSON of `value`, at most `max_len` characters.
pub fn summarize(value: &Value, max_len: usize) -> String {
    shorten(&value.to_string(), max_len)
}

/// Records a call; returns its id.
pub fn insert(conn: &Connection, call: &NewCall) -> Result<i64, RpcError> {
    conn.execute(
        "INSERT INTO mcp_calls
           (ts, worktree, server, tool, arguments, decision, approval_id, outcome)
         VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8)",
        params![
            util::now(),
            call.worktree.as_str(),
            shorten(&call.server, NAME_LEN),
            shorten(&call.tool, NAME_LEN),
            shorten(&call.arguments, SUMMARY_LEN),
            call.decision.as_str(),
            call.approval_id,
            call.outcome,
        ],
    )
    .map_err(db_err)?;
    Ok(conn.last_insert_rowid())
}

/// Attaches the approval a pending call waits for.
pub fn set_approval(conn: &Connection, id: i64, approval_id: i64) -> Result<(), RpcError> {
    conn.execute(
        "UPDATE mcp_calls SET approval_id = ?2 WHERE id = ?1",
        params![id, approval_id],
    )
    .map_err(db_err)?;
    Ok(())
}

/// Completes a call: outcome, duration and the shortened result or error.
pub fn finish(
    conn: &Connection,
    id: i64,
    outcome: &str,
    duration_ms: i64,
    result: Option<&str>,
    error: Option<&str>,
) -> Result<(), RpcError> {
    let changed = conn
        .execute(
            "UPDATE mcp_calls SET outcome = ?2, duration_ms = ?3, result = ?4, error = ?5
             WHERE id = ?1",
            params![
                id,
                outcome,
                duration_ms,
                result.map(|r| shorten(r, SUMMARY_LEN)),
                error.map(|e| shorten(e, SUMMARY_LEN)),
            ],
        )
        .map_err(db_err)?;
    if changed == 0 {
        return Err(util::failed(format!("mcp call {id} is not in the log")));
    }
    Ok(())
}

fn row_to_record(row: &Row<'_>) -> rusqlite::Result<Option<McpCallRecord>> {
    let worktree: String = row.get("worktree")?;
    let decision: String = row.get("decision")?;
    let (Ok(worktree), Some(decision)) = (WtName::parse(&worktree), Decision::parse(&decision))
    else {
        // A corrupt row is skipped rather than failing the whole listing.
        return Ok(None);
    };
    Ok(Some(McpCallRecord {
        id: row.get("id")?,
        ts: row.get("ts")?,
        worktree,
        server: row.get("server")?,
        tool: row.get("tool")?,
        arguments: row.get("arguments")?,
        decision,
        approval_id: row.get("approval_id")?,
        outcome: row.get("outcome")?,
        duration_ms: row.get("duration_ms")?,
        result: row.get("result")?,
        error: row.get("error")?,
    }))
}

/// [`insert`] on its own connection to the database at `db_path`.
pub fn insert_at(db_path: &Path, call: &NewCall) -> Result<i64, RpcError> {
    insert(&open(db_path)?, call)
}

/// [`finish`] on its own connection to the database at `db_path`.
pub fn finish_at(
    db_path: &Path,
    id: i64,
    outcome: &str,
    duration_ms: i64,
    result: Option<&str>,
    error: Option<&str>,
) -> Result<(), RpcError> {
    finish(&open(db_path)?, id, outcome, duration_ms, result, error)
}

/// The log, newest first; with a worktree, its calls and its children's.
pub fn list(conn: &Connection, params: &McpCallsParams) -> Result<Vec<McpCallRecord>, RpcError> {
    let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
    let worktree = params.worktree.as_ref().map(WtName::as_str);
    let children = worktree.map(|w| format!("{w}/%"));
    let mut stmt = conn
        .prepare(
            "SELECT * FROM mcp_calls
             WHERE ?1 IS NULL OR worktree = ?1 OR worktree LIKE ?2
             ORDER BY id DESC LIMIT ?3",
        )
        .map_err(db_err)?;
    let rows = stmt
        .query_map(params![worktree, children, limit], row_to_record)
        .map_err(db_err)?;
    let mut out = Vec::new();
    for row in rows {
        if let Some(record) = row.map_err(db_err)? {
            out.push(record);
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn call(worktree: &str, tool: &str) -> Result<NewCall, Box<dyn std::error::Error>> {
        Ok(NewCall {
            worktree: WtName::parse(worktree)?,
            server: "github".into(),
            tool: tool.into(),
            arguments: summarize(&json!({"repo": "a/b"}), SUMMARY_LEN),
            decision: Decision::Ask,
            approval_id: None,
            outcome: OUTCOME_PENDING.into(),
        })
    }

    #[test]
    fn summaries_are_bounded() {
        assert_eq!(summarize(&json!({"a": 1}), SUMMARY_LEN), r#"{"a":1}"#);
        let long = json!({"text": "가".repeat(2000)});
        let s = summarize(&long, SUMMARY_LEN);
        assert_eq!(s.chars().count(), SUMMARY_LEN);
        assert!(s.ends_with('…'));
        assert_eq!(shorten("abc", 3), "abc");
        assert_eq!(shorten("abcd", 3), "ab…");
    }

    #[test]
    fn insert_finish_and_list() -> TestResult {
        let dir = tempfile::tempdir()?;
        let conn = open(&dir.path().join("agentd.db"))?;
        let a = insert(&conn, &call("a", "create_pr")?)?;
        let b = insert(&conn, &call("a/child", "list_issues")?)?;
        let c = insert(&conn, &call("other", "x")?)?;
        set_approval(&conn, a, 7)?;
        finish(&conn, a, OUTCOME_OK, 12, Some(&"r".repeat(900)), None)?;
        finish(&conn, b, OUTCOME_ERROR, 3, None, Some("boom"))?;
        assert!(finish(&conn, 999, OUTCOME_OK, 1, None, None).is_err());

        let all = list(&conn, &McpCallsParams::default())?;
        assert_eq!(
            all.iter().map(|r| r.id).collect::<Vec<_>>(),
            [c, b, a],
            "newest first"
        );
        let first = all.iter().find(|r| r.id == a).ok_or("missing")?;
        assert_eq!(first.approval_id, Some(7));
        assert_eq!(first.decision, Decision::Ask);
        assert_eq!(first.outcome, OUTCOME_OK);
        assert_eq!(first.duration_ms, Some(12));
        assert_eq!(
            first.result.as_deref().map(|r| r.chars().count()),
            Some(SUMMARY_LEN)
        );
        assert_eq!(first.arguments, r#"{"repo":"a/b"}"#);
        let pending = all.iter().find(|r| r.id == c).ok_or("missing")?;
        assert_eq!(
            (pending.outcome.as_str(), pending.duration_ms),
            ("pending", None)
        );

        let scoped = list(
            &conn,
            &McpCallsParams {
                worktree: Some(WtName::parse("a")?),
                limit: None,
            },
        )?;
        assert_eq!(scoped.iter().map(|r| r.id).collect::<Vec<_>>(), [b, a]);
        let limited = list(
            &conn,
            &McpCallsParams {
                worktree: None,
                limit: Some(1),
            },
        )?;
        assert_eq!(limited.len(), 1);

        // The table is created by Db::open too, and survives reopening.
        drop(conn);
        crate::db::Db::open(&dir.path().join("agentd.db"))?;
        let conn = open(&dir.path().join("agentd.db"))?;
        assert_eq!(list(&conn, &McpCallsParams::default())?.len(), 3);
        Ok(())
    }

    #[test]
    fn prefix_filter_does_not_match_siblings() -> TestResult {
        let conn = Connection::open_in_memory()?;
        conn.execute_batch(SCHEMA)?;
        insert(&conn, &call("ab", "x")?)?;
        insert(&conn, &call("a", "x")?)?;
        let scoped = list(
            &conn,
            &McpCallsParams {
                worktree: Some(WtName::parse("a")?),
                limit: None,
            },
        )?;
        assert_eq!(scoped.len(), 1);
        Ok(())
    }
}
