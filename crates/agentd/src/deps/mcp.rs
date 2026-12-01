//! External MCP server packages (`[mcp.<name>] package = "github-mcp@1.4"`,
//! ADR 0009): package names → nixpkgs attributes, version check, store
//! paths realized with GC roots, and the server's executable.
//!
//! A package is `<name>@<version>` or `<name>` (any version). Known names
//! map through [`KNOWN`]; any other name is taken as the nixpkgs attribute
//! itself, as `[deps]` does for packages without a table entry.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use neurox_core::rpc::RpcError;

use super::{attrs, choose, probe_expr, profile, NixBackend, Probe, NIX_FEATURES};
use crate::project::lock::{self, LockedMcp};
use crate::project::manifest::McpServer;

/// A server package agentd knows how to start.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KnownServer {
    /// The name used in project.toml.
    pub package: &'static str,
    /// nixpkgs attribute.
    pub attr: &'static str,
    /// Executable under `bin/`.
    pub bin: &'static str,
    /// Arguments that select the stdio transport.
    pub args: &'static [&'static str],
    /// `(variable, secret)`: also export the secret under the name the
    /// program reads, when the server lists that secret.
    pub env: &'static [(&'static str, &'static str)],
}

/// Kept small on purpose: one row per server whose attribute, binary or
/// arguments differ from the defaults.
pub const KNOWN: &[KnownServer] = &[KnownServer {
    package: "github-mcp",
    attr: "github-mcp-server",
    bin: "github-mcp-server",
    args: &["stdio"],
    env: &[("GITHUB_PERSONAL_ACCESS_TOKEN", "GITHUB_TOKEN")],
}];

pub fn known(package_name: &str) -> Option<&'static KnownServer> {
    KNOWN.iter().find(|k| k.package == package_name)
}

/// `(name, version request)` of `github-mcp@1.4`; `*` when no version.
pub fn split_package(package: &str) -> Result<(&str, &str), String> {
    let (name, request) = match package.split_once('@') {
        Some((n, r)) => (n, r),
        None => (package, "*"),
    };
    let name_ok = name
        .bytes()
        .next()
        .is_some_and(|b| b.is_ascii_lowercase() || b.is_ascii_digit())
        && attrs::is_valid_attr(name);
    if !name_ok {
        return Err(format!(
            "package {package:?}: the name must be lowercase letters, digits, '_' and '-'"
        ));
    }
    if !attrs::is_valid_request(request) || request.is_empty() {
        return Err(format!(
            "package {package:?}: the version must be \"*\" or dotted numbers such as \"1.4\""
        ));
    }
    Ok((name, request))
}

/// The nixpkgs attribute for a package name.
pub fn attr_for(package_name: &str) -> String {
    known(package_name).map_or_else(|| package_name.to_owned(), |k| k.attr.to_owned())
}

/// Arguments for the server's executable.
pub fn args_for(package: &str) -> Vec<String> {
    split_package(package)
        .ok()
        .and_then(|(name, _)| known(name))
        .map(|k| k.args.iter().map(|a| (*a).to_owned()).collect())
        .unwrap_or_default()
}

/// Extra `(variable, secret)` aliases for the server's environment.
pub fn env_aliases(package: &str) -> Vec<(String, String)> {
    split_package(package)
        .ok()
        .and_then(|(name, _)| known(name))
        .map(|k| {
            k.env
                .iter()
                .map(|(v, s)| ((*v).to_owned(), (*s).to_owned()))
                .collect()
        })
        .unwrap_or_default()
}

