//! Dependency backend: Nix (ADR 0008). `resolve` turns `[deps]` into a
//! lock; `realize` builds a profile from a lock without evaluating nixpkgs.
//!
//! OWNER: M4 subagent "nix". The public items below are used by the rest of
//! agentd and must not change without updating the callers.
//!
//! All external commands (`nix`, `nix-store`) go through a [`Runner`], so
//! tests can fake them without Nix installed.

pub mod attrs;
pub mod mcp;
pub mod profile;

use std::collections::BTreeMap;
use std::future::Future;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path, PathBuf};
use std::pin::Pin;
use std::sync::Arc;

use neurox_core::api::{error_code, LockedPackage};
use neurox_core::rpc::RpcError;
use serde::Deserialize;
use sha2::{Digest, Sha256};

use crate::config::Config;
use crate::project::lock::{self, Lock};

/// Output of a command: stdout on success, an error carrying stderr
/// otherwise.
pub type RunFuture = Pin<Box<dyn Future<Output = Result<String, RpcError>> + Send + 'static>>;

/// Runs an external program. [`SystemRunner`] in agentd; a fake in tests.
pub trait Runner: Send + Sync {
    fn run(&self, program: &str, args: &[String]) -> RunFuture;
}

/// Runs the real program from agentd's `PATH`.
#[derive(Debug, Clone, Copy, Default)]
pub struct SystemRunner;

impl Runner for SystemRunner {
    fn run(&self, program: &str, args: &[String]) -> RunFuture {
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args);
        let what = program.to_owned();
        Box::pin(async move { crate::util::run(cmd, &what).await })
    }
}

/// `nix` needs this on systems that do not enable it globally.
const NIX_FEATURES: [&str; 2] = ["--extra-experimental-features", "nix-command"];

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::INVALID_PARAMS, message)
}

/// Escapes `s` for a double-quoted Nix string.
pub fn nix_string(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 2);
    out.push('"');
    for c in s.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '$' => out.push_str("\\$"),
            '\n' => out.push_str("\\n"),
            '\r' => out.push_str("\\r"),
            '\t' => out.push_str("\\t"),
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

/// The expression that probes every attribute in one evaluation of
/// nixpkgs. Each result is `{ status = "ok"; version; out; }` (not `outPath`: Nix serializes any attribute set with an `outPath` to that string),
/// `{ status = "missing"; }` or `{ status = "error"; }` (throws, such as
/// broken or unfree packages and removed aliases, or not a package).
///
/// Attributes must be [`attrs::is_valid_attr`]; others are skipped.
pub fn probe_expr(nixpkgs: &Path, attrs_: &[String]) -> String {
    let list: Vec<String> = attrs_
        .iter()
        .filter(|a| attrs::is_valid_attr(a))
        .map(|a| nix_string(a))
        .collect();
    format!(
        r#"let
  pkgs = import {path} {{ config = {{ }}; overlays = [ ]; }};
  probe = a:
    if !(builtins.hasAttr a pkgs) then {{ status = "missing"; }}
    else
      let
        r = builtins.tryEval (
          let p = pkgs.${{a}}; in
          if builtins.isAttrs p && p ? outPath then
            let
              v = {{
                version = if p ? version then toString p.version else "";
                out = builtins.unsafeDiscardStringContext (toString p.outPath);
              }};
            in builtins.deepSeq v v
          else null);
      in
      if r.success && r.value != null then {{ status = "ok"; inherit (r.value) version out; }}
      else {{ status = "error"; }};
in builtins.listToAttrs (map (a: {{ name = a; value = probe a; }}) [ {list} ])"#,
        path = nix_string(&nixpkgs.to_string_lossy()),
        list = list.join(" "),
    )
}

/// One attribute's result from [`probe_expr`].
#[derive(Debug, Clone, PartialEq, Eq, Deserialize)]
#[serde(tag = "status", rename_all = "lowercase")]
pub enum Probe {
    Ok {
        version: String,
        #[serde(rename = "out")]
        out_path: String,
    },
    Missing,
    Error,
}

