//! `sys backup` (docs/spec.md §14 "백업", ADR 0012 "Disk and backups").
//!
//! Layout of `<to>/neurox-backup-<UTC timestamp>/`:
//!
//! ```text
//! MANIFEST.json                 files with size and SHA-256, projects, warnings
//! config/neurox.toml            if the system has one
//! config/agentd.toml            agentd's configuration
//! agentd.db                     consistent copy (SQLite backup API)
//! projects/<id>/project.toml    every known project (`id` as in profiles)
//! projects/<id>/project.lock
//! snapshots/<wt>/<snap>.btrfs   with --snapshots: `btrfs send` streams
//! snapshots/<wt>/<snap>.index   saved git index of that snapshot
//! secrets/agents/*.enc          with --include-secrets: the encrypted store,
//! secrets/named/*.enc           never master.key
//! ```
//!
//! agentd (root) builds the directory with mode 0700 owned by root, so
//! nobody can plant links in it meanwhile, then hands it to the human user
//! (directories 0700, files 0600; links are never created or followed).
//! The human asked for the backup and must be able to move it; it holds
//! nothing the human cannot already read through agentd, and secrets only
//! in encrypted form.

use std::collections::BTreeSet;
use std::ffi::OsStr;
use std::io::{self, Read, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use neurox_core::api::{error_code, BackupReport, SysBackupParams};
use neurox_core::rpc::RpcError;
use rusqlite::{Connection, OpenFlags};
use serde::Serialize;
use sha2::{Digest, Sha256};

use crate::daemon::Daemon;
use crate::gc::{is_subvolume, parse_snap_name};
use crate::util;

/// Where `neurox.toml` may live (ADR 0012: the installer writes it under
/// `/etc/nixos`, images under `/etc/neurox`).
pub const NEUROX_TOML: &[&str] = &["/etc/neurox/neurox.toml", "/etc/nixos/neurox.toml"];
/// Largest project.toml / project.lock copied.
const MAX_PROJECT_FILE: u64 = 4 * 1024 * 1024;
/// `statfs` magic of btrfs.
const BTRFS_MAGIC: i64 = 0x9123_683E;

#[derive(Debug, thiserror::Error)]
pub enum BackupError {
    #[error("{what}: {source}")]
    Io {
        what: String,
        #[source]
        source: io::Error,
    },
    #[error("copying the database: {0}")]
    Sqlite(#[from] rusqlite::Error),
    #[error("{0}")]
    Invalid(String),
    #[error("{0} already exists")]
    Exists(PathBuf),
    #[error("{0}")]
    Command(String),
}

fn io_err(what: impl Into<String>) -> impl FnOnce(io::Error) -> BackupError {
    let what = what.into();
    move |source| BackupError::Io { what, source }
}

/// Everything a backup needs, gathered by the daemon.
#[derive(Debug, Clone)]
pub struct Job {
    pub to: PathBuf,
    pub now: i64,
    pub snapshots: bool,
    pub include_secrets: bool,
    pub db_path: PathBuf,
    /// `(source, path inside the backup)`.
    pub config_files: Vec<(PathBuf, String)>,
    /// Main repositories of known projects.
    pub repos: Vec<PathBuf>,
    pub snapshots_dir: PathBuf,
    pub secrets_dir: PathBuf,
    /// Owner of the finished backup; `None` leaves it to the caller (tests).
    pub owner: Option<(u32, u32)>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct ManifestFile {
    pub path: String,
    pub bytes: u64,
    pub sha256: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct ManifestProject {
    pub repo: PathBuf,
    /// Directory under `projects/`.
    pub id: String,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, serde::Deserialize)]
pub struct Manifest {
    pub format: u32,
    pub created_at: i64,
    pub neurox_version: String,
    pub snapshots: bool,
    pub include_secrets: bool,
    pub projects: Vec<ManifestProject>,
    pub files: Vec<ManifestFile>,
    pub warnings: Vec<String>,
}

/// `20261202T130501Z`.
pub fn utc_stamp(ts: i64) -> String {
    let days = ts.div_euclid(86_400);
    let secs = ts.rem_euclid(86_400);
    // Civil date from days since 1970-01-01 (H. Hinnant's algorithm).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}{month:02}{day:02}T{:02}{:02}{:02}Z",
        secs / 3600,
        secs % 3600 / 60,
        secs % 60
    )
}

fn sha256_file(path: &Path) -> io::Result<(u64, String)> {
    let mut file = std::fs::File::open(path)?;
    let mut hasher = Sha256::new();
    let mut buf = vec![0u8; 1 << 16];
    let mut total = 0u64;
    loop {
        let n = file.read(&mut buf)?;
        if n == 0 {
            break;
        }
        hasher.update(&buf[..n]);
        total += n as u64;
    }
    let hex = hasher
        .finalize()
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect();
    Ok((total, hex))
}

/// Opens a regular file without following a final symlink; `None` when it
/// does not exist.
fn open_regular(path: &Path, max: u64) -> Result<Option<Vec<u8>>, BackupError> {
    let file = match std::fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW)
        .open(path)
    {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) if e.raw_os_error() == Some(libc::ELOOP) => {
            return Err(BackupError::Invalid(format!(
                "{} is a symbolic link; not copied",
                path.display()
            )))
        }
        Err(e) => return Err(io_err(format!("reading {}", path.display()))(e)),
    };
    let meta = file
        .metadata()
        .map_err(io_err(format!("reading {}", path.display())))?;
    if !meta.is_file() {
        return Err(BackupError::Invalid(format!(
            "{} is not a regular file; not copied",
            path.display()
        )));
    }
    if meta.len() > max {
        return Err(BackupError::Invalid(format!(
            "{} is larger than {max} bytes; not copied",
            path.display()
        )));
    }
    let mut data = Vec::new();
    file.take(max)
        .read_to_end(&mut data)
        .map_err(io_err(format!("reading {}", path.display())))?;
    Ok(Some(data))
}

