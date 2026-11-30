//! Verification (`[verify]` in project.toml) and the retry limit
//! (docs/spec.md §6 "자율 해결 루프", ADR 0006).
//!
//! OWNER: M2 subagent "review". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use std::path::Path;
use std::time::Duration;

use neurox_core::agent_api::{VerifyResult, VerifySpec, VerifyStep};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection, OptionalExtension};

use crate::util::failed;

/// Tables owned by this module; executed by `Db::open`.
///
/// `verify_failures` keeps, per worktree, the signature of the most recent
/// failure and how many times in a row it occurred.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS verify_failures (
    worktree  TEXT NOT NULL,
    signature TEXT NOT NULL,
    count     INTEGER NOT NULL,
    last_ts   INTEGER NOT NULL,
    PRIMARY KEY (worktree, signature)
);
";

/// How many trailing output lines go into a verify signature.
const SIGNATURE_LINES: usize = 20;

/// Reads `[verify]` from `<src>/project.toml`, keeping file order. A missing
/// file or table means no steps.
pub fn read_spec(src: &Path) -> Result<VerifySpec, String> {
    let path = src.join("project.toml");
    let text = match std::fs::read_to_string(&path) {
        Ok(t) => t,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(VerifySpec::default()),
        Err(e) => return Err(format!("{}: {e}", path.display())),
    };
    parse_spec(&text).map_err(|e| format!("{}: {e}", path.display()))
}

/// Parses the text of a project.toml; see [`read_spec`].
pub fn parse_spec(text: &str) -> Result<VerifySpec, String> {
    let doc: toml::Table = toml::from_str(text).map_err(|e| e.to_string())?;
    let Some(verify) = doc.get("verify") else {
        return Ok(VerifySpec::default());
    };
    let Some(table) = verify.as_table() else {
        return Err("[verify] must be a table of step = \"command\"".to_owned());
    };
    let mut steps = Vec::with_capacity(table.len());
    for (name, value) in table {
        let Some(command) = value.as_str() else {
            return Err(format!(
                "[verify] step {name:?} must be a command string, not a {}",
                value.type_str()
            ));
        };
        if command.trim().is_empty() {
            return Err(format!("[verify] step {name:?} has an empty command"));
        }
        steps.push(VerifyStep {
            name: name.clone(),
            command: command.to_owned(),
        });
    }
    Ok(VerifySpec { steps })
}

/// Signature of a failed verify step: step, exit code and the normalized
/// last lines of output (numbers, hex ids and temp paths removed).
///
/// Format: `<step>:<16 hex digits>`.
pub fn verify_signature(result: &VerifyResult) -> String {
    let lines: Vec<String> = result
        .output_tail
        .lines()
        .map(normalize_line)
        .filter(|l| !l.is_empty())
        .collect();
    let start = lines.len().saturating_sub(SIGNATURE_LINES);
    let material = format!(
        "verify\0{}\0{}\0{}",
        result.name,
        result.exit_code,
        lines[start..].join("\n")
    );
    format!("{}:{:016x}", result.name, fnv1a64(material.as_bytes()))
}

/// Signature of a failed shell command: `cmd:<16 hex digits>` of the
/// normalized command and its exit code.
pub fn command_signature(command: &str, exit_code: i32) -> String {
    let material = format!("cmd\0{}\0{exit_code}", normalize_line(command));
    format!("cmd:{:016x}", fnv1a64(material.as_bytes()))
}

/// 64-bit FNV-1a: small, stable across releases and platforms.
pub fn fnv1a64(bytes: &[u8]) -> u64 {
    let mut hash: u64 = 0xcbf2_9ce4_8422_2325;
    for b in bytes {
        hash ^= u64::from(*b);
        hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
    }
    hash
}

/// Normalizes one output line so that run-specific details do not change a
/// signature: terminal escapes are stripped, only the text after the last
/// carriage return is kept (progress bars), temp paths become `/tmp/X`, hex
/// ids (7+ hex digits with at least one digit, or `0x…`) become `H`, other
/// digit runs become `N`, and whitespace is collapsed.
pub fn normalize_line(line: &str) -> String {
    let line = strip_ansi(line);
    let line = line.rsplit('\r').next().unwrap_or_default();
    let line = replace_temp_paths(line);
    let mut out = String::with_capacity(line.len());
    let mut word = String::new();
    for c in line.chars() {
        if c.is_ascii_alphanumeric() {
            word.push(c);
        } else {
            flush_word(&mut word, &mut out);
            out.push(c);
        }
    }
    flush_word(&mut word, &mut out);
    out.split_whitespace().collect::<Vec<_>>().join(" ")
}

