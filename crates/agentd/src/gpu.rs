//! GPU queue (docs/spec.md §14 "GPU", ADR 0012 "GPU queue").
//!
//! Worktrees whose trusted `project.toml` (base commit, ADR 0008) says
//! `[resources] gpu = true` get one GPU each. With none free they wait in
//! status `queued`, in the order they were queued, and start when a GPU is
//! released (the worktree stops, finishes, fails or is removed).
//!
//! State lives in two tables of `agentd.db`, so assignments and the queue
//! survive an agentd restart. A background task reconciles them with the
//! worktrees' statuses and starts the next queued worktree; every lifecycle
//! change that may free a GPU wakes it.
//!
//! The inventory comes from `nvidia-smi` (indices `0..n`), or from
//! `gpu.fake_devices` in agentd.toml for tests (`fake0`, `fake1`, …).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::Duration;

use neurox_core::api::{error_code, GpuStatus, SystemStatus, WtStatus};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection, OptionalExtension};

use crate::config::Config;
use crate::daemon::Daemon;
use crate::db::{StatusChange, WtRecord};
use crate::util;

pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS gpu_assignments (
    gpu         INTEGER PRIMARY KEY,
    worktree    TEXT NOT NULL UNIQUE,
    assigned_at INTEGER NOT NULL
);
CREATE TABLE IF NOT EXISTS gpu_queue (
    seq        INTEGER PRIMARY KEY AUTOINCREMENT,
    worktree   TEXT NOT NULL UNIQUE,
    resume     INTEGER NOT NULL,
    queued_at  INTEGER NOT NULL
);
";

/// How often the queue is reconciled even without a wake-up.
const RECONCILE_EVERY: Duration = Duration::from_secs(30);
/// How long `nvidia-smi` may take.
const NVIDIA_SMI_TIMEOUT: Duration = Duration::from_secs(5);

/// Device nodes every CUDA process needs besides `/dev/nvidia<N>`.
pub const SHARED_DEVICES: &[&str] = &["/dev/nvidiactl", "/dev/nvidia-uvm", "/dev/nvidia-uvm-tools"];
/// NixOS puts the user-space driver (libcuda) here.
pub const DRIVER_DIR: &str = "/run/opengl-driver";

/// Host device nodes passed into a sandbox for GPU `index` (bound only if
/// they exist).
pub fn device_nodes(index: u32) -> Vec<String> {
    let mut nodes = vec![format!("/dev/nvidia{index}")];
    nodes.extend(SHARED_DEVICES.iter().map(|d| (*d).to_owned()));
    nodes
}

/// One GPU of the inventory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Device {
    pub index: u32,
    pub name: String,
}

/// A queued worktree.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Waiting {
    pub worktree: String,
    /// Start with the adapter's resume command (it was resumed, not created).
    pub resume: bool,
}

/// `nvidia-smi --query-gpu=index,name --format=csv,noheader`.
pub fn parse_inventory(csv: &str) -> Vec<Device> {
    let mut out: Vec<Device> = csv
        .lines()
        .filter_map(|line| {
            let (index, name) = line.split_once(',')?;
            Some(Device {
                index: index.trim().parse().ok()?,
                name: name.trim().to_owned(),
            })
        })
        .collect();
    out.sort_by_key(|d| d.index);
    out.dedup_by_key(|d| d.index);
    out
}

pub fn fake_inventory(n: u32) -> Vec<Device> {
    (0..n)
        .map(|index| Device {
            index,
            name: format!("fake{index}"),
        })
        .collect()
}

// ------------------------------------------------------- SQL, testable

fn open(db_path: &Path) -> rusqlite::Result<Connection> {
    let conn = Connection::open(db_path)?;
    conn.busy_timeout(Duration::from_secs(5))?;
    conn.execute_batch(SCHEMA)?;
    Ok(conn)
}