/// The executable of a realized package: the table's `bin`, else
/// `bin/<attr>`, else the only file in `bin/`.
pub fn find_bin(store_path: &Path, package_name: &str, attr: &str) -> Result<PathBuf, String> {
    let dir = store_path.join("bin");
    if let Some(k) = known(package_name) {
        let p = dir.join(k.bin);
        return if p.is_file() {
            Ok(p)
        } else {
            Err(format!("{} has no bin/{}", store_path.display(), k.bin))
        };
    }
    let by_attr = dir.join(attr);
    if by_attr.is_file() {
        return Ok(by_attr);
    }
    let mut entries: Vec<PathBuf> = std::fs::read_dir(&dir)
        .map_err(|e| format!("{}: {e}", dir.display()))?
        .filter_map(|e| e.ok().map(|e| e.path()))
        .filter(|p| p.is_file())
        .collect();
    entries.sort();
    match entries.len() {
        1 => Ok(entries.remove(0)),
        0 => Err(format!("{} has no executables", dir.display())),
        _ => Err(format!(
            "{} has several executables; cannot tell which one is the MCP server",
            dir.display()
        )),
    }
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::INVALID_PARAMS, message)
}

impl NixBackend {
    async fn probe(&self, attrs_: &[String]) -> Result<BTreeMap<String, Probe>, RpcError> {
        if attrs_.is_empty() {
            return Ok(BTreeMap::new());
        }
        let nixpkgs = self.nixpkgs();
        let mut args: Vec<String> = NIX_FEATURES.iter().map(|s| (*s).to_owned()).collect();
        args.extend(["eval", "--impure", "--json", "--expr"].map(str::to_owned));
        args.push(probe_expr(&nixpkgs, attrs_));
        tracing::info!(nixpkgs = %nixpkgs.display(), attrs = ?attrs_, "evaluating nixpkgs for MCP servers");
        let out = self.runner.run("nix", &args).await?;
        serde_json::from_str(&out)
            .map_err(|e| crate::util::failed(format!("parsing nix eval output: {e}")))
    }

    /// Resolves every server's package (one evaluation), realizes the store
    /// paths with GC roots and finds each executable.
    pub async fn resolve_mcp(
        &self,
        servers: &BTreeMap<String, McpServer>,
    ) -> Result<Vec<LockedMcp>, RpcError> {
        let mut wanted = Vec::new();
        for (name, s) in servers {
            let (pkg, request) =
                split_package(&s.package).map_err(|e| invalid(format!("[mcp.{name}]: {e}")))?;
            wanted.push((name, s, pkg, request, attr_for(pkg)));
        }
        let mut all: Vec<String> = wanted.iter().map(|w| w.4.clone()).collect();
        all.sort();
        all.dedup();
        let probes = self.probe(&all).await?;
        let mut out = Vec::new();
        for (name, s, pkg, request, attr) in wanted {
            let p = choose(pkg, request, std::slice::from_ref(&attr), &probes)
                .map_err(|e| invalid(format!("[mcp.{name}] {}", e.message)))?;
            let mut m = LockedMcp {
                name: name.clone(),
                package: s.package.clone(),
                version: p.version,
                attr: p.attr,
                store_path: p.store_path,
                bin: String::new(),
            };
            let bin = self
                .realize_store_path(&m.store_path)
                .await
                .and_then(|path| {
                    find_bin(&path, pkg, &m.attr)
                        .map_err(|e| crate::util::failed(format!("[mcp.{name}]: {e}")))
                })?;
            m.bin = bin.to_string_lossy().into_owned();
            out.push(m);
        }
        out.sort_by(|a, b| a.name.cmp(&b.name));
        Ok(out)
    }

    /// Makes sure a locked server's store path exists (fetching it by hash)
    /// and is kept by a GC root; returns its executable. The lock entry is
    /// checked again here: it may come from another machine.
    pub async fn realize_mcp(&self, m: &LockedMcp) -> Result<PathBuf, RpcError> {
        lock::validate_bin(&m.store_path, &m.bin).map_err(invalid)?;
        let path = self.realize_store_path(&m.store_path).await?;
        let bin = PathBuf::from(&m.bin);
        if !bin.is_file() {
            return Err(crate::util::failed(format!(
                "[mcp.{}]: {} is missing",
                m.name, m.bin
            )));
        }
        debug_assert!(bin.starts_with(&path));
        Ok(bin)
    }

