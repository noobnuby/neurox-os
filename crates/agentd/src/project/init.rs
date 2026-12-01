//! `project init`: draft a project.toml from what the repository contains
//! (docs/spec.md §8).
//!
//! OWNER: M4 subagent "init". The public items below are used by the rest
//! of agentd and must not change without updating the callers.
//!
//! The inspection is read-only and shallow: files at the repository root,
//! the names in `.github/workflows`, and the origin URL from the git config.
//! Nothing is executed. The output is deterministic: the same files give the
//! same draft byte for byte.

use std::path::{Path, PathBuf};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Draft {
    /// Human-readable findings, e.g. `Cargo.toml → rust`.
    pub detected: Vec<String>,
    /// The draft file; must parse with `manifest::parse`.
    pub text: String,
}

/// Larger files are not inspected (a manifest is never this big).
const MAX_FILE: u64 = 1024 * 1024;

const CRATES_HOSTS: &[&str] = &["crates.io", "static.crates.io", "index.crates.io"];
const NPM_HOSTS: &[&str] = &["registry.npmjs.org"];
const PYPI_HOSTS: &[&str] = &["pypi.org", "files.pythonhosted.org"];
const GO_HOSTS: &[&str] = &["proxy.golang.org", "sum.golang.org"];

/// One recognised toolchain: what it needs and how it is verified.
struct Stack {
    /// Short name used to keep `[verify]` keys unique (`go-test`).
    id: &'static str,
    /// The files that gave it away, for comments and `detected`.
    sources: Vec<&'static str>,
    deps: Vec<(&'static str, String)>,
    verify: Vec<(&'static str, &'static str)>,
    hosts: &'static [&'static str],
}

/// Looks at the repository's files (read-only) and drafts a manifest.
pub fn draft(repo: &Path) -> Draft {
    let root = Root::new(repo);
    let mut stacks: Vec<Stack> = [rust(&root), node(&root), python(&root), go(&root)]
        .into_iter()
        .flatten()
        .collect();
    if stacks.iter().all(|s| s.verify.is_empty()) {
        stacks.extend(make(&root));
    }
    stacks.extend(compose(&root));

    let mut detected: Vec<String> = stacks.iter().map(finding).collect();
    let workflows = workflow_names(&root);
    if !workflows.is_empty() {
        detected.push(format!(
            ".github/workflows → {} (not imported; check [verify] matches CI)",
            workflows.join(", ")
        ));
    }
    let name = project_name(repo);
    let origin = origin_url(repo);
    tracing::debug!(
        repo = %repo.display(),
        stacks = stacks.len(),
        "drafted project.toml"
    );
    Draft {
        detected,
        text: render(&name, origin.as_deref(), &stacks),
    }
}

// ------------------------------------------------------------------ reading

/// The repository root, with reads confined to it.
struct Root {
    dir: PathBuf,
    canonical: Option<PathBuf>,
}

impl Root {
    fn new(dir: &Path) -> Self {
        Root {
            dir: dir.to_owned(),
            canonical: std::fs::canonicalize(dir).ok(),
        }
    }

    /// A regular file directly under the root (symlinks only when they stay
    /// inside the repository), at most [`MAX_FILE`] bytes.
    fn read(&self, name: &str) -> Option<String> {
        let path = self.dir.join(name);
        let real = std::fs::canonicalize(&path).ok()?;
        if !self.canonical.as_ref().is_some_and(|c| real.starts_with(c)) {
            return None;
        }
        read_small(&real)
    }

    fn has_dir(&self, name: &str) -> bool {
        self.dir.join(name).is_dir()
    }
}

fn read_small(path: &Path) -> Option<String> {
    let meta = std::fs::metadata(path).ok()?;
    if !meta.is_file() || meta.len() > MAX_FILE {
        return None;
    }
    std::fs::read_to_string(path).ok()
}