pub fn assigned(conn: &Connection, worktree: &str) -> rusqlite::Result<Option<u32>> {
    conn.query_row(
        "SELECT gpu FROM gpu_assignments WHERE worktree = ?1",
        params![worktree],
        |r| r.get(0),
    )
    .optional()
}

/// `(gpu, worktree)` ordered by GPU.
pub fn assignments(conn: &Connection) -> rusqlite::Result<Vec<(u32, String)>> {
    let mut stmt = conn.prepare("SELECT gpu, worktree FROM gpu_assignments ORDER BY gpu")?;
    let rows = stmt.query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?;
    rows.collect()
}

/// The worktree's GPU: the one it already has, else the lowest free one of
/// `inventory`; `None` when all are taken.
pub fn try_assign(
    conn: &mut Connection,
    inventory: &[Device],
    worktree: &str,
    now: i64,
) -> rusqlite::Result<Option<u32>> {
    let tx = conn.transaction()?;
    let mine: Option<u32> = tx
        .query_row(
            "SELECT gpu FROM gpu_assignments WHERE worktree = ?1",
            params![worktree],
            |r| r.get(0),
        )
        .optional()?;
    if mine.is_some() {
        return Ok(mine);
    }
    let used: HashSet<u32> = {
        let mut stmt = tx.prepare("SELECT gpu FROM gpu_assignments")?;
        let rows = stmt.query_map([], |r| r.get::<_, u32>(0))?;
        rows.collect::<rusqlite::Result<_>>()?
    };
    let Some(free) = inventory
        .iter()
        .map(|d| d.index)
        .find(|i| !used.contains(i))
    else {
        return Ok(None);
    };
    tx.execute(
        "INSERT INTO gpu_assignments (gpu, worktree, assigned_at) VALUES (?1, ?2, ?3)",
        params![free, worktree, now],
    )?;
    tx.commit()?;
    Ok(Some(free))
}

pub fn release(conn: &Connection, worktree: &str) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "DELETE FROM gpu_assignments WHERE worktree = ?1",
        params![worktree],
    )? > 0)
}

/// Appends to the queue (a worktree already queued keeps its place).
pub fn enqueue(conn: &Connection, worktree: &str, resume: bool, now: i64) -> rusqlite::Result<()> {
    conn.execute(
        "INSERT INTO gpu_queue (worktree, resume, queued_at) VALUES (?1, ?2, ?3)
         ON CONFLICT (worktree) DO UPDATE SET resume = excluded.resume",
        params![worktree, resume, now],
    )?;
    Ok(())
}

pub fn dequeue(conn: &Connection, worktree: &str) -> rusqlite::Result<bool> {
    Ok(conn.execute(
        "DELETE FROM gpu_queue WHERE worktree = ?1",
        params![worktree],
    )? > 0)
}

/// Queued worktrees, first come first.
pub fn queue(conn: &Connection) -> rusqlite::Result<Vec<Waiting>> {
    let mut stmt = conn.prepare("SELECT worktree, resume FROM gpu_queue ORDER BY seq")?;
    let rows = stmt.query_map([], |r| {
        Ok(Waiting {
            worktree: r.get(0)?,
            resume: r.get(1)?,
        })
    })?;
    rows.collect()
}

/// Drops assignments of worktrees that no longer hold a GPU (not starting,
/// not running) and queue entries of worktrees no longer queued.
/// `status_of` gives each worktree's status; `None` means it is gone.
/// Returns the worktrees whose GPU was released.
pub fn reconcile(
    conn: &Connection,
    status_of: impl Fn(&str) -> Option<WtStatus>,
) -> rusqlite::Result<Vec<String>> {
    let mut released = Vec::new();
    for (_, wt) in assignments(conn)? {
        let holds = matches!(
            status_of(&wt),
            Some(WtStatus::Creating | WtStatus::Running | WtStatus::WaitingApproval)
        );
        if !holds && release(conn, &wt)? {
            released.push(wt);
        }
    }
    for w in queue(conn)? {
        if status_of(&w.worktree) != Some(WtStatus::Queued) {
            dequeue(conn, &w.worktree)?;
        }
    }
    Ok(released)
}