/// The backup directory being written.
struct Out {
    root: PathBuf,
    files: Vec<ManifestFile>,
    warnings: Vec<String>,
}

impl Out {
    fn path(&self, rel: &str) -> Result<PathBuf, BackupError> {
        let path = self.root.join(rel);
        if let Some(parent) = path.parent() {
            std::fs::DirBuilder::new()
                .recursive(true)
                .mode(0o700)
                .create(parent)
                .map_err(io_err(format!("creating {}", parent.display())))?;
        }
        Ok(path)
    }

    /// Records a file written at `rel` by someone else (SQLite, btrfs).
    fn register(&mut self, rel: &str) -> Result<(), BackupError> {
        let path = self.root.join(rel);
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600))
            .map_err(io_err(format!("chmod {}", path.display())))?;
        let (bytes, sha256) =
            sha256_file(&path).map_err(io_err(format!("hashing {}", path.display())))?;
        self.files.push(ManifestFile {
            path: rel.to_owned(),
            bytes,
            sha256,
        });
        Ok(())
    }

    fn write(&mut self, rel: &str, data: &[u8]) -> Result<(), BackupError> {
        let path = self.path(rel)?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create_new(true)
            .mode(0o600)
            .custom_flags(libc::O_NOFOLLOW)
            .open(&path)
            .map_err(io_err(format!("creating {}", path.display())))?;
        file.write_all(data)
            .and_then(|()| file.sync_all())
            .map_err(io_err(format!("writing {}", path.display())))?;
        self.register(rel)
    }

    /// Copies a regular file if it exists; problems become warnings.
    fn copy(&mut self, src: &Path, rel: &str, max: u64) -> Result<bool, BackupError> {
        match open_regular(src, max) {
            Ok(Some(data)) => {
                self.write(rel, &data)?;
                Ok(true)
            }
            Ok(None) => Ok(false),
            Err(BackupError::Invalid(why)) => {
                self.warnings.push(why);
                Ok(false)
            }
            Err(e) => Err(e),
        }
    }
}

/// Consistent copy of a live SQLite database.
pub fn copy_database(src: &Path, dest: &Path) -> Result<(), BackupError> {
    let from = Connection::open_with_flags(src, OpenFlags::SQLITE_OPEN_READ_ONLY)?;
    let mut to = Connection::open(dest)?;
    let backup = rusqlite::backup::Backup::new(&from, &mut to)?;
    backup.run_to_completion(256, std::time::Duration::from_millis(5), None)?;
    drop(backup);
    to.close().map_err(|(_, e)| BackupError::Sqlite(e))?;
    Ok(())
}

// `f_type`'s integer type differs between architectures.
#[allow(clippy::useless_conversion)]
fn on_btrfs(path: &Path) -> bool {
    rustix::fs::statfs(path).is_ok_and(|st| i64::from(st.f_type) == BTRFS_MAGIC)
}

