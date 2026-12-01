//! Claude Code usage records (docs/decisions/0006, "Cost and budget").
//!
//! Claude Code appends one JSON object per line to
//! `~/.claude/projects/<project>/<session>.jsonl` (sub-agent transcripts live
//! further down the tree). Assistant entries carry the API response's
//! `message.id`, `message.model` and `message.usage`. The same response can
//! be written several times (one line per streamed content block, and again
//! when a session is resumed into a new file), so entries are deduplicated by
//! message id and request id across all files of a home.
//!
//! The home belongs to the sandboxed agent, so it is read defensively:
//! symlinks are not followed, the walk is bounded, and anything that does not
//! parse is skipped.

use std::collections::HashMap;
use std::fs;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, OnceLock};
use std::time::SystemTime;

use serde::Deserialize;

use super::rfc3339;

/// Directory depth below `projects/` that is searched.
const MAX_DEPTH: usize = 8;
/// Session files read per home.
const MAX_FILES: usize = 10_000;
/// Files kept in the process-wide cache before it is cleared.
const MAX_CACHED_FILES: usize = 20_000;

/// Token counts of one API response.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Tokens {
    pub input: u64,
    pub output: u64,
    pub cache_write: u64,
    pub cache_read: u64,
}

impl Tokens {
    pub fn is_zero(&self) -> bool {
        *self == Tokens::default()
    }
}

/// One assistant line of a session log.
#[derive(Debug, Clone, PartialEq)]
pub struct Entry {
    pub message_id: Option<String>,
    pub request_id: Option<String>,
    /// Unix seconds; `None` when missing or malformed.
    pub timestamp: Option<i64>,
    pub model: String,
    pub tokens: Tokens,
}

#[derive(Deserialize)]
struct RawLine {
    #[serde(rename = "type")]
    kind: Option<String>,
    timestamp: Option<String>,
    #[serde(rename = "requestId")]
    request_id: Option<String>,
    message: Option<RawMessage>,
}

#[derive(Deserialize)]
struct RawMessage {
    id: Option<String>,
    model: Option<String>,
    usage: Option<RawUsage>,
}

#[derive(Deserialize)]
struct RawUsage {
    input_tokens: Option<u64>,
    output_tokens: Option<u64>,
    cache_creation_input_tokens: Option<u64>,
    cache_read_input_tokens: Option<u64>,
}

/// Parses one log line; `None` for anything that is not an assistant
/// response with usage.
pub fn parse_line(line: &str) -> Option<Entry> {
    // Cheap pre-filter: most lines (user turns, tool results) are skipped
    // without a full JSON parse.
    if !line.contains("\"assistant\"") || !line.contains("\"usage\"") {
        return None;
    }
    let raw: RawLine = serde_json::from_str(line).ok()?;
    if raw.kind.as_deref() != Some("assistant") {
        return None;
    }
    let message = raw.message?;
    let usage = message.usage?;
    Some(Entry {
        message_id: message.id.filter(|s| !s.is_empty()),
        request_id: raw.request_id.filter(|s| !s.is_empty()),
        timestamp: raw.timestamp.as_deref().and_then(rfc3339::parse),
        model: message.model.unwrap_or_default(),
        tokens: Tokens {
            input: usage.input_tokens.unwrap_or(0),
            output: usage.output_tokens.unwrap_or(0),
            cache_write: usage.cache_creation_input_tokens.unwrap_or(0),
            cache_read: usage.cache_read_input_tokens.unwrap_or(0),
        },
    })
}

/// Parses a whole session file; unreadable lines are skipped.
fn parse_file(path: &Path) -> std::io::Result<Vec<Entry>> {
    let reader = BufReader::new(fs::File::open(path)?);
    let mut entries = Vec::new();
    for line in reader.split(b'\n') {
        let line = line?;
        // Invalid UTF-8 (e.g. a line cut mid-write) is just skipped.
        if let Ok(text) = std::str::from_utf8(&line) {
            entries.extend(parse_line(text));
        }
    }
    Ok(entries)
}

#[derive(Clone)]
struct CachedFile {
    len: u64,
    mtime: Option<SystemTime>,
    entries: Arc<Vec<Entry>>,
}

fn cache() -> &'static Mutex<HashMap<PathBuf, CachedFile>> {
    static CACHE: OnceLock<Mutex<HashMap<PathBuf, CachedFile>>> = OnceLock::new();
    CACHE.get_or_init(|| Mutex::new(HashMap::new()))
}

/// Entries of `path`, re-parsed only when its length or mtime changed.
fn file_entries(path: &Path, meta: &fs::Metadata) -> Arc<Vec<Entry>> {
    let len = meta.len();
    let mtime = meta.modified().ok();
    {
        let map = cache().lock().unwrap_or_else(|e| e.into_inner());
        if let Some(hit) = map.get(path) {
            if hit.len == len && hit.mtime == mtime {
                return Arc::clone(&hit.entries);
            }
        }
    }
    let entries = match parse_file(path) {
        Ok(entries) => Arc::new(entries),
        Err(e) => {
            tracing::debug!(path = %path.display(), error = %e, "reading Claude Code session log");
            return Arc::new(Vec::new());
        }
    };
    let mut map = cache().lock().unwrap_or_else(|e| e.into_inner());
    if map.len() >= MAX_CACHED_FILES && !map.contains_key(path) {
        map.clear();
    }
    map.insert(
        path.to_owned(),
        CachedFile {
            len,
            mtime,
            entries: Arc::clone(&entries),
        },
    );
    entries
}