fn flush_word(word: &mut String, out: &mut String) {
    if word.is_empty() {
        return;
    }
    let is_hex_id = (word.len() >= 7
        && word.chars().all(|c| c.is_ascii_hexdigit())
        && word.chars().any(|c| c.is_ascii_digit()))
        || ((word.starts_with("0x") || word.starts_with("0X"))
            && word.len() > 2
            && word[2..].chars().all(|c| c.is_ascii_hexdigit()));
    if is_hex_id {
        out.push('H');
    } else {
        let mut in_digits = false;
        for c in word.chars() {
            if c.is_ascii_digit() {
                if !in_digits {
                    out.push('N');
                }
                in_digits = true;
            } else {
                out.push(c);
                in_digits = false;
            }
        }
    }
    word.clear();
}

/// Removes ANSI escape sequences (CSI, OSC and two-byte escapes).
fn strip_ansi(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut chars = s.chars().peekable();
    while let Some(c) = chars.next() {
        if c != '\x1b' {
            out.push(c);
            continue;
        }
        match chars.next() {
            Some('[') => {
                // Parameters and intermediates, then one final byte @..~.
                for c in chars.by_ref() {
                    if ('@'..='~').contains(&c) {
                        break;
                    }
                }
            }
            Some(']') => {
                // Until BEL or ESC \.
                while let Some(c) = chars.next() {
                    if c == '\x07' {
                        break;
                    }
                    if c == '\x1b' {
                        if chars.peek() == Some(&'\\') {
                            chars.next();
                        }
                        break;
                    }
                }
            }
            _ => {}
        }
    }
    out
}

/// `/tmp/…` and `/var/tmp/…` up to the next whitespace or quote become
/// `/tmp/X`.
fn replace_temp_paths(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut rest = s;
    loop {
        let found = ["/var/tmp/", "/tmp/"]
            .iter()
            .filter_map(|p| rest.find(p).map(|i| (i, p.len())))
            .min_by_key(|(i, _)| *i);
        let Some((i, len)) = found else {
            out.push_str(rest);
            return out;
        };
        out.push_str(&rest[..i]);
        out.push_str("/tmp/X");
        let tail = &rest[i + len..];
        let end = tail
            .find(|c: char| c.is_whitespace() || matches!(c, '\'' | '"' | '`' | ')' | ']' | ','))
            .unwrap_or(tail.len());
        rest = &tail[end..];
    }
}

/// Counts repeated failures per worktree (persisted in SQLite).
///
/// "Same error N times" means N *consecutive* failures with one signature:
/// a failure with a different signature restarts the count at 1, so only
/// the latest signature is kept per worktree. [`RetryTracker::clear`]
/// forgets everything after a passing verify.
pub struct RetryTracker {
    db_path: std::path::PathBuf,
}

impl RetryTracker {
    pub fn new(db_path: &Path) -> Self {
        Self {
            db_path: db_path.to_path_buf(),
        }
    }

    fn conn(&self) -> Result<Connection, RpcError> {
        let conn = Connection::open(&self.db_path)
            .map_err(|e| failed(format!("retry tracker database: {e}")))?;
        conn.busy_timeout(Duration::from_secs(5))
            .map_err(|e| failed(format!("retry tracker database: {e}")))?;
        conn.execute_batch(SCHEMA)
            .map_err(|e| failed(format!("retry tracker schema: {e}")))?;
        Ok(conn)
    }

