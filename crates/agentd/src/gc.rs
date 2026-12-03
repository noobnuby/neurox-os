//! `sys gc` (docs/spec.md §14 "디스크 정리", ADR 0012 "Disk and backups").
//!
//! What goes, in this order:
//! 1. snapshots older than `snap.retention_days` under
//!    `<snapshots_dir>/<id>/` (`<ts>-<n>` and `removed-<ts>`); the newest
//!    snapshot of an existing worktree always stays. Snapshots of removed
//!    worktrees (no database record) all go once they are old enough, and
//!    then their directory;
//! 2. leftovers of removed worktrees: entries named after a worktree id
//!    that has no record, in the worktrees, state, proxy and agent
//!    directories and `profiles/worktrees/`;
//! 3. dependency profiles no project generation and no existing worktree
//!    points at, with their GC roots (ADR 0008);
//! 4. `nix-collect-garbage` (never `-d`: old system generations stay for
//!    `sys rollback`).
//!
//! Safety: only entries directly inside agentd's own directories are
//! touched, only names agentd itself creates are considered (worktree ids,
//! snapshot ids, profile hashes), symlinks are removed as links and never
//! followed, and `remove_dir_all` does not follow symlinks either.

use std::collections::{HashMap, HashSet};
use std::io;
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use neurox_core::api::{GcReport, Severity, SysGcParams};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;

use crate::daemon::Daemon;
use crate::util;

/// Root file system use above which `sys gc` runs by itself (percent).
pub const AUTO_THRESHOLD_PERCENT: f32 = 85.0;
/// How often the root file system is checked.
pub const AUTO_EVERY: Duration = Duration::from_secs(600);
/// Unfinished profile builds (`.tmp-*`) younger than this are left alone.
const TMP_PROFILE_GRACE_SECS: i64 = 3600;
/// Inode number of a btrfs subvolume root.
const BTRFS_SUBVOLUME_INO: u64 = 256;

const DAY: i64 = 86_400;

// ------------------------------------------------------------ pure parts

/// A snapshot entry in `<snapshots_dir>/<id>/`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub struct SnapName {
    pub ts: i64,
    /// `n` of `<ts>-<n>`; `removed-<ts>` sorts after every `<ts>-<n>`.
    pub n: u64,
    pub removed: bool,
}

/// Parses `<ts>-<n>` (snapshot module) or `removed-<ts>` (`wt rm`).
pub fn parse_snap_name(name: &str) -> Option<SnapName> {
    let digits = |s: &str| !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit());
    if let Some(ts) = name.strip_prefix("removed-") {
        if !digits(ts) {
            return None;
        }
        return Some(SnapName {
            ts: ts.parse().ok()?,
            n: u64::MAX,
            removed: true,
        });
    }
    let (ts, n) = name.split_once('-')?;
    (digits(ts) && digits(n)).then_some(())?;
    Some(SnapName {
        ts: ts.parse().ok()?,
        n: n.parse().ok()?,
        removed: false,
    })
}

/// The worktree a directory entry named `id` belongs to, if `id` is a
/// worktree id at all (`a_b` for `a/b`).
pub fn name_of_id(id: &str) -> Option<WtName> {
    let name = WtName::parse(&id.replace('_', "/")).ok()?;
    (name.id() == id).then_some(name)
}