/// Picks the first candidate that exists and satisfies the request.
pub fn choose(
    name: &str,
    request: &str,
    candidates: &[String],
    probes: &BTreeMap<String, Probe>,
) -> Result<LockedPackage, RpcError> {
    let mut tried = Vec::new();
    for attr in candidates {
        match probes.get(attr) {
            Some(Probe::Ok { version, out_path }) => {
                if attrs::version_matches(request, version) {
                    return Ok(LockedPackage {
                        name: name.to_owned(),
                        request: request.to_owned(),
                        version: version.clone(),
                        attr: attr.clone(),
                        store_path: out_path.clone(),
                    });
                }
                tried.push(format!("{attr} is {version}"));
            }
            Some(Probe::Missing) | None => tried.push(format!("{attr} does not exist")),
            Some(Probe::Error) => tried.push(format!("{attr} failed to evaluate")),
        }
    }
    Err(invalid(format!(
        "{name} = \"{request}\": nixpkgs has no matching package ({})",
        tried.join("; ")
    )))
}

/// SHA-256 (hex) of `bytes`.
fn sha256_hex(bytes: &[u8]) -> String {
    Sha256::digest(bytes)
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// Identifier of a project (repository path) for its generations
/// directory: the first 16 hex characters of SHA-256 of the path.
pub fn project_id(project: &Path) -> String {
    let mut hex = sha256_hex(project.as_os_str().as_bytes());
    hex.truncate(16);
    hex
}

/// The profile hash of a lock, as [`lock::profile_hash`] defines it
/// (SHA-256 of the sorted store paths, one per line). Falls back to the
/// same computation here while `lock::profile_hash` is not available, and
/// refuses anything that is not a plain hex name (it becomes a path).
pub fn profile_hash(l: &Lock) -> Result<String, RpcError> {
    let mut hash = lock::profile_hash(l);
    if hash.is_empty() {
        let mut paths: Vec<&str> = l.packages.iter().map(|p| p.store_path.as_str()).collect();
        paths.sort_unstable();
        let text: String = paths.iter().map(|p| format!("{p}\n")).collect();
        hash = sha256_hex(text.as_bytes());
    }
    if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(crate::util::failed(format!("bad profile hash {hash:?}")));
    }
    Ok(hash)
}

pub struct NixBackend {
    cfg: Config,
    runner: Arc<dyn Runner>,
    store_dir: PathBuf,
}

impl NixBackend {
    pub fn new(cfg: &Config) -> Self {
        Self::with_runner(cfg, Arc::new(SystemRunner))
    }

    /// For tests: a fake [`Runner`].
    pub fn with_runner(cfg: &Config, runner: Arc<dyn Runner>) -> Self {
        Self {
            cfg: cfg.clone(),
            runner,
            store_dir: PathBuf::from("/nix/store"),
        }
    }

    /// For tests: where store paths may live (default `/nix/store`).
    #[must_use]
    pub fn with_store_dir(mut self, dir: impl Into<PathBuf>) -> Self {
        self.store_dir = dir.into();
        self
    }

    fn nixpkgs(&self) -> PathBuf {
        std::fs::canonicalize(&self.cfg.nixpkgs).unwrap_or_else(|_| self.cfg.nixpkgs.clone())
    }

    /// `nixpkgs/<narHash>` of the configured nixpkgs.
    async fn source(&self, nixpkgs: &Path) -> Result<String, RpcError> {
        let path = nixpkgs.to_string_lossy().into_owned();
        let out = if nixpkgs.parent() == Some(self.store_dir.as_path()) {
            let args = ["--query", "--hash", path.as_str()].map(str::to_owned);
            self.runner.run("nix-store", &args).await?
        } else {
            let mut args: Vec<String> = NIX_FEATURES.iter().map(|s| (*s).to_owned()).collect();
            args.extend(["hash", "path", path.as_str()].map(str::to_owned));
            self.runner.run("nix", &args).await?
        };
        let hash = out.trim();
        if hash.is_empty() || hash.contains(char::is_whitespace) {
            return Err(crate::util::failed(format!(
                "unexpected hash of {path}: {hash:?}"
            )));
        }
        Ok(format!("nixpkgs/{hash}"))
    }

