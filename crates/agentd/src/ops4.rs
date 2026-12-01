//! M4 operations on [`Daemon`]: project.toml, dependencies and profiles
//! (docs/spec.md §8, ADR 0008).

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use neurox_core::api::{error_code, DepInfo, LockInfo, ProjectInitResult};
use neurox_core::rpc::RpcError;

use crate::daemon::{api_err, Daemon};
use crate::db::WtRecord;
use crate::project::{self, lock, manifest};
use crate::util;

fn manifest_err(e: manifest::ManifestError) -> RpcError {
    api_err(RpcError::INVALID_PARAMS, e.to_string())
}

impl Daemon {
    pub(crate) async fn repo_root(&self, repo: &Path) -> Result<PathBuf, RpcError> {
        Ok(self
            .git
            .out(repo, &["rev-parse", "--show-toplevel"])
            .await?
            .into())
    }

    /// Writes a file in the user's repository as the user (so it keeps
    /// their ownership), atomically.
    pub(crate) async fn write_as_user(&self, path: &Path, text: &str) -> Result<(), RpcError> {
        let tmp = path.with_extension("neurox-tmp");
        let dir = path.parent().unwrap_or(Path::new("/"));
        // Absolute: the agentd service PATH has coreutils but no shell.
        let mut cmd = tokio::process::Command::new("/bin/sh");
        cmd.arg("-c")
            .arg(r#"cat > "$1" && mv -f "$1" "$2""#)
            .arg("sh")
            .arg(&tmp)
            .arg(path)
            .current_dir(dir)
            .uid(self.human.uid)
            .gid(self.human.gid)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::piped())
            .kill_on_drop(true);
        let mut child = cmd.spawn().map_err(util::io_failed("writing file"))?;
        if let Some(mut stdin) = child.stdin.take() {
            use tokio::io::AsyncWriteExt;
            stdin
                .write_all(text.as_bytes())
                .await
                .map_err(util::io_failed("writing file"))?;
        }
        let out = child
            .wait_with_output()
            .await
            .map_err(util::io_failed("writing file"))?;
        if !out.status.success() {
            return Err(util::failed(format!(
                "writing {}: {}",
                path.display(),
                String::from_utf8_lossy(&out.stderr).trim()
            )));
        }
        Ok(())
    }

    pub(crate) fn read_manifest_text(dir: &Path) -> Result<String, RpcError> {
        let path = dir.join(project::MANIFEST);
        std::fs::read_to_string(&path).map_err(|e| {
            if e.kind() == std::io::ErrorKind::NotFound {
                api_err(
                    error_code::NOT_FOUND,
                    format!(
                        "no {} in {}; create one with `neurox project init`",
                        project::MANIFEST,
                        dir.display()
                    ),
                )
            } else {
                util::failed(format!("{}: {e}", path.display()))
            }
        })
    }

    pub(crate) fn read_lock(dir: &Path) -> Result<Option<lock::Lock>, RpcError> {
        match std::fs::read_to_string(dir.join(project::LOCKFILE)) {
            Ok(text) => lock::parse(&text)
                .map(Some)
                .map_err(|e| api_err(RpcError::INVALID_PARAMS, format!("project.lock: {e}"))),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(util::failed(format!("project.lock: {e}"))),
        }
    }

    fn dep_infos(deps: &BTreeMap<String, String>, lock: Option<&lock::Lock>) -> Vec<DepInfo> {
        deps.iter()
            .map(|(name, request)| DepInfo {
                name: name.clone(),
                request: request.clone(),
                locked: lock.and_then(|l| {
                    l.packages
                        .iter()
                        .find(|p| &p.name == name && &p.request == request)
                        .cloned()
                }),
            })
            .collect()
    }

    // ------------------------------------------------------------ commands

    pub async fn project_init(
        &self,
        repo: &Path,
        write: bool,
    ) -> Result<ProjectInitResult, RpcError> {
        let root = self.repo_root(repo).await?;
        let path = root.join(project::MANIFEST);
        let draft = project::init::draft(&root);
        manifest::parse(&draft.text)
            .map_err(|e| util::failed(format!("generated draft is invalid: {e}")))?;
        if write {
            if path.exists() {
                return Err(api_err(
                    error_code::ALREADY_EXISTS,
                    format!("{} already exists", path.display()),
                ));
            }
            self.write_as_user(&path, &draft.text).await?;
        }
        Ok(ProjectInitResult {
            path,
            content: draft.text,
            detected: draft.detected,
            written: write,
        })
    }

