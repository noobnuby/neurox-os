//! Skills (docs/spec.md §9, ADR 0009): Agent Skills folders in three layers.
//!
//! 1. system — installed with the package (`share/neurox/skills/system`);
//! 2. user — `~/.neurox/skills/` of the human user;
//! 3. project — `[skills] local` (default `.agents/skills`) of the project.
//!
//! A later layer hides a skill of the same name in an earlier one. For a
//! worktree the project layer is read from the **base commit** in the main
//! repository (like the trusted project.toml, ADR 0008), never from the
//! agent's checkout. The effective set is copied into the agent's home in the
//! agent's own layout ([`neurox_adapters::Adapter::skills_dir`]) every time
//! the agent starts (create and resume).
//!
//! Every file operation runs in a child process (`agentd skills`) with the
//! human user's uid: the user and project layers and the agent home are
//! controlled by the user or the agent, so agentd (root) never follows their
//! symbolic links or writes into them itself.

use std::collections::BTreeMap;
use std::io::{Read, Write};
use std::os::unix::fs::PermissionsExt;
use std::path::{Component, Path, PathBuf};
use std::sync::Arc;

use neurox_core::api::{error_code, SkillInfo, SkillLayer};
use neurox_core::rpc::RpcError;
use serde::{Deserialize, Serialize};

use crate::daemon::{api_err, Daemon};
use crate::db::WtRecord;
use crate::project::{self, manifest};
use crate::util;

/// The file that makes a folder a skill.
pub const SKILL_FILE: &str = "SKILL.md";
/// `[skills] local` when not set.
pub const DEFAULT_LOCAL: &str = ".agents/skills";
/// `[skills] include` when not set.
pub const DEFAULT_INCLUDE: [&str; 2] = ["system", "user"];
/// The user layer, relative to the human user's home.
pub const USER_DIR: &str = ".neurox/skills";
pub const MAX_NAME: usize = 64;
pub const MAX_DESCRIPTION: usize = 1024;
/// `SKILL.md` files larger than this are refused (they are read whole).
const MAX_SKILL_FILE: u64 = 1024 * 1024;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum SkillError {
    /// The skill or its `SKILL.md` is malformed.
    #[error("{0}")]
    Invalid(String),
    #[error("{0}")]
    NotFound(String),
    #[error("{0}")]
    Failed(String),
}

impl SkillError {
    fn invalid(message: impl Into<String>) -> Self {
        Self::Invalid(message.into())
    }

    fn io(what: impl std::fmt::Display, e: std::io::Error) -> Self {
        Self::Failed(format!("{what}: {e}"))
    }

    pub fn code(&self) -> i32 {
        match self {
            Self::Invalid(_) => RpcError::INVALID_PARAMS,
            Self::NotFound(_) => error_code::NOT_FOUND,
            Self::Failed(_) => error_code::FAILED,
        }
    }
}

// ------------------------------------------------------------ front matter

/// The required fields of a `SKILL.md` front matter.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FrontMatter {
    pub name: String,
    pub description: String,
}

/// Checks a skill name (Agent Skills): 1–64 lowercase letters, digits and
/// hyphens, not starting or ending with a hyphen, no `--`.
pub fn validate_name(name: &str) -> Result<(), SkillError> {
    let chars_ok = name
        .chars()
        .all(|c| c.is_ascii_lowercase() || c.is_ascii_digit() || c == '-');
    let ok = !name.is_empty()
        && name.len() <= MAX_NAME
        && chars_ok
        && !name.starts_with('-')
        && !name.ends_with('-')
        && !name.contains("--");
    if ok {
        Ok(())
    } else {
        Err(SkillError::invalid(format!(
            "invalid skill name {name:?}: use 1-{MAX_NAME} lowercase letters, digits and \
             single hyphens (not at the start or end)"
        )))
    }
}