/// Whether `name` looks like a profile hash (hex, as `deps::profile_hash`).
fn is_profile_hash(name: &str) -> bool {
    name.len() >= 16 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

/// `<hash>-<n>` GC roots of profiles; `mcp-…` and anything else is not ours
/// to judge.
fn gcroot_profile_hash(name: &str) -> Option<&str> {
    let (hash, n) = name.rsplit_once('-')?;
    (is_profile_hash(hash) && !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        .then_some(hash)
}

/// Whether a snapshot taken at `ts` is past its retention at `now`.
/// `retention_days = 0` means every snapshot is.
pub fn expired(ts: i64, now: i64, retention_days: u32) -> bool {
    now.saturating_sub(ts) >= i64::from(retention_days) * DAY
}

/// Whether the automatic run should start.
pub fn over_threshold(percent: f32) -> bool {
    percent > AUTO_THRESHOLD_PERCENT
}

/// Bytes freed according to `nix-collect-garbage`'s last summary line, e.g.
/// `12 store paths deleted, 345.67 MiB freed`.
pub fn parse_freed(output: &str) -> u64 {
    let Some(line) = output.lines().rev().find(|l| l.contains(" freed")) else {
        return 0;
    };
    let Some(before) = line.split(" freed").next() else {
        return 0;
    };
    let mut words = before.rsplit(char::is_whitespace);
    let unit = words.next().unwrap_or_default();
    let Some(value) = words.next().and_then(|v| v.parse::<f64>().ok()) else {
        return 0;
    };
    let mult: f64 = match unit {
        "bytes" | "B" => 1.0,
        "KiB" => 1024.0,
        "MiB" => 1024.0 * 1024.0,
        "GiB" => 1024.0 * 1024.0 * 1024.0,
        "TiB" => 1024.0 * 1024.0 * 1024.0 * 1024.0,
        _ => return 0,
    };
    (value * mult) as u64
}

/// A snapshot to delete.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SnapVictim {
    pub worktree: WtName,
    /// Directory entry name: `<ts>-<n>` or `removed-<ts>`.
    pub id: String,
    /// The subvolume; `None` when only an orphaned `.index` file is left.
    pub path: Option<PathBuf>,
    /// `<id>.index`, if present.
    pub index: Option<PathBuf>,
}

impl SnapVictim {
    pub fn label(&self) -> String {
        format!("{}/{}", self.worktree, self.id)
    }
}

/// Everything `sys gc` would remove from agentd's directories.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Plan {
    pub snapshots: Vec<SnapVictim>,
    /// Leftovers of removed worktrees (including emptied snapshot
    /// directories, removed last).
    pub leftovers: Vec<PathBuf>,
    pub profiles: Vec<PathBuf>,
    pub gcroots: Vec<PathBuf>,
}

/// Where to look and what exists.
#[derive(Debug, Clone)]
pub struct Inputs {
    pub snapshots_dir: PathBuf,
    /// Directories holding one entry per worktree id.
    pub per_worktree_dirs: Vec<PathBuf>,
    pub profiles_dir: PathBuf,
    pub gcroots_dir: PathBuf,
    /// Ids of worktrees that have a database record.
    pub existing: HashSet<String>,
    /// Newest snapshot id with a database row, per worktree id.
    pub newest_rows: HashMap<String, String>,
    pub now: i64,
    pub retention_days: u32,
}