    pub async fn deps_list(&self, repo: &Path) -> Result<Vec<DepInfo>, RpcError> {
        let root = self.repo_root(repo).await?;
        let m = manifest::parse(&Self::read_manifest_text(&root)?).map_err(manifest_err)?;
        let lock = Self::read_lock(&root)?;
        Ok(Self::dep_infos(&m.deps, lock.as_ref()))
    }

    pub async fn deps_add(
        &self,
        repo: &Path,
        name: &str,
        version: Option<&str>,
    ) -> Result<Vec<DepInfo>, RpcError> {
        let root = self.repo_root(repo).await?;
        let text = Self::read_manifest_text(&root)?;
        let edited =
            manifest::add_dep(&text, name, version.unwrap_or("*")).map_err(manifest_err)?;
        manifest::parse(&edited).map_err(manifest_err)?;
        self.write_as_user(&root.join(project::MANIFEST), &edited)
            .await?;
        self.deps_list(&root).await
    }

    pub async fn deps_rm(&self, repo: &Path, name: &str) -> Result<Vec<DepInfo>, RpcError> {
        let root = self.repo_root(repo).await?;
        let text = Self::read_manifest_text(&root)?;
        let edited = manifest::remove_dep(&text, name).map_err(manifest_err)?;
        self.write_as_user(&root.join(project::MANIFEST), &edited)
            .await?;
        self.deps_list(&root).await
    }

    pub(crate) fn lock_info(path: PathBuf, l: &lock::Lock) -> LockInfo {
        LockInfo {
            path,
            backend: l.backend.clone(),
            source: l.source.clone(),
            packages: l.packages.clone(),
            profile_hash: lock::profile_hash(l),
        }
    }

    /// `project deps lock`: resolve `[deps]` and write project.lock.
    pub async fn deps_lock(&self, repo: &Path) -> Result<LockInfo, RpcError> {
        let root = self.repo_root(repo).await?;
        let m = manifest::parse(&Self::read_manifest_text(&root)?).map_err(manifest_err)?;
        // `[deps]` and `[mcp.*]` (ADR 0009); the human's command approves
        // the servers it locks.
        let l = self.lock_project(&root, &m).await?;
        let path = root.join(project::LOCKFILE);
        self.write_as_user(&path, &lock::render(&l)).await?;
        self.approve_locked_servers(&root, &m, &l)?;
        Ok(Self::lock_info(path, &l))
    }

    // ------------------------------------------------------- worktree side

    /// `project.toml` at the worktree's base commit in the main repository:
    /// the copy the agent cannot edit (ADR 0008 "Trusted copy").
    pub(crate) async fn trusted_manifest(
        &self,
        rec: &WtRecord,
    ) -> Result<Option<manifest::Manifest>, RpcError> {
        self.manifest_at(&rec.info.repo, &rec.info.base).await
    }

    pub(crate) async fn manifest_at(
        &self,
        repo: &Path,
        commit: &str,
    ) -> Result<Option<manifest::Manifest>, RpcError> {
        let spec = format!("{commit}:{}", project::MANIFEST);
        let exists = self.git.out(repo, &["cat-file", "-e", &spec]).await.is_ok();
        if !exists {
            return Ok(None);
        }
        let text = self.git.raw(repo, &["show", &spec]).await?;
        manifest::parse(&text).map(Some).map_err(manifest_err)
    }

    /// `[verify]` from the trusted copy: the agent cannot weaken its own
    /// verification by editing project.toml in its checkout.
    pub(crate) async fn verify_spec(
        &self,
        rec: &WtRecord,
    ) -> Result<neurox_core::agent_api::VerifySpec, RpcError> {
        let steps = self
            .trusted_manifest(rec)
            .await?
            .map(|m| m.verify)
            .unwrap_or_default()
            .into_iter()
            .map(|(name, command)| neurox_core::agent_api::VerifyStep { name, command })
            .collect();
        Ok(neurox_core::agent_api::VerifySpec { steps })
    }

    /// Memory and CPU limits: `[resources]` of the trusted copy over the
    /// system defaults.
    pub(crate) async fn resource_limits(&self, rec: &WtRecord) -> (String, String) {
        let m = self.trusted_manifest(rec).await.ok().flatten();
        let memory = m
            .as_ref()
            .and_then(|m| m.resources.memory.clone())
            .unwrap_or_else(|| self.cfg.resources.memory.clone());
        let cpu_quota = match m.as_ref().and_then(|m| m.resources.cpus) {
            Some(cpus) => format!("{}%", u64::from(cpus) * 100),
            None => self.cfg.resources.cpu_quota.clone(),
        };
        (memory, cpu_quota)
    }

