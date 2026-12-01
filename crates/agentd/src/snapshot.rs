//! Checkpoints: btrfs snapshots of a worktree subvolume plus git state
//! (docs/spec.md §6 "체크포인트", ADR 0006).
//!
//! OWNER: M2 subagent "snapshots". The public signatures below are used by
//! the rest of agentd and must not change without updating the callers.
//!
//! Layout, for worktree id `<id>` and snapshot id `<snap>`:
//! - `<snapshots_dir>/<id>/<snap>`: read-only btrfs snapshot of the worktree
//!   subvolume (checkout `src/` and agent `home/`),
//! - `<snapshots_dir>/<id>/<snap>.index`: copy of the worktree's git index
//!   (the per-worktree git dir lives in the main repository, outside the
//!   subvolume), root-only 0600,
//! - a row in the `snapshots` table: HEAD commit, what HEAD pointed to,
//!   branch, reason, auto flag, time and the change fingerprint.
//!
//! `removed-<ts>` snapshots taken by `wt rm` have no row and are not listed.

pub mod fingerprint;
pub mod store;

use std::ffi::OsString;
use std::io::Write as _;
use std::os::unix::fs::OpenOptionsExt as _;
use std::path::{Path, PathBuf};

use neurox_core::api::{error_code, SnapshotInfo};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::config::Config;
use crate::db::WtRecord;
use crate::util::{self, failed, io_failed, Git};

pub use store::{SnapshotRecord, Store};

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = store::SCHEMA;

/// What a rollback restores.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum RollbackScope {
    /// The whole subvolume: checkout and agent home.
    Worktree,
    /// The checkout only.
    Checkout,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CreateOptions {
    /// Taken automatically (hook, resume, review) rather than requested.
    pub auto: bool,
    /// Skip when nothing changed since the last snapshot or the last one is
    /// younger than 30 s.
    pub dedup: bool,
}

pub struct Snapshots {
    cfg: Config,
}

// ------------------------------------------------------------ pure helpers

/// `<unix-ts>-<n>`.
pub fn snapshot_id(ts: i64, n: u64) -> String {
    format!("{ts}-{n}")
}

/// The first `<ts>-<n>` (n ≥ 1) for which `taken` is false.
pub fn next_id(ts: i64, mut taken: impl FnMut(&str) -> bool) -> String {
    let mut n: u64 = 1;
    loop {
        let id = snapshot_id(ts, n);
        if !taken(&id) {
            return id;
        }
        n += 1;
    }
}

/// Whether `id` has the `<digits>-<digits>` form this module creates (so it
/// is safe as a path component).
pub fn is_valid_id(id: &str) -> bool {
    let Some((ts, n)) = id.split_once('-') else {
        return false;
    };
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    digits(ts) && digits(n)
}

/// `btrfs` arguments for a read-only snapshot of `src` at `dest`.
pub fn btrfs_snapshot_argv(src: &Path, dest: &Path) -> Vec<OsString> {
    vec![
        "subvolume".into(),
        "snapshot".into(),
        "-r".into(),
        src.into(),
        dest.into(),
    ]
}

/// `btrfs` arguments to delete the subvolume at `path`.
pub fn btrfs_delete_argv(path: &Path) -> Vec<OsString> {
    vec!["subvolume".into(), "delete".into(), path.into()]
}

fn with_trailing_slash(path: &Path) -> OsString {
    let mut s = path.as_os_str().to_owned();
    if !s.to_string_lossy().ends_with('/') {
        s.push("/");
    }
    s
}

/// `rsync` arguments that make `target` an exact copy of `snapshot`
/// (contents of the directories, hard links, ACLs, xattrs, numeric owners;
/// extra files are deleted).
pub fn rsync_argv(snapshot: &Path, target: &Path) -> Vec<OsString> {
    vec![
        "-aHAX".into(),
        "--delete".into(),
        "--numeric-ids".into(),
        with_trailing_slash(snapshot),
        with_trailing_slash(target),
    ]
}

/// What `git rev-parse --symbolic-full-name HEAD` printed: the ref HEAD
/// points to, or `None` when detached (`HEAD`).
pub fn parse_head_ref(out: &str) -> Option<String> {
    let out = out.trim();
    out.starts_with("refs/").then(|| out.to_owned())
}