/// Unquotes a YAML scalar on one line: `"…"` (with `\` escapes), `'…'`
/// (with `''`) or a plain scalar (a ` #` starts a comment).
fn scalar(raw: &str) -> Result<String, SkillError> {
    let raw = raw.trim();
    if let Some(rest) = raw.strip_prefix('"') {
        let mut out = String::new();
        let mut chars = rest.chars();
        while let Some(c) = chars.next() {
            match c {
                '"' => return Ok(out),
                '\\' => match chars.next() {
                    Some('n') => out.push('\n'),
                    Some('t') => out.push('\t'),
                    Some(other) => out.push(other),
                    None => break,
                },
                c => out.push(c),
            }
        }
        Err(SkillError::invalid("unterminated double-quoted string"))
    } else if let Some(rest) = raw.strip_prefix('\'') {
        let mut out = String::new();
        let mut chars = rest.chars().peekable();
        while let Some(c) = chars.next() {
            if c == '\'' {
                if chars.peek() == Some(&'\'') {
                    chars.next();
                    out.push('\'');
                } else {
                    return Ok(out);
                }
            } else {
                out.push(c);
            }
        }
        Err(SkillError::invalid("unterminated single-quoted string"))
    } else {
        let value = raw.find(" #").map_or(raw, |i| &raw[..i]);
        Ok(value.trim_end().to_owned())
    }
}

/// Parses the YAML front matter of a `SKILL.md` (between `---` lines) and
/// returns `name` and `description`, both required.
///
/// Only the YAML a front matter needs is understood: top-level `key: value`
/// with plain or quoted scalars, block scalars (`|`, `>`) and indented
/// continuation lines. Other keys (`license`, `metadata`, …) are skipped.
pub fn parse_front_matter(text: &str) -> Result<FrontMatter, SkillError> {
    let text = text.strip_prefix('\u{feff}').unwrap_or(text);
    let mut lines = text.lines();
    if lines.next().map(str::trim_end) != Some("---") {
        return Err(SkillError::invalid(
            "SKILL.md must start with a `---` front matter block",
        ));
    }
    let mut body = Vec::new();
    let mut closed = false;
    for line in lines {
        let end = line.trim_end();
        if end == "---" || end == "..." {
            closed = true;
            break;
        }
        body.push(line);
    }
    if !closed {
        return Err(SkillError::invalid(
            "SKILL.md front matter is not closed by `---`",
        ));
    }

    let mut fields: BTreeMap<String, String> = BTreeMap::new();
    let mut i = 0;
    while i < body.len() {
        let line = body[i];
        i += 1;
        let trimmed = line.trim();
        if trimmed.is_empty() || trimmed.starts_with('#') {
            continue;
        }
        if line.starts_with([' ', '\t']) {
            // Belongs to a nested value of a key we skip.
            continue;
        }
        let Some((key, value)) = line.split_once(':') else {
            return Err(SkillError::invalid(format!(
                "front matter line {i}: expected `key: value`"
            )));
        };
        let key = key.trim().to_owned();
        let value = value.trim();
        // Indented lines that follow belong to this key.
        let mut more = Vec::new();
        while i < body.len() && (body[i].starts_with([' ', '\t']) || body[i].trim().is_empty()) {
            more.push(body[i]);
            i += 1;
        }
        while more.last().is_some_and(|l| l.trim().is_empty()) {
            more.pop();
        }
        let block = value.strip_prefix(['|', '>']).map(|rest| {
            (
                value.starts_with('|'),
                rest.trim_start_matches(['-', '+']).trim(),
            )
        });
        let parsed = match block {
            Some((literal, rest)) if rest.is_empty() || rest.starts_with('#') => {
                let indent = more
                    .iter()
                    .filter(|l| !l.trim().is_empty())
                    .map(|l| l.len() - l.trim_start().len())
                    .min()
                    .unwrap_or(0);
                let parts: Vec<&str> = more
                    .iter()
                    .map(|l| l.get(indent..).unwrap_or("").trim_end())
                    .collect();
                if literal {
                    parts.join("\n")
                } else {
                    parts
                        .iter()
                        .filter(|p| !p.is_empty())
                        .copied()
                        .collect::<Vec<_>>()
                        .join(" ")
                }
            }
            _ if value.is_empty() => {
                // A plain scalar on the following lines, or a nested map.
                let joined: Vec<&str> = more
                    .iter()
                    .map(|l| l.trim())
                    .filter(|l| !l.is_empty())
                    .collect();
                if joined
                    .iter()
                    .any(|l| l.contains(": ") || l.starts_with("- "))
                {
                    String::new()
                } else {
                    scalar(&joined.join(" "))?
                }
            }
            _ => {
                let mut v = scalar(value)?;
                // Multi-line plain scalar.
                if !value.starts_with(['"', '\'']) {
                    for l in more.iter().map(|l| l.trim()).filter(|l| !l.is_empty()) {
                        v.push(' ');
                        v.push_str(&scalar(l)?);
                    }
                }
                v
            }
        };
        fields.insert(key, parsed);
    }

    let name = fields.remove("name").unwrap_or_default();
    let description = fields.remove("description").unwrap_or_default();
    if name.trim().is_empty() {
        return Err(SkillError::invalid("SKILL.md front matter needs a `name`"));
    }
    validate_name(&name)?;
    let description = description.trim().to_owned();
    if description.is_empty() {
        return Err(SkillError::invalid(format!(
            "skill {name}: front matter needs a `description`"
        )));
    }
    if description.chars().count() > MAX_DESCRIPTION {
        return Err(SkillError::invalid(format!(
            "skill {name}: description is longer than {MAX_DESCRIPTION} characters"
        )));
    }
    Ok(FrontMatter { name, description })
}

