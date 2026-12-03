//! State collection (docs/spec.md §10 "상태 출처", ADR 0006): cgroup
//! `memory.events`, `/dev/kmsg`, PSI, `/proc`, disk usage, GPU.
//!
//! OWNER: M2 subagent "events". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.
//!
//! The parsers live in [`parse`] and are pure; this module reads the files,
//! keeps the little state needed between samples and stores events in the
//! `sys_events` table of the main database (own connection, WAL).

pub mod parse;

use std::collections::HashMap;
use std::io::{Read, Seek, SeekFrom};
use std::os::unix::fs::MetadataExt;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use neurox_core::agent_api::{
    AgentContext, AgentEventsParams, GpuSummary, ProcessInfo, ShellInfo, SystemSummary,
};
use neurox_core::api::{
    DiskUsage, GpuStatus, Pressure, Severity, SysEvent, SysEventsParams, SystemStatus,
};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use rusqlite::{params, Connection};

use crate::config::Config;
use crate::util;
use parse::{CpuTimes, KernelEvent, OomTracker, RateLimiter};

/// Tables owned by this module; executed by `Db::open`.
pub const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS sys_events (
    id       INTEGER PRIMARY KEY AUTOINCREMENT,
    ts       INTEGER NOT NULL,
    worktree TEXT,
    kind     TEXT NOT NULL,
    severity TEXT NOT NULL,
    message  TEXT NOT NULL
);
CREATE INDEX IF NOT EXISTS sys_events_by_ts ON sys_events (ts);
";

/// Lists live worktrees and their systemd scope units.
pub type UnitLister = Arc<dyn Fn() -> Vec<(WtName, String)> + Send + Sync>;

/// PSI avg10 at or above this is a warning (percent).
pub const PRESSURE_THRESHOLD: f32 = 60.0;
/// Disk usage at or above this is a warning (percent).
pub const DISK_THRESHOLD: u64 = 90;
const PRESSURE_EVERY: Duration = Duration::from_secs(300);
const DISK_EVERY: Duration = Duration::from_secs(1800);
const KERNEL_ERROR_EVERY: Duration = Duration::from_secs(60);
/// Window of `status().recent`.
const STATUS_RECENT_SECS: i64 = 600;
/// Window and size of `context().events`.
const CONTEXT_RECENT_SECS: i64 = 900;
const CONTEXT_MAX_EVENTS: usize = 10;
const DEFAULT_EVENTS_SINCE: i64 = 3600;
const DEFAULT_LIMIT: u32 = 200;
const MAX_LIMIT: u32 = 1000;
/// How long `nvidia-smi` may take.
const GPU_TIMEOUT: Duration = Duration::from_secs(3);

/// Where the collector reads from; overridable for tests.
#[derive(Debug, Clone)]
pub struct Sources {
    /// Directory holding the worktree scopes (`<root>/<unit>/memory.events`).
    pub cgroup_root: PathBuf,
    /// `/proc`.
    pub proc_root: PathBuf,
    /// `/dev/kmsg`.
    pub kmsg: PathBuf,
    /// Mount points whose usage is watched (duplicates of one file system are
    /// reported once).
    pub disks: Vec<PathBuf>,
    /// `nvidia-smi`, looked up in `PATH` when relative.
    pub nvidia_smi: PathBuf,
}

impl Sources {
    pub fn system(cfg: &Config) -> Self {
        Self {
            cgroup_root: PathBuf::from("/sys/fs/cgroup/system.slice"),
            proc_root: PathBuf::from("/proc"),
            kmsg: PathBuf::from("/dev/kmsg"),
            disks: vec![PathBuf::from("/"), cfg.state_dir.clone()],
            nvidia_smi: PathBuf::from("nvidia-smi"),
        }
    }
}

#[derive(Debug, Default)]
struct CpuState {
    last: Option<(Instant, CpuTimes)>,
    percent: f32,
}

#[derive(Debug, Default)]
struct State {
    oom: OomTracker,
    limits: RateLimiter,
    /// Counter increases waiting for a matching kmsg line:
    /// worktree → (new kills, first seen).
    pending: HashMap<WtName, (u64, i64)>,
}