/// `*.jsonl` regular files under `dir` (symlinks are not followed).
fn session_files(dir: &Path) -> Vec<(PathBuf, fs::Metadata)> {
    let mut out = Vec::new();
    let mut stack = vec![(dir.to_owned(), 0usize)];
    while let Some((dir, depth)) = stack.pop() {
        let Ok(read) = fs::read_dir(&dir) else {
            continue;
        };
        for entry in read.flatten() {
            let path = entry.path();
            let Ok(meta) = fs::symlink_metadata(&path) else {
                continue;
            };
            if meta.is_dir() {
                if depth < MAX_DEPTH {
                    stack.push((path, depth + 1));
                }
            } else if meta.is_file() && path.extension().is_some_and(|e| e == "jsonl") {
                out.push((path, meta));
                if out.len() >= MAX_FILES {
                    tracing::warn!(dir = %dir.display(), "too many Claude Code session logs; reading the first {MAX_FILES}");
                    return out;
                }
            }
        }
    }
    // Deterministic order, so deduplication picks the same entry every time.
    out.sort_by(|a, b| a.0.cmp(&b.0));
    out
}

/// Deduplicated responses recorded under `<home>/.claude/projects`, or
/// `None` when that directory does not exist.
pub fn responses(home: &Path) -> Option<Vec<Entry>> {
    let dir = home.join(".claude").join("projects");
    // `symlink_metadata`: the agent must not point this at another tree.
    if !fs::symlink_metadata(&dir).is_ok_and(|m| m.is_dir()) {
        return None;
    }
    let mut dedup = Dedup::default();
    for (path, meta) in session_files(&dir) {
        for entry in file_entries(&path, &meta).iter() {
            dedup.add(entry);
        }
    }
    Some(dedup.finish())
}

/// Keeps one entry per API response: the one with the most output tokens
/// (streamed lines carry growing output counts).
#[derive(Default)]
struct Dedup {
    entries: Vec<Entry>,
    by_message: HashMap<String, usize>,
    by_request: HashMap<String, usize>,
}

impl Dedup {
    fn add(&mut self, entry: &Entry) {
        let existing = entry
            .message_id
            .as_ref()
            .and_then(|id| self.by_message.get(id))
            .or_else(|| {
                entry
                    .request_id
                    .as_ref()
                    .and_then(|id| self.by_request.get(id))
            })
            .copied();
        let slot = match existing {
            Some(i) => {
                if entry.tokens.output > self.entries[i].tokens.output {
                    // Keep ids already known for this slot.
                    let old = std::mem::replace(&mut self.entries[i], entry.clone());
                    let new = &mut self.entries[i];
                    if new.message_id.is_none() {
                        new.message_id = old.message_id;
                    }
                    if new.request_id.is_none() {
                        new.request_id = old.request_id;
                    }
                }
                i
            }
            None => {
                self.entries.push(entry.clone());
                self.entries.len() - 1
            }
        };
        if let Some(id) = &entry.message_id {
            self.by_message.entry(id.clone()).or_insert(slot);
        }
        if let Some(id) = &entry.request_id {
            self.by_request.entry(id.clone()).or_insert(slot);
        }
    }