fn command(program: &str, args: &[&OsStr]) -> Result<String, BackupError> {
    let out = std::process::Command::new(program)
        .args(args)
        .stdin(std::process::Stdio::null())
        .output()
        .map_err(|e| BackupError::Command(format!("{program}: {e}")))?;
    if !out.status.success() {
        return Err(BackupError::Command(format!(
            "{program} {} failed: {}",
            args.iter()
                .map(|a| a.to_string_lossy())
                .collect::<Vec<_>>()
                .join(" "),
            String::from_utf8_lossy(&out.stderr).trim()
        )));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// `btrfs send` streams of every read-only snapshot.
fn export_snapshots(job: &Job, out: &mut Out) -> Result<(), BackupError> {
    if !job.snapshots_dir.is_dir() {
        return Ok(());
    }
    if !on_btrfs(&job.snapshots_dir) {
        out.warnings.push(format!(
            "snapshots not exported: {} is not on btrfs",
            job.snapshots_dir.display()
        ));
        return Ok(());
    }
    let mut dirs: Vec<_> = std::fs::read_dir(&job.snapshots_dir)
        .map_err(io_err("reading snapshots"))?
        .filter_map(Result::ok)
        .collect();
    dirs.sort_by_key(std::fs::DirEntry::file_name);
    for wt in dirs {
        let Some(id) = wt.file_name().to_str().map(str::to_owned) else {
            continue;
        };
        if crate::gc::name_of_id(&id).is_none() || !wt.file_type().is_ok_and(|t| t.is_dir()) {
            continue;
        }
        let mut snaps: Vec<_> = std::fs::read_dir(wt.path())
            .map_err(io_err("reading snapshots"))?
            .filter_map(Result::ok)
            .collect();
        snaps.sort_by_key(std::fs::DirEntry::file_name);
        for snap in snaps {
            let Some(name) = snap.file_name().to_str().map(str::to_owned) else {
                continue;
            };
            let path = snap.path();
            if let Some(stem) = name.strip_suffix(".index") {
                if parse_snap_name(stem).is_some() {
                    out.copy(&path, &format!("snapshots/{id}/{name}"), u64::MAX)?;
                }
                continue;
            }
            if parse_snap_name(&name).is_none() || !is_subvolume(&path) {
                continue;
            }
            let ro = command(
                "btrfs",
                &[
                    OsStr::new("property"),
                    OsStr::new("get"),
                    OsStr::new("-ts"),
                    path.as_os_str(),
                    OsStr::new("ro"),
                ],
            )
            .is_ok_and(|s| s.trim() == "ro=true");
            if !ro {
                out.warnings
                    .push(format!("{id}/{name}: not a read-only snapshot; skipped"));
                continue;
            }
            let rel = format!("snapshots/{id}/{name}.btrfs");
            let dest = out.path(&rel)?;
            command(
                "btrfs",
                &[
                    OsStr::new("send"),
                    OsStr::new("-q"),
                    OsStr::new("-f"),
                    dest.as_os_str(),
                    path.as_os_str(),
                ],
            )?;
            out.register(&rel)?;
        }
    }
    Ok(())
}

/// The encrypted secret files; never `master.key` or anything else.
fn export_secrets(job: &Job, out: &mut Out) -> Result<(), BackupError> {
    for kind in ["agents", "named"] {
        let dir = job.secrets_dir.join(kind);
        let entries = match std::fs::read_dir(&dir) {
            Ok(e) => e,
            Err(e) if e.kind() == io::ErrorKind::NotFound => continue,
            Err(e) => return Err(io_err(format!("reading {}", dir.display()))(e)),
        };
        let mut names: Vec<String> = entries
            .filter_map(Result::ok)
            .filter_map(|e| e.file_name().to_str().map(str::to_owned))
            .filter(|n| n.ends_with(".enc") && !n.starts_with('.'))
            .collect();
        names.sort();
        for name in names {
            out.copy(&dir.join(&name), &format!("secrets/{kind}/{name}"), 1 << 20)?;
        }
    }
    out.warnings.push(
        "secrets are encrypted with this machine's master key, which is not in the backup"
            .to_owned(),
    );
    Ok(())
}

/// Hands the finished backup to its owner: directories 0700, files 0600,
/// without following links.
fn hand_over(root: &Path, owner: (u32, u32)) -> io::Result<()> {
    let (uid, gid) = owner;
    let chown = |p: &Path| std::os::unix::fs::lchown(p, Some(uid), Some(gid));
    for entry in std::fs::read_dir(root)? {
        let entry = entry?;
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        if meta.is_dir() {
            hand_over(&path, owner)?;
        } else if meta.is_file() {
            chown(&path)?;
        }
    }
    chown(root)
}

fn build(job: &Job, root: &Path) -> Result<BackupReport, BackupError> {
    let mut out = Out {
        root: root.to_path_buf(),
        files: Vec::new(),
        warnings: Vec::new(),
    };
    for (src, rel) in &job.config_files {
        out.copy(src, rel, MAX_PROJECT_FILE)?;
    }
    let db = out.path("agentd.db")?;
    copy_database(&job.db_path, &db)?;
    out.register("agentd.db")?;

    let mut projects = Vec::new();
    let repos: BTreeSet<&PathBuf> = job.repos.iter().collect();
    for repo in repos {
        let id = crate::deps::project_id(repo);
        let mut any = false;
        for file in [crate::project::MANIFEST, crate::project::LOCKFILE] {
            any |= out.copy(
                &repo.join(file),
                &format!("projects/{id}/{file}"),
                MAX_PROJECT_FILE,
            )?;
        }
        if any {
            projects.push(ManifestProject {
                repo: repo.clone(),
                id,
            });
        }
    }
    if job.snapshots {
        export_snapshots(job, &mut out)?;
    }
    if job.include_secrets {
        export_secrets(job, &mut out)?;
    }
    let manifest = Manifest {
        format: 1,
        created_at: job.now,
        neurox_version: neurox_core::VERSION.to_owned(),
        snapshots: job.snapshots,
        include_secrets: job.include_secrets,
        projects,
        files: out.files.clone(),
        warnings: out.warnings.clone(),
    };
    let text = serde_json::to_vec_pretty(&manifest)
        .map_err(|e| BackupError::Invalid(format!("MANIFEST.json: {e}")))?;
    out.write("MANIFEST.json", &text)?;
    Ok(BackupReport {
        path: root.to_path_buf(),
        bytes: out.files.iter().map(|f| f.bytes).sum(),
        files: out.files.into_iter().map(|f| f.path).collect(),
        warnings: out.warnings,
    })
}

/// Writes `<to>/neurox-backup-<stamp>/`. A failed backup leaves nothing
/// behind.
pub fn run(job: &Job) -> Result<BackupReport, BackupError> {
    if !job.to.is_absolute() {
        return Err(BackupError::Invalid(format!(
            "{}: the backup directory must be an absolute path",
            job.to.display()
        )));
    }
    match std::fs::metadata(&job.to) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => {
            return Err(BackupError::Invalid(format!(
                "{} is not a directory",
                job.to.display()
            )))
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            std::fs::DirBuilder::new()
                .mode(0o700)
                .create(&job.to)
                .map_err(io_err(format!("creating {}", job.to.display())))?;
            if let Some(owner) = job.owner {
                std::os::unix::fs::lchown(&job.to, Some(owner.0), Some(owner.1))
                    .map_err(io_err(format!("chown {}", job.to.display())))?;
            }
        }
        Err(e) => return Err(io_err(format!("checking {}", job.to.display()))(e)),
    }
    let root = job.to.join(format!("neurox-backup-{}", utc_stamp(job.now)));
    match std::fs::DirBuilder::new().mode(0o700).create(&root) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
            return Err(BackupError::Exists(root));
        }
        Err(e) => return Err(io_err(format!("creating {}", root.display()))(e)),
    }
    // The umask may have taken bits away; make it exactly 0700.
    std::fs::set_permissions(&root, std::fs::Permissions::from_mode(0o700))
        .map_err(io_err(format!("chmod {}", root.display())))?;
    let result = build(job, &root).and_then(|report| {
        if let Some(owner) = job.owner {
            hand_over(&root, owner).map_err(io_err("handing the backup to its owner"))?;
        }
        Ok(report)
    });
    if result.is_err() {
        let _ = std::fs::remove_dir_all(&root);
    }
    result
}