/// `1.83.0`, `>=3.11`, `^20.1` → the first `major.minor` (or `major` when
/// `minor_too` is false) found in the text.
fn first_version(text: &str, minor_too: bool) -> Option<String> {
    let start = text.find(|c: char| c.is_ascii_digit())?;
    let rest = &text[start..];
    let mut parts = rest
        .split(|c: char| !c.is_ascii_digit() && c != '.')
        .next()?
        .split('.')
        .filter(|p| !p.is_empty());
    let major = parts.next()?;
    if !minor_too {
        return Some(major.to_owned());
    }
    match parts.next() {
        Some(minor) => Some(format!("{major}.{minor}")),
        None => Some(major.to_owned()),
    }
}

// ------------------------------------------------------------------ stacks

fn rust(root: &Root) -> Option<Stack> {
    root.read("Cargo.toml")?;
    let mut sources = vec!["Cargo.toml"];
    let mut version = "*".to_owned();
    for file in ["rust-toolchain.toml", "rust-toolchain"] {
        let Some(text) = root.read(file) else {
            continue;
        };
        if let Some(v) = toolchain_version(&text) {
            version = v;
            sources.push(file);
        }
        break;
    }
    Some(Stack {
        id: "rust",
        sources,
        deps: vec![("rust", version), ("cargo", "*".to_owned())],
        verify: vec![("build", "cargo build"), ("test", "cargo test")],
        hosts: CRATES_HOSTS,
    })
}

/// `channel = "1.83.0"` (TOML form) or a bare `1.83` (legacy form);
/// `stable`/`nightly` pin nothing.
fn toolchain_version(text: &str) -> Option<String> {
    let channel = match text.parse::<toml::Table>() {
        Ok(t) => t
            .get("toolchain")?
            .get("channel")?
            .as_str()
            .map(str::to_owned)?,
        Err(_) => text.lines().next()?.trim().to_owned(),
    };
    if channel.starts_with(|c: char| c.is_ascii_digit()) {
        first_version(&channel, true)
    } else {
        None
    }
}

fn node(root: &Root) -> Option<Stack> {
    let text = root.read("package.json")?;
    let json: serde_json::Value = serde_json::from_str(&text).unwrap_or_default();
    let version = json
        .pointer("/engines/node")
        .and_then(|v| v.as_str())
        .and_then(|v| first_version(v, false))
        .unwrap_or_else(|| "*".to_owned());
    let script = |name: &str| json.pointer(&format!("/scripts/{name}")).is_some();
    let mut verify = Vec::new();
    if script("build") {
        verify.push(("build", "npm run build"));
    }
    if script("test") {
        verify.push(("test", "npm test"));
    }
    Some(Stack {
        id: "node",
        sources: vec!["package.json"],
        deps: vec![("nodejs", version)],
        verify,
        hosts: NPM_HOSTS,
    })
}

