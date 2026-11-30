//! `review diff` and `review comment` (docs/spec.md §12, ADR 0006 "Review").
//!
//! OWNER: M2 subagent "review". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use std::path::{Component, Path};

use neurox_core::api::ReviewDiff;
use neurox_core::rpc::RpcError;
use tokio::io::AsyncBufReadExt;

use crate::db::WtRecord;
use crate::util::{failed, Git};

/// Largest diff text returned by [`diff`]; the rest is replaced by a note.
pub const MAX_DIFF_BYTES: usize = 2 * 1024 * 1024;

/// Longest quoted line in a review comment, in characters.
pub const MAX_QUOTE_CHARS: usize = 200;

/// Most bytes read from a file to find the commented line.
const MAX_READ_BYTES: u64 = 64 * 1024 * 1024;

/// Unified diff of the worktree against its base commit: commits,
/// uncommitted changes and untracked files.
///
/// `changes` follows [`crate::changes::parse`] (the same numbers as
/// `wt list`): line counts of tracked files plus the list of changed and
/// untracked files.
pub async fn diff(git: &Git, rec: &WtRecord) -> Result<ReviewDiff, RpcError> {
    let dir = &rec.info.path;
    let base = rec.info.base.as_str();
    let mut text = git
        .raw(dir, &["diff", "--no-color", "--no-ext-diff", base, "--"])
        .await?;
    let numstat = git.out(dir, &["diff", "--numstat", base, "--"]).await?;
    let untracked_z = git
        .raw(dir, &["ls-files", "--others", "--exclude-standard", "-z"])
        .await?;
    let untracked: Vec<&str> = untracked_z.split('\0').filter(|p| !p.is_empty()).collect();
    for file in &untracked {
        text.push_str(&new_file_diff(git, dir, file).await?);
    }
    let changes = crate::changes::parse(&numstat, &untracked.join("\n"));
    Ok(ReviewDiff {
        base: rec.info.base.clone(),
        diff: truncate_diff(text, MAX_DIFF_BYTES),
        changes,
    })
}