/// Directory entries as `(name, path, metadata without following links)`.
fn entries(dir: &Path) -> io::Result<Vec<(String, PathBuf, std::fs::Metadata)>> {
    let read = match std::fs::read_dir(dir) {
        Ok(r) => r,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e),
    };
    let mut out = Vec::new();
    for entry in read {
        let entry = entry?;
        let Some(name) = entry.file_name().to_str().map(str::to_owned) else {
            continue; // not a name agentd creates
        };
        let path = entry.path();
        let meta = std::fs::symlink_metadata(&path)?;
        out.push((name, path, meta));
    }
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn plan_snapshots(inp: &Inputs, plan: &mut Plan) -> io::Result<()> {
    for (id, dir, meta) in entries(&inp.snapshots_dir)? {
        if !meta.is_dir() {
            continue;
        }
        let Some(worktree) = name_of_id(&id) else {
            continue;
        };
        let exists = inp.existing.contains(&id);
        let list = entries(&dir)?;
        // Snapshots by name, and index files by their snapshot's name.
        let mut snaps: Vec<(SnapName, String, PathBuf)> = Vec::new();
        let mut indexes: HashMap<String, PathBuf> = HashMap::new();
        let mut unknown = 0usize;
        for (name, path, meta) in &list {
            if let Some(stem) = name.strip_suffix(".index") {
                if parse_snap_name(stem).is_some() && meta.is_file() {
                    indexes.insert(stem.to_owned(), path.clone());
                    continue;
                }
            }
            match parse_snap_name(name) {
                Some(s) if meta.is_dir() => snaps.push((s, name.clone(), path.clone())),
                _ => unknown += 1,
            }
        }
        let mut keep: HashSet<String> = HashSet::new();
        if exists {
            if let Some((_, newest, _)) = snaps.iter().max_by_key(|(s, _, _)| *s) {
                keep.insert(newest.clone());
            }
            if let Some(row) = inp.newest_rows.get(&id) {
                keep.insert(row.clone());
            }
        }
        let index_count = indexes.len();
        let mut gone = 0usize;
        let mut indexes_gone = 0usize;
        for (s, name, path) in &snaps {
            if keep.contains(name) || !expired(s.ts, inp.now, inp.retention_days) {
                continue;
            }
            let index = indexes.remove(name);
            indexes_gone += usize::from(index.is_some());
            plan.snapshots.push(SnapVictim {
                worktree: worktree.clone(),
                id: name.clone(),
                path: Some(path.clone()),
                index,
            });
            gone += 1;
        }
        // Index files whose snapshot is gone already.
        let snap_names: HashSet<&String> = snaps.iter().map(|(_, n, _)| n).collect();
        let mut orphans: Vec<(String, PathBuf)> = indexes.into_iter().collect();
        orphans.sort();
        for (name, path) in orphans {
            if snap_names.contains(&name) {
                continue; // its snapshot stays
            }
            let ts = parse_snap_name(&name).map_or(inp.now, |s| s.ts);
            if expired(ts, inp.now, inp.retention_days) {
                plan.snapshots.push(SnapVictim {
                    worktree: worktree.clone(),
                    id: name,
                    path: None,
                    index: Some(path),
                });
                indexes_gone += 1;
            }
        }
        // A removed worktree's directory goes once nothing is left in it.
        if !exists && unknown == 0 && gone == snaps.len() && indexes_gone == index_count {
            plan.leftovers.push(dir.clone());
        }
    }
    Ok(())
}

fn plan_leftovers(inp: &Inputs, plan: &mut Plan) -> io::Result<()> {
    for dir in &inp.per_worktree_dirs {
        for (id, path, _) in entries(dir)? {
            if name_of_id(&id).is_some() && !inp.existing.contains(&id) {
                plan.leftovers.push(path);
            }
        }
    }
    Ok(())
}

/// The profile hash a link points at, if it is `<profiles_dir>/<hash>`.
fn linked_profile(link: &Path, profiles_dir: &Path) -> Option<String> {
    let target = std::fs::read_link(link).ok()?;
    if target.parent() != Some(profiles_dir) {
        return None;
    }
    let name = target.file_name()?.to_str()?;
    is_profile_hash(name).then(|| name.to_owned())
}

fn plan_profiles(inp: &Inputs, plan: &mut Plan) -> io::Result<()> {
    let profiles = &inp.profiles_dir;
    let mut referenced: HashSet<String> = HashSet::new();
    for (_, project, meta) in entries(&profiles.join("projects"))? {
        if !meta.is_dir() {
            continue;
        }
        for (_, link, meta) in entries(&project)? {
            if meta.file_type().is_symlink() {
                referenced.extend(linked_profile(&link, profiles));
            }
        }
    }
    for (id, link, meta) in entries(&profiles.join("worktrees"))? {
        if meta.file_type().is_symlink() && inp.existing.contains(&id) {
            referenced.extend(linked_profile(&link, profiles));
        }
    }
    let mut kept: HashSet<String> = HashSet::new();
    for (name, path, meta) in entries(profiles)? {
        if !meta.is_dir() {
            continue;
        }
        if is_profile_hash(&name) {
            if referenced.contains(&name) {
                kept.insert(name);
            } else {
                plan.profiles.push(path);
            }
        } else if name.starts_with(".tmp-") {
            let age = inp.now.saturating_sub(meta.mtime());
            if age >= TMP_PROFILE_GRACE_SECS {
                plan.profiles.push(path);
            }
        }
    }
    for (name, path, meta) in entries(&inp.gcroots_dir)? {
        if !meta.file_type().is_symlink() {
            continue;
        }
        if let Some(hash) = gcroot_profile_hash(&name) {
            if !kept.contains(hash) && !referenced.contains(hash) {
                plan.gcroots.push(path);
            }
        }
    }
    Ok(())
}

