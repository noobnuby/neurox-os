//! `project.toml`: parsing, validation and formatting-preserving edits
//! (docs/spec.md §8, ADR 0008).
//!
//! OWNER: M4 subagent "manifest". The public items below are used by the
//! rest of agentd and must not change without updating the callers.

use std::collections::BTreeMap;
use std::ops::Range;

use toml_edit::{Document, DocumentMut, Item, Key, TableLike, Value};

/// A parse or validation error, with a location when known.
#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
#[error("project.toml{}: {message}", .line.map(|l| format!(":{l}")).unwrap_or_default())]
pub struct ManifestError {
    /// 1-based line, when known.
    pub line: Option<usize>,
    pub message: String,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ProjectSection {
    pub name: String,
    pub repo: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Resources {
    /// e.g. `8G` (systemd MemoryMax syntax).
    pub memory: Option<String>,
    pub cpus: Option<u32>,
    pub gpu: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Budget {
    /// e.g. `5usd`.
    pub default: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Network {
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct McpServer {
    /// e.g. `github-mcp@1.4`.
    pub package: String,
    pub secrets: Vec<String>,
    pub allow: Vec<String>,
    pub ask: Vec<String>,
    pub deny: Vec<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Skills {
    pub include: Vec<String>,
    pub local: Option<String>,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Memory {
    pub file: Option<String>,
}

/// Everything in `project.toml` (spec §8).
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Manifest {
    pub project: ProjectSection,
    /// name → version request (`3.11`, `16`, `*`).
    pub deps: BTreeMap<String, String>,
    /// `(name, command)` in file order.
    pub verify: Vec<(String, String)>,
    pub resources: Resources,
    pub budget: Budget,
    pub network: Network,
    pub mcp: BTreeMap<String, McpServer>,
    pub skills: Skills,
    pub memory: Memory,
}

impl ManifestError {
    fn new(line: Option<usize>, message: impl Into<String>) -> Self {
        Self {
            line,
            message: message.into(),
        }
    }
}

/// Checks a `[deps]` package name: `[a-z0-9][a-z0-9._+-]*`.
pub fn validate_dep_name(name: &str) -> Result<(), String> {
    let mut chars = name.chars();
    let ok = match chars.next() {
        Some(c) if c.is_ascii_lowercase() || c.is_ascii_digit() => chars.all(|c| {
            c.is_ascii_lowercase() || c.is_ascii_digit() || matches!(c, '.' | '_' | '+' | '-')
        }),
        _ => false,
    };
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid package name {name:?}: use lowercase letters, digits and . _ + - \
             (starting with a letter or digit)"
        ))
    }
}

/// Checks a `[deps]` version request: `*` or a version such as `3`, `3.11`,
/// `1.83.0` (digits separated by dots).
pub fn validate_request(request: &str) -> Result<(), String> {
    let ok = request == "*"
        || request
            .split('.')
            .all(|part| !part.is_empty() && part.chars().all(|c| c.is_ascii_digit()));
    if ok {
        Ok(())
    } else {
        Err(format!(
            "invalid version request {request:?}: use \"*\" (any version) or a version \
             like \"3\", \"3.11\" or \"1.83.0\""
        ))
    }
}

/// 1-based line of a byte offset.
fn line_at(text: &str, offset: usize) -> usize {
    let end = offset.min(text.len());
    text.as_bytes()
        .get(..end)
        .map_or(0, |b| b.iter().filter(|&&c| c == b'\n').count())
        + 1
}

struct Ctx<'a> {
    text: &'a str,
}

impl Ctx<'_> {
    fn line(&self, span: Option<Range<usize>>) -> Option<usize> {
        span.map(|s| line_at(self.text, s.start))
    }

    /// Line of a key/value pair: the key if it has a position, else the value.
    fn kv_line(&self, key: &Key, item: &Item) -> Option<usize> {
        self.line(key.span()).or_else(|| self.line(item.span()))
    }
}

fn err(line: Option<usize>, message: impl Into<String>) -> ManifestError {
    ManifestError::new(line, message)
}

/// `(key, item, line)` of a table-like item, in file order.
fn entries<'a>(ctx: &Ctx<'_>, table: &'a dyn TableLike) -> Vec<(&'a str, &'a Item, Option<usize>)> {
    table
        .iter()
        .filter_map(|(k, _)| table.get_key_value(k))
        .map(|(key, item)| (key.get(), item, ctx.kv_line(key, item)))
        .collect()
}

fn section<'a>(
    name: &str,
    item: &'a Item,
    line: Option<usize>,
) -> Result<&'a dyn TableLike, ManifestError> {
    item.as_table_like()
        .ok_or_else(|| err(line, format!("`{name}` must be a table ([{name}])")))
}