/// `git diff --no-index /dev/null <file>`: a new-file diff. Exit code 1
/// means "there are differences" and is the normal result here.
async fn new_file_diff(git: &Git, dir: &Path, file: &str) -> Result<String, RpcError> {
    let mut cmd = git.cmd(dir);
    cmd.args([
        "diff",
        "--no-index",
        "--no-color",
        "--no-ext-diff",
        "--",
        "/dev/null",
        file,
    ])
    .stdin(std::process::Stdio::null())
    .kill_on_drop(true);
    let out = cmd
        .output()
        .await
        .map_err(|e| failed(format!("git diff --no-index {file}: {e}")))?;
    match out.status.code() {
        Some(0 | 1) => Ok(String::from_utf8_lossy(&out.stdout).into_owned()),
        _ => Err(failed(format!(
            "git diff --no-index {file} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        ))),
    }
}

/// Caps `text` at `max` bytes (cut at a line end when possible) and notes
/// how much was left out.
pub fn truncate_diff(mut text: String, max: usize) -> String {
    if text.len() <= max {
        return text;
    }
    let mut cut = max;
    while !text.is_char_boundary(cut) {
        cut -= 1;
    }
    if let Some(nl) = text[..cut].rfind('\n') {
        cut = nl + 1;
    }
    let omitted = text.len() - cut;
    text.truncate(cut);
    if !text.is_empty() && !text.ends_with('\n') {
        text.push('\n');
    }
    text.push_str(&format!("... diff truncated ({omitted} bytes omitted)\n"));
    text
}

/// Splits `path:line` (on the last `:`); rejects an empty path, absolute
/// paths, `..` components and line numbers that are not positive integers.
pub fn parse_location(location: &str) -> Result<(String, u32), String> {
    let Some((path, line)) = location.rsplit_once(':') else {
        return Err(format!("location {location:?} must be <path>:<line>"));
    };
    if path.is_empty() {
        return Err(format!("location {location:?} has an empty path"));
    }
    if path.chars().any(char::is_control) {
        return Err(format!("location {location:?} contains control characters"));
    }
    if path.starts_with('/') || path.starts_with('\\') || Path::new(path).is_absolute() {
        return Err(format!(
            "location {location:?}: the path must be relative to the repository"
        ));
    }
    let parent = Path::new(path)
        .components()
        .any(|c| !matches!(c, Component::Normal(_) | Component::CurDir))
        || path.split(['/', '\\']).any(|c| c == "..");
    if parent {
        return Err(format!(
            "location {location:?}: the path must not contain `..`"
        ));
    }
    let line: u32 = line
        .parse()
        .map_err(|_| format!("location {location:?}: {line:?} is not a line number"))?;
    if line == 0 {
        return Err(format!("location {location:?}: line numbers start at 1"));
    }
    Ok((path.to_owned(), line))
}

/// The message typed to the agent for a review comment, quoting the line.
///
/// The file is read as it is on disk now. A path that resolves outside the
/// checkout (through symlinks) is refused. The message is a single line:
/// it is typed into the agent's terminal, where a newline would submit it
/// early.
pub async fn comment_message(
    _git: &Git,
    rec: &WtRecord,
    location: &str,
    text: &str,
) -> Result<String, RpcError> {
    let (path, line_no) = parse_location(location).map_err(failed)?;
    let quote = match read_line(&rec.info.path, &path, line_no).await? {
        Some(line) => {
            let line = one_line(&line);
            let quoted: String = line.chars().take(MAX_QUOTE_CHARS).collect();
            let more = if line.chars().count() > MAX_QUOTE_CHARS {
                "..."
            } else {
                ""
            };
            format!("line: \"{quoted}{more}\"")
        }
        None => "line not found".to_owned(),
    };
    Ok(format!(
        "Review comment on {path}:{line_no} ({quote}): {}",
        one_line(text)
    ))
}

/// Line `line_no` (1-based) of `root/rel`, or `None` when the file or the
/// line does not exist. Errors when the path escapes `root`.
async fn read_line(root: &Path, rel: &str, line_no: u32) -> Result<Option<String>, RpcError> {
    let root = tokio::fs::canonicalize(root)
        .await
        .map_err(|e| failed(format!("worktree checkout {}: {e}", root.display())))?;
    let full = match tokio::fs::canonicalize(root.join(rel)).await {
        Ok(p) => p,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(failed(format!("{rel}: {e}"))),
    };
    if !full.starts_with(&root) {
        return Err(failed(format!("{rel} resolves outside the worktree")));
    }
    let meta = tokio::fs::metadata(&full)
        .await
        .map_err(|e| failed(format!("{rel}: {e}")))?;
    if !meta.is_file() {
        return Ok(None);
    }
    let file = tokio::fs::File::open(&full)
        .await
        .map_err(|e| failed(format!("{rel}: {e}")))?;
    let mut reader = tokio::io::BufReader::new(tokio::io::AsyncReadExt::take(file, MAX_READ_BYTES));
    let mut buf = Vec::new();
    for n in 1..=line_no {
        buf.clear();
        let read = reader
            .read_until(b'\n', &mut buf)
            .await
            .map_err(|e| failed(format!("{rel}: {e}")))?;
        if read == 0 {
            return Ok(None);
        }
        if n == line_no {
            return Ok(Some(String::from_utf8_lossy(&buf).into_owned()));
        }
    }
    Ok(None)
}

/// Joins lines with ` / `, turns control characters into spaces and
/// collapses whitespace, so the text is safe to type as one line.
pub fn one_line(text: &str) -> String {
    text.lines()
        .map(|l| {
            l.chars()
                .map(|c| if c.is_control() { ' ' } else { c })
                .collect::<String>()
                .split_whitespace()
                .collect::<Vec<_>>()
                .join(" ")
        })
        .filter(|l| !l.is_empty())
        .collect::<Vec<_>>()
        .join(" / ")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_locations() {
        assert_eq!(
            parse_location("src/auth.rs:42"),
            Ok(("src/auth.rs".into(), 42))
        );
        assert_eq!(parse_location("./a.rs:1"), Ok(("./a.rs".into(), 1)));
        assert_eq!(parse_location("a:b.rs:7"), Ok(("a:b.rs".into(), 7)));
        assert_eq!(
            parse_location("C:\\x\\y.rs:3"),
            Ok(("C:\\x\\y.rs".into(), 3))
        );
    }

    #[test]
    fn rejects_bad_locations() {
        for bad in [
            "src/auth.rs",
            ":42",
            "/etc/passwd:1",
            "\\abs:1",
            "../x.rs:1",
            "a/../../x.rs:1",
            "a\\..\\x.rs:1",
            "a.rs:0",
            "a.rs:x",
            "a.rs:-1",
            "a.rs:",
            "a\n.rs:1",
        ] {
            assert!(parse_location(bad).is_err(), "{bad:?} accepted");
        }
    }

    #[test]
    fn one_line_joins_and_collapses() {
        assert_eq!(
            one_line("  fix\tthis \n\n  and\x1bthat  \r\n"),
            "fix this / and that"
        );
        assert_eq!(one_line(""), "");
    }

    #[test]
    fn truncates_at_a_line_end() {
        let text = "aaaa\nbbbb\ncccc\n".to_owned();
        assert_eq!(truncate_diff(text.clone(), 100), text);
        assert_eq!(
            truncate_diff(text, 12),
            "aaaa\nbbbb\n... diff truncated (5 bytes omitted)\n"
        );
        // No newline before the cap: cut at a char boundary.
        let long = "é".repeat(10);
        let out = truncate_diff(long, 5);
        assert!(out.starts_with("éé\n... diff truncated (16 bytes omitted)"));
    }
}