/// What `sys gc` would remove from agentd's directories (no Nix store).
pub fn plan(inp: &Inputs) -> io::Result<Plan> {
    let mut plan = Plan::default();
    plan_leftovers(inp, &mut plan)?;
    // Emptied snapshot directories go after their contents.
    let mut snaps = Plan::default();
    plan_snapshots(inp, &mut snaps)?;
    plan.snapshots = snaps.snapshots;
    plan.leftovers.extend(snaps.leftovers);
    plan_profiles(inp, &mut plan)?;
    Ok(plan)
}

/// Whether `path` is a btrfs subvolume (not following links).
pub fn is_subvolume(path: &Path) -> bool {
    std::fs::symlink_metadata(path).is_ok_and(|m| m.is_dir() && m.ino() == BTRFS_SUBVOLUME_INO)
}

/// Removes one entry without following symlinks: a link or file is
/// unlinked, a directory removed with its contents.
pub fn remove_entry(path: &Path) -> io::Result<()> {
    let meta = match std::fs::symlink_metadata(path) {
        Ok(m) => m,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(()),
        Err(e) => return Err(e),
    };
    if meta.is_dir() {
        std::fs::remove_dir_all(path)
    } else {
        std::fs::remove_file(path)
    }
}

/// Root file system use in percent.
pub fn root_percent() -> f32 {
    match rustix::fs::statvfs("/") {
        Ok(st) if st.f_blocks > 0 => {
            let used = st.f_blocks.saturating_sub(st.f_bfree);
            (used as f64 * 100.0 / st.f_blocks as f64) as f32
        }
        _ => 0.0,
    }
}

/// Root file system bytes in use.
fn root_used_bytes() -> u64 {
    rustix::fs::statvfs("/")
        .map(|st| {
            st.f_blocks
                .saturating_sub(st.f_bfree)
                .saturating_mul(st.f_frsize)
        })
        .unwrap_or(0)
}

/// `1.2 GiB`.
pub fn human_bytes(bytes: u64) -> String {
    const UNITS: [&str; 5] = ["bytes", "KiB", "MiB", "GiB", "TiB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} bytes")
    } else {
        format!("{value:.1} {}", UNITS[unit])
    }
}

// ------------------------------------------------------------- daemon

async fn btrfs_delete(path: &Path) -> Result<(), RpcError> {
    let mut cmd = tokio::process::Command::new("btrfs");
    cmd.arg("subvolume").arg("delete").arg(path);
    util::run(cmd, &format!("btrfs subvolume delete {}", path.display()))
        .await
        .map(drop)
}

/// Removes a directory that may be a btrfs subvolume.
async fn remove_tree(path: &Path) -> Result<(), RpcError> {
    if is_subvolume(path) {
        match btrfs_delete(path).await {
            Ok(()) => return Ok(()),
            Err(e) => {
                tracing::debug!(path = %path.display(), error = %e.message, "btrfs delete; trying a plain removal")
            }
        }
    }
    let p = path.to_path_buf();
    tokio::task::spawn_blocking(move || remove_entry(&p))
        .await
        .map_err(|e| util::failed(format!("removing {}: {e}", path.display())))?
        .map_err(|e| util::failed(format!("removing {}: {e}", path.display())))
}

