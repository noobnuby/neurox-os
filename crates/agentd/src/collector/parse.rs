//! Pure parsers and formatters for the state sources. Everything here works
//! on text that was already read, so it can be tested with sample output.

use std::collections::HashMap;

use neurox_core::api::Severity;
use neurox_core::names::WtName;

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;
/// Longest message stored for a kernel line.
const MAX_MESSAGE: usize = 300;

// ------------------------------------------------------------------ kmsg

/// One `/dev/kmsg` record: `<prio>,<seq>,<usec>,<flags>[,...];message`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct KmsgRecord {
    /// Syslog level (0 emerg … 7 debug), facility removed.
    pub level: u8,
    pub seq: u64,
    pub usec: u64,
    pub message: String,
}

/// Parses one record. Continuation lines (` KEY=value` dictionary entries)
/// are dropped; unprintable bytes are escaped by the kernel as `\xNN`.
pub fn parse_kmsg(record: &str) -> Option<KmsgRecord> {
    let (header, rest) = record.split_once(';')?;
    let mut fields = header.split(',');
    let prio: u32 = fields.next()?.trim().parse().ok()?;
    let seq: u64 = fields.next()?.trim().parse().ok()?;
    let usec: u64 = fields.next()?.trim().parse().ok()?;
    let message = rest.lines().next().unwrap_or("").trim_end().to_owned();
    Some(KmsgRecord {
        level: u8::try_from(prio & 7).ok()?,
        seq,
        usec,
        message,
    })
}

/// An OOM kill seen in the kernel log.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OomKill {
    pub pid: u32,
    pub task: String,
    /// Worktree whose cgroup the task was in, when known.
    pub worktree: Option<WtName>,
    /// `true` for the `oom-kill:` summary line (carries the cgroup),
    /// `false` for `Killed process ...`.
    pub summary: bool,
}

/// What a kernel line means for us.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum KernelEvent {
    Oom(OomKill),
    /// A hardware or driver/file-system error.
    Error {
        kind: &'static str,
        message: String,
    },
}

/// `key=value` pairs of an `oom-kill:` line.
fn oom_fields(text: &str) -> HashMap<&str, &str> {
    text.split(',')
        .filter_map(|pair| pair.split_once('='))
        .map(|(k, v)| (k.trim(), v.trim()))
        .collect()
}

/// Worktree of a cgroup path such as
/// `/system.slice/neurox-wt-login-fix.scope/payload`: looks for a
/// `neurox-wt-<id>.scope` component, first in `units`, then by reversing the
/// id (names cannot contain `_`, so `_` maps back to `/`).
pub fn memcg_worktree(path: &str, units: &HashMap<String, WtName>) -> Option<WtName> {
    path.split('/').find_map(|component| {
        if let Some(name) = units.get(component) {
            return Some(name.clone());
        }
        let id = component
            .strip_prefix("neurox-wt-")?
            .strip_suffix(".scope")?;
        WtName::parse(&id.replace('_', "/")).ok()
    })
}

/// `Killed process 4312 (rustc)` → (4312, "rustc").
fn killed_process(message: &str) -> Option<(u32, String)> {
    let (_, rest) = message.split_once("Killed process ")?;
    let (pid, rest) = rest.split_once(' ')?;
    let pid = pid.parse().ok()?;
    let task = rest.strip_prefix('(')?.split_once(')')?.0;
    Some((pid, task.to_owned()))
}

/// Hardware/driver error patterns: (needle, kind).
const ERROR_PATTERNS: &[(&str, &str)] = &[
    ("Hardware Error", "hardware"),
    ("mce:", "hardware"),
    ("Machine check", "hardware"),
    ("NVRM: Xid", "hardware"),
    ("I/O error", "kernel"),
    ("EXT4-fs error", "kernel"),
    ("BTRFS error", "kernel"),
    ("BTRFS critical", "kernel"),
    ("XFS (", "kernel"),
];