// ------------------------------------------------------------- daemon

impl Daemon {
    /// Main repositories agentd knows: of existing worktrees and of project
    /// network rules.
    fn known_repos(&self) -> Result<Vec<PathBuf>, RpcError> {
        let mut repos: Vec<PathBuf> = self
            .db()?
            .list()?
            .into_iter()
            .map(|r| r.info.repo)
            .collect();
        if let Ok(conn) =
            Connection::open_with_flags(self.cfg.db_path(), OpenFlags::SQLITE_OPEN_READ_ONLY)
        {
            if let Ok(mut stmt) = conn.prepare("SELECT DISTINCT project FROM network_rules") {
                if let Ok(rows) = stmt.query_map([], |r| r.get::<_, String>(0)) {
                    repos.extend(rows.filter_map(Result::ok).map(PathBuf::from));
                }
            }
        }
        repos.retain(|r| r.is_absolute());
        repos.sort();
        repos.dedup();
        Ok(repos)
    }

    /// `sys.backup`.
    pub async fn sys_backup(&self, p: SysBackupParams) -> Result<BackupReport, RpcError> {
        let mut config_files = Vec::new();
        if let Some(found) = NEUROX_TOML.iter().map(PathBuf::from).find(|p| p.exists()) {
            config_files.push((found, "config/neurox.toml".to_owned()));
        }
        let agentd_toml = self
            .cfg
            .source
            .clone()
            .unwrap_or_else(|| PathBuf::from(crate::config::DEFAULT_CONFIG_PATH));
        config_files.push((agentd_toml, "config/agentd.toml".to_owned()));
        let config_files = resolve_system_files(config_files);
        let job = Job {
            to: p.to,
            now: util::now(),
            snapshots: p.snapshots,
            include_secrets: p.include_secrets,
            db_path: self.cfg.db_path(),
            config_files,
            repos: self.known_repos()?,
            snapshots_dir: self.cfg.snapshots_dir(),
            secrets_dir: self.cfg.secrets_dir(),
            owner: Some((self.human.uid, self.human.gid)),
        };
        let report = tokio::task::spawn_blocking(move || run(&job))
            .await
            .map_err(|e| util::failed(format!("backup: {e}")))?
            .map_err(|e| match e {
                BackupError::Invalid(m) => RpcError::new(RpcError::INVALID_PARAMS, m),
                BackupError::Exists(p) => RpcError::new(
                    error_code::ALREADY_EXISTS,
                    format!("{} already exists", p.display()),
                ),
                other => util::failed(format!("backup: {other}")),
            })?;
        tracing::info!(
            path = %report.path.display(),
            files = report.files.len(),
            bytes = report.bytes,
            snapshots = p.snapshots,
            secrets = p.include_secrets,
            "backup written"
        );
        Ok(report)
    }
}