fn python(root: &Root) -> Option<Stack> {
    let files = ["pyproject.toml", "requirements.txt", "setup.py"];
    let found: Vec<(&'static str, String)> = files
        .into_iter()
        .filter_map(|f| root.read(f).map(|t| (f, t)))
        .collect();
    if found.is_empty() {
        return None;
    }
    let mut version = "3".to_owned();
    if let Some((_, text)) = found.iter().find(|(f, _)| *f == "pyproject.toml") {
        if let Ok(t) = text.parse::<toml::Table>() {
            let requested = t
                .get("project")
                .and_then(|p| p.get("requires-python"))
                .or_else(|| {
                    t.get("tool")
                        .and_then(|t| t.get("poetry"))
                        .and_then(|p| p.get("dependencies"))
                        .and_then(|d| d.get("python"))
                })
                .and_then(|v| v.as_str());
            if let Some(v) = requested.and_then(|r| first_version(r, true)) {
                version = v;
            }
        }
    }
    let pytest = root.has_dir("tests") || found.iter().any(|(_, t)| t.contains("pytest"));
    Some(Stack {
        id: "python",
        sources: found.iter().map(|(f, _)| *f).collect(),
        deps: vec![("python", version)],
        verify: if pytest {
            vec![("test", "pytest")]
        } else {
            Vec::new()
        },
        hosts: PYPI_HOSTS,
    })
}

fn go(root: &Root) -> Option<Stack> {
    let text = root.read("go.mod")?;
    let version = text
        .lines()
        .filter_map(|l| l.trim().strip_prefix("go "))
        .find_map(|v| first_version(v, true))
        .unwrap_or_else(|| "*".to_owned());
    Some(Stack {
        id: "go",
        sources: vec!["go.mod"],
        deps: vec![("go", version)],
        verify: vec![("build", "go build ./..."), ("test", "go test ./...")],
        hosts: GO_HOSTS,
    })
}

fn make(root: &Root) -> Option<Stack> {
    let text = root.read("Makefile")?;
    let has_test = text.lines().any(|l| {
        l.strip_prefix("test")
            .is_some_and(|rest| rest.trim_start().starts_with(':'))
    });
    has_test.then(|| Stack {
        id: "make",
        sources: vec!["Makefile"],
        deps: Vec::new(),
        verify: vec![("test", "make test")],
        hosts: &[],
    })
}

fn compose(root: &Root) -> Option<Stack> {
    let files = [
        "docker-compose.yml",
        "docker-compose.yaml",
        "compose.yaml",
        "compose.yml",
    ];
    for file in files {
        let Some(text) = root.read(file) else {
            continue;
        };
        let version = text.match_indices("postgres:").find_map(|(i, m)| {
            let tag = &text[i + m.len()..];
            tag.starts_with(|c: char| c.is_ascii_digit())
                .then(|| first_version(tag, false))
                .flatten()
        });
        if let Some(version) = version {
            return Some(Stack {
                id: "compose",
                sources: vec![file],
                deps: vec![("postgresql", version)],
                verify: Vec::new(),
                hosts: &[],
            });
        }
    }
    None
}

fn workflow_names(root: &Root) -> Vec<String> {
    let Ok(entries) = std::fs::read_dir(root.dir.join(".github").join("workflows")) else {
        return Vec::new();
    };
    let mut names: Vec<String> = entries
        .filter_map(Result::ok)
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.ends_with(".yml") || n.ends_with(".yaml"))
        .collect();
    names.sort();
    names
}

fn finding(s: &Stack) -> String {
    let mut out = format!("{} →", s.sources.join(", "));
    let deps: Vec<String> = s
        .deps
        .iter()
        .map(|(n, v)| {
            if v == "*" {
                (*n).to_owned()
            } else {
                format!("{n} {v}")
            }
        })
        .collect();
    if !deps.is_empty() {
        out.push(' ');
        out.push_str(&deps.join(", "));
    }
    if !s.verify.is_empty() {
        let cmds: Vec<&str> = s.verify.iter().map(|(_, c)| *c).collect();
        out.push_str(if deps.is_empty() { " " } else { "; " });
        out.push_str("verify: ");
        out.push_str(&cmds.join(", "));
    }
    out
}

// ------------------------------------------------------------- project info

/// The directory name, reduced to `[A-Za-z0-9._-]`.
fn project_name(repo: &Path) -> String {
    let raw = repo
        .file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut name = String::new();
    for c in raw.chars() {
        if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
            name.push(c);
        } else if !name.ends_with('-') {
            name.push('-');
        }
    }
    let name = name.trim_matches(|c| matches!(c, '-' | '.'));
    if name.is_empty() {
        "project".to_owned()
    } else {
        name.to_owned()
    }
}