/// Classifies one kernel record. `units` maps unit names to worktrees.
pub fn classify_kmsg(rec: &KmsgRecord, units: &HashMap<String, WtName>) -> Option<KernelEvent> {
    let msg = rec.message.as_str();
    if let Some(rest) = msg.strip_prefix("oom-kill:") {
        let fields = oom_fields(rest);
        let pid = fields.get("pid")?.parse().ok()?;
        let task = (*fields.get("task")?).to_owned();
        let worktree = fields
            .get("task_memcg")
            .and_then(|p| memcg_worktree(p, units))
            .or_else(|| {
                fields
                    .get("oom_memcg")
                    .and_then(|p| memcg_worktree(p, units))
            });
        return Some(KernelEvent::Oom(OomKill {
            pid,
            task,
            worktree,
            summary: true,
        }));
    }
    if msg.contains("Killed process ")
        && (msg.starts_with("Out of memory") || msg.starts_with("Memory cgroup out of memory"))
    {
        let (pid, task) = killed_process(msg)?;
        return Some(KernelEvent::Oom(OomKill {
            pid,
            task,
            worktree: None,
            summary: false,
        }));
    }
    let kind = ERROR_PATTERNS
        .iter()
        .find(|(needle, _)| msg.contains(needle) && (*needle != "XFS (" || msg.contains("error")))
        .map(|(_, kind)| *kind)
        // Anything the kernel itself rates critical or worse.
        .or((rec.level <= 2 && !msg.is_empty()).then_some("kernel"))?;
    Some(KernelEvent::Error {
        kind,
        message: truncate(msg, MAX_MESSAGE),
    })
}

/// The spec's OOM message: `OOM kill: rustc (pid 4312, worktree login-fix)`.
pub fn oom_message(kill: &OomKill) -> String {
    match &kill.worktree {
        Some(name) => format!(
            "OOM kill: {} (pid {}, worktree {name})",
            kill.task, kill.pid
        ),
        None => format!("OOM kill: {} (pid {})", kill.task, kill.pid),
    }
}

/// Key that groups repeated kernel errors (digits removed) for rate limits.
pub fn error_key(message: &str) -> String {
    message
        .chars()
        .filter(|c| !c.is_ascii_digit())
        .take(60)
        .collect()
}

fn truncate(text: &str, max: usize) -> String {
    match text.char_indices().nth(max) {
        Some((i, _)) => format!("{}…", &text[..i]),
        None => text.to_owned(),
    }
}

// ---------------------------------------------------------------- cgroup

/// `oom_kill` counter of a cgroup `memory.events` file.
pub fn oom_kill_count(memory_events: &str) -> Option<u64> {
    memory_events.lines().find_map(|line| {
        let (key, value) = line.split_once(char::is_whitespace)?;
        (key == "oom_kill").then(|| value.trim().parse().ok())?
    })
}

// ------------------------------------------------------------------ /proc

/// `some avg10=…` of a PSI file, in percent.
pub fn psi_some_avg10(text: &str) -> Option<f32> {
    let line = text.lines().find(|l| l.starts_with("some "))?;
    line.split_whitespace()
        .find_map(|field| field.strip_prefix("avg10="))
        .and_then(|v| v.parse().ok())
}

/// `(used, total)` bytes from `/proc/meminfo` (used = total − available).
pub fn meminfo(text: &str) -> Option<(u64, u64)> {
    let field = |name: &str| -> Option<u64> {
        text.lines().find_map(|line| {
            let rest = line.strip_prefix(name)?.strip_prefix(':')?;
            let kb: u64 = rest.split_whitespace().next()?.parse().ok()?;
            Some(kb * 1024)
        })
    };
    let total = field("MemTotal")?;
    let available = field("MemAvailable")?;
    Some((total.saturating_sub(available), total))
}

/// Aggregate CPU times from `/proc/stat`, in clock ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct CpuTimes {
    pub total: u64,
    pub idle: u64,
}