    /// Records a failure and returns how many times this signature has
    /// failed in a row for this worktree.
    pub fn record_failure(&self, name: &WtName, signature: &str, ts: i64) -> Result<u32, RpcError> {
        let db_err = |e: rusqlite::Error| failed(format!("retry tracker: {e}"));
        let mut conn = self.conn()?;
        let tx = conn.transaction().map_err(db_err)?;
        let wt = name.as_str();
        let previous: Option<i64> = tx
            .query_row(
                "SELECT count FROM verify_failures WHERE worktree = ?1 AND signature = ?2",
                params![wt, signature],
                |row| row.get(0),
            )
            .optional()
            .map_err(db_err)?;
        let count = previous.unwrap_or(0).saturating_add(1);
        tx.execute(
            "DELETE FROM verify_failures WHERE worktree = ?1 AND signature <> ?2",
            params![wt, signature],
        )
        .map_err(db_err)?;
        tx.execute(
            "INSERT INTO verify_failures (worktree, signature, count, last_ts)
             VALUES (?1, ?2, ?3, ?4)
             ON CONFLICT (worktree, signature)
             DO UPDATE SET count = excluded.count, last_ts = excluded.last_ts",
            params![wt, signature, count, ts],
        )
        .map_err(db_err)?;
        tx.commit().map_err(db_err)?;
        tracing::debug!(worktree = wt, signature, count, "recorded failure");
        Ok(u32::try_from(count).unwrap_or(u32::MAX))
    }