/// agentd's own configuration files, resolved to what they point to: they
/// are root's system files, and NixOS installs them as links into
/// /nix/store (`environment.etc`). Files users control (project files) are
/// never followed; this is only for `config_files`.
fn resolve_system_files(files: Vec<(PathBuf, String)>) -> Vec<(PathBuf, String)> {
    files
        .into_iter()
        .map(|(path, name)| (std::fs::canonicalize(&path).unwrap_or(path), name))
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn system_config_links_are_resolved() -> R {
        let dir = tempfile::tempdir()?;
        let store = dir.path().join("store-agentd.toml");
        std::fs::write(&store, "user = \"u\"\n")?;
        let etc = dir.path().join("agentd.toml");
        std::os::unix::fs::symlink(&store, &etc)?;
        let missing = dir.path().join("missing.toml");
        let out = resolve_system_files(vec![
            (etc, "config/agentd.toml".into()),
            (missing.clone(), "config/neurox.toml".into()),
        ]);
        assert_eq!(out[0].0, std::fs::canonicalize(&store)?);
        assert_eq!(out[1].0, missing);
        Ok(())
    }

    #[test]
    fn stamps() {
        assert_eq!(utc_stamp(0), "19700101T000000Z");
        assert_eq!(utc_stamp(1_795_963_614), "20261129T144654Z");
        assert_eq!(utc_stamp(951_782_400), "20000229T000000Z");
    }

    fn job(dir: &Path) -> Result<Job, Box<dyn std::error::Error>> {
        let state = dir.join("state");
        std::fs::create_dir_all(state.join("secrets/agents"))?;
        std::fs::create_dir_all(state.join("secrets/named"))?;
        std::fs::write(state.join("secrets/master.key"), [7u8; 32])?;
        std::fs::write(state.join("secrets/agents/claude.enc"), b"sealed")?;
        std::fs::write(state.join("secrets/named/GITHUB_TOKEN.enc"), b"sealed2")?;
        std::fs::write(state.join("secrets/named/.x.tmp"), b"partial")?;
        let db = state.join("agentd.db");
        let mut d = crate::db::Db::open(&db)?;
        d.set_setting("wt.auto_push", "true")?;
        let repo = dir.join("repo");
        std::fs::create_dir_all(&repo)?;
        std::fs::write(repo.join("project.toml"), "[project]\nname = \"x\"\n")?;
        let linked = dir.join("linked");
        std::fs::create_dir_all(&linked)?;
        std::os::unix::fs::symlink(
            state.join("secrets/master.key"),
            linked.join("project.toml"),
        )?;
        std::fs::write(dir.join("agentd.toml"), "user = \"u\"\n")?;
        Ok(Job {
            to: dir.join("out"),
            now: 1_795_963_614,
            snapshots: true,
            include_secrets: true,
            db_path: db,
            config_files: vec![
                (dir.join("missing.toml"), "config/neurox.toml".into()),
                (dir.join("agentd.toml"), "config/agentd.toml".into()),
            ],
            repos: vec![repo, linked],
            snapshots_dir: state.join("snapshots"),
            secrets_dir: state.join("secrets"),
            owner: None,
        })
    }

    #[test]
    fn writes_files_and_a_manifest_but_never_the_master_key() -> R {
        let dir = tempfile::tempdir()?;
        let job = job(dir.path())?;
        let report = run(&job)?;
        let root = dir.path().join("out/neurox-backup-20261129T144654Z");
        assert_eq!(report.path, root);
        let mode = |p: &Path| std::fs::metadata(p).map(|m| m.permissions().mode() & 0o777);
        assert_eq!(mode(&root)?, 0o700);
        assert_eq!(mode(&root.join("agentd.db"))?, 0o600);
        let id = crate::deps::project_id(&dir.path().join("repo"));
        let mut files = report.files.clone();
        files.sort();
        assert_eq!(
            files,
            [
                "MANIFEST.json".to_owned(),
                "agentd.db".to_owned(),
                "config/agentd.toml".to_owned(),
                format!("projects/{id}/project.toml"),
                "secrets/agents/claude.enc".to_owned(),
                "secrets/named/GITHUB_TOKEN.enc".to_owned(),
            ]
        );
        assert!(!root.join("secrets/master.key").exists());
        let manifest: Manifest =
            serde_json::from_slice(&std::fs::read(root.join("MANIFEST.json"))?)?;
        assert_eq!(manifest.files.len(), 5, "the manifest does not list itself");
        for f in &manifest.files {
            let (bytes, sha) = sha256_file(&root.join(&f.path))?;
            assert_eq!(
                (bytes, sha.as_str()),
                (f.bytes, f.sha256.as_str()),
                "{}",
                f.path
            );
        }
        assert_eq!(manifest.projects.len(), 1);
        // A symlinked project.toml is refused, not followed.
        assert!(
            report.warnings.iter().any(|w| w.contains("symbolic link")),
            "{:?}",
            report.warnings
        );
        // The copied database is a working database.
        let copy = crate::db::Db::open(&root.join("agentd.db"))?;
        assert_eq!(copy.setting("wt.auto_push")?.value, "true");

        // The same second again: refused, nothing overwritten.
        assert!(matches!(run(&job), Err(BackupError::Exists(_))));
        Ok(())
    }

    #[test]
    fn relative_targets_are_refused() -> R {
        let dir = tempfile::tempdir()?;
        let mut job = job(dir.path())?;
        job.to = PathBuf::from("relative");
        assert!(matches!(run(&job), Err(BackupError::Invalid(_))));
        Ok(())
    }

    #[test]
    fn non_btrfs_snapshots_become_a_warning() -> R {
        let dir = tempfile::tempdir()?;
        let job = job(dir.path())?;
        std::fs::create_dir_all(job.snapshots_dir.join("a/1-1"))?;
        if on_btrfs(&job.snapshots_dir) {
            return Ok(()); // the test machine itself is on btrfs
        }
        let report = run(&job)?;
        assert!(report.warnings.iter().any(|w| w.contains("not on btrfs")));
        assert!(!report.files.iter().any(|f| f.starts_with("snapshots/")));
        Ok(())
    }
}