/// Parses the `cpu ` line (user nice system idle iowait irq softirq steal;
/// guest time is already part of user).
pub fn cpu_times(stat: &str) -> Option<CpuTimes> {
    let line = stat.lines().find(|l| l.starts_with("cpu "))?;
    let values: Vec<u64> = line
        .split_whitespace()
        .skip(1)
        .take(8)
        .map(str::parse)
        .collect::<Result<_, _>>()
        .ok()?;
    if values.len() < 4 {
        return None;
    }
    let idle = values[3] + values.get(4).copied().unwrap_or(0);
    Some(CpuTimes {
        total: values.iter().sum(),
        idle,
    })
}

/// Busy percentage between two samples.
pub fn cpu_percent(prev: CpuTimes, cur: CpuTimes) -> Option<f32> {
    let total = cur.total.checked_sub(prev.total)?;
    let idle = cur.idle.checked_sub(prev.idle)?;
    if total == 0 {
        return None;
    }
    let busy = total.saturating_sub(idle) as f64;
    Some((busy * 100.0 / total as f64) as f32)
}

// ------------------------------------------------------------------- GPU

/// One line of `nvidia-smi --query-gpu=name,memory.used,memory.total,
/// utilization.gpu --format=csv,noheader,nounits` (memory in MiB).
#[derive(Debug, Clone, PartialEq)]
pub struct GpuLine {
    pub name: String,
    pub memory_used_bytes: u64,
    pub memory_total_bytes: u64,
    pub utilization_percent: Option<f32>,
}

pub fn nvidia_smi(csv: &str) -> Vec<GpuLine> {
    const MIB: u64 = 1024 * 1024;
    csv.lines()
        .filter_map(|line| {
            let fields: Vec<&str> = line.split(',').map(str::trim).collect();
            if fields.len() < 4 || fields[0].is_empty() {
                return None;
            }
            let mib = |s: &str| s.parse::<f64>().ok().map(|v| (v * MIB as f64) as u64);
            Some(GpuLine {
                name: fields[0].to_owned(),
                memory_used_bytes: mib(fields[1]).unwrap_or(0),
                memory_total_bytes: mib(fields[2]).unwrap_or(0),
                utilization_percent: fields[3].parse().ok(),
            })
        })
        .collect()
}

/// `NVIDIA GeForce RTX 4090` → `RTX 4090`.
pub fn short_gpu_name(name: &str) -> String {
    let name = name.strip_prefix("NVIDIA ").unwrap_or(name);
    name.strip_prefix("GeForce ").unwrap_or(name).to_owned()
}

// ------------------------------------------------------------ formatting

/// `"14.2/16 GB"`: used with one decimal, total rounded (GiB).
pub fn used_total_gb(used: u64, total: u64) -> String {
    format!(
        "{:.1}/{:.0} GB",
        used as f64 / GIB,
        (total as f64 / GIB).round()
    )
}

/// Percentage, rounded down to an integer (0 for an empty total).
pub fn percent(used: u64, total: u64) -> u64 {
    if total == 0 {
        0
    } else {
        ((used as u128 * 100) / total as u128) as u64
    }
}

/// UTC `HH:MM` of a Unix timestamp.
pub fn hh_mm(ts: i64) -> String {
    let secs = ts.rem_euclid(86_400);
    format!("{:02}:{:02}", secs / 3600, (secs % 3600) / 60)
}

pub fn severity_str(s: Severity) -> &'static str {
    match s {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Error => "error",
    }
}

pub fn parse_severity(s: &str) -> Option<Severity> {
    match s {
        "info" => Some(Severity::Info),
        "warning" => Some(Severity::Warning),
        "error" => Some(Severity::Error),
        _ => None,
    }
}

// ------------------------------------------------------- stateful helpers

/// At most one event per key per interval.
#[derive(Debug, Default)]
pub struct RateLimiter {
    last: HashMap<String, i64>,
}