impl Daemon {
    fn gc_inputs(&self) -> Result<Inputs, RpcError> {
        let records = self.db()?.list()?;
        let retention_days = self
            .db()?
            .setting("snap.retention_days")?
            .value
            .parse::<u32>()
            .unwrap_or(14);
        let store = crate::snapshot::Store::open(&self.cfg.db_path())
            .map_err(|e| util::failed(format!("snapshot database: {e}")))?;
        let mut newest_rows = HashMap::new();
        for rec in &records {
            if let Ok(Some(latest)) = store.latest(&rec.info.name) {
                newest_rows.insert(rec.info.name.id(), latest.info.id);
            }
        }
        let profiles_dir = self.cfg.profiles_dir();
        Ok(Inputs {
            snapshots_dir: self.cfg.snapshots_dir(),
            per_worktree_dirs: vec![
                self.cfg.worktrees_dir(),
                self.cfg.state_dir.join("state"),
                self.cfg.proxy_dir.clone(),
                self.cfg.agent_dir.clone(),
                profiles_dir.join("worktrees"),
            ],
            gcroots_dir: self.cfg.gcroots_dir.clone(),
            profiles_dir,
            existing: records.iter().map(|r| r.info.name.id()).collect(),
            newest_rows,
            now: util::now(),
            retention_days,
        })
    }

    /// `sys.gc`.
    pub async fn sys_gc(&self, p: SysGcParams) -> Result<GcReport, RpcError> {
        let before = root_percent();
        // No worktree is created, started or removed meanwhile, so nothing
        // planned here comes back into use.
        let guard = self.lifecycle.lock().await;
        let inputs = self.gc_inputs()?;
        let plan = tokio::task::spawn_blocking(move || plan(&inputs))
            .await
            .map_err(|e| util::failed(format!("planning gc: {e}")))?
            .map_err(util::io_failed("planning gc"))?;
        let mut report = GcReport {
            dry_run: p.dry_run,
            snapshots: plan.snapshots.iter().map(SnapVictim::label).collect(),
            worktrees: plan
                .leftovers
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            profiles: plan
                .profiles
                .iter()
                .map(|p| p.display().to_string())
                .collect(),
            store_bytes_freed: 0,
            disk_percent_before: before,
            disk_percent_after: before,
        };
        if p.dry_run {
            return Ok(report);
        }
        self.gc_apply(&plan).await;
        drop(guard);
        report.store_bytes_freed = self.collect_store_garbage().await;
        report.disk_percent_after = root_percent();
        tracing::info!(
            snapshots = report.snapshots.len(),
            leftovers = report.worktrees.len(),
            profiles = report.profiles.len(),
            store_bytes_freed = report.store_bytes_freed,
            "gc finished"
        );
        Ok(report)
    }

    /// Removes what the plan lists; failures are logged and skipped.
    async fn gc_apply(&self, plan: &Plan) {
        let store = crate::snapshot::Store::open(&self.cfg.db_path()).ok();
        for v in &plan.snapshots {
            if let Some(path) = &v.path {
                if let Err(e) = remove_tree(path).await {
                    tracing::warn!(snapshot = %v.label(), error = %e.message, "gc: removing snapshot");
                    continue;
                }
            }
            if let Some(index) = &v.index {
                if let Err(e) = remove_entry(index) {
                    tracing::warn!(path = %index.display(), error = %e, "gc: removing index copy");
                }
            }
            if let Some(store) = &store {
                if let Err(e) = store.delete(&v.worktree, &v.id) {
                    tracing::warn!(snapshot = %v.label(), error = %e, "gc: removing snapshot row");
                }
            }
            tracing::info!(snapshot = %v.label(), "gc: snapshot removed");
        }
        for path in &plan.leftovers {
            match remove_tree(path).await {
                Ok(()) => tracing::info!(path = %path.display(), "gc: leftover removed"),
                Err(e) => tracing::warn!(error = %e.message, "gc: removing leftover"),
            }
        }
        for path in plan.profiles.iter().chain(&plan.gcroots) {
            match remove_entry(path) {
                Ok(()) => tracing::info!(path = %path.display(), "gc: profile entry removed"),
                Err(e) => {
                    tracing::warn!(path = %path.display(), error = %e, "gc: removing profile entry");
                }
            }
        }
    }

    /// `nix-collect-garbage` (without `-d`); bytes freed, 0 on failure.
    async fn collect_store_garbage(&self) -> u64 {
        let cmd = tokio::process::Command::new("nix-collect-garbage");
        match util::run(cmd, "nix-collect-garbage").await {
            Ok(out) => parse_freed(&out),
            Err(e) => {
                tracing::warn!(error = %e.message, "gc: nix-collect-garbage");
                0
            }
        }
    }