/// The git commands that restore HEAD: with a symbolic HEAD the ref is moved
/// and HEAD re-attached to it; otherwise HEAD is detached at `head`.
pub fn restore_head_commands(head: &str, head_ref: Option<&str>, msg: &str) -> Vec<Vec<String>> {
    let s = |v: &[&str]| v.iter().map(|a| (*a).to_owned()).collect::<Vec<_>>();
    match head_ref {
        Some(r) => vec![
            s(&["update-ref", "-m", msg, r, head]),
            s(&["symbolic-ref", "-m", msg, "HEAD", r]),
        ],
        None => vec![s(&["update-ref", "--no-deref", "-m", msg, "HEAD", head])],
    }
}

fn not_found(message: impl Into<String>) -> RpcError {
    RpcError::new(error_code::NOT_FOUND, message)
}

fn db_err(e: rusqlite::Error) -> RpcError {
    failed(format!("snapshot database: {e}"))
}

async fn run_tool(program: &str, argv: Vec<OsString>) -> Result<(), RpcError> {
    let what = format!(
        "{program} {}",
        argv.iter()
            .map(|a| a.to_string_lossy())
            .collect::<Vec<_>>()
            .join(" ")
    );
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(argv);
    util::run(cmd, &what).await.map(drop)
}

/// Writes `data` to `dest` through a temporary file and a rename.
fn write_atomic(dest: &Path, data: &[u8], mode: u32) -> std::io::Result<()> {
    let mut tmp_name = dest.as_os_str().to_owned();
    tmp_name.push(".neurox-tmp");
    let tmp = PathBuf::from(tmp_name);
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(mode)
        .open(&tmp)?;
    file.write_all(data)?;
    file.sync_all()?;
    drop(file);
    std::fs::rename(&tmp, dest)
}

// ------------------------------------------------------------- snapshots

impl Snapshots {
    pub fn new(cfg: &Config) -> Self {
        Self { cfg: cfg.clone() }
    }

    fn store(&self) -> Result<Store, RpcError> {
        Store::open(&self.cfg.db_path()).map_err(db_err)
    }

    /// Directory holding the snapshots of `name`.
    pub fn dir(&self, name: &WtName) -> PathBuf {
        self.cfg.snapshots_dir().join(name.id())
    }

    /// Path of a snapshot subvolume.
    pub fn path(&self, name: &WtName, id: &str) -> PathBuf {
        self.dir(name).join(id)
    }

    /// Path of a snapshot's saved git index.
    pub fn index_path(&self, name: &WtName, id: &str) -> PathBuf {
        self.dir(name).join(format!("{id}.index"))
    }

    /// Fingerprint of the checkout now; `None` (and a warning) when it
    /// cannot be computed.
    pub async fn fingerprint(&self, git: &Git, checkout: &Path, head: &str) -> Option<String> {
        let status = match git
            .raw(
                checkout,
                &[
                    "--no-optional-locks",
                    "status",
                    "--porcelain=v1",
                    "-z",
                    "--untracked-files=all",
                ],
            )
            .await
        {
            Ok(s) => s,
            Err(e) => {
                tracing::warn!(checkout = %checkout.display(), error = %e.message, "git status for fingerprint");
                return None;
            }
        };
        let root = checkout.to_path_buf();
        let walk = tokio::task::spawn_blocking(move || {
            fingerprint::tree_stat(&root, fingerprint::MAX_WALK_ENTRIES)
        })
        .await;
        match walk {
            Ok(Ok(Some(tree))) => Some(fingerprint::fingerprint(head, status.as_bytes(), &tree)),
            Ok(Ok(None)) => {
                tracing::debug!(checkout = %checkout.display(), "checkout too large to fingerprint");
                None
            }
            Ok(Err(e)) => {
                tracing::warn!(checkout = %checkout.display(), error = %e, "fingerprint walk");
                None
            }
            Err(e) => {
                tracing::warn!(error = %e, "fingerprint task");
                None
            }
        }
    }