impl RateLimiter {
    /// `true` (and remembers `now`) when `key` may fire.
    pub fn allow(&mut self, key: &str, now: i64, interval: i64) -> bool {
        match self.last.get(key) {
            Some(&last) if now - last < interval => false,
            _ => {
                self.last.insert(key.to_owned(), now);
                true
            }
        }
    }
}

/// How long a kmsg OOM record covers a counter increase of the same
/// worktree (seconds).
pub const OOM_DEDUP_SECS: i64 = 10;

/// Tracks `oom_kill` counters per unit and the OOM kills already recorded
/// from the kernel log, so each kill is recorded once.
#[derive(Debug, Default)]
pub struct OomTracker {
    counters: HashMap<String, u64>,
    /// Worktree → last time kmsg recorded an OOM kill for it.
    kmsg_seen: HashMap<WtName, i64>,
    /// Pids recorded from `oom-kill:` lines (pid → time), to skip the
    /// following `Killed process` line of the same kill.
    pids: HashMap<u32, i64>,
}

impl OomTracker {
    /// New counter value of a unit; returns how many kills are new. The
    /// first value seen is only a baseline.
    pub fn observe(&mut self, unit: &str, count: u64) -> u64 {
        match self.counters.insert(unit.to_owned(), count) {
            Some(prev) => count.saturating_sub(prev),
            None => 0,
        }
    }

    /// Forgets units that no longer exist.
    pub fn retain_units(&mut self, live: &[String]) {
        self.counters.retain(|unit, _| live.contains(unit));
    }

    /// Whether a kmsg OOM kill should be recorded; remembers it.
    pub fn kmsg_kill(&mut self, kill: &OomKill, now: i64) -> bool {
        self.pids.retain(|_, ts| now - *ts < 60);
        if !kill.summary && self.pids.contains_key(&kill.pid) {
            return false;
        }
        self.pids.insert(kill.pid, now);
        if let Some(name) = &kill.worktree {
            self.kmsg_seen.insert(name.clone(), now);
        }
        true
    }