fn unknown(path: &str, key: &str, line: Option<usize>) -> ManifestError {
    err(line, format!("unknown key `{key}` in [{path}]"))
}

fn string(path: &str, item: &Item, line: Option<usize>) -> Result<String, ManifestError> {
    item.as_str()
        .map(str::to_owned)
        .ok_or_else(|| err(line, format!("`{path}` must be a string")))
}

fn non_empty_string(path: &str, item: &Item, line: Option<usize>) -> Result<String, ManifestError> {
    let s = string(path, item, line)?;
    if s.trim().is_empty() {
        return Err(err(line, format!("`{path}` must not be empty")));
    }
    Ok(s)
}

fn string_array(
    ctx: &Ctx<'_>,
    path: &str,
    item: &Item,
    line: Option<usize>,
) -> Result<Vec<String>, ManifestError> {
    let array = item
        .as_array()
        .ok_or_else(|| err(line, format!("`{path}` must be an array of strings")))?;
    array
        .iter()
        .map(|v: &Value| {
            v.as_str().map(str::to_owned).ok_or_else(|| {
                err(
                    ctx.line(v.span()).or(line),
                    format!("`{path}` must contain only strings"),
                )
            })
        })
        .collect()
}

/// `allow`/`ask`/`deny` in `[network]`: an array, or the string `"*"`.
fn rule_list(
    ctx: &Ctx<'_>,
    path: &str,
    item: &Item,
    line: Option<usize>,
) -> Result<Vec<String>, ManifestError> {
    match item.as_str() {
        Some("*") => Ok(vec!["*".to_owned()]),
        Some(other) => Err(err(
            line,
            format!("`{path}` must be an array of strings or \"*\", not {other:?}"),
        )),
        None => string_array(ctx, path, item, line),
    }
}

fn is_memory_size(s: &str) -> bool {
    let digits = s.strip_suffix(['K', 'M', 'G', 'T']).unwrap_or(s);
    !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit())
}

fn parse_project(
    ctx: &Ctx<'_>,
    t: &dyn TableLike,
    line: Option<usize>,
) -> Result<ProjectSection, ManifestError> {
    let mut name = None;
    let mut repo = None;
    for (k, item, l) in entries(ctx, t) {
        match k {
            "name" => name = Some(non_empty_string("project.name", item, l)?),
            "repo" => repo = Some(string("project.repo", item, l)?),
            _ => return Err(unknown("project", k, l)),
        }
    }
    let name = name.ok_or_else(|| err(line, "[project] needs `name`"))?;
    Ok(ProjectSection { name, repo })
}

fn parse_deps(ctx: &Ctx<'_>, t: &dyn TableLike) -> Result<BTreeMap<String, String>, ManifestError> {
    let mut deps = BTreeMap::new();
    for (k, item, l) in entries(ctx, t) {
        validate_dep_name(k).map_err(|m| err(l, format!("[deps]: {m}")))?;
        let request = string(&format!("deps.{k}"), item, l)?;
        validate_request(&request).map_err(|m| err(l, format!("[deps] {k}: {m}")))?;
        deps.insert(k.to_owned(), request);
    }
    Ok(deps)
}

fn parse_verify(ctx: &Ctx<'_>, t: &dyn TableLike) -> Result<Vec<(String, String)>, ManifestError> {
    entries(ctx, t)
        .into_iter()
        .map(|(k, item, l)| {
            Ok((
                k.to_owned(),
                non_empty_string(&format!("verify.{k}"), item, l)?,
            ))
        })
        .collect()
}