pub struct Collector {
    db_path: PathBuf,
    sources: Sources,
    conn: Mutex<Option<Connection>>,
    cpu: Mutex<CpuState>,
    state: Mutex<State>,
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    // A panic while holding one of these locks leaves plain data behind,
    // which is still usable.
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

fn db_err(e: rusqlite::Error) -> RpcError {
    util::failed(format!("system events database: {e}"))
}

impl Collector {
    pub fn new(cfg: &Config) -> Self {
        Self::with_sources(cfg.db_path(), Sources::system(cfg))
    }

    /// A collector on an arbitrary database and set of sources (tests).
    pub fn with_sources(db_path: PathBuf, sources: Sources) -> Self {
        Self {
            db_path,
            sources,
            conn: Mutex::new(None),
            cpu: Mutex::new(CpuState::default()),
            state: Mutex::new(State::default()),
        }
    }

    /// Starts background sampling. Must be called inside the tokio runtime.
    pub fn spawn(self: &Arc<Self>, units: UnitLister) {
        // /dev/kmsg reads block forever; a plain thread keeps them off the
        // runtime and does not delay its shutdown.
        let this = Arc::clone(self);
        let lister = Arc::clone(&units);
        if let Err(e) = std::thread::Builder::new()
            .name("kmsg".into())
            .spawn(move || this.kmsg_loop(&lister))
        {
            tracing::warn!(error = %e, "cannot start the kernel log reader");
        }

        let this = Arc::clone(self);
        tokio::spawn(async move {
            let mut tick = tokio::time::interval(Duration::from_secs(1));
            tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            let mut n: u64 = 0;
            loop {
                tick.tick().await;
                let this = Arc::clone(&this);
                let units = Arc::clone(&units);
                let round = n;
                if let Err(e) = tokio::task::spawn_blocking(move || this.poll(round, &units)).await
                {
                    tracing::warn!(error = %e, "state poll failed");
                }
                n = n.wrapping_add(1);
            }
        });
    }

    /// Checks one worktree's cgroup right now (e.g. before answering an
    /// agent whose command just failed), so a fresh OOM kill is recorded.
    pub async fn scan_worktree(&self, name: &WtName, unit: &str) {
        let new = self.check_unit(name, unit);
        if new == 0 && !self.has_pending(name) {
            return;
        }
        // The kernel logs the kill before it bumps the counter, but our
        // reader thread may not have handled the line yet.
        tokio::time::sleep(Duration::from_millis(200)).await;
        self.settle_pending(util::now(), true);
    }

    /// Records an event raised elsewhere in agentd (budget, retry limit...).
    pub fn record(
        &self,
        worktree: Option<&WtName>,
        kind: &str,
        severity: Severity,
        message: &str,
    ) -> Result<SysEvent, RpcError> {
        self.record_at(util::now(), worktree, kind, severity, message)
    }

    /// [`Collector::record`] with an explicit time.
    pub fn record_at(
        &self,
        ts: i64,
        worktree: Option<&WtName>,
        kind: &str,
        severity: Severity,
        message: &str,
    ) -> Result<SysEvent, RpcError> {
        let id = self.with_conn(|conn| {
            conn.execute(
                "INSERT INTO sys_events (ts, worktree, kind, severity, message)
                 VALUES (?1, ?2, ?3, ?4, ?5)",
                params![
                    ts,
                    worktree.map(WtName::as_str),
                    kind,
                    parse::severity_str(severity),
                    message
                ],
            )?;
            Ok(conn.last_insert_rowid())
        })?;
        Ok(SysEvent {
            id,
            ts,
            worktree: worktree.cloned(),
            kind: kind.to_owned(),
            severity,
            message: message.to_owned(),
        })
    }

    pub fn status(&self) -> Result<SystemStatus, RpcError> {
        let (memory_used_bytes, memory_total_bytes) = self.memory().unwrap_or((0, 0));
        Ok(SystemStatus {
            cpu_percent: self.cpu_percent(),
            memory_used_bytes,
            memory_total_bytes,
            disks: self.disks(),
            gpus: self.gpus(),
            pressure: self.pressure(),
            recent: self.query_recent(util::now() - STATUS_RECENT_SECS, None, usize::MAX)?,
        })
    }

    pub fn events(&self, params: &SysEventsParams) -> Result<Vec<SysEvent>, RpcError> {
        let since = params
            .since
            .unwrap_or_else(|| util::now() - DEFAULT_EVENTS_SINCE);
        let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let worktree = params.worktree.as_ref().map(WtName::as_str);
        let mut events = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, ts, worktree, kind, severity, message FROM sys_events
                 WHERE ts >= ?1 AND (?2 IS NULL OR worktree = ?2)
                 ORDER BY ts DESC, id DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![since, worktree, limit], row_to_event)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        events.reverse();
        Ok(events.into_iter().flatten().collect())
    }