    /// Evaluates nixpkgs once for all dependencies and returns the lock.
    pub async fn resolve(&self, deps: &BTreeMap<String, String>) -> Result<Lock, RpcError> {
        let mut wanted: Vec<(&String, &String, Vec<String>)> = Vec::new();
        for (name, request) in deps {
            if !attrs::is_valid_request(request) {
                return Err(invalid(format!(
                    "{name} = \"{request}\": a version is \"*\" or dotted numbers such as \"3.11\""
                )));
            }
            let cands = attrs::candidates(name, request);
            if cands.is_empty() {
                return Err(invalid(format!(
                    "{name}: not a valid package name (letters, digits, '_' and '-')"
                )));
            }
            wanted.push((name, request, cands));
        }
        let nixpkgs = self.nixpkgs();
        let source = self.source(&nixpkgs).await?;
        let mut all: Vec<String> = wanted.iter().flat_map(|w| w.2.clone()).collect();
        all.sort();
        all.dedup();
        let probes: BTreeMap<String, Probe> = if all.is_empty() {
            BTreeMap::new()
        } else {
            let mut args: Vec<String> = NIX_FEATURES.iter().map(|s| (*s).to_owned()).collect();
            args.extend(["eval", "--impure", "--json", "--expr"].map(str::to_owned));
            args.push(probe_expr(&nixpkgs, &all));
            tracing::info!(nixpkgs = %nixpkgs.display(), attrs = ?all, "evaluating nixpkgs");
            let out = self.runner.run("nix", &args).await?;
            serde_json::from_str(&out)
                .map_err(|e| crate::util::failed(format!("parsing nix eval output: {e}")))?
        };
        let mut packages = wanted
            .iter()
            .map(|(name, request, cands)| choose(name, request, cands, &probes))
            .collect::<Result<Vec<_>, _>>()?;
        packages.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(Lock {
            version: lock::LOCK_VERSION,
            backend: "nix".to_owned(),
            source,
            packages,
            mcp: Vec::new(),
        })
    }

    /// A lock's store path, if it is a direct child of the store (the lock
    /// comes from the agent's checkout, so it is not trusted).
    fn store_path(&self, p: &LockedPackage) -> Result<PathBuf, RpcError> {
        let path = PathBuf::from(&p.store_path);
        let ok = path.parent() == Some(self.store_dir.as_path())
            && matches!(path.components().next_back(), Some(Component::Normal(_)));
        if ok {
            Ok(path)
        } else {
            Err(invalid(format!(
                "project.lock: {}: {:?} is not a path in {}",
                p.name,
                p.store_path,
                self.store_dir.display()
            )))
        }
    }