    async fn realize_store_path(&self, store_path: &str) -> Result<PathBuf, RpcError> {
        let path = PathBuf::from(store_path);
        let file_name = match (path.parent(), path.file_name()) {
            (Some(parent), Some(f)) if parent == self.store_dir => f.to_string_lossy().into_owned(),
            _ => {
                return Err(invalid(format!(
                    "{store_path:?} is not a path in {}",
                    self.store_dir.display()
                )))
            }
        };
        let hash: String = file_name.chars().take_while(|c| *c != '-').collect();
        if hash.is_empty() || !hash.bytes().all(|b| b.is_ascii_alphanumeric()) {
            return Err(invalid(format!("{store_path:?} has no store hash")));
        }
        self.runner
            .run(
                "nix-store",
                &["--realise".to_owned(), store_path.to_owned()],
            )
            .await?;
        if !path.exists() {
            return Err(crate::util::failed(format!(
                "{store_path} is missing after nix-store --realise"
            )));
        }
        let gcroots = self.cfg.gcroots_dir.clone();
        let root = format!("mcp-{hash}");
        let p = path.clone();
        tokio::task::spawn_blocking(move || profile::add_gc_roots(&gcroots, &root, &[p]))
            .await
            .map_err(|e| crate::util::failed(format!("adding GC root: {e}")))?
            .map_err(crate::util::io_failed("adding GC root"))?;
        Ok(path)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn packages_split_into_name_and_request() {
        assert_eq!(split_package("github-mcp@1.4"), Ok(("github-mcp", "1.4")));
        assert_eq!(split_package("mcp-nixos"), Ok(("mcp-nixos", "*")));
        assert_eq!(split_package("x@*"), Ok(("x", "*")));
        for bad in [
            "", "@1", "Git@1", "a b@1", "a@>=1", "a@", "a\"b", "${x}@1", "-a@1",
        ] {
            assert!(split_package(bad).is_err(), "accepted {bad:?}");
        }
    }

    #[test]
    fn known_servers_map_to_attributes_and_arguments() {
        assert_eq!(attr_for("github-mcp"), "github-mcp-server");
        assert_eq!(attr_for("mcp-nixos"), "mcp-nixos");
        assert_eq!(args_for("github-mcp@1.4"), ["stdio"]);
        assert!(args_for("mcp-nixos").is_empty());
        assert_eq!(
            env_aliases("github-mcp@1"),
            [(
                "GITHUB_PERSONAL_ACCESS_TOKEN".to_owned(),
                "GITHUB_TOKEN".to_owned()
            )]
        );
        for k in KNOWN {
            assert!(attrs::is_valid_attr(k.attr));
            assert!(split_package(k.package).is_ok());
        }
    }

    #[test]
    fn executables_are_found() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let pkg = dir.path().join("pkg");
        std::fs::create_dir_all(pkg.join("bin"))?;
        assert!(find_bin(&pkg, "other", "other").is_err());
        std::fs::write(pkg.join("bin/only"), "")?;
        assert_eq!(
            find_bin(&pkg, "other", "other").ok(),
            Some(pkg.join("bin/only"))
        );
        std::fs::write(pkg.join("bin/second"), "")?;
        assert!(find_bin(&pkg, "other", "other").is_err());
        std::fs::write(pkg.join("bin/other"), "")?;
        assert_eq!(
            find_bin(&pkg, "other", "other").ok(),
            Some(pkg.join("bin/other"))
        );
        // Known packages use the table's binary only.
        assert!(find_bin(&pkg, "github-mcp", "github-mcp-server").is_err());
        std::fs::write(pkg.join("bin/github-mcp-server"), "")?;
        assert!(find_bin(&pkg, "github-mcp", "github-mcp-server").is_ok());
        Ok(())
    }
}