/// Parses a skill's `SKILL.md` and checks that its name matches the folder.
pub fn parse_skill(dir_name: &str, text: &str) -> Result<FrontMatter, SkillError> {
    let fm = parse_front_matter(text)
        .map_err(|e| SkillError::invalid(format!("skill folder {dir_name}: {e}")))?;
    if fm.name != dir_name {
        return Err(SkillError::invalid(format!(
            "skill folder {dir_name}: front matter name {:?} must match the folder name",
            fm.name
        )));
    }
    Ok(fm)
}

// ------------------------------------------------------------------ layers

/// Which of the system and user layers `[skills] include` selects. The
/// project layer comes from `[skills] local` and is always used when it
/// exists (spec §8 lists both keys together).
pub fn included_layers(include: &[String]) -> Result<(bool, bool), SkillError> {
    if include.is_empty() {
        return Ok((true, true));
    }
    let mut system = false;
    let mut user = false;
    for layer in include {
        match layer.as_str() {
            "system" => system = true,
            "user" => user = true,
            "project" => {}
            other => {
                return Err(SkillError::invalid(format!(
                    "[skills] include: unknown layer {other:?} (use \"system\", \"user\")"
                )))
            }
        }
    }
    Ok((system, user))
}

/// Checks `[skills] local`: a relative path inside the repository.
pub fn validate_local(local: &str) -> Result<(), SkillError> {
    let path = Path::new(local);
    let ok = !local.trim().is_empty()
        && path
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if ok {
        Ok(())
    } else {
        Err(SkillError::invalid(format!(
            "[skills] local must be a relative path inside the repository, not {local:?}"
        )))
    }
}

/// Where the project layer is read from.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ProjectSource {
    /// A directory on disk (the human's own checkout).
    Dir(PathBuf),
    /// `dir` at `commit` of `repo` (a worktree's trusted base commit).
    Git {
        repo: PathBuf,
        commit: String,
        dir: String,
    },
}

/// The layers to read; `None` leaves a layer out.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct Sources {
    pub system: Option<PathBuf>,
    pub user: Option<PathBuf>,
    pub project: Option<ProjectSource>,
}

/// Where a found skill's files are.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Origin {
    Dir(PathBuf),
    /// Folder `path` at `commit` of `repo`.
    Git {
        repo: PathBuf,
        commit: String,
        path: String,
    },
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct Found {
    info: SkillInfo,
    origin: Origin,
}

/// Skills in one directory layer. A missing directory is an empty layer;
/// malformed skills are reported in `warnings` and left out.
fn scan_dir(layer: SkillLayer, dir: &Path, warnings: &mut Vec<String>) -> Vec<Found> {
    let entries = match std::fs::read_dir(dir) {
        Ok(entries) => entries,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Vec::new(),
        Err(e) => {
            warnings.push(format!("{}: {e}", dir.display()));
            return Vec::new();
        }
    };
    let mut found = Vec::new();
    for entry in entries.flatten() {
        let path = entry.path();
        // Real folders only: a symbolic link could point anywhere.
        if !entry.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let Some(dir_name) = entry.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if dir_name.starts_with('.') {
            continue;
        }
        let skill_file = path.join(SKILL_FILE);
        match read_skill_file(&skill_file).and_then(|text| parse_skill(&dir_name, &text)) {
            Ok(fm) => found.push(Found {
                info: SkillInfo {
                    name: fm.name,
                    description: fm.description,
                    layer,
                    path: path.clone(),
                    shadowed: false,
                },
                origin: Origin::Dir(path),
            }),
            Err(SkillError::NotFound(_)) => {}
            Err(e) => warnings.push(format!("{}: {e}", path.display())),
        }
    }
    found
}