/// The git config of the repository: `.git/config`, or for a linked
/// worktree (`.git` is a file) the main repository's config.
fn git_config(repo: &Path) -> Option<String> {
    let dot_git = repo.join(".git");
    if dot_git.is_dir() {
        return read_small(&dot_git.join("config"));
    }
    let pointer = read_small(&dot_git)?;
    let gitdir = pointer.lines().find_map(|l| l.strip_prefix("gitdir:"))?;
    let gitdir = repo.join(gitdir.trim());
    let common = match read_small(&gitdir.join("commondir")) {
        Some(c) => gitdir.join(c.trim()),
        None => gitdir,
    };
    read_small(&common.join("config"))
}

/// `[remote "origin"] url` as `host/owner/name`.
fn origin_url(repo: &Path) -> Option<String> {
    let config = git_config(repo)?;
    let mut in_origin = false;
    for line in config.lines() {
        let line = line.trim();
        if line.starts_with('[') {
            in_origin = line == r#"[remote "origin"]"#;
        } else if in_origin {
            if let Some((key, value)) = line.split_once('=') {
                if key.trim() == "url" {
                    return normalize_remote(value.trim());
                }
            }
        }
    }
    None
}

/// `https://github.com/me/app.git`, `git@github.com:me/app.git`,
/// `ssh://git@github.com/me/app` → `github.com/me/app`. Credentials in the
/// URL are dropped; local paths give `None`.
fn normalize_remote(url: &str) -> Option<String> {
    let url = url.trim().trim_matches('"');
    let rest = if let Some((scheme, rest)) = url.split_once("://") {
        if scheme == "file" {
            return None;
        }
        // Drop `user[:token]@` and a port.
        let (host, path) = rest.split_once('/').unwrap_or((rest, ""));
        let host = host.rsplit_once('@').map_or(host, |(_, h)| h);
        let host = host.split_once(':').map_or(host, |(h, _)| h);
        format!("{host}/{path}")
    } else if let Some((left, path)) = url.split_once(':') {
        // scp-like `git@host:path`; a bare local path has no colon or a
        // slash before it.
        if left.contains('/') || left.is_empty() {
            return None;
        }
        let host = left.rsplit_once('@').map_or(left, |(_, h)| h);
        format!("{host}/{}", path.trim_start_matches('/'))
    } else {
        return None;
    };
    let rest = rest.trim_end_matches('/');
    let rest = rest.strip_suffix(".git").unwrap_or(rest);
    let host = rest.split('/').next().unwrap_or("");
    if host.is_empty() || !rest.contains('/') {
        return None;
    }
    Some(rest.to_owned())
}

// ---------------------------------------------------------------- rendering