fn db_err(e: rusqlite::Error) -> RpcError {
    util::failed(format!("GPU queue database: {e}"))
}

// ------------------------------------------------------------- the queue

pub struct Gpus {
    db_path: PathBuf,
    fake_devices: u32,
    inventory: OnceLock<Vec<Device>>,
    wake: tokio::sync::Notify,
}

/// What a start may do.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Admission {
    /// The worktree does not ask for a GPU.
    NoGpu,
    /// Start now with this GPU.
    Assigned(u32),
    /// Wait in the queue.
    Queued,
}

impl Gpus {
    pub fn new(cfg: &Config) -> Self {
        Self {
            db_path: cfg.db_path(),
            fake_devices: cfg.gpu.fake_devices,
            inventory: OnceLock::new(),
            wake: tokio::sync::Notify::new(),
        }
    }

    /// The GPUs of this machine, read once.
    pub fn inventory(&self) -> &[Device] {
        self.inventory.get_or_init(|| {
            if self.fake_devices > 0 {
                tracing::info!(
                    count = self.fake_devices,
                    "using fake GPUs (gpu.fake_devices)"
                );
                return fake_inventory(self.fake_devices);
            }
            let devices = query_nvidia_smi();
            if !devices.is_empty() {
                tracing::info!(count = devices.len(), "GPUs found");
            }
            devices
        })
    }

    pub fn is_fake(&self) -> bool {
        self.fake_devices > 0
    }

    fn conn(&self) -> Result<Connection, RpcError> {
        open(&self.db_path).map_err(db_err)
    }

    /// The GPU assigned to `name`, if any.
    pub fn assigned(&self, name: &WtName) -> Option<u32> {
        self.conn()
            .ok()
            .and_then(|c| assigned(&c, name.as_str()).ok().flatten())
    }

    /// Releases `name`'s GPU and wakes the queue.
    pub fn release(&self, name: &WtName) {
        match self.conn().map(|c| release(&c, name.as_str())) {
            Ok(Ok(true)) => tracing::info!(%name, "GPU released"),
            Ok(Ok(false)) => {}
            Ok(Err(e)) => tracing::warn!(%name, error = %e, "releasing GPU"),
            Err(e) => tracing::warn!(%name, error = %e.message, "releasing GPU"),
        }
        self.wake();
    }

    pub fn dequeue(&self, name: &WtName) -> Result<(), RpcError> {
        dequeue(&self.conn()?, name.as_str()).map_err(db_err)?;
        Ok(())
    }

    /// Wakes the background task.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    fn try_assign(&self, name: &WtName) -> Result<Option<u32>, RpcError> {
        let mut conn = self.conn()?;
        try_assign(&mut conn, self.inventory(), name.as_str(), util::now()).map_err(db_err)
    }

    /// Fills `index` and `worktree` of `status.gpus` (and lists fake GPUs).
    pub fn annotate(&self, status: &mut SystemStatus) {
        if self.is_fake() && status.gpus.is_empty() {
            status.gpus = self
                .inventory()
                .iter()
                .map(|d| GpuStatus {
                    name: d.name.clone(),
                    memory_used_bytes: 0,
                    memory_total_bytes: 0,
                    utilization_percent: None,
                    index: Some(d.index),
                    worktree: None,
                })
                .collect();
        }
        let Ok(list) = self.conn().and_then(|c| assignments(&c).map_err(db_err)) else {
            return;
        };
        for (gpu, wt) in list {
            if let Some(g) = status.gpus.iter_mut().find(|g| g.index == Some(gpu)) {
                g.worktree = WtName::parse(&wt).ok();
            }
        }
    }
}