fn read_skill_file(path: &Path) -> Result<String, SkillError> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(meta) => meta,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Err(SkillError::NotFound(format!("no {SKILL_FILE}")))
        }
        Err(e) => return Err(SkillError::io(path.display(), e)),
    };
    if !meta.is_file() {
        return Err(SkillError::invalid(format!(
            "{SKILL_FILE} must be a regular file"
        )));
    }
    if meta.len() > MAX_SKILL_FILE {
        return Err(SkillError::invalid(format!(
            "{SKILL_FILE} is larger than {MAX_SKILL_FILE} bytes"
        )));
    }
    let mut text = String::new();
    std::fs::File::open(path)
        .and_then(|mut f| f.read_to_string(&mut text))
        .map_err(|e| SkillError::io(path.display(), e))?;
    Ok(text)
}

// --------------------------------------------------------------------- git

/// Runs git in `repo`; returns stdout bytes.
fn git(repo: &Path, args: &[&str]) -> Result<Vec<u8>, SkillError> {
    let out = std::process::Command::new("git")
        .arg("-C")
        .arg(repo)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| SkillError::io("running git", e))?;
    if !out.status.success() {
        return Err(SkillError::Failed(format!(
            "git {}: {}",
            args.join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(out.stdout)
}

/// One entry of `git ls-tree -r -z`.
#[derive(Debug, Clone, PartialEq, Eq)]
struct TreeEntry {
    mode: String,
    kind: String,
    object: String,
    path: String,
}

fn ls_tree(repo: &Path, commit: &str, dir: &str) -> Result<Vec<TreeEntry>, SkillError> {
    let spec = format!("{}/", dir.trim_end_matches('/'));
    let out = git(
        repo,
        &["ls-tree", "-r", "-z", "--full-tree", commit, "--", &spec],
    )?;
    let mut entries = Vec::new();
    for record in out.split(|&b| b == 0).filter(|r| !r.is_empty()) {
        let record = String::from_utf8_lossy(record);
        let Some((meta, path)) = record.split_once('\t') else {
            continue;
        };
        let mut parts = meta.split_whitespace();
        if let (Some(mode), Some(kind), Some(object)) = (parts.next(), parts.next(), parts.next()) {
            entries.push(TreeEntry {
                mode: mode.to_owned(),
                kind: kind.to_owned(),
                object: object.to_owned(),
                path: path.to_owned(),
            });
        }
    }
    Ok(entries)
}

fn blob(repo: &Path, object: &str) -> Result<Vec<u8>, SkillError> {
    git(repo, &["cat-file", "blob", object])
}

/// Skills in `dir` at `commit`.
fn scan_git(
    repo: &Path,
    commit: &str,
    dir: &str,
    warnings: &mut Vec<String>,
) -> Result<Vec<Found>, SkillError> {
    let dir = dir.trim_end_matches('/');
    let mut found = Vec::new();
    for entry in ls_tree(repo, commit, dir)? {
        let Some(rest) = entry.path.strip_prefix(&format!("{dir}/")) else {
            continue;
        };
        let Some((dir_name, file)) = rest.split_once('/') else {
            continue;
        };
        if file != SKILL_FILE || entry.kind != "blob" || dir_name.starts_with('.') {
            continue;
        }
        let shown = format!("{commit:.12}:{}", entry.path);
        if entry.mode == "120000" {
            warnings.push(format!("{shown}: must be a regular file"));
            continue;
        }
        let bytes = blob(repo, &entry.object)?;
        if bytes.len() as u64 > MAX_SKILL_FILE {
            warnings.push(format!("{shown}: larger than {MAX_SKILL_FILE} bytes"));
            continue;
        }
        let text = String::from_utf8_lossy(&bytes);
        match parse_skill(dir_name, &text) {
            Ok(fm) => {
                let path = format!("{dir}/{dir_name}");
                found.push(Found {
                    info: SkillInfo {
                        name: fm.name,
                        description: fm.description,
                        layer: SkillLayer::Project,
                        path: repo.join(&path),
                        shadowed: false,
                    },
                    origin: Origin::Git {
                        repo: repo.to_path_buf(),
                        commit: commit.to_owned(),
                        path,
                    },
                });
            }
            Err(e) => warnings.push(format!("{shown}: {e}")),
        }
    }
    Ok(found)
}

// ---------------------------------------------------------------- resolving

/// Every skill of every layer, sorted by layer and name, with `shadowed` set
/// on those hidden by a later layer.
fn resolve(sources: &Sources, warnings: &mut Vec<String>) -> Result<Vec<Found>, SkillError> {
    let mut all = Vec::new();
    if let Some(dir) = &sources.system {
        all.extend(scan_dir(SkillLayer::System, dir, warnings));
    }
    if let Some(dir) = &sources.user {
        all.extend(scan_dir(SkillLayer::User, dir, warnings));
    }
    match &sources.project {
        Some(ProjectSource::Dir(dir)) => all.extend(scan_dir(SkillLayer::Project, dir, warnings)),
        Some(ProjectSource::Git { repo, commit, dir }) => {
            all.extend(scan_git(repo, commit, dir, warnings)?);
        }
        None => {}
    }
    all.sort_by(|a, b| (a.info.layer, &a.info.name).cmp(&(b.info.layer, &b.info.name)));
    let mut winner: BTreeMap<String, SkillLayer> = BTreeMap::new();
    for f in &all {
        winner.insert(f.info.name.clone(), f.info.layer);
    }
    for f in &mut all {
        f.info.shadowed = winner.get(&f.info.name) != Some(&f.info.layer);
    }
    Ok(all)
}

/// [`resolve`] as API values.
pub fn list(sources: &Sources, warnings: &mut Vec<String>) -> Result<Vec<SkillInfo>, SkillError> {
    Ok(resolve(sources, warnings)?
        .into_iter()
        .map(|f| f.info)
        .collect())
}

// ------------------------------------------------------------------ copying

/// Copies a directory tree: folders and regular files (keeping the
/// executable bit); symbolic links and other files are skipped.
fn copy_tree(from: &Path, to: &Path, warnings: &mut Vec<String>) -> Result<(), SkillError> {
    std::fs::create_dir_all(to).map_err(|e| SkillError::io(to.display(), e))?;
    let entries = std::fs::read_dir(from).map_err(|e| SkillError::io(from.display(), e))?;
    for entry in entries {
        let entry = entry.map_err(|e| SkillError::io(from.display(), e))?;
        let src = entry.path();
        let dst = to.join(entry.file_name());
        let kind = entry
            .file_type()
            .map_err(|e| SkillError::io(src.display(), e))?;
        if kind.is_dir() {
            copy_tree(&src, &dst, warnings)?;
        } else if kind.is_file() {
            std::fs::copy(&src, &dst).map_err(|e| SkillError::io(src.display(), e))?;
        } else {
            warnings.push(format!("{}: not a regular file, skipped", src.display()));
        }
    }
    Ok(())
}

/// Writes the files of a skill folder at a commit into `to`.
fn export_git(
    repo: &Path,
    commit: &str,
    path: &str,
    to: &Path,
    warnings: &mut Vec<String>,
) -> Result<(), SkillError> {
    std::fs::create_dir_all(to).map_err(|e| SkillError::io(to.display(), e))?;
    for entry in ls_tree(repo, commit, path)? {
        let Some(rel) = entry.path.strip_prefix(&format!("{path}/")) else {
            continue;
        };
        let rel_path = Path::new(rel);
        if !rel_path
            .components()
            .all(|c| matches!(c, Component::Normal(_)))
        {
            continue;
        }
        let executable = match (entry.kind.as_str(), entry.mode.as_str()) {
            ("blob", "100644") => false,
            ("blob", "100755") => true,
            _ => {
                warnings.push(format!("{}: not a regular file, skipped", entry.path));
                continue;
            }
        };
        let dst = to.join(rel_path);
        if let Some(parent) = dst.parent() {
            std::fs::create_dir_all(parent).map_err(|e| SkillError::io(parent.display(), e))?;
        }
        let bytes = blob(repo, &entry.object)?;
        std::fs::write(&dst, bytes).map_err(|e| SkillError::io(dst.display(), e))?;
        if executable {
            std::fs::set_permissions(&dst, std::fs::Permissions::from_mode(0o755))
                .map_err(|e| SkillError::io(dst.display(), e))?;
        }
    }
    Ok(())
}

fn remove_any(path: &Path) -> Result<(), SkillError> {
    let result = match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => std::fs::remove_dir_all(path),
        Ok(_) => std::fs::remove_file(path),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(()),
        Err(e) => Err(e),
    };
    result.map_err(|e| SkillError::io(path.display(), e))
}

/// A sibling of `path` for building its replacement.
fn sibling(path: &Path, suffix: &str) -> PathBuf {
    let name = path
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    path.with_file_name(format!(".{name}.{suffix}"))
}

/// Replaces `dest` by a directory built with `fill`.
fn replace_dir(
    dest: &Path,
    fill: impl FnOnce(&Path) -> Result<(), SkillError>,
) -> Result<(), SkillError> {
    let new = sibling(dest, "neurox-new");
    let old = sibling(dest, "neurox-old");
    remove_any(&new)?;
    remove_any(&old)?;
    if let Some(parent) = dest.parent() {
        std::fs::create_dir_all(parent).map_err(|e| SkillError::io(parent.display(), e))?;
    }
    std::fs::create_dir(&new).map_err(|e| SkillError::io(new.display(), e))?;
    if let Err(e) = fill(&new) {
        let _ = remove_any(&new);
        return Err(e);
    }
    let had_old = std::fs::symlink_metadata(dest).is_ok();
    if had_old {
        std::fs::rename(dest, &old).map_err(|e| SkillError::io(dest.display(), e))?;
    }
    std::fs::rename(&new, dest).map_err(|e| SkillError::io(dest.display(), e))?;
    if had_old {
        remove_any(&old)?;
    }
    Ok(())
}

/// Replaces `dest` with the effective skills of `sources`; returns them.
pub fn install(
    sources: &Sources,
    dest: &Path,
    warnings: &mut Vec<String>,
) -> Result<Vec<SkillInfo>, SkillError> {
    let effective: Vec<Found> = resolve(sources, warnings)?
        .into_iter()
        .filter(|f| !f.info.shadowed)
        .collect();
    replace_dir(dest, |new| {
        for f in &effective {
            let to = new.join(&f.info.name);
            match &f.origin {
                Origin::Dir(dir) => copy_tree(dir, &to, warnings)?,
                Origin::Git { repo, commit, path } => {
                    export_git(repo, commit, path, &to, warnings)?;
                }
            }
        }
        Ok(())
    })?;
    Ok(effective.into_iter().map(|f| f.info).collect())
}

/// Copies the skill folder `source` into `project_dir/<name>` (replacing an
/// older version); returns its name.
pub fn add(
    source: &Path,
    project_dir: &Path,
    warnings: &mut Vec<String>,
) -> Result<String, SkillError> {
    let meta = std::fs::symlink_metadata(source).map_err(|e| {
        if e.kind() == std::io::ErrorKind::NotFound {
            SkillError::NotFound(format!("{} does not exist", source.display()))
        } else {
            SkillError::io(source.display(), e)
        }
    })?;
    if !meta.is_dir() {
        return Err(SkillError::invalid(format!(
            "{} is not a directory with a {SKILL_FILE}",
            source.display()
        )));
    }
    let dir_name = source
        .file_name()
        .and_then(|n| n.to_str())
        .ok_or_else(|| SkillError::invalid(format!("{} has no name", source.display())))?;
    let text = match read_skill_file(&source.join(SKILL_FILE)) {
        Err(SkillError::NotFound(_)) => {
            return Err(SkillError::invalid(format!(
                "{} has no {SKILL_FILE}",
                source.display()
            )))
        }
        other => other?,
    };
    let fm = parse_skill(dir_name, &text)?;
    let dest = project_dir.join(&fm.name);
    replace_dir(&dest, |new| copy_tree(source, new, warnings))?;
    Ok(fm.name)
}

/// Removes `project_dir/<name>`.
pub fn remove(name: &str, project_dir: &Path) -> Result<(), SkillError> {
    validate_name(name)?;
    let dest = project_dir.join(name);
    match std::fs::symlink_metadata(&dest) {
        Ok(_) => remove_any(&dest),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Err(SkillError::NotFound(format!(
            "no project skill {name} in {}",
            project_dir.display()
        ))),
        Err(e) => Err(SkillError::io(dest.display(), e)),
    }
}

// -------------------------------------------------------------- child process

/// What `agentd skills` does (JSON on stdin).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "op", rename_all = "snake_case")]
pub enum Request {
    List {
        sources: Sources,
    },
    Install {
        sources: Sources,
        dest: PathBuf,
    },
    Add {
        source: PathBuf,
        project_dir: PathBuf,
        sources: Sources,
    },
    Rm {
        name: String,
        project_dir: PathBuf,
        sources: Sources,
    },
}

/// `agentd skills` answer (JSON on stdout).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Reply {
    pub skills: Vec<SkillInfo>,
    pub warnings: Vec<String>,
    /// `(code, message)` on failure.
    pub error: Option<(i32, String)>,
}

/// Runs a request in the current process.
pub fn handle(request: &Request) -> Reply {
    let mut warnings = Vec::new();
    let result = match request {
        Request::List { sources } => list(sources, &mut warnings),
        Request::Install { sources, dest } => install(sources, dest, &mut warnings),
        Request::Add {
            source,
            project_dir,
            sources,
        } => add(source, project_dir, &mut warnings).and_then(|_| list(sources, &mut warnings)),
        Request::Rm {
            name,
            project_dir,
            sources,
        } => remove(name, project_dir).and_then(|()| list(sources, &mut warnings)),
    };
    match result {
        Ok(skills) => Reply {
            skills,
            warnings,
            error: None,
        },
        Err(e) => Reply {
            skills: Vec::new(),
            warnings,
            error: Some((e.code(), e.to_string())),
        },
    }
}

/// Entry point of `agentd skills`: reads a [`Request`], writes a [`Reply`].
pub fn child_main() -> anyhow::Result<()> {
    let mut input = String::new();
    std::io::stdin().read_to_string(&mut input)?;
    let request: Request = serde_json::from_str(&input)?;
    let reply = handle(&request);
    let mut stdout = std::io::stdout().lock();
    serde_json::to_writer(&mut stdout, &reply)?;
    stdout.flush()?;
    Ok(())
}

// ------------------------------------------------------------------ daemon

impl Daemon {
    /// Runs a request in `agentd skills` as the human user.
    async fn skills_child(&self, request: &Request) -> Result<Reply, RpcError> {
        let input = serde_json::to_vec(request).map_err(|e| util::failed(e.to_string()))?;
        let mut cmd = tokio::process::Command::new(&self.exe);
        cmd.arg("skills")
            .uid(self.human.uid)
            .gid(self.human.gid)
            .env_clear()
            .env("HOME", &self.human.home)
            .env("PATH", &self.git.path_env)
            .current_dir("/")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd
            .spawn()
            .map_err(util::io_failed("starting agentd skills"))?;
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            stdin
                .write_all(&input)
                .await
                .map_err(util::io_failed("agentd skills"))?;
        }
        let out = child
            .wait_with_output()
            .await
            .map_err(util::io_failed("agentd skills"))?;
        if !out.status.success() {
            return Err(util::failed(format!(
                "agentd skills: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        let reply: Reply = serde_json::from_slice(&out.stdout)
            .map_err(|e| util::failed(format!("agentd skills: bad reply: {e}")))?;
        for warning in &reply.warnings {
            tracing::warn!(%warning, "skills");
        }
        if let Some((code, message)) = &reply.error {
            return Err(api_err(*code, message.clone()));
        }
        Ok(reply)
    }

    /// The system layer directory.
    pub(crate) fn system_skills_dir(&self) -> PathBuf {
        self.cfg.system_skills_dir(&self.exe)
    }

    fn layer_sources(
        &self,
        skills: &manifest::Skills,
        project: impl FnOnce(&str) -> ProjectSource,
    ) -> Result<Sources, RpcError> {
        let invalid = |e: SkillError| api_err(e.code(), e.to_string());
        let (system, user) = included_layers(&skills.include).map_err(invalid)?;
        let local = skills.local.as_deref().unwrap_or(DEFAULT_LOCAL);
        validate_local(local).map_err(invalid)?;
        Ok(Sources {
            system: system.then(|| self.system_skills_dir()),
            user: user.then(|| self.human.home.join(USER_DIR)),
            project: Some(project(local)),
        })
    }

    /// Repository root and the `[skills]` of its project.toml (working tree:
    /// these are the human's own commands).
    async fn project_skills(&self, repo: &Path) -> Result<(PathBuf, Sources, PathBuf), RpcError> {
        let root = PathBuf::from(
            self.git
                .out(repo, &["rev-parse", "--show-toplevel"])
                .await?,
        );
        let skills = match std::fs::read_to_string(root.join(project::MANIFEST)) {
            Ok(text) => {
                manifest::parse(&text)
                    .map_err(|e| api_err(RpcError::INVALID_PARAMS, e.to_string()))?
                    .skills
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => manifest::Skills::default(),
            Err(e) => return Err(util::failed(format!("project.toml: {e}"))),
        };
        let mut project_dir = root.clone();
        let sources = self.layer_sources(&skills, |local| {
            project_dir = root.join(local);
            ProjectSource::Dir(project_dir.clone())
        })?;
        Ok((root, sources, project_dir))
    }

    /// `project.skill_list`.
    pub async fn skill_list(&self, repo: &Path) -> Result<Vec<SkillInfo>, RpcError> {
        let (_, sources, _) = self.project_skills(repo).await?;
        Ok(self.skills_child(&Request::List { sources }).await?.skills)
    }

    /// `project.skill_add`: copy a skill folder into the project's skills
    /// (as the human user, so the files keep their owner).
    pub async fn skill_add(&self, repo: &Path, source: &Path) -> Result<Vec<SkillInfo>, RpcError> {
        if !source.is_absolute() {
            return Err(api_err(
                RpcError::INVALID_PARAMS,
                "the skill folder must be an absolute path",
            ));
        }
        let (_, sources, project_dir) = self.project_skills(repo).await?;
        let request = Request::Add {
            source: source.to_path_buf(),
            project_dir,
            sources,
        };
        Ok(self.skills_child(&request).await?.skills)
    }

    /// `project.skill_rm`.
    pub async fn skill_rm(&self, repo: &Path, name: &str) -> Result<Vec<SkillInfo>, RpcError> {
        validate_name(name).map_err(|e| api_err(e.code(), e.to_string()))?;
        let (_, sources, project_dir) = self.project_skills(repo).await?;
        let request = Request::Rm {
            name: name.to_owned(),
            project_dir,
            sources,
        };
        Ok(self.skills_child(&request).await?.skills)
    }

    /// Before the agent starts (create and resume): the effective skills,
    /// with the project layer from the trusted base commit, copied into the
    /// agent's home. A failure is recorded as an event; the agent still
    /// starts.
    pub(crate) async fn install_skills(
        self: &Arc<Self>,
        rec: &WtRecord,
        adapter: &dyn neurox_adapters::Adapter,
    ) {
        let name = &rec.info.name;
        let result = async {
            let skills = match self.trusted_manifest(rec).await {
                Ok(m) => m.map(|m| m.skills).unwrap_or_default(),
                Err(e) => {
                    tracing::warn!(%name, error = %e.message, "trusted project.toml; default skills");
                    manifest::Skills::default()
                }
            };
            let sources = self.layer_sources(&skills, |local| ProjectSource::Git {
                repo: rec.info.repo.clone(),
                commit: rec.info.base.clone(),
                dir: local.trim_start_matches("./").to_owned(),
            })?;
            let dest = self
                .wt_dir(name)
                .join("home")
                .join(adapter.skills_dir());
            self.skills_child(&Request::Install { sources, dest }).await
        }
        .await;
        let (kind, message) = match result {
            Ok(reply) => {
                let names: Vec<_> = reply.skills.iter().map(|s| s.name.as_str()).collect();
                tracing::info!(%name, skills = ?names, "skills installed");
                ("skills", format!("skills: {}", names.join(", ")))
            }
            Err(e) => {
                tracing::warn!(%name, error = %e.message, "installing skills");
                ("skills", format!("skills not installed: {}", e.message))
            }
        };
        let _ = self
            .db()
            .map(|mut db| db.add_event(name, util::now(), kind, &message));
    }
}

#[cfg(test)]
mod tests;
