//! `project.lock` (ADR 0008).
//!
//! OWNER: M4 subagent "manifest". The public items below are used by the
//! rest of agentd and must not change without updating the callers.

use std::collections::{BTreeMap, BTreeSet};
use std::fmt::Write as _;

use neurox_core::api::LockedPackage;
use serde::Deserialize;
use sha2::{Digest, Sha256};

pub const LOCK_VERSION: u32 = 1;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Lock {
    pub version: u32,
    /// `nix`.
    pub backend: String,
    /// Identity of the package source, e.g. `nixpkgs/<narHash>`.
    pub source: String,
    /// Sorted by name.
    pub packages: Vec<LockedPackage>,
    /// External MCP servers (`[[mcp]]`, ADR 0009), sorted by server name.
    /// Not part of the profile hash: they are not in the agent's profile.
    pub mcp: Vec<LockedMcp>,
}

/// One `[mcp.<name>]` server's package, pinned (ADR 0009).
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct LockedMcp {
    /// The server's name in project.toml (`github`).
    pub name: String,
    /// As written in project.toml (`github-mcp@1.4`).
    pub package: String,
    /// The exact version.
    pub version: String,
    /// The nixpkgs attribute.
    pub attr: String,
    pub store_path: String,
    /// The executable, inside `store_path`.
    pub bin: String,
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawLock {
    version: u32,
    backend: String,
    source: String,
    #[serde(default)]
    package: Vec<RawPackage>,
    #[serde(default)]
    mcp: Vec<LockedMcp>,
}

/// Checks that `bin` is a file path strictly inside `store_path`
/// (`<store_path>/<relative path>` without `.`/`..` components).
pub fn validate_bin(store_path: &str, bin: &str) -> Result<(), String> {
    let rest = bin
        .strip_prefix(store_path)
        .and_then(|r| r.strip_prefix('/'))
        .ok_or_else(|| format!("bin {bin:?} is not inside {store_path:?}"))?;
    if rest.is_empty()
        || rest
            .split('/')
            .any(|c| c.is_empty() || c == "." || c == "..")
    {
        return Err(format!(
            "bin {bin:?} is not a plain path inside the store path"
        ));
    }
    Ok(())
}

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct RawPackage {
    name: String,
    request: String,
    version: String,
    attr: String,
    store_path: String,
}

const STORE_DIR: &str = "/nix/store/";
const NIX_BASE32: &str = "0123456789abcdfghijklmnpqrsvwxyz";

/// Checks `/nix/store/<32 nix-base32 chars>-<name>` (a top-level store path).
pub fn validate_store_path(path: &str) -> Result<(), String> {
    let bad = || format!("invalid store path {path:?}: expected /nix/store/<hash>-<name>");
    let rest = path.strip_prefix(STORE_DIR).ok_or_else(bad)?;
    let (hash, name) = rest.split_once('-').ok_or_else(bad)?;
    if hash.len() != 32 || !hash.chars().all(|c| NIX_BASE32.contains(c)) {
        return Err(format!(
            "invalid store path {path:?}: the hash must be 32 nix-base32 characters"
        ));
    }
    if name.is_empty() || name.contains('/') {
        return Err(bad());
    }
    Ok(())
}

pub fn parse(text: &str) -> Result<Lock, String> {
    let raw: RawLock = toml::from_str(text).map_err(|e| e.to_string())?;
    if raw.version != LOCK_VERSION {
        return Err(format!(
            "unsupported lock version {} (this agentd reads version {LOCK_VERSION})",
            raw.version
        ));
    }
    if raw.backend.is_empty() {
        return Err("`backend` must not be empty".to_owned());
    }
    let mut seen = BTreeSet::new();
    let mut packages = Vec::with_capacity(raw.package.len());
    for p in raw.package {
        if p.name.is_empty() {
            return Err("a [[package]] has an empty name".to_owned());
        }
        if !seen.insert(p.name.clone()) {
            return Err(format!("package {:?} is locked twice", p.name));
        }
        validate_store_path(&p.store_path).map_err(|e| format!("package {:?}: {e}", p.name))?;
        packages.push(LockedPackage {
            name: p.name,
            request: p.request,
            version: p.version,
            attr: p.attr,
            store_path: p.store_path,
        });
    }
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    let mut seen = BTreeSet::new();
    let mut mcp = raw.mcp;
    for m in &mcp {
        if m.name.is_empty() {
            return Err("an [[mcp]] has an empty name".to_owned());
        }
        if !seen.insert(m.name.clone()) {
            return Err(format!("mcp server {:?} is locked twice", m.name));
        }
        validate_store_path(&m.store_path).map_err(|e| format!("mcp {:?}: {e}", m.name))?;
        validate_bin(&m.store_path, &m.bin).map_err(|e| format!("mcp {:?}: {e}", m.name))?;
    }
    mcp.sort_by(|a, b| a.name.cmp(&b.name));
    Ok(Lock {
        version: raw.version,
        backend: raw.backend,
        source: raw.source,
        packages,
        mcp,
    })
}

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
            c if c.is_control() => {
                let _ = write!(out, "\\u{:04X}", u32::from(c));
            }
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// Stable text: the same lock always renders to the same bytes.
pub fn render(lock: &Lock) -> String {
    let mut packages: Vec<&LockedPackage> = lock.packages.iter().collect();
    packages.sort_by(|a, b| a.name.cmp(&b.name));
    let mut out = String::new();
    let _ = writeln!(out, "version = {}", lock.version);
    let _ = writeln!(out, "backend = {}", quote(&lock.backend));
    let _ = writeln!(out, "source = {}", quote(&lock.source));
    for p in packages {
        out.push_str("\n[[package]]\n");
        let _ = writeln!(out, "name = {}", quote(&p.name));
        let _ = writeln!(out, "request = {}", quote(&p.request));
        let _ = writeln!(out, "version = {}", quote(&p.version));
        let _ = writeln!(out, "attr = {}", quote(&p.attr));
        let _ = writeln!(out, "store_path = {}", quote(&p.store_path));
    }
    // Locks without servers render exactly as before `[[mcp]]` existed.
    let mut servers: Vec<&LockedMcp> = lock.mcp.iter().collect();
    servers.sort_by(|a, b| a.name.cmp(&b.name));
    for m in servers {
        out.push_str("\n[[mcp]]\n");
        let _ = writeln!(out, "name = {}", quote(&m.name));
        let _ = writeln!(out, "package = {}", quote(&m.package));
        let _ = writeln!(out, "version = {}", quote(&m.version));
        let _ = writeln!(out, "attr = {}", quote(&m.attr));
        let _ = writeln!(out, "store_path = {}", quote(&m.store_path));
        let _ = writeln!(out, "bin = {}", quote(&m.bin));
    }
    out
}

/// The locked entry for server `name` if it pins exactly `package`.
pub fn mcp_entry<'a>(lock: &'a Lock, name: &str, package: &str) -> Option<&'a LockedMcp> {
    lock.mcp
        .iter()
        .find(|m| m.name == name && m.package == package)
}

/// SHA-256 (hex) of the sorted store paths, one per line.
pub fn profile_hash(lock: &Lock) -> String {
    let mut paths: Vec<&str> = lock
        .packages
        .iter()
        .map(|p| p.store_path.as_str())
        .collect();
    paths.sort_unstable();
    let mut hasher = Sha256::new();
    for p in paths {
        hasher.update(p.as_bytes());
        hasher.update(b"\n");
    }
    hasher
        .finalize()
        .iter()
        .fold(String::with_capacity(64), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// Whether every `[deps]` entry is locked with the same request and the
/// lock has nothing else.
pub fn covers(lock: &Lock, deps: &BTreeMap<String, String>) -> bool {
    let locked: BTreeMap<&str, &str> = lock
        .packages
        .iter()
        .map(|p| (p.name.as_str(), p.request.as_str()))
        .collect();
    locked.len() == lock.packages.len()
        && locked.len() == deps.len()
        && deps
            .iter()
            .all(|(name, request)| locked.get(name.as_str()) == Some(&request.as_str()))
}