    /// Forgets failures after a success (verify passed).
    pub fn clear(&self, name: &WtName) -> Result<(), RpcError> {
        self.conn()?
            .execute(
                "DELETE FROM verify_failures WHERE worktree = ?1",
                params![name.as_str()],
            )
            .map_err(|e| failed(format!("retry tracker: {e}")))?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn result(name: &str, exit_code: i32, output: &str) -> VerifyResult {
        VerifyResult {
            name: name.into(),
            command: "cargo test".into(),
            exit_code,
            output_tail: output.into(),
        }
    }

    #[test]
    fn spec_keeps_file_order_and_ignores_other_tables() -> TestResult {
        let spec = parse_spec(
            "[project]\nname = \"x\"\n\n[verify]\ntest = \"cargo test\"\nlint = \"cargo clippy\"\nbuild = \"cargo build\"\n",
        )?;
        let names: Vec<_> = spec.steps.iter().map(|s| s.name.as_str()).collect();
        assert_eq!(names, ["test", "lint", "build"]);
        assert_eq!(spec.steps[1].command, "cargo clippy");
        Ok(())
    }

    #[test]
    fn spec_without_verify_is_empty() -> TestResult {
        assert_eq!(
            parse_spec("[project]\nname = \"x\"\n")?,
            VerifySpec::default()
        );
        assert_eq!(parse_spec("")?, VerifySpec::default());
        Ok(())
    }

    #[test]
    fn spec_rejects_non_strings_and_bad_toml() {
        let err = parse_spec("[verify]\ntest = 3\n").err().unwrap_or_default();
        assert!(err.contains("\"test\"") && err.contains("integer"), "{err}");
        assert!(parse_spec("[verify]\ntest = [\"a\"]\n").is_err());
        assert!(parse_spec("[verify.test]\ncmd = \"a\"\n").is_err());
        assert!(parse_spec("verify = \"x\"\n").is_err());
        assert!(parse_spec("[verify]\ntest = \"  \"\n").is_err());
        assert!(parse_spec("[verify\n").is_err());
    }

    #[test]
    fn read_spec_handles_missing_file() -> TestResult {
        let dir = tempfile::tempdir()?;
        assert_eq!(read_spec(dir.path())?, VerifySpec::default());
        std::fs::write(
            dir.path().join("project.toml"),
            "[verify]\nz = \"b\"\na = \"c\"\n",
        )?;
        let spec = read_spec(dir.path())?;
        assert_eq!(spec.steps[0].name, "z");
        assert_eq!(spec.steps[1].command, "c");
        std::fs::write(dir.path().join("project.toml"), "[verify]\nz = 1\n")?;
        assert!(read_spec(dir.path())
            .err()
            .unwrap_or_default()
            .contains("project.toml"));
        Ok(())
    }

    #[test]
    fn normalizes_run_specific_details() {
        assert_eq!(
            normalize_line("\x1b[31merror\x1b[0m[E0308]: at src/a.rs:42:7   took 3.21s"),
            "error[EN]: at src/a.rs:N:N took N.Ns"
        );
        assert_eq!(
            normalize_line("commit 1a2b3c4d5e and 0x7ffe12ab, word deadbeef"),
            "commit H and H, word deadbeef"
        );
        assert_eq!(
            normalize_line("wrote /tmp/.tmpAbC123/out.txt and '/var/tmp/x y'"),
            "wrote /tmp/X and '/tmp/X y'"
        );
        assert_eq!(normalize_line("50%\r100% done"), "N% done");
        assert_eq!(normalize_line("\x1b]0;title\x07ok"), "ok");
    }

    #[test]
    fn verify_signature_ignores_noise_but_not_errors() {
        let a = verify_signature(&result(
            "test",
            101,
            "running 3 tests\ntest x ... FAILED\nfinished in 0.52s\n",
        ));
        let b = verify_signature(&result(
            "test",
            101,
            "\nrunning 4 tests\ntest x ... FAILED\nfinished in 1.07s\n\n",
        ));
        assert_eq!(a, b);
        assert!(a.starts_with("test:"));
        assert_eq!(a.len(), "test:".len() + 16);
        assert_ne!(
            a,
            verify_signature(&result(
                "test",
                1,
                "running 3 tests\ntest x ... FAILED\nfinished in 0.52s\n"
            ))
        );
        assert_ne!(
            a,
            verify_signature(&result(
                "lint",
                101,
                "running 3 tests\ntest x ... FAILED\nfinished in 0.52s\n"
            ))
        );
        assert_ne!(
            a,
            verify_signature(&result(
                "test",
                101,
                "running 3 tests\ntest y ... FAILED\nfinished in 0.52s\n"
            ))
        );
    }

    #[test]
    fn verify_signature_uses_only_the_last_lines() {
        let tail: String = (0..20).map(|i| format!("line {i}x\n")).collect();
        let a = verify_signature(&result("t", 1, &format!("early a\n{tail}")));
        let b = verify_signature(&result("t", 1, &format!("early b\n{tail}")));
        assert_eq!(a, b);
    }

    #[test]
    fn command_signature_is_stable() {
        let a = command_signature("cargo test -p foo", 101);
        assert_eq!(a, command_signature("cargo  test -p foo", 101));
        assert!(a.starts_with("cmd:"));
        assert_ne!(a, command_signature("cargo test -p foo", 1));
        assert_ne!(a, command_signature("cargo build -p foo", 101));
    }

    #[test]
    fn fnv_known_values() {
        assert_eq!(fnv1a64(b""), 0xcbf2_9ce4_8422_2325);
        assert_eq!(fnv1a64(b"a"), 0xaf63_dc4c_8601_ec8c);
    }

    #[test]
    fn retry_tracker_counts_consecutive_failures() -> TestResult {
        let dir = tempfile::tempdir()?;
        let tracker = RetryTracker::new(&dir.path().join("agentd.db"));
        let a = WtName::parse("a")?;
        let b = WtName::parse("b")?;
        assert_eq!(tracker.record_failure(&a, "test:1", 1)?, 1);
        assert_eq!(tracker.record_failure(&a, "test:1", 2)?, 2);
        assert_eq!(tracker.record_failure(&b, "test:1", 2)?, 1);
        assert_eq!(tracker.record_failure(&a, "test:1", 3)?, 3);
        // A different error restarts the count, also for the old one.
        assert_eq!(tracker.record_failure(&a, "test:2", 4)?, 1);
        assert_eq!(tracker.record_failure(&a, "test:1", 5)?, 1);
        assert_eq!(tracker.record_failure(&a, "test:1", 6)?, 2);
        // Persisted: a new tracker on the same database continues.
        let again = RetryTracker::new(&dir.path().join("agentd.db"));
        assert_eq!(again.record_failure(&a, "test:1", 7)?, 3);
        tracker.clear(&a)?;
        assert_eq!(tracker.record_failure(&a, "test:1", 8)?, 1);
        assert_eq!(tracker.record_failure(&b, "test:1", 9)?, 2);
        Ok(())
    }

    #[test]
    fn retry_tracker_shares_the_daemon_database() -> TestResult {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("agentd.db");
        let _db = crate::db::Db::open(&path)?;
        let tracker = RetryTracker::new(&path);
        let a = WtName::parse("a")?;
        assert_eq!(tracker.record_failure(&a, "x", 1)?, 1);
        assert_eq!(tracker.record_failure(&a, "x", 1)?, 2);
        Ok(())
    }
}