    fn finish(self) -> Vec<Entry> {
        self.entries
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn line(id: &str, req: Option<&str>, ts: &str, model: &str, out: u64) -> String {
        let req = req.map_or(String::new(), |r| format!(r#""requestId":"{r}","#));
        format!(
            r#"{{"parentUuid":"p","type":"assistant",{req}"timestamp":"{ts}","message":{{"id":"{id}","type":"message","role":"assistant","model":"{model}","content":[{{"type":"text","text":"hi"}}],"usage":{{"input_tokens":10,"output_tokens":{out},"cache_creation_input_tokens":5,"cache_read_input_tokens":7,"service_tier":"standard"}}}}}}"#
        )
    }

    #[test]
    fn parses_assistant_line() {
        let entry = parse_line(&line(
            "msg_1",
            Some("req_1"),
            "2026-11-30T09:02:19.123Z",
            "claude-opus-5-5",
            42,
        ));
        assert_eq!(
            entry,
            Some(Entry {
                message_id: Some("msg_1".into()),
                request_id: Some("req_1".into()),
                timestamp: Some(1_796_029_339),
                model: "claude-opus-5-5".into(),
                tokens: Tokens {
                    input: 10,
                    output: 42,
                    cache_write: 5,
                    cache_read: 7
                },
            })
        );
    }

    #[test]
    fn skips_other_lines() {
        for text in [
            "",
            "not json",
            r#"{"type":"user","message":{"role":"user","content":"assistant usage"}}"#,
            r#"{"type":"assistant","message":{"id":"m","model":"x"}}"#,
            r#"{"type":"summary","summary":"\"assistant\" \"usage\""}"#,
            r#"{"type":"assistant","message":{"usage":{"input_tokens":"many"}}}"#,
            r#"{"type":"assistant","message":{"id":"m","usage":{"input_tokens":1}"#,
        ] {
            assert_eq!(parse_line(text), None, "{text}");
        }
    }

    #[test]
    fn missing_fields_default() {
        let entry = parse_line(r#"{"type":"assistant","message":{"usage":{"output_tokens":3}}}"#);
        let entry = entry.expect("entry");
        assert_eq!(entry.model, "");
        assert_eq!(entry.timestamp, None);
        assert_eq!(entry.message_id, None);
        assert_eq!(entry.tokens.output, 3);
        assert_eq!(entry.tokens.input, 0);
    }

    fn entry(msg: Option<&str>, req: Option<&str>, out: u64) -> Entry {
        Entry {
            message_id: msg.map(Into::into),
            request_id: req.map(Into::into),
            timestamp: Some(0),
            model: "m".into(),
            tokens: Tokens {
                output: out,
                ..Tokens::default()
            },
        }
    }

    #[test]
    fn dedup_by_message_and_request() {
        let mut d = Dedup::default();
        d.add(&entry(Some("a"), Some("r1"), 1));
        d.add(&entry(Some("a"), Some("r1"), 9));
        d.add(&entry(Some("a"), None, 4));
        // Same request, message id missing on this line.
        d.add(&entry(None, Some("r1"), 3));
        d.add(&entry(Some("b"), None, 2));
        // Without any id, lines are counted separately.
        d.add(&entry(None, None, 5));
        d.add(&entry(None, None, 5));
        let out = d.finish();
        let outputs: Vec<u64> = out.iter().map(|e| e.tokens.output).collect();
        assert_eq!(outputs, vec![9, 2, 5, 5]);
        assert_eq!(out[0].message_id.as_deref(), Some("a"));
    }

    #[test]
    fn dedup_keeps_ids_of_replaced_entry() {
        let mut d = Dedup::default();
        d.add(&entry(Some("a"), None, 1));
        d.add(&entry(None, Some("r"), 0));
        d.add(&entry(None, Some("r"), 7));
        d.add(&entry(Some("a"), Some("r"), 8));
        let out = d.finish();
        // "a" and "r" were first seen as two responses; later lines join
        // the first slot that matches.
        assert_eq!(out.len(), 2);
        assert_eq!(out[0].tokens.output, 8);
        assert_eq!(out[1].tokens.output, 7);
    }

    #[test]
    fn responses_walks_tree_and_skips_symlinks() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        assert!(responses(home.path()).is_none());
        let projects = home.path().join(".claude/projects");
        let deep = projects.join("-src-repo/session-1/subagents");
        fs::create_dir_all(&deep)?;
        fs::write(
            projects.join("-src-repo/s.jsonl"),
            line("m1", None, "2026-11-30T09:00:00Z", "x", 1) + "\n",
        )?;
        fs::write(
            deep.join("agent-1.jsonl"),
            line("m2", None, "2026-11-30T09:00:00Z", "x", 2),
        )?;
        fs::write(
            projects.join("notes.txt"),
            line("m3", None, "2026-11-30T09:00:00Z", "x", 3),
        )?;
        let outside = tempfile::tempdir()?;
        fs::write(
            outside.path().join("o.jsonl"),
            line("m4", None, "2026-11-30T09:00:00Z", "x", 4),
        )?;
        std::os::unix::fs::symlink(outside.path(), projects.join("link"))?;
        std::os::unix::fs::symlink(outside.path().join("o.jsonl"), projects.join("link.jsonl"))?;
        let mut ids: Vec<String> = responses(home.path())
            .expect("dir exists")
            .into_iter()
            .filter_map(|e| e.message_id)
            .collect();
        ids.sort();
        assert_eq!(ids, vec!["m1", "m2"]);
        Ok(())
    }

    #[test]
    fn cache_sees_appends() -> Result<(), Box<dyn std::error::Error>> {
        let home = tempfile::tempdir()?;
        let dir = home.path().join(".claude/projects/p");
        fs::create_dir_all(&dir)?;
        let file = dir.join("s.jsonl");
        fs::write(
            &file,
            line("m1", None, "2026-11-30T09:00:00Z", "x", 1) + "\n",
        )?;
        assert_eq!(responses(home.path()).map(|r| r.len()), Some(1));
        // Cached: same result.
        assert_eq!(responses(home.path()).map(|r| r.len()), Some(1));
        let mut text = fs::read_to_string(&file)?;
        text.push_str(&line("m2", None, "2026-11-30T09:00:01Z", "x", 1));
        text.push('\n');
        fs::write(&file, text)?;
        assert_eq!(responses(home.path()).map(|r| r.len()), Some(2));
        Ok(())
    }
}