    /// Takes a snapshot of `worktree_dir` (the subvolume). Returns `None`
    /// when skipped by deduplication.
    pub async fn create(
        &self,
        git: &Git,
        rec: &WtRecord,
        worktree_dir: &Path,
        reason: &str,
        opts: CreateOptions,
    ) -> Result<Option<SnapshotInfo>, RpcError> {
        let name = &rec.info.name;
        let checkout = &rec.info.path;
        let now = util::now();
        let last = if opts.dedup {
            self.store()?.latest(name).map_err(db_err)?
        } else {
            None
        };
        if let Some(last) = &last {
            if fingerprint::too_recent(now, last.info.created_at) {
                tracing::debug!(%name, last = %last.info.id, "checkpoint skipped: last one is recent");
                return Ok(None);
            }
        }

        let head = git
            .out(checkout, &["rev-parse", "--verify", "HEAD"])
            .await?;
        let head_ref = parse_head_ref(
            &git.out(checkout, &["rev-parse", "--symbolic-full-name", "HEAD"])
                .await?,
        );
        let git_dir = PathBuf::from(
            git.out(checkout, &["rev-parse", "--absolute-git-dir"])
                .await?,
        );
        let fp = self.fingerprint(git, checkout, &head).await;

        let decision = fingerprint::decide(
            now,
            last.as_ref()
                .map(|l| (l.info.created_at, l.fingerprint.as_deref())),
            fp.as_deref(),
        );
        if let Some(skip) = decision {
            tracing::debug!(%name, ?skip, "checkpoint skipped");
            return Ok(None);
        }

        let dir = self.dir(name);
        std::fs::create_dir_all(&dir).map_err(io_failed("creating snapshot dir"))?;
        // The connection is not `Sync`; keep it out of the awaits.
        let id = {
            let store = self.store()?;
            next_id(now, |id| {
                store.id_taken(name, id).unwrap_or(true)
                    || self.path(name, id).exists()
                    || self.index_path(name, id).exists()
            })
        };
        let snap_path = self.path(name, &id);
        let index_path = self.index_path(name, &id);

        run_tool("btrfs", btrfs_snapshot_argv(worktree_dir, &snap_path)).await?;

        let record = SnapshotRecord {
            info: SnapshotInfo {
                id: id.clone(),
                worktree: name.clone(),
                created_at: now,
                reason: reason.to_owned(),
                head,
                auto: opts.auto,
            },
            branch: rec.info.branch.clone(),
            head_ref,
            has_index: false,
            fingerprint: fp,
        };
        let result = self.save_metadata(record, &git_dir.join("index"), &index_path);

        match result {
            Ok(info) => {
                tracing::info!(%name, id = %info.id, reason, auto = opts.auto, "snapshot taken");
                Ok(Some(info))
            }
            Err(e) => {
                let _ = std::fs::remove_file(&index_path);
                if let Err(del) = run_tool("btrfs", btrfs_delete_argv(&snap_path)).await {
                    tracing::warn!(%name, %id, error = %del.message, "removing incomplete snapshot");
                }
                Err(e)
            }
        }
    }

    /// Saves the index copy and the row of a just-taken snapshot.
    fn save_metadata(
        &self,
        mut record: SnapshotRecord,
        index: &Path,
        index_copy: &Path,
    ) -> Result<SnapshotInfo, RpcError> {
        record.has_index = match std::fs::read(index) {
            Ok(data) => {
                write_atomic(index_copy, &data, 0o600).map_err(io_failed("saving git index"))?;
                true
            }
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => false,
            Err(e) => return Err(failed(format!("reading git index: {e}"))),
        };
        self.store()?.insert(&record).map_err(db_err)?;
        Ok(record.info)
    }

    /// Newest first.
    pub fn list(&self, name: &WtName) -> Result<Vec<SnapshotInfo>, RpcError> {
        Ok(self
            .store()?
            .list(name)
            .map_err(db_err)?
            .into_iter()
            .map(|r| r.info)
            .collect())
    }

    /// The stored record of a snapshot; `id = None` = latest.
    pub fn find(&self, name: &WtName, id: Option<&str>) -> Result<SnapshotRecord, RpcError> {
        let store = self.store()?;
        match id {
            Some(id) => {
                if !is_valid_id(id) {
                    return Err(not_found(format!("snapshot {id:?} of {name} not found")));
                }
                store
                    .get(name, id)
                    .map_err(db_err)?
                    .ok_or_else(|| not_found(format!("snapshot {id} of {name} not found")))
            }
            None => store
                .latest(name)
                .map_err(db_err)?
                .ok_or_else(|| not_found(format!("{name} has no snapshots"))),
        }
    }

    /// Deletes the metadata of all snapshots of `name`; the snapshot
    /// subvolumes and index copies stay on disk. Meant for `wt rm`, so a new
    /// worktree with the same name does not list its predecessor's snapshots.
    pub fn forget(&self, name: &WtName) -> Result<usize, RpcError> {
        self.store()?.forget(name).map_err(db_err)
    }