    /// Whether kmsg already recorded a kill of this worktree recently.
    pub fn kmsg_recent(&self, name: &WtName, now: i64) -> bool {
        self.kmsg_seen
            .get(name)
            .is_some_and(|ts| now - ts <= OOM_DEDUP_SECS)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type R = Result<(), Box<dyn std::error::Error>>;

    const OOM_LINE: &str = "3,1092,48213456789,-;oom-kill:constraint=CONSTRAINT_MEMCG,nodemask=(null),cpuset=/,mems_allowed=0,oom_memcg=/system.slice/neurox-wt-login-fix.scope,task_memcg=/system.slice/neurox-wt-login-fix.scope,task=rustc,pid=4312,uid=1000";
    const KILLED_LINE: &str = "3,1093,48213456800,-;Memory cgroup out of memory: Killed process 4312 (rustc) total-vm:2398812kB, anon-rss:1048576kB, file-rss:0kB, shmem-rss:0kB, UID:1000 pgtables:4096kB oom_score_adj:0";

    fn name(s: &str) -> WtName {
        WtName::parse(s).unwrap_or_else(|e| panic!("{e}"))
    }

    fn units() -> HashMap<String, WtName> {
        let n = name("login-fix");
        HashMap::from([(n.unit(), n)])
    }

    #[test]
    fn kmsg_record_header() -> R {
        let rec = parse_kmsg(
            "6,339,5140900,-,caller=T1;NET: Registered PF_INET6 protocol family\n SUBSYSTEM=net\n",
        )
        .ok_or("parse")?;
        assert_eq!(rec.level, 6);
        assert_eq!(rec.seq, 339);
        assert_eq!(rec.usec, 5_140_900);
        assert_eq!(rec.message, "NET: Registered PF_INET6 protocol family");
        // Facility bits are removed: 11 = facility 1, level 3.
        assert_eq!(parse_kmsg("11,1,2,-;x").ok_or("parse")?.level, 3);
        assert!(parse_kmsg("garbage").is_none());
        assert!(parse_kmsg("a,b,c;msg").is_none());
        Ok(())
    }

    #[test]
    fn oom_kill_line_maps_to_worktree() -> R {
        let rec = parse_kmsg(OOM_LINE).ok_or("parse")?;
        let Some(KernelEvent::Oom(kill)) = classify_kmsg(&rec, &units()) else {
            return Err("not an OOM".into());
        };
        assert_eq!(kill.pid, 4312);
        assert_eq!(kill.task, "rustc");
        assert_eq!(kill.worktree, Some(name("login-fix")));
        assert!(kill.summary);
        assert_eq!(
            oom_message(&kill),
            "OOM kill: rustc (pid 4312, worktree login-fix)"
        );
        Ok(())
    }

    #[test]
    fn oom_kill_of_unknown_unit_reverses_the_id() -> R {
        let line = OOM_LINE.replace(
            "neurox-wt-login-fix.scope",
            "neurox-wt-login-fix_tests.scope",
        );
        let rec = parse_kmsg(&line).ok_or("parse")?;
        let Some(KernelEvent::Oom(kill)) = classify_kmsg(&rec, &HashMap::new()) else {
            return Err("not an OOM".into());
        };
        assert_eq!(kill.worktree, Some(name("login-fix/tests")));
        Ok(())
    }

    #[test]
    fn global_oom_has_no_worktree() -> R {
        let rec = parse_kmsg("3,10,20,-;oom-kill:constraint=CONSTRAINT_NONE,nodemask=(null),cpuset=/,mems_allowed=0,global_oom,task_memcg=/user.slice/user-1000.slice/session-2.scope,task=firefox,pid=999,uid=1000")
            .ok_or("parse")?;
        let Some(KernelEvent::Oom(kill)) = classify_kmsg(&rec, &units()) else {
            return Err("not an OOM".into());
        };
        assert_eq!(kill.worktree, None);
        assert_eq!(oom_message(&kill), "OOM kill: firefox (pid 999)");
        Ok(())
    }

    #[test]
    fn nested_cgroup_inside_scope() {
        assert_eq!(
            memcg_worktree("/system.slice/neurox-wt-login-fix.scope/sandbox", &units()),
            Some(name("login-fix"))
        );
        assert_eq!(memcg_worktree("/system.slice/sshd.service", &units()), None);
        assert_eq!(
            memcg_worktree("/system.slice/neurox-wt-BAD.scope", &units()),
            None
        );
    }

    #[test]
    fn killed_process_lines() -> R {
        let rec = parse_kmsg(KILLED_LINE).ok_or("parse")?;
        let Some(KernelEvent::Oom(kill)) = classify_kmsg(&rec, &units()) else {
            return Err("not an OOM".into());
        };
        assert_eq!(
            (kill.pid, kill.task.as_str(), kill.summary),
            (4312, "rustc", false)
        );
        let rec = parse_kmsg("3,5,6,-;Out of memory: Killed process 77 (cc1plus) total-vm:1kB")
            .ok_or("parse")?;
        assert!(matches!(
            classify_kmsg(&rec, &units()),
            Some(KernelEvent::Oom(OomKill { pid: 77, .. }))
        ));
        Ok(())
    }

    #[test]
    fn hardware_and_driver_errors() -> R {
        let cases = [
            ("3,1,1,-;mce: [Hardware Error]: Machine check events logged", "hardware"),
            ("4,1,1,-;mce: CPU0: Core temperature above threshold", "hardware"),
            ("4,1,1,-;NVRM: Xid (PCI:0000:01:00): 79, pid=1234, GPU has fallen off the bus.", "hardware"),
            ("3,1,1,-;I/O error, dev nvme0n1, sector 123456 op 0x0:(READ) flags 0x80700 phys_seg 1 prio class 2", "kernel"),
            ("2,1,1,-;EXT4-fs error (device sda1): ext4_lookup:1855: inode #2: comm ls: deleted inode referenced", "kernel"),
            ("3,1,1,-;BTRFS error (device nvme0n1p2): bdev /dev/nvme0n1p2 errs: wr 0, rd 1, flush 0, corrupt 0, gen 0", "kernel"),
            ("2,1,1,-;watchdog: BUG: soft lockup - CPU#3 stuck for 22s!", "kernel"),
        ];
        for (line, kind) in cases {
            let rec = parse_kmsg(line).ok_or("parse")?;
            match classify_kmsg(&rec, &units()) {
                Some(KernelEvent::Error { kind: k, message }) => {
                    assert_eq!(k, kind, "{line}");
                    assert_eq!(message, rec.message);
                }
                other => return Err(format!("{line}: {other:?}").into()),
            }
        }
        Ok(())
    }

    #[test]
    fn ordinary_lines_are_ignored() -> R {
        for line in [
            "6,1,1,-;nvidia: loading out-of-tree module taints kernel.",
            "6,1,1,-;EXT4-fs (sda1): mounted filesystem with ordered data mode.",
            "4,1,1,-;XFS (sdb1): Mounting V5 Filesystem",
            "5,1,1,-;audit: type=1400 audit(1700000000.000:2): apparmor=\"STATUS\"",
        ] {
            let rec = parse_kmsg(line).ok_or("parse")?;
            assert_eq!(classify_kmsg(&rec, &units()), None, "{line}");
        }
        Ok(())
    }

    #[test]
    fn long_messages_are_truncated() -> R {
        let line = format!("3,1,1,-;I/O error {}", "x".repeat(1000));
        let rec = parse_kmsg(&line).ok_or("parse")?;
        let Some(KernelEvent::Error { message, .. }) = classify_kmsg(&rec, &units()) else {
            return Err("no event".into());
        };
        assert_eq!(message.chars().count(), MAX_MESSAGE + 1);
        assert!(message.ends_with('…'));
        Ok(())
    }

    #[test]
    fn error_keys_ignore_numbers() {
        assert_eq!(
            error_key("I/O error, dev sda, sector 1"),
            error_key("I/O error, dev sda, sector 999")
        );
    }

    #[test]
    fn memory_events() {
        let text = "low 0\nhigh 0\nmax 1532\noom 3\noom_kill 2\noom_group_kill 0\n";
        assert_eq!(oom_kill_count(text), Some(2));
        assert_eq!(oom_kill_count("low 0\noom 1\n"), None);
        assert_eq!(oom_kill_count(""), None);
    }

    #[test]
    fn psi() {
        let text = "some avg10=61.52 avg60=40.10 avg300=12.00 total=123456789\nfull avg10=30.00 avg60=20.00 avg300=5.00 total=1234\n";
        assert_eq!(psi_some_avg10(text), Some(61.52));
        assert_eq!(
            psi_some_avg10("full avg10=1.00 avg60=0.00 avg300=0.00 total=1\n"),
            None
        );
    }

    #[test]
    fn meminfo_used_and_total() {
        let text = "MemTotal:       16303428 kB\nMemFree:          812344 kB\nMemAvailable:    1414660 kB\nBuffers:          123 kB\n";
        let (used, total) = meminfo(text).unwrap_or_default();
        assert_eq!(total, 16_303_428 * 1024);
        assert_eq!(used, (16_303_428 - 1_414_660) * 1024);
        assert_eq!(used_total_gb(used, total), "14.2/16 GB");
        assert_eq!(meminfo("MemTotal: 1 kB\n"), None);
    }

    #[test]
    fn cpu_usage_between_samples() -> R {
        let a = cpu_times("cpu  1000 0 500 8000 500 0 0 0 0 0\ncpu0 1 2 3 4\n").ok_or("a")?;
        let b = cpu_times("cpu  1200 0 530 8700 570 0 0 0 0 0\n").ok_or("b")?;
        assert_eq!(
            a,
            CpuTimes {
                total: 10_000,
                idle: 8500
            }
        );
        // 1000 ticks passed, 770 idle.
        let pct = cpu_percent(a, b).ok_or("pct")?;
        assert!((pct - 23.0).abs() < 0.01, "{pct}");
        assert_eq!(cpu_percent(a, a), None);
        assert_eq!(cpu_percent(b, a), None);
        assert_eq!(cpu_times("intr 1 2 3"), None);
        Ok(())
    }

    #[test]
    fn nvidia_smi_csv() {
        let gpus =
            nvidia_smi("NVIDIA GeForce RTX 4090, 22630, 24564, 87\nTesla T4, 0, 15360, [N/A]\n\n");
        assert_eq!(gpus.len(), 2);
        assert_eq!(gpus[0].name, "NVIDIA GeForce RTX 4090");
        assert_eq!(gpus[0].memory_used_bytes, 22_630 * 1024 * 1024);
        assert_eq!(gpus[0].utilization_percent, Some(87.0));
        assert_eq!(gpus[1].utilization_percent, None);
        assert_eq!(
            used_total_gb(gpus[0].memory_used_bytes, gpus[0].memory_total_bytes),
            "22.1/24 GB"
        );
        assert_eq!(short_gpu_name(&gpus[0].name), "RTX 4090");
        assert_eq!(short_gpu_name("Tesla T4"), "Tesla T4");
        assert!(nvidia_smi("").is_empty());
    }

    #[test]
    fn formatting() {
        assert_eq!(hh_mm(0), "00:00");
        assert_eq!(hh_mm(1_795_963_614), "14:46");
        assert_eq!(hh_mm(48 * 60), "00:48");
        assert_eq!(percent(91, 100), 91);
        assert_eq!(percent(5, 0), 0);
        for s in [Severity::Info, Severity::Warning, Severity::Error] {
            assert_eq!(parse_severity(severity_str(s)), Some(s));
        }
        assert_eq!(parse_severity("fatal"), None);
    }

    #[test]
    fn rate_limiter() {
        let mut rl = RateLimiter::default();
        assert!(rl.allow("disk:/", 100, 1800));
        assert!(!rl.allow("disk:/", 1000, 1800));
        assert!(rl.allow("disk:/var", 1000, 1800));
        assert!(rl.allow("disk:/", 1900, 1800));
    }

    #[test]
    fn oom_tracker_counts_and_dedupes() -> R {
        let mut t = OomTracker::default();
        let unit = "neurox-wt-login-fix.scope";
        assert_eq!(t.observe(unit, 3), 0, "first value is a baseline");
        assert_eq!(t.observe(unit, 3), 0);
        assert_eq!(t.observe(unit, 5), 2);

        let n = name("login-fix");
        assert!(!t.kmsg_recent(&n, 100));
        let Some(KernelEvent::Oom(summary)) =
            classify_kmsg(&parse_kmsg(OOM_LINE).ok_or("p")?, &units())
        else {
            return Err("oom".into());
        };
        let Some(KernelEvent::Oom(killed)) =
            classify_kmsg(&parse_kmsg(KILLED_LINE).ok_or("p")?, &units())
        else {
            return Err("oom".into());
        };
        assert!(t.kmsg_kill(&summary, 100));
        assert!(!t.kmsg_kill(&killed, 100), "same kill twice");
        assert!(t.kmsg_recent(&n, 105));
        assert!(!t.kmsg_recent(&n, 100 + OOM_DEDUP_SECS + 1));
        // A `Killed process` line without a summary is recorded.
        let lone = OomKill { pid: 1, ..killed };
        assert!(t.kmsg_kill(&lone, 200));

        t.retain_units(&[]);
        assert_eq!(t.observe(unit, 9), 0, "baseline again after forgetting");
        Ok(())
    }
}