    /// Runs `sys gc` when `/` is over [`AUTO_THRESHOLD_PERCENT`] and
    /// records a `disk` event (no notification, ADR 0011).
    pub async fn auto_gc(&self) {
        let percent = root_percent();
        if !over_threshold(percent) {
            return;
        }
        let used_before = root_used_bytes();
        match self.sys_gc(SysGcParams { dry_run: false }).await {
            Ok(report) => {
                let freed = used_before.saturating_sub(root_used_bytes());
                let message = format!(
                    "gc ran automatically (/ at {percent:.0}%), freed {}: {} snapshots, {} leftovers, {} profiles, {} from the Nix store; / now at {:.0}%",
                    human_bytes(freed),
                    report.snapshots.len(),
                    report.worktrees.len(),
                    report.profiles.len(),
                    human_bytes(report.store_bytes_freed),
                    report.disk_percent_after,
                );
                if let Err(e) = self
                    .collector
                    .record(None, "disk", Severity::Warning, &message)
                {
                    tracing::warn!(error = %e.message, "recording gc event");
                }
                tracing::warn!("{message}");
            }
            Err(e) => tracing::warn!(error = %e.message, "automatic gc failed"),
        }
    }

    /// Checks the root file system every [`AUTO_EVERY`] (the first time a
    /// minute after start).
    pub fn spawn_auto_gc(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_secs(60)).await;
            let mut tick = tokio::time::interval(AUTO_EVERY);
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            loop {
                tick.tick().await;
                let Some(daemon) = weak.upgrade() else {
                    return;
                };
                daemon.auto_gc().await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::symlink;

    type R = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn snapshot_names() {
        assert_eq!(
            parse_snap_name("100-2"),
            Some(SnapName {
                ts: 100,
                n: 2,
                removed: false
            })
        );
        assert_eq!(
            parse_snap_name("removed-7").map(|s| (s.ts, s.removed)),
            Some((7, true))
        );
        for bad in [
            "",
            "1",
            "-1",
            "1-",
            "a-1",
            "removed-",
            "removed-x",
            "1-1.index",
        ] {
            assert_eq!(parse_snap_name(bad), None, "{bad}");
        }
        // removed-<ts> is newer than every snapshot of the same second.
        assert!(parse_snap_name("removed-5") > parse_snap_name("5-9"));
    }

    #[test]
    fn ids_and_hashes() {
        assert_eq!(name_of_id("a_b").map(|n| n.to_string()), Some("a/b".into()));
        assert_eq!(name_of_id("ok"), WtName::parse("ok").ok());
        for bad in ["", ".tmp", "A", "a__b", "_a", "a.tmp"] {
            assert_eq!(name_of_id(bad), None, "{bad}");
        }
        let h = "0123456789abcdef".repeat(4);
        assert_eq!(gcroot_profile_hash(&format!("{h}-3")), Some(h.as_str()));
        assert_eq!(gcroot_profile_hash(&format!("mcp-{h}-0")), None);
        assert_eq!(gcroot_profile_hash("abc-1"), None);
    }

    #[test]
    fn retention() {
        assert!(expired(0, 0, 0), "0 days: everything is expired");
        assert!(!expired(100, 100 + DAY - 1, 1));
        assert!(expired(100, 100 + DAY, 1));
        assert!(over_threshold(85.5));
        assert!(!over_threshold(85.0));
    }

    #[test]
    fn freed_bytes_from_nix_output() {
        assert_eq!(
            parse_freed("deleting '/nix/store/x'\n3 store paths deleted, 1.50 MiB freed\n"),
            1_572_864
        );
        assert_eq!(parse_freed("0 store paths deleted, 0.00 MiB freed"), 0);
        assert_eq!(parse_freed("2 store paths deleted, 10 bytes freed"), 10);
        assert_eq!(
            parse_freed("1 store paths deleted, 2.00 GiB freed"),
            2 * 1024 * 1024 * 1024
        );
        assert_eq!(parse_freed("garbage"), 0);
        assert_eq!(human_bytes(512), "512 bytes");
        assert_eq!(human_bytes(1536), "1.5 KiB");
    }

    struct Tree {
        _tmp: tempfile::TempDir,
        root: PathBuf,
    }

    impl Tree {
        fn new() -> std::io::Result<Self> {
            let tmp = tempfile::tempdir()?;
            let root = tmp.path().to_path_buf();
            for d in [
                "snapshots",
                "worktrees",
                "state",
                "proxy",
                "agent",
                "profiles",
                "gcroots",
            ] {
                std::fs::create_dir_all(root.join(d))?;
            }
            Ok(Self { _tmp: tmp, root })
        }

        fn p(&self, rel: &str) -> PathBuf {
            self.root.join(rel)
        }

        fn mkdir(&self, rel: &str) -> std::io::Result<()> {
            std::fs::create_dir_all(self.p(rel))
        }

        fn touch(&self, rel: &str) -> std::io::Result<()> {
            std::fs::write(self.p(rel), b"x")
        }

        fn inputs(&self, existing: &[&str], now: i64, days: u32) -> Inputs {
            Inputs {
                snapshots_dir: self.p("snapshots"),
                per_worktree_dirs: vec![
                    self.p("worktrees"),
                    self.p("state"),
                    self.p("proxy"),
                    self.p("agent"),
                    self.p("profiles/worktrees"),
                ],
                profiles_dir: self.p("profiles"),
                gcroots_dir: self.p("gcroots"),
                existing: existing.iter().map(|s| (*s).to_owned()).collect(),
                newest_rows: HashMap::new(),
                now,
                retention_days: days,
            }
        }
    }

    fn labels(plan: &Plan) -> Vec<String> {
        let mut l: Vec<String> = plan.snapshots.iter().map(SnapVictim::label).collect();
        l.sort();
        l
    }

    #[test]
    fn snapshots_past_retention_go_but_never_the_newest() -> R {
        let t = Tree::new()?;
        let now = 100 * DAY;
        let old = now - 20 * DAY;
        for s in [
            format!("{old}-1"),
            format!("{old}-2"),
            format!("{}-1", now - DAY),
        ] {
            t.mkdir(&format!("snapshots/a/{s}"))?;
        }
        t.touch(&format!("snapshots/a/{old}-1.index"))?;
        t.mkdir("snapshots/a/not-ours")?;
        let plan = plan(&t.inputs(&["a"], now, 14))?;
        assert_eq!(labels(&plan), [format!("a/{old}-1"), format!("a/{old}-2")]);
        let first = plan
            .snapshots
            .iter()
            .find(|v| v.id == format!("{old}-1"))
            .ok_or("missing")?;
        assert_eq!(
            first.index,
            Some(t.p(&format!("snapshots/a/{old}-1.index")))
        );
        assert!(plan.leftovers.is_empty(), "{:?}", plan.leftovers);

        // 0 days: everything except the newest.
        let plan = plan_fn(&t.inputs(&["a"], now, 0))?;
        assert_eq!(plan.snapshots.len(), 2);

        // The newest snapshot with a row stays too, even if it is older.
        let mut inp = t.inputs(&["a"], now, 0);
        inp.newest_rows.insert("a".into(), format!("{old}-2"));
        let plan = plan_fn(&inp)?;
        assert_eq!(labels(&plan), [format!("a/{old}-1")]);
        Ok(())
    }

    fn plan_fn(inp: &Inputs) -> io::Result<Plan> {
        plan(inp)
    }

    #[test]
    fn removed_worktrees_lose_everything_once_expired() -> R {
        let t = Tree::new()?;
        let now = 100 * DAY;
        t.mkdir(&format!("snapshots/gone/{}-1", now - 30 * DAY))?;
        t.touch(&format!("snapshots/gone/{}-1.index", now - 30 * DAY))?;
        t.mkdir(&format!("snapshots/gone/removed-{}", now - 20 * DAY))?;
        t.mkdir(&format!("snapshots/young/removed-{}", now - DAY))?;
        let plan = plan(&t.inputs(&[], now, 14))?;
        assert_eq!(
            labels(&plan),
            [
                format!("gone/{}-1", now - 30 * DAY),
                format!("gone/removed-{}", now - 20 * DAY)
            ]
        );
        assert_eq!(plan.leftovers, [t.p("snapshots/gone")]);
        Ok(())
    }

    #[test]
    fn leftovers_are_entries_of_worktrees_without_a_record() -> R {
        let t = Tree::new()?;
        for d in [
            "worktrees/ghost",
            "worktrees/live",
            "state/ghost",
            "state/live_child",
        ] {
            t.mkdir(d)?;
        }
        t.mkdir("proxy/ghost_x")?;
        t.mkdir("worktrees/.hidden")?;
        t.touch("state/NOT_AN_ID")?;
        let plan = plan(&t.inputs(&["live", "live_child"], 0, 14))?;
        let mut got = plan.leftovers.clone();
        got.sort();
        assert_eq!(
            got,
            [
                t.p("proxy/ghost_x"),
                t.p("state/ghost"),
                t.p("worktrees/ghost")
            ]
        );
        Ok(())
    }

    #[test]
    fn unreferenced_profiles_and_their_roots_go() -> R {
        let t = Tree::new()?;
        let h = |c: char| c.to_string().repeat(64);
        let (used, by_wt, unused, gone_wt) = (h('a'), h('b'), h('c'), h('d'));
        for x in [&used, &by_wt, &unused, &gone_wt] {
            t.mkdir(&format!("profiles/{x}/bin"))?;
            symlink("/nix/store/x", t.p(&format!("gcroots/{x}-0")))?;
        }
        symlink("/nix/store/y", t.p(&format!("gcroots/mcp-{unused}-0")))?;
        t.mkdir("profiles/projects/p1")?;
        symlink(
            t.p(&format!("profiles/{used}")),
            t.p("profiles/projects/p1/gen-1"),
        )?;
        symlink("gen-1", t.p("profiles/projects/p1/current"))?;
        t.mkdir("profiles/worktrees")?;
        symlink(
            t.p(&format!("profiles/{by_wt}")),
            t.p("profiles/worktrees/w"),
        )?;
        symlink(
            t.p(&format!("profiles/{gone_wt}")),
            t.p("profiles/worktrees/old"),
        )?;
        // Old unfinished build: removed; a fresh one would be kept.
        t.mkdir("profiles/.tmp-abc-1-0")?;
        let plan = plan(&t.inputs(&["w"], util::now() + 2 * TMP_PROFILE_GRACE_SECS, 14))?;
        let mut profiles = plan.profiles.clone();
        profiles.sort();
        assert_eq!(
            profiles,
            [
                t.p("profiles/.tmp-abc-1-0"),
                t.p(&format!("profiles/{unused}")),
                t.p(&format!("profiles/{gone_wt}")),
            ]
        );
        let mut roots = plan.gcroots.clone();
        roots.sort();
        assert_eq!(
            roots,
            [
                t.p(&format!("gcroots/{unused}-0")),
                t.p(&format!("gcroots/{gone_wt}-0"))
            ]
        );
        assert_eq!(plan.leftovers, [t.p("profiles/worktrees/old")]);
        Ok(())
    }

    #[test]
    fn removal_never_follows_symlinks() -> R {
        let t = Tree::new()?;
        t.mkdir("outside/keep")?;
        t.touch("outside/keep/file")?;
        t.mkdir("worktrees/ghost")?;
        symlink(t.p("outside"), t.p("worktrees/ghost/link"))?;
        symlink(t.p("outside"), t.p("state/ghost"))?;
        let plan = plan(&t.inputs(&[], 0, 14))?;
        for path in &plan.leftovers {
            remove_entry(path)?;
        }
        assert!(!t.p("worktrees/ghost").exists());
        assert!(t.p("state/ghost").symlink_metadata().is_err());
        assert!(t.p("outside/keep/file").exists());
        Ok(())
    }
}