    /// Makes sure every store path exists (`nix-store --realise`, fetching
    /// by hash), builds the profile directory and its GC roots, and returns
    /// the profile directory. Idempotent.
    pub async fn realize(&self, l: &Lock) -> Result<PathBuf, RpcError> {
        if l.backend != "nix" {
            return Err(invalid(format!(
                "project.lock: backend {:?} is not supported (expected \"nix\")",
                l.backend
            )));
        }
        let hash = profile_hash(l)?;
        let paths = l
            .packages
            .iter()
            .map(|p| self.store_path(p))
            .collect::<Result<Vec<_>, _>>()?;
        if !paths.is_empty() {
            let mut args = vec!["--realise".to_owned()];
            args.extend(paths.iter().map(|p| p.to_string_lossy().into_owned()));
            tracing::info!(profile = %hash, count = paths.len(), "realising store paths");
            self.runner.run("nix-store", &args).await?;
        }
        if let Some(missing) = paths.iter().find(|p| !p.exists()) {
            return Err(crate::util::failed(format!(
                "{} is missing after nix-store --realise",
                missing.display()
            )));
        }
        let gcroots = self.cfg.gcroots_dir.clone();
        let profiles = self.cfg.profiles_dir();
        let h = hash.clone();
        let (dir, clashes) = tokio::task::spawn_blocking(move || {
            profile::add_gc_roots(&gcroots, &h, &paths)?;
            profile::ensure_profile(&profiles, &h, &paths)
        })
        .await
        .map_err(|e| crate::util::failed(format!("building profile: {e}")))?
        .map_err(crate::util::io_failed("building profile"))?;
        for clash in clashes {
            tracing::warn!(profile = %hash, "{clash}");
        }
        Ok(dir)
    }

    fn project_dir(&self, project: &Path) -> PathBuf {
        self.cfg
            .profiles_dir()
            .join("projects")
            .join(project_id(project))
    }

    /// Makes `profile` the current generation of `project` (atomic).
    pub fn switch(&self, project: &Path, profile: &Path) -> Result<(), RpcError> {
        let dir = self.project_dir(project);
        let generation =
            profile::switch(&dir, profile).map_err(crate::util::io_failed("switching profile"))?;
        tracing::info!(
            project = %project.display(),
            profile = %profile.display(),
            generation,
            "profile switched"
        );
        Ok(())
    }

    /// Points `project` back at its previous generation; returns it.
    pub fn rollback(&self, project: &Path) -> Result<PathBuf, RpcError> {
        let dir = self.project_dir(project);
        match profile::rollback(&dir).map_err(crate::util::io_failed("rolling back profile"))? {
            Some(p) => {
                tracing::info!(project = %project.display(), profile = %p.display(), "profile rolled back");
                Ok(p)
            }
            None => Err(RpcError::new(
                error_code::NOT_FOUND,
                format!("{}: no previous profile generation", project.display()),
            )),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn nix_string_escapes() {
        assert_eq!(nix_string("/nix/store/x"), "\"/nix/store/x\"");
        assert_eq!(nix_string("a\"b"), "\"a\\\"b\"");
        assert_eq!(nix_string("${x}"), "\"\\${x}\"");
        assert_eq!(nix_string("a\\b"), "\"a\\\\b\"");
    }

    #[test]
    fn probe_expr_quotes_and_filters() {
        let e = probe_expr(
            Path::new("/p\"; abort \"x"),
            &["python311".to_owned(), "bad\"attr".to_owned()],
        );
        assert!(e.contains("import \"/p\\\"; abort \\\"x\""));
        assert!(e.contains("[ \"python311\" ]"));
        assert!(!e.contains("bad"));
    }

    #[test]
    fn probe_json() -> Result<(), serde_json::Error> {
        let m: BTreeMap<String, Probe> = serde_json::from_str(
            r#"{"a":{"status":"ok","version":"1.2","out":"/nix/store/x-a"},
                "b":{"status":"missing"},"c":{"status":"error"}}"#,
        )?;
        assert_eq!(
            m["a"],
            Probe::Ok {
                version: "1.2".into(),
                out_path: "/nix/store/x-a".into()
            }
        );
        assert_eq!(m["b"], Probe::Missing);
        assert_eq!(m["c"], Probe::Error);
        Ok(())
    }

    #[test]
    fn project_ids() {
        let a = project_id(Path::new("/home/u/repo"));
        assert_eq!(a.len(), 16);
        assert!(a.bytes().all(|b| b.is_ascii_hexdigit()));
        assert_eq!(a, project_id(Path::new("/home/u/repo")));
        assert_ne!(a, project_id(Path::new("/home/u/repo2")));
    }

    #[test]
    fn sha256_known_value() {
        assert_eq!(
            sha256_hex(b"abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