    /// [`Collector::status`] as one worktree's agent sees it: `recent` holds
    /// its own anomalies and system-wide ones only.
    pub fn status_for(&self, name: &WtName) -> Result<SystemStatus, RpcError> {
        let (memory_used_bytes, memory_total_bytes) = self.memory().unwrap_or((0, 0));
        Ok(SystemStatus {
            cpu_percent: self.cpu_percent(),
            memory_used_bytes,
            memory_total_bytes,
            disks: self.disks(),
            gpus: self.gpus(),
            pressure: self.pressure(),
            recent: self.query_recent(util::now() - STATUS_RECENT_SECS, Some(name), usize::MAX)?,
        })
    }

    /// Events for an agent (`system_events`): its own and system-wide ones,
    /// or with `all` every event. Oldest first, at most `limit` (the newest).
    pub fn agent_events(
        &self,
        name: &WtName,
        params: &AgentEventsParams,
    ) -> Result<Vec<SysEvent>, RpcError> {
        let since = params
            .since
            .unwrap_or_else(|| util::now() - DEFAULT_EVENTS_SINCE);
        let limit = params.limit.unwrap_or(DEFAULT_LIMIT).clamp(1, MAX_LIMIT);
        let worktree = (!params.all).then(|| name.as_str());
        let mut events = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, ts, worktree, kind, severity, message FROM sys_events
                 WHERE ts >= ?1 AND (?2 IS NULL OR worktree = ?2 OR worktree IS NULL)
                 ORDER BY ts DESC, id DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![since, worktree, limit], row_to_event)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        events.reverse();
        Ok(events.into_iter().flatten().collect())
    }

    /// Host pid of a process of a worktree's scope unit, given its pid in
    /// the sandbox (ADR 0010).
    pub fn host_pid(&self, unit: &str, ns_pid: u32) -> Option<u32> {
        crate::procs::host_pid(
            &self.sources.cgroup_root.join(unit),
            &self.sources.proc_root,
            ns_pid,
        )
    }

    /// `/proc`, or its stand-in in tests.
    pub fn proc_root(&self) -> &Path {
        &self.sources.proc_root
    }

    /// Processes in the cgroup of a worktree's scope unit.
    pub fn processes(&self, unit: &str) -> Vec<ProcessInfo> {
        crate::procs::list(
            &self.sources.cgroup_root.join(unit),
            &self.sources.proc_root,
        )
    }

    /// The spec §10 summary for one worktree: system numbers plus recent
    /// anomalies that concern it (its own events and system-wide ones).
    pub fn context(
        &self,
        name: &WtName,
        shell: Option<ShellInfo>,
    ) -> Result<AgentContext, RpcError> {
        let (used, total) = self.memory().unwrap_or((0, 0));
        let disk = self
            .disks()
            .into_iter()
            .max_by_key(|d| parse::percent(d.used_bytes, d.total_bytes))
            .map(|d| {
                format!(
                    "{} {}%",
                    d.mount,
                    parse::percent(d.used_bytes, d.total_bytes)
                )
            })
            .unwrap_or_default();
        let gpu = self
            .gpus()
            .into_iter()
            .max_by_key(|g| parse::percent(g.memory_used_bytes, g.memory_total_bytes))
            .map(|g| GpuSummary {
                name: parse::short_gpu_name(&g.name),
                vram: parse::used_total_gb(g.memory_used_bytes, g.memory_total_bytes),
            });
        let events = self
            .query_recent(
                util::now() - CONTEXT_RECENT_SECS,
                Some(name),
                CONTEXT_MAX_EVENTS,
            )?
            .into_iter()
            .map(|e| format!("{} {}", parse::hh_mm(e.ts), e.message))
            .collect();
        Ok(AgentContext {
            shell,
            system: SystemSummary {
                cpu: format!("{:.0}%", self.cpu_percent()),
                mem: parse::used_total_gb(used, total),
                disk,
            },
            gpu,
            events,
        })
    }

    // ------------------------------------------------------------ database

    fn with_conn<T>(
        &self,
        f: impl FnOnce(&Connection) -> rusqlite::Result<T>,
    ) -> Result<T, RpcError> {
        let mut guard = lock(&self.conn);
        if guard.is_none() {
            let conn = Connection::open(&self.db_path).map_err(db_err)?;
            conn.busy_timeout(Duration::from_secs(5)).map_err(db_err)?;
            conn.execute_batch(SCHEMA).map_err(db_err)?;
            *guard = Some(conn);
        }
        match guard.as_ref() {
            Some(conn) => f(conn).map_err(db_err),
            None => Err(util::failed("system events database unavailable")),
        }
    }

    /// Warnings and errors since `since`, oldest first, at most `max` (the
    /// newest ones). With a worktree: its events and system-wide ones.
    fn query_recent(
        &self,
        since: i64,
        worktree: Option<&WtName>,
        max: usize,
    ) -> Result<Vec<SysEvent>, RpcError> {
        let max = i64::try_from(max).unwrap_or(i64::MAX);
        let worktree = worktree.map(WtName::as_str);
        let mut events = self.with_conn(|conn| {
            let mut stmt = conn.prepare(
                "SELECT id, ts, worktree, kind, severity, message FROM sys_events
                 WHERE ts >= ?1 AND severity IN ('warning', 'error')
                   AND (?2 IS NULL OR worktree = ?2 OR worktree IS NULL)
                 ORDER BY ts DESC, id DESC LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![since, worktree, max], row_to_event)?;
            rows.collect::<rusqlite::Result<Vec<_>>>()
        })?;
        events.reverse();
        Ok(events.into_iter().flatten().collect())
    }

    /// Records from a background source; failures are only logged.
    fn emit(&self, worktree: Option<&WtName>, kind: &str, severity: Severity, message: &str) {
        match self.record(worktree, kind, severity, message) {
            Ok(_) => tracing::warn!(worktree = worktree.map(WtName::as_str), kind, "{message}"),
            Err(e) => tracing::warn!(kind, error = %e.message, "recording system event"),
        }
    }

    fn allow(&self, key: &str, now: i64, every: Duration) -> bool {
        let every = i64::try_from(every.as_secs()).unwrap_or(i64::MAX);
        lock(&self.state).limits.allow(key, now, every)
    }

    // ---------------------------------------------------------- kernel log

    fn kmsg_loop(&self, units: &UnitLister) {
        let path = &self.sources.kmsg;
        let mut file = match std::fs::File::open(path) {
            Ok(f) => f,
            Err(e) => {
                tracing::warn!(path = %path.display(), error = %e, "kernel log unavailable");
                return;
            }
        };
        // Only messages from now on.
        if let Err(e) = file.seek(SeekFrom::End(0)) {
            tracing::warn!(error = %e, "seeking the kernel log");
        }
        let mut map = unit_map(units);
        let mut refreshed = Instant::now();
        let mut buf = vec![0u8; 8192];
        loop {
            let n = match file.read(&mut buf) {
                Ok(0) => return,
                Ok(n) => n,
                // Records were overwritten before we read them.
                Err(e) if e.raw_os_error() == Some(libc::EPIPE) => continue,
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                Err(e) => {
                    tracing::warn!(error = %e, "reading the kernel log");
                    return;
                }
            };
            let text = String::from_utf8_lossy(&buf[..n]);
            let Some(rec) = parse::parse_kmsg(&text) else {
                continue;
            };
            if rec.message.starts_with("oom-kill:") && refreshed.elapsed() > Duration::from_secs(1)
            {
                map = unit_map(units);
                refreshed = Instant::now();
            }
            if let Some(event) = parse::classify_kmsg(&rec, &map) {
                self.handle_kernel_event(event, util::now());
            }
        }
    }

    /// Records a classified kernel line, deduplicated and rate-limited.
    pub fn handle_kernel_event(&self, event: KernelEvent, now: i64) {
        match event {
            KernelEvent::Oom(kill) => {
                if !lock(&self.state).oom.kmsg_kill(&kill, now) {
                    return;
                }
                self.emit(
                    kill.worktree.as_ref(),
                    "oom_kill",
                    Severity::Error,
                    &parse::oom_message(&kill),
                );
            }
            KernelEvent::Error { kind, message } => {
                let key = format!("kmsg:{}", parse::error_key(&message));
                if self.allow(&key, now, KERNEL_ERROR_EVERY) {
                    self.emit(None, kind, Severity::Error, &message);
                }
            }
        }
    }

    // -------------------------------------------------------------- cgroup

    /// Reads one unit's `oom_kill` counter; returns the number of new kills
    /// (also queued as pending until a kmsg line or the grace time).
    fn check_unit(&self, name: &WtName, unit: &str) -> u64 {
        let path = self.sources.cgroup_root.join(unit).join("memory.events");
        let Some(count) = std::fs::read_to_string(&path)
            .ok()
            .and_then(|t| parse::oom_kill_count(&t))
        else {
            return 0;
        };
        let mut state = lock(&self.state);
        let new = state.oom.observe(unit, count);
        if new > 0 {
            let entry = state
                .pending
                .entry(name.clone())
                .or_insert((0, util::now()));
            entry.0 += new;
        }
        new
    }

    fn has_pending(&self, name: &WtName) -> bool {
        lock(&self.state).pending.contains_key(name)
    }

    /// Records counter-only OOM kills that kmsg did not explain. Without
    /// `force` a kill waits one second for its kmsg line.
    fn settle_pending(&self, now: i64, force: bool) {
        let ready: Vec<(WtName, u64)> = {
            let mut state = lock(&self.state);
            let State { oom, pending, .. } = &mut *state;
            let mut ready = Vec::new();
            pending.retain(|name, (count, first)| {
                if oom.kmsg_recent(name, now) {
                    return false;
                }
                if force || now - *first >= 1 {
                    ready.push((name.clone(), *count));
                    return false;
                }
                true
            });
            ready
        };
        for (name, _count) in ready {
            self.emit(
                Some(&name),
                "oom_kill",
                Severity::Error,
                &format!("OOM kill in worktree {name} (memory limit reached)"),
            );
        }
    }

    /// One background round (every second).
    fn poll(&self, round: u64, units: &UnitLister) {
        let now = util::now();
        let live = units();
        for (name, unit) in &live {
            self.check_unit(name, unit);
        }
        self.settle_pending(now, false);
        {
            let mut state = lock(&self.state);
            let names: Vec<String> = live.iter().map(|(_, unit)| unit.clone()).collect();
            state.oom.retain_units(&names);
        }
        self.sample_cpu();
        if round.is_multiple_of(10) {
            self.check_pressure(now);
        }
        if round.is_multiple_of(30) {
            self.check_disks(now);
        }
    }

    // ---------------------------------------------------------------- /proc

    fn read_proc(&self, file: &str) -> Option<String> {
        std::fs::read_to_string(self.sources.proc_root.join(file)).ok()
    }

    fn memory(&self) -> Option<(u64, u64)> {
        parse::meminfo(&self.read_proc("meminfo")?)
    }

    /// Takes a `/proc/stat` sample and updates the busy percentage.
    fn sample_cpu(&self) -> Option<f32> {
        let cur = parse::cpu_times(&self.read_proc("stat")?)?;
        let mut cpu = lock(&self.cpu);
        if let Some((at, prev)) = cpu.last {
            if at.elapsed() < Duration::from_millis(100) {
                // Too close to the last sample to say anything new.
                return Some(cpu.percent);
            }
            if let Some(p) = parse::cpu_percent(prev, cur) {
                cpu.percent = p;
            }
            cpu.last = Some((Instant::now(), cur));
            return Some(cpu.percent);
        }
        cpu.last = Some((Instant::now(), cur));
        None
    }

    /// Busy percentage since the previous sample; the very first call
    /// samples over 200 ms.
    fn cpu_percent(&self) -> f32 {
        if let Some(p) = self.sample_cpu() {
            return p;
        }
        std::thread::sleep(Duration::from_millis(200));
        self.sample_cpu().unwrap_or(0.0)
    }

    fn pressure(&self) -> Pressure {
        let read = |r: &str| {
            self.read_proc(&format!("pressure/{r}"))
                .and_then(|t| parse::psi_some_avg10(&t))
                .unwrap_or(0.0)
        };
        Pressure {
            cpu: read("cpu"),
            memory: read("memory"),
            io: read("io"),
        }
    }

    fn check_pressure(&self, now: i64) {
        let p = self.pressure();
        for (resource, value) in [("cpu", p.cpu), ("memory", p.memory), ("io", p.io)] {
            if value >= PRESSURE_THRESHOLD
                && self.allow(&format!("pressure:{resource}"), now, PRESSURE_EVERY)
            {
                self.emit(
                    None,
                    "pressure",
                    Severity::Warning,
                    &format!("{resource} pressure {value:.0}% (avg10)"),
                );
            }
        }
    }

    // ---------------------------------------------------------------- disk

    fn disks(&self) -> Vec<DiskUsage> {
        let mut seen = Vec::new();
        let mut out = Vec::new();
        for path in &self.sources.disks {
            let Ok(meta) = std::fs::metadata(path) else {
                continue;
            };
            if seen.contains(&meta.dev()) {
                continue;
            }
            seen.push(meta.dev());
            match rustix::fs::statvfs(path) {
                Ok(st) => {
                    let total = st.f_blocks.saturating_mul(st.f_frsize);
                    let used = st
                        .f_blocks
                        .saturating_sub(st.f_bfree)
                        .saturating_mul(st.f_frsize);
                    out.push(DiskUsage {
                        mount: path.display().to_string(),
                        used_bytes: used,
                        total_bytes: total,
                    });
                }
                Err(e) => tracing::debug!(path = %path.display(), error = %e, "statvfs"),
            }
        }
        out
    }

    fn check_disks(&self, now: i64) {
        for disk in self.disks() {
            if parse::percent(disk.used_bytes, disk.total_bytes) >= DISK_THRESHOLD
                && self.allow(&format!("disk:{}", disk.mount), now, DISK_EVERY)
            {
                self.emit(
                    None,
                    "disk",
                    Severity::Warning,
                    &format!("disk {} exceeded {DISK_THRESHOLD}%", disk.mount),
                );
            }
        }
    }

    // ----------------------------------------------------------------- GPU

    fn gpus(&self) -> Vec<GpuStatus> {
        let Some(exe) = find_executable(&self.sources.nvidia_smi) else {
            return Vec::new();
        };
        let mut cmd = std::process::Command::new(exe);
        cmd.args([
            "--query-gpu=name,memory.used,memory.total,utilization.gpu",
            "--format=csv,noheader,nounits",
        ]);
        match run_with_timeout(cmd, GPU_TIMEOUT) {
            // nvidia-smi lists GPUs in index order.
            Some(out) => parse::nvidia_smi(&out)
                .into_iter()
                .enumerate()
                .map(|(i, g)| GpuStatus {
                    name: g.name,
                    memory_used_bytes: g.memory_used_bytes,
                    memory_total_bytes: g.memory_total_bytes,
                    utilization_percent: g.utilization_percent,
                    index: u32::try_from(i).ok(),
                    worktree: None,
                })
                .collect(),
            None => Vec::new(),
        }
    }
}