    fn worktree_profile_link(&self, rec: &WtRecord) -> PathBuf {
        self.cfg
            .profiles_dir()
            .join("worktrees")
            .join(rec.info.name.id())
    }

    /// The worktree's profile, if it has one (used when building the
    /// sandbox).
    pub(crate) fn profile_for(&self, rec: &WtRecord) -> Option<PathBuf> {
        let link = self.worktree_profile_link(rec);
        std::fs::canonicalize(&link).ok().filter(|p| p.is_dir())
    }

    /// Before the agent starts: make sure the checkout's `[deps]` are locked
    /// and realized, and point the worktree at the profile.
    pub(crate) async fn prepare_profile(self: &Arc<Self>, rec: &WtRecord) -> Result<(), RpcError> {
        let link = self.worktree_profile_link(rec);
        let src = &rec.info.path;
        let text = match std::fs::read_to_string(src.join(project::MANIFEST)) {
            Ok(text) => text,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
                let _ = std::fs::remove_file(&link);
                return Ok(());
            }
            Err(e) => return Err(util::failed(format!("project.toml: {e}"))),
        };
        let m = manifest::parse(&text).map_err(manifest_err)?;
        if m.deps.is_empty() {
            let _ = std::fs::remove_file(&link);
            return Ok(());
        }
        let l = match Self::read_lock(src)? {
            Some(l) if lock::covers(&l, &m.deps) => l,
            old => {
                // Lock in the worktree; the agent (or human) commits it.
                // `[[mcp]]` entries are kept as they were (ADR 0009).
                let mut l = self.deps.resolve(&m.deps).await?;
                l.mcp = old.map(|o| o.mcp).unwrap_or_default();
                self.write_as_user(&src.join(project::LOCKFILE), &lock::render(&l))
                    .await?;
                let _ = self.db().map(|mut db| {
                    db.add_event(
                        &rec.info.name,
                        util::now(),
                        "deps",
                        "project.lock written for [deps]",
                    )
                });
                l
            }
        };
        let profile = self.deps.realize(&l).await?;
        // agentd's umask (0007) leaves the farm 0770 root:neurox, but bwrap
        // runs as the user without supplementary groups and must read it.
        // It holds only symlinks into the (public) Nix store.
        open_dirs(&self.cfg.profiles_dir()).map_err(util::io_failed("profile permissions"))?;
        open_dirs_recursive(&profile).map_err(util::io_failed("profile permissions"))?;
        self.deps.switch(&rec.info.repo, &profile)?;
        if let Some(parent) = link.parent() {
            std::fs::create_dir_all(parent).map_err(util::io_failed("profile links"))?;
        }
        let tmp = link.with_extension("tmp");
        let _ = std::fs::remove_file(&tmp);
        std::os::unix::fs::symlink(&profile, &tmp).map_err(util::io_failed("profile link"))?;
        std::fs::rename(&tmp, &link).map_err(util::io_failed("profile link"))?;
        let message = format!("dependencies: profile {}", lock::profile_hash(&l));
        let _ = self
            .db()
            .map(|mut db| db.add_event(&rec.info.name, util::now(), "deps", &message));
        Ok(())
    }
}

/// Makes one directory world-readable and traversable (0755).
fn open_dirs(dir: &Path) -> std::io::Result<()> {
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755))
}

/// 0755 on `dir` and every directory below it; symlinks are not followed.
fn open_dirs_recursive(dir: &Path) -> std::io::Result<()> {
    open_dirs(dir)?;
    for entry in std::fs::read_dir(dir)? {
        let entry = entry?;
        if entry.file_type()?.is_dir() {
            open_dirs_recursive(&entry.path())?;
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    #[test]
    fn profile_dirs_become_readable_without_following_symlinks() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let farm = dir.path().join("farm");
        std::fs::create_dir_all(farm.join("bin"))?;
        std::fs::set_permissions(&farm, std::fs::Permissions::from_mode(0o770))?;
        std::fs::set_permissions(farm.join("bin"), std::fs::Permissions::from_mode(0o770))?;
        let outside = dir.path().join("outside");
        std::fs::create_dir(&outside)?;
        std::fs::set_permissions(&outside, std::fs::Permissions::from_mode(0o700))?;
        std::os::unix::fs::symlink(&outside, farm.join("share"))?;
        open_dirs_recursive(&farm)?;
        let mode = |p: &Path| std::fs::metadata(p).map(|m| m.permissions().mode() & 0o777);
        assert_eq!(mode(&farm)?, 0o755);
        assert_eq!(mode(&farm.join("bin"))?, 0o755);
        assert_eq!(mode(&outside)?, 0o700, "symlink target must not change");
        Ok(())
    }
}