fn query_nvidia_smi() -> Vec<Device> {
    let mut child = match std::process::Command::new("nvidia-smi")
        .args(["--query-gpu=index,name", "--format=csv,noheader"])
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
    {
        Ok(child) => child,
        Err(_) => return Vec::new(), // no NVIDIA driver
    };
    let deadline = std::time::Instant::now() + NVIDIA_SMI_TIMEOUT;
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => {
                let mut out = String::new();
                if let Some(mut stdout) = child.stdout.take() {
                    let _ = std::io::Read::read_to_string(&mut stdout, &mut out);
                }
                return parse_inventory(&out);
            }
            Ok(Some(_)) | Err(_) => return Vec::new(),
            Ok(None) if std::time::Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            Ok(None) => {
                let _ = child.kill();
                let _ = child.wait();
                tracing::warn!("nvidia-smi timed out; no GPUs assumed");
                return Vec::new();
            }
        }
    }
}

// ------------------------------------------------------------- daemon

impl Daemon {
    /// `[resources] gpu` of the trusted manifest (base commit).
    pub(crate) async fn wants_gpu(&self, rec: &WtRecord) -> bool {
        self.trusted_manifest(rec)
            .await
            .ok()
            .flatten()
            .is_some_and(|m| m.resources.gpu)
    }

    /// Decides whether `rec` may start now. Queues it when every GPU is
    /// taken; fails when the machine has no GPU at all.
    pub(crate) async fn gpu_admit(
        &self,
        rec: &WtRecord,
        resume: bool,
    ) -> Result<Admission, RpcError> {
        if !self.wants_gpu(rec).await {
            return Ok(Admission::NoGpu);
        }
        let name = &rec.info.name;
        if self.gpus.inventory().is_empty() {
            return Err(RpcError::new(
                error_code::FAILED,
                "project.toml asks for a GPU ([resources] gpu = true) but this machine has none",
            ));
        }
        // First come, first served: a worktree does not overtake the queue.
        let ahead = self
            .gpus
            .conn()
            .and_then(|c| queue(&c).map_err(db_err))?
            .into_iter()
            .any(|w| w.worktree != name.as_str());
        if !ahead {
            if let Some(gpu) = self.gpus.try_assign(name)? {
                return Ok(Admission::Assigned(gpu));
            }
        }
        enqueue(&self.gpus.conn()?, name.as_str(), resume, util::now()).map_err(db_err)?;
        Ok(Admission::Queued)
    }

    /// Records that `name` waits for a GPU.
    pub(crate) fn mark_queued(&self, name: &WtName) -> Result<neurox_core::api::WtInfo, RpcError> {
        let info = self
            .db()?
            .transition(name, WtStatus::Queued, util::now(), StatusChange::default())?
            .info;
        self.db()?
            .add_event(name, util::now(), "gpu", "waiting for a free GPU")?;
        tracing::info!(%name, "queued for a GPU");
        Ok(info)
    }