fn row_to_event(row: &rusqlite::Row<'_>) -> rusqlite::Result<Option<SysEvent>> {
    let worktree: Option<String> = row.get(2)?;
    let severity: String = row.get(4)?;
    let Some(severity) = parse::parse_severity(&severity) else {
        return Ok(None);
    };
    Ok(Some(SysEvent {
        id: row.get(0)?,
        ts: row.get(1)?,
        // A name that no longer parses is shown as system-wide.
        worktree: worktree.and_then(|w| WtName::parse(&w).ok()),
        kind: row.get(3)?,
        severity,
        message: row.get(5)?,
    }))
}

fn unit_map(units: &UnitLister) -> HashMap<String, WtName> {
    units()
        .into_iter()
        .map(|(name, unit)| (unit, name))
        .collect()
}

/// `exe` itself when it has a directory part, else the first match in `PATH`.
fn find_executable(exe: &Path) -> Option<PathBuf> {
    if exe.components().count() > 1 {
        return exe.is_file().then(|| exe.to_path_buf());
    }
    let path = std::env::var_os("PATH")?;
    std::env::split_paths(&path)
        .map(|dir| dir.join(exe))
        .find(|p| p.is_file())
}

/// Runs a command and returns stdout when it succeeds within `timeout`.
fn run_with_timeout(mut cmd: std::process::Command, timeout: Duration) -> Option<String> {
    let mut child = cmd
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null())
        .spawn()
        .ok()?;
    let deadline = Instant::now() + timeout;
    loop {
        match child.try_wait() {
            Ok(Some(status)) => {
                let mut out = String::new();
                child.stdout.take()?.read_to_string(&mut out).ok()?;
                return status.success().then_some(out);
            }
            Ok(None) if Instant::now() < deadline => {
                std::thread::sleep(Duration::from_millis(20));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                tracing::debug!("nvidia-smi timed out");
                return None;
            }
        }
    }
}

#[cfg(test)]
mod tests;