fn parse_resources(ctx: &Ctx<'_>, t: &dyn TableLike) -> Result<Resources, ManifestError> {
    let mut r = Resources::default();
    for (k, item, l) in entries(ctx, t) {
        match k {
            "memory" => {
                let m = string("resources.memory", item, l)?;
                if !is_memory_size(&m) {
                    return Err(err(
                        l,
                        format!(
                            "`resources.memory` must be a size like \"8G\" \
                             (digits, then optionally K, M, G or T), not {m:?}"
                        ),
                    ));
                }
                r.memory = Some(m);
            }
            "cpus" => {
                let n = item
                    .as_integer()
                    .ok_or_else(|| err(l, "`resources.cpus` must be an integer"))?;
                let cpus = u32::try_from(n)
                    .ok()
                    .filter(|n| (1..=1024).contains(n))
                    .ok_or_else(|| {
                        err(
                            l,
                            format!("`resources.cpus` must be between 1 and 1024, not {n}"),
                        )
                    })?;
                r.cpus = Some(cpus);
            }
            "gpu" => {
                r.gpu = item
                    .as_bool()
                    .ok_or_else(|| err(l, "`resources.gpu` must be true or false"))?;
            }
            _ => return Err(unknown("resources", k, l)),
        }
    }
    Ok(r)
}

fn parse_budget(ctx: &Ctx<'_>, t: &dyn TableLike) -> Result<Budget, ManifestError> {
    let mut b = Budget::default();
    for (k, item, l) in entries(ctx, t) {
        match k {
            "default" => b.default = Some(non_empty_string("budget.default", item, l)?),
            _ => return Err(unknown("budget", k, l)),
        }
    }
    Ok(b)
}

fn parse_network(ctx: &Ctx<'_>, t: &dyn TableLike) -> Result<Network, ManifestError> {
    let mut n = Network::default();
    for (k, item, l) in entries(ctx, t) {
        match k {
            "allow" => n.allow = rule_list(ctx, "network.allow", item, l)?,
            "ask" => n.ask = rule_list(ctx, "network.ask", item, l)?,
            "deny" => n.deny = rule_list(ctx, "network.deny", item, l)?,
            _ => return Err(unknown("network", k, l)),
        }
    }
    Ok(n)
}

fn parse_mcp(
    ctx: &Ctx<'_>,
    t: &dyn TableLike,
) -> Result<BTreeMap<String, McpServer>, ManifestError> {
    let mut servers = BTreeMap::new();
    for (name, item, line) in entries(ctx, t) {
        let path = format!("mcp.{name}");
        let st = section(&path, item, line)?;
        let line = ctx.line(item.span()).or(line);
        let mut package = None;
        let mut s = McpServer::default();
        for (k, item, l) in entries(ctx, st) {
            let key_path = format!("{path}.{k}");
            match k {
                "package" => package = Some(non_empty_string(&key_path, item, l)?),
                "secrets" => s.secrets = string_array(ctx, &key_path, item, l)?,
                "allow" => s.allow = string_array(ctx, &key_path, item, l)?,
                "ask" => s.ask = string_array(ctx, &key_path, item, l)?,
                "deny" => s.deny = string_array(ctx, &key_path, item, l)?,
                _ => return Err(unknown(&path, k, l)),
            }
        }
        s.package = package.ok_or_else(|| err(line, format!("[{path}] needs `package`")))?;
        servers.insert(name.to_owned(), s);
    }
    Ok(servers)
}

fn parse_skills(ctx: &Ctx<'_>, t: &dyn TableLike) -> Result<Skills, ManifestError> {
    let mut s = Skills::default();
    for (k, item, l) in entries(ctx, t) {
        match k {
            "include" => s.include = string_array(ctx, "skills.include", item, l)?,
            "local" => s.local = Some(non_empty_string("skills.local", item, l)?),
            _ => return Err(unknown("skills", k, l)),
        }
    }
    Ok(s)
}