    /// Releases GPUs nobody uses and starts queued worktrees while GPUs are
    /// free. Takes the lifecycle lock.
    pub async fn gpu_dispatch(self: &Arc<Self>) {
        let _guard = self.lifecycle.lock().await;
        let Ok(records) = self.db().and_then(|db| db.list().map_err(RpcError::from)) else {
            return;
        };
        let statuses: std::collections::HashMap<String, WtStatus> = records
            .iter()
            .map(|r| (r.info.name.as_str().to_owned(), r.info.status))
            .collect();
        let waiting = match self.gpus.conn().and_then(|c| {
            reconcile(&c, |wt| statuses.get(wt).copied()).map_err(db_err)?;
            queue(&c).map_err(db_err)
        }) {
            Ok(w) => w,
            Err(e) => {
                tracing::warn!(error = %e.message, "GPU queue");
                return;
            }
        };
        for w in waiting {
            let Ok(name) = WtName::parse(&w.worktree) else {
                continue;
            };
            let gpu = match self.gpus.try_assign(&name) {
                Ok(Some(gpu)) => gpu,
                Ok(None) => break, // all taken; the order is kept
                Err(e) => {
                    tracing::warn!(%name, error = %e.message, "assigning GPU");
                    break;
                }
            };
            let _ = self.gpus.dequeue(&name);
            let Ok(rec) = self
                .db()
                .and_then(|db| db.get(&name).map_err(RpcError::from))
            else {
                self.gpus.release(&name);
                continue;
            };
            let now = util::now();
            match self.start_agent(&rec, w.resume).await {
                Ok(()) => {
                    let change = StatusChange {
                        boot_id: Some(self.boot_id.clone()),
                        ..Default::default()
                    };
                    if let Ok(mut db) = self.db() {
                        let _ = db.transition(&name, WtStatus::Running, now, change);
                        let _ = db.add_event(&name, now, "gpu", &format!("GPU {gpu} assigned"));
                    }
                    tracing::info!(%name, gpu, "queued worktree started");
                }
                Err(e) => {
                    let _ = self.db().map(|mut db| {
                        let change = StatusChange {
                            error: Some(e.message.clone()),
                            ..Default::default()
                        };
                        db.transition(&name, WtStatus::Failed, now, change)
                    });
                    if let Ok(c) = self.gpus.conn() {
                        let _ = release(&c, name.as_str());
                    }
                    tracing::warn!(%name, error = %e.message, "starting queued worktree");
                }
            }
        }
    }