    /// Restores files, build outputs, HEAD and the index. The subvolume is
    /// kept (the running sandbox has it mounted). `id = None` = latest.
    pub async fn rollback(
        &self,
        git: &Git,
        rec: &WtRecord,
        worktree_dir: &Path,
        id: Option<&str>,
    ) -> Result<SnapshotInfo, RpcError> {
        self.rollback_in(git, rec, worktree_dir, id, RollbackScope::Worktree)
            .await
    }

    /// [`Snapshots::rollback`] of the checkout only (`src/`, HEAD and the
    /// index), keeping the agent's home: what an agent asks for with the
    /// `snapshot_rollback` tool while it runs. Its home holds its session
    /// and the usage records budgets are computed from, which must not go
    /// back in time (ADR 0009).
    pub async fn rollback_checkout(
        &self,
        git: &Git,
        rec: &WtRecord,
        worktree_dir: &Path,
        id: Option<&str>,
    ) -> Result<SnapshotInfo, RpcError> {
        self.rollback_in(git, rec, worktree_dir, id, RollbackScope::Checkout)
            .await
    }

    async fn rollback_in(
        &self,
        git: &Git,
        rec: &WtRecord,
        worktree_dir: &Path,
        id: Option<&str>,
        scope: RollbackScope,
    ) -> Result<SnapshotInfo, RpcError> {
        let name = &rec.info.name;
        let snap = self.find(name, id)?;
        let snap_path = self.path(name, &snap.info.id);
        if !snap_path.is_dir() {
            return Err(failed(format!(
                "snapshot directory {} is missing",
                snap_path.display()
            )));
        }
        let index_copy = if snap.has_index {
            let path = self.index_path(name, &snap.info.id);
            Some(std::fs::read(&path).map_err(io_failed("reading saved git index"))?)
        } else {
            None
        };

        // 1. Files, including untracked and ignored ones (build outputs).
        let (from, to) = match scope {
            RollbackScope::Worktree => (snap_path.clone(), worktree_dir.to_path_buf()),
            RollbackScope::Checkout => {
                let rel = rec.info.path.strip_prefix(worktree_dir).map_err(|_| {
                    failed(format!(
                        "checkout {} is not inside {}",
                        rec.info.path.display(),
                        worktree_dir.display()
                    ))
                })?;
                (snap_path.join(rel), rec.info.path.clone())
            }
        };
        if !from.is_dir() {
            return Err(failed(format!(
                "snapshot {} has no {}",
                snap.info.id,
                from.display()
            )));
        }
        run_tool("rsync", rsync_argv(&from, &to)).await?;

        // 2. HEAD (and the branch it points to).
        let checkout = &rec.info.path;
        let msg = format!("neurox: rollback to snapshot {}", snap.info.id);
        for args in restore_head_commands(&snap.info.head, snap.head_ref.as_deref(), &msg) {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            git.out(checkout, &args).await?;
        }

        // 3. The index, in the per-worktree git dir.
        let git_dir = PathBuf::from(
            git.out(checkout, &["rev-parse", "--absolute-git-dir"])
                .await?,
        );
        let index = git_dir.join("index");
        match index_copy {
            Some(data) => {
                write_atomic(&index, &data, 0o644).map_err(io_failed("restoring git index"))?;
                std::os::unix::fs::chown(&index, Some(git.human.uid), Some(git.human.gid))
                    .map_err(io_failed("chown git index"))?;
            }
            None => match std::fs::remove_file(&index) {
                Ok(()) => {}
                Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
                Err(e) => return Err(failed(format!("removing git index: {e}"))),
            },
        }

        tracing::info!(%name, id = %snap.info.id, head = %snap.info.head, "rolled back");
        Ok(snap.info)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ids() {
        assert_eq!(snapshot_id(1_700_000_000, 1), "1700000000-1");
        assert_eq!(next_id(5, |_| false), "5-1");
        let taken = ["5-1", "5-2"];
        assert_eq!(next_id(5, |id| taken.contains(&id)), "5-3");
        assert!(is_valid_id("1700000000-12"));
        for bad in [
            "", "-", "1-", "-1", "1", "a-1", "1-b", "../1-1", "1-1/..", "1-1-1",
        ] {
            assert!(!is_valid_id(bad), "{bad:?}");
        }
    }

    #[test]
    fn argv_builders() {
        let s = |v: Vec<OsString>| {
            v.into_iter()
                .map(|a| a.to_string_lossy().into_owned())
                .collect::<Vec<_>>()
        };
        assert_eq!(
            s(btrfs_snapshot_argv(
                Path::new("/var/lib/neurox/worktrees/a"),
                Path::new("/var/lib/neurox/snapshots/a/1-1")
            )),
            [
                "subvolume",
                "snapshot",
                "-r",
                "/var/lib/neurox/worktrees/a",
                "/var/lib/neurox/snapshots/a/1-1"
            ]
        );
        assert_eq!(
            s(btrfs_delete_argv(Path::new("/s/a/1-1"))),
            ["subvolume", "delete", "/s/a/1-1"]
        );
        assert_eq!(
            s(rsync_argv(Path::new("/s/a/1-1"), Path::new("/w/a/"))),
            ["-aHAX", "--delete", "--numeric-ids", "/s/a/1-1/", "/w/a/"]
        );
    }

    #[test]
    fn head_refs() {
        assert_eq!(
            parse_head_ref("refs/heads/neurox/a\n"),
            Some("refs/heads/neurox/a".to_owned())
        );
        assert_eq!(parse_head_ref("HEAD"), None);
        assert_eq!(
            restore_head_commands("abc", Some("refs/heads/x"), "m"),
            vec![
                vec!["update-ref", "-m", "m", "refs/heads/x", "abc"],
                vec!["symbolic-ref", "-m", "m", "HEAD", "refs/heads/x"],
            ]
        );
        assert_eq!(
            restore_head_commands("abc", None, "m"),
            vec![vec!["update-ref", "--no-deref", "-m", "m", "HEAD", "abc"]]
        );
    }

    #[test]
    fn atomic_write_sets_mode() -> Result<(), Box<dyn std::error::Error>> {
        use std::os::unix::fs::PermissionsExt as _;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("x.index");
        write_atomic(&path, b"one", 0o600)?;
        write_atomic(&path, b"two", 0o600)?;
        assert_eq!(std::fs::read(&path)?, b"two");
        assert_eq!(
            std::fs::metadata(&path)?.permissions().mode() & 0o777,
            0o600
        );
        Ok(())
    }

    fn config(dir: &Path) -> Config {
        Config {
            state_dir: dir.to_path_buf(),
            ..Config::default()
        }
    }

    fn record(wt: &WtName, id: &str, ts: i64) -> SnapshotRecord {
        SnapshotRecord {
            info: SnapshotInfo {
                id: id.to_owned(),
                worktree: wt.clone(),
                created_at: ts,
                reason: "r".to_owned(),
                head: "abc".to_owned(),
                auto: false,
            },
            branch: "neurox/a".to_owned(),
            head_ref: None,
            has_index: false,
            fingerprint: None,
        }
    }

    #[test]
    fn list_find_and_forget() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let snaps = Snapshots::new(&config(dir.path()));
        let a = WtName::parse("a/b")?;
        assert!(snaps.list(&a)?.is_empty());
        let err = snaps.find(&a, None).err().ok_or("expected error")?;
        assert_eq!(err.code, error_code::NOT_FOUND);

        let store = Store::open(&dir.path().join("agentd.db"))?;
        store.insert(&record(&a, "10-1", 10))?;
        store.insert(&record(&a, "20-1", 20))?;
        let ids: Vec<String> = snaps.list(&a)?.into_iter().map(|s| s.id).collect();
        assert_eq!(ids, ["20-1", "10-1"]);
        assert_eq!(snaps.find(&a, None)?.info.id, "20-1");
        assert_eq!(snaps.find(&a, Some("10-1"))?.info.id, "10-1");
        for bad in ["30-1", "../../etc"] {
            let err = snaps.find(&a, Some(bad)).err().ok_or("expected error")?;
            assert_eq!(err.code, error_code::NOT_FOUND);
        }
        assert_eq!(
            snaps.path(&a, "10-1"),
            dir.path().join("snapshots/a_b/10-1")
        );
        assert_eq!(
            snaps.index_path(&a, "10-1"),
            dir.path().join("snapshots/a_b/10-1.index")
        );
        assert_eq!(snaps.forget(&a)?, 2);
        assert!(snaps.list(&a)?.is_empty());
        Ok(())
    }
}