fn parse_memory(ctx: &Ctx<'_>, t: &dyn TableLike) -> Result<Memory, ManifestError> {
    let mut m = Memory::default();
    for (k, item, l) in entries(ctx, t) {
        match k {
            "file" => m.file = Some(non_empty_string("memory.file", item, l)?),
            _ => return Err(unknown("memory", k, l)),
        }
    }
    Ok(m)
}

fn syntax_error(text: &str, e: &toml_edit::TomlError) -> ManifestError {
    ManifestError::new(
        e.span().map(|s| line_at(text, s.start)),
        format!("invalid TOML: {}", e.message().trim()),
    )
}

/// Parses and validates; unknown keys are errors.
pub fn parse(text: &str) -> Result<Manifest, ManifestError> {
    let doc = Document::parse(text).map_err(|e| syntax_error(text, &e))?;
    let ctx = Ctx { text };
    let mut m = Manifest::default();
    let mut project = None;
    for (k, item, l) in entries(&ctx, doc.as_table()) {
        // A section's line is its `[header]` when it has one.
        let l = if item.is_table() {
            ctx.line(item.span()).or(l)
        } else {
            l
        };
        let t = section(k, item, l)?;
        match k {
            "project" => project = Some(parse_project(&ctx, t, l)?),
            "deps" => m.deps = parse_deps(&ctx, t)?,
            "verify" => m.verify = parse_verify(&ctx, t)?,
            "resources" => m.resources = parse_resources(&ctx, t)?,
            "budget" => m.budget = parse_budget(&ctx, t)?,
            "network" => m.network = parse_network(&ctx, t)?,
            "mcp" => m.mcp = parse_mcp(&ctx, t)?,
            "skills" => m.skills = parse_skills(&ctx, t)?,
            "memory" => m.memory = parse_memory(&ctx, t)?,
            _ => {
                return Err(err(
                    l,
                    format!(
                        "unknown section [{k}] (expected project, deps, verify, resources, \
                         budget, network, mcp, skills or memory)"
                    ),
                ))
            }
        }
    }
    m.project = project.ok_or_else(|| err(None, "missing [project] section"))?;
    Ok(m)
}

fn edit_doc(text: &str) -> Result<DocumentMut, ManifestError> {
    text.parse::<DocumentMut>()
        .map_err(|e| syntax_error(text, &e))
}

/// Adds or replaces `[deps] name = "version"`, keeping the rest of the text
/// (comments, order, formatting) as it was. Creates `[deps]` if missing.
pub fn add_dep(text: &str, name: &str, version: &str) -> Result<String, ManifestError> {
    validate_dep_name(name).map_err(|m| err(None, m))?;
    validate_request(version).map_err(|m| err(None, m))?;
    let mut doc = edit_doc(text)?;
    let root = doc.as_table_mut();
    if !root.contains_key("deps") {
        let mut table = toml_edit::Table::new();
        if !text.trim().is_empty() {
            table.decor_mut().set_prefix("\n");
        }
        root.insert("deps", Item::Table(table));
    }
    let deps = root
        .get_mut("deps")
        .and_then(Item::as_table_like_mut)
        .ok_or_else(|| err(None, "`deps` must be a table ([deps])"))?;
    match deps.get_mut(name) {
        Some(Item::Value(old)) => {
            // Keep the spacing and any trailing comment.
            let decor = old.decor().clone();
            let mut new = Value::from(version);
            *new.decor_mut() = decor;
            *old = new;
        }
        _ => {
            deps.insert(name, toml_edit::value(version));
        }
    }
    Ok(doc.to_string())
}

/// Removes `[deps] name`; error if it is not there.
pub fn remove_dep(text: &str, name: &str) -> Result<String, ManifestError> {
    let mut doc = edit_doc(text)?;
    let removed = doc
        .as_table_mut()
        .get_mut("deps")
        .and_then(Item::as_table_like_mut)
        .and_then(|deps| deps.remove(name));
    if removed.is_none() {
        return Err(err(None, format!("`{name}` is not in [deps]")));
    }
    Ok(doc.to_string())
}