    /// Runs [`Daemon::gpu_dispatch`] on every wake-up and every 30 s.
    pub fn spawn_gpu_queue(self: &Arc<Self>) {
        let weak = Arc::downgrade(self);
        tokio::spawn(async move {
            loop {
                let Some(daemon) = weak.upgrade() else {
                    return;
                };
                daemon.gpu_dispatch().await;
                // A wake-up sent meanwhile is kept as a permit (notify_one).
                let _ = tokio::time::timeout(RECONCILE_EVERY, daemon.gpus.wake.notified()).await;
            }
        });
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    fn conn() -> rusqlite::Result<Connection> {
        let c = Connection::open_in_memory()?;
        c.execute_batch(SCHEMA)?;
        Ok(c)
    }

    #[test]
    fn inventory_parsing_and_fakes() {
        let inv = parse_inventory("1, Tesla T4\n0, NVIDIA GeForce RTX 4090\n\nbad\n");
        assert_eq!(inv.iter().map(|d| d.index).collect::<Vec<_>>(), [0, 1]);
        assert_eq!(inv[1].name, "Tesla T4");
        let fake = fake_inventory(2);
        assert_eq!(
            fake[1],
            Device {
                index: 1,
                name: "fake1".into()
            }
        );
        assert!(fake_inventory(0).is_empty());
        assert_eq!(
            device_nodes(3),
            [
                "/dev/nvidia3",
                "/dev/nvidiactl",
                "/dev/nvidia-uvm",
                "/dev/nvidia-uvm-tools"
            ]
        );
    }

    #[test]
    fn one_gpu_per_worktree_lowest_first() -> R {
        let mut c = conn()?;
        let inv = fake_inventory(2);
        assert_eq!(try_assign(&mut c, &inv, "a", 1)?, Some(0));
        assert_eq!(try_assign(&mut c, &inv, "a", 2)?, Some(0), "idempotent");
        assert_eq!(try_assign(&mut c, &inv, "b", 3)?, Some(1));
        assert_eq!(try_assign(&mut c, &inv, "c", 4)?, None);
        assert!(release(&c, "a")?);
        assert!(!release(&c, "a")?);
        assert_eq!(try_assign(&mut c, &inv, "c", 5)?, Some(0));
        assert_eq!(assignments(&c)?, [(0, "c".to_owned()), (1, "b".to_owned())]);
        assert_eq!(try_assign(&mut c, &[], "d", 6)?, None, "no GPUs at all");
        Ok(())
    }

    #[test]
    fn queue_keeps_arrival_order() -> R {
        let c = conn()?;
        enqueue(&c, "b", false, 1)?;
        enqueue(&c, "a", true, 2)?;
        enqueue(&c, "c", false, 3)?;
        enqueue(&c, "b", true, 4)?; // already queued: keeps its place
        let order: Vec<_> = queue(&c)?
            .into_iter()
            .map(|w| (w.worktree, w.resume))
            .collect();
        assert_eq!(
            order,
            [
                ("b".to_owned(), true),
                ("a".to_owned(), true),
                ("c".to_owned(), false)
            ]
        );
        assert!(dequeue(&c, "a")?);
        assert_eq!(queue(&c)?.len(), 2);
        Ok(())
    }

    #[test]
    fn release_lets_the_next_in_line_start() -> R {
        let mut c = conn()?;
        let inv = fake_inventory(1);
        assert_eq!(try_assign(&mut c, &inv, "first", 1)?, Some(0));
        enqueue(&c, "second", false, 2)?;
        enqueue(&c, "third", false, 3)?;
        let mut statuses = std::collections::HashMap::from([
            ("first".to_owned(), WtStatus::Running),
            ("second".to_owned(), WtStatus::Queued),
            ("third".to_owned(), WtStatus::Queued),
        ]);
        // Nothing changes while the first one runs.
        assert!(reconcile(&c, |w| statuses.get(w).copied())?.is_empty());
        let next = queue(&c)?.into_iter().next().ok_or("empty queue")?;
        assert_eq!(try_assign(&mut c, &inv, &next.worktree, 4)?, None);

        // The first one stops: its GPU goes to the second, not the third.
        statuses.insert("first".into(), WtStatus::Paused);
        assert_eq!(reconcile(&c, |w| statuses.get(w).copied())?, ["first"]);
        let next = queue(&c)?.into_iter().next().ok_or("empty queue")?;
        assert_eq!(next.worktree, "second");
        assert_eq!(try_assign(&mut c, &inv, &next.worktree, 5)?, Some(0));
        dequeue(&c, "second")?;

        // A queued worktree that was stopped or removed leaves the queue.
        statuses.remove("third");
        reconcile(&c, |w| statuses.get(w).copied())?;
        assert!(queue(&c)?.is_empty());
        // A starting worktree keeps its GPU.
        statuses.insert("second".into(), WtStatus::Creating);
        assert!(reconcile(&c, |w| statuses.get(w).copied())?.is_empty());
        Ok(())
    }

    #[test]
    fn fake_gpus_are_listed_with_their_worktree() -> R {
        let dir = tempfile::tempdir()?;
        let cfg = Config {
            state_dir: dir.path().to_path_buf(),
            gpu: crate::config::GpuConfig { fake_devices: 2 },
            ..Default::default()
        };
        let gpus = Gpus::new(&cfg);
        assert_eq!(gpus.inventory().len(), 2);
        let a = WtName::parse("a")?;
        assert_eq!(gpus.try_assign(&a)?, Some(0));
        assert_eq!(gpus.assigned(&a), Some(0));
        let mut status = SystemStatus {
            cpu_percent: 0.0,
            memory_used_bytes: 0,
            memory_total_bytes: 0,
            disks: vec![],
            gpus: vec![],
            pressure: Default::default(),
            recent: vec![],
        };
        gpus.annotate(&mut status);
        assert_eq!(status.gpus.len(), 2);
        assert_eq!(status.gpus[0].name, "fake0");
        assert_eq!(status.gpus[0].worktree, Some(a.clone()));
        assert_eq!(status.gpus[1].worktree, None);
        gpus.release(&a);
        assert_eq!(gpus.assigned(&a), None);
        Ok(())
    }
}