/// A TOML basic string.
fn quote(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '"' => out.push_str("\\\""),
            '\\' => out.push_str("\\\\"),
            '\n' => out.push_str("\\n"),
            '\t' => out.push_str("\\t"),
            '\r' => out.push_str("\\r"),
            c if c.is_control() => out.push_str(&format!("\\u{:04X}", u32::from(c))),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

fn render(name: &str, origin: Option<&str>, stacks: &[Stack]) -> String {
    let mut t = String::new();
    t.push_str("# project.toml (docs/spec.md §8), drafted by `neurox project init`.\n");
    t.push_str("# Review every section before saving.\n\n");

    t.push_str("[project]\n");
    t.push_str(&format!("name = {}\n", quote(name)));
    if let Some(origin) = origin {
        t.push_str(&format!("repo = {}\n", quote(origin)));
    }

    t.push_str("\n[deps]\n");
    let mut seen_deps: Vec<&str> = Vec::new();
    for s in stacks {
        let deps: Vec<_> = s
            .deps
            .iter()
            .filter(|(n, _)| !seen_deps.contains(n))
            .collect();
        if deps.is_empty() {
            continue;
        }
        t.push_str(&format!("# detected from {}\n", s.sources.join(", ")));
        for (n, v) in deps {
            seen_deps.push(n);
            t.push_str(&format!("{n} = {}\n", quote(v)));
        }
    }
    if seen_deps.is_empty() {
        t.push_str("# nothing detected; add with `neurox project deps add <name> [version]`\n");
    }

    t.push_str("\n[verify]                   # what \"fixed\" means\n");
    let mut keys: Vec<String> = Vec::new();
    for s in stacks {
        if s.verify.is_empty() {
            continue;
        }
        t.push_str(&format!("# detected from {}\n", s.sources.join(", ")));
        for (key, cmd) in &s.verify {
            let mut key = (*key).to_owned();
            if keys.contains(&key) {
                key = format!("{}-{key}", s.id);
            }
            t.push_str(&format!("{key} = {}\n", quote(cmd)));
            keys.push(key);
        }
    }
    if keys.is_empty() {
        t.push_str("# nothing detected; e.g. test = \"make test\"\n");
    }

    t.push_str("\n[resources]\nmemory = \"8G\"\ncpus = 4\ngpu = false\n");
    t.push_str("\n[budget]\ndefault = \"5usd\"           # per-worktree limit\n");

    let mut hosts: Vec<&str> = Vec::new();
    for h in stacks
        .iter()
        .flat_map(|s| s.hosts.iter().copied())
        .chain(["github.com"])
    {
        if !hosts.contains(&h) {
            hosts.push(h);
        }
    }
    let allow: Vec<String> = hosts.iter().map(|h| quote(h)).collect();
    t.push_str(&format!(
        "\n[network]\nallow = [{}]\nask = \"*\"\n",
        allow.join(", ")
    ));

    t.push_str("\n[skills]\ninclude = [\"system\", \"user\"]\nlocal = \".agents/skills\"\n");
    t.push_str(
        "\n[memory]\nfile = \".neurox/NOTES.md\"   # project notes, given to every worktree\n",
    );
    t
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn versions() {
        assert_eq!(first_version(">=3.11", true).as_deref(), Some("3.11"));
        assert_eq!(first_version("^20.1.0", false).as_deref(), Some("20"));
        assert_eq!(first_version(">=18 <21", false).as_deref(), Some("18"));
        assert_eq!(first_version("1.83.0", true).as_deref(), Some("1.83"));
        assert_eq!(first_version("3", true).as_deref(), Some("3"));
        assert_eq!(first_version("lts", false), None);
    }

    #[test]
    fn toolchains() {
        assert_eq!(
            toolchain_version("[toolchain]\nchannel = \"1.83.0\"\n").as_deref(),
            Some("1.83")
        );
        assert_eq!(toolchain_version("1.80\n").as_deref(), Some("1.80"));
        assert_eq!(
            toolchain_version("[toolchain]\nchannel = \"stable\"\n"),
            None
        );
        assert_eq!(toolchain_version("nightly-2024-01-01\n"), None);
    }

    #[test]
    fn remotes() {
        let n = |u| normalize_remote(u);
        assert_eq!(
            n("https://github.com/me/app.git").as_deref(),
            Some("github.com/me/app")
        );
        assert_eq!(
            n("git@github.com:me/app.git").as_deref(),
            Some("github.com/me/app")
        );
        assert_eq!(
            n("ssh://git@gitlab.com:22/g/sub/app").as_deref(),
            Some("gitlab.com/g/sub/app")
        );
        assert_eq!(
            n("https://user:s3cret@github.com/me/app/").as_deref(),
            Some("github.com/me/app")
        );
        assert_eq!(n("/srv/git/app.git"), None);
        assert_eq!(n("file:///srv/git/app.git"), None);
        assert_eq!(n("../app"), None);
    }

    #[test]
    fn names() {
        assert_eq!(project_name(Path::new("/x/My App!")), "My-App");
        assert_eq!(project_name(Path::new("/x/my_app.rs")), "my_app.rs");
        assert_eq!(project_name(Path::new("/")), "project");
    }

    #[test]
    fn quoting() {
        assert_eq!(quote(r#"a"b\c"#), r#""a\"b\\c""#);
        assert_eq!(quote("x\u{1}"), "\"x\\u0001\"");
    }
}
