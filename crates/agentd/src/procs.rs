//! Processes of one worktree (`processes` tool, spec §9): the pids in the
//! cgroup of its scope unit (and any sub-cgroups), described from `/proc`.
//!
//! The agent runs in its own pid namespace, so pids are reported as the
//! agent sees them: the `NSpid` entry for the sandbox's namespace (the
//! second level). Processes outside that namespace (the supervisor and the
//! sandbox launcher, which share the scope) are left out. On a kernel
//! without `NSpid`, or when no process of the scope is in a nested
//! namespace, host pids are reported as they are.

use std::collections::HashMap;
use std::path::Path;

use neurox_core::agent_api::ProcessInfo;

/// `/proc/<pid>/stat` times are in USER_HZ, which is 100 on every
/// architecture Linux exports to user space (x86, arm, riscv, ...).
const CLOCK_TICKS: f64 = 100.0;
/// Longest reported command line (characters).
const MAX_COMMAND: usize = 500;
/// Processes reported at most (a cgroup is limited by `TasksMax` anyway).
const MAX_PROCESSES: usize = 2000;

/// What `/proc/<pid>/stat` and `status` say about one process.
#[derive(Debug, Clone, PartialEq)]
struct Raw {
    pid: u32,
    ppid: u32,
    state: String,
    comm: String,
    ticks: u64,
    rss_kb: u64,
    /// `NSpid`: the pid in each namespace, outermost first.
    nspid: Vec<u32>,
}

/// `pid (comm) state ppid ... utime stime ...`; `comm` may contain spaces
/// and parentheses, so the fields are split after the last `)`.
fn parse_stat(text: &str) -> Option<(u32, String, String, u32, u64)> {
    let open = text.find('(')?;
    let close = text.rfind(')')?;
    let pid = text.get(..open)?.trim().parse().ok()?;
    let comm = text.get(open + 1..close)?.to_owned();
    let rest: Vec<&str> = text.get(close + 1..)?.split_whitespace().collect();
    // rest[0] = state (field 3), rest[1] = ppid (4), rest[11] = utime (14),
    // rest[12] = stime (15).
    let state = (*rest.first()?).to_owned();
    let ppid = rest.get(1)?.parse().ok()?;
    let utime: u64 = rest.get(11)?.parse().ok()?;
    let stime: u64 = rest.get(12)?.parse().ok()?;
    Some((pid, comm, state, ppid, utime.saturating_add(stime)))
}

/// `VmRSS` (kB) and `NSpid` of `/proc/<pid>/status`.
fn parse_status(text: &str) -> (u64, Vec<u32>) {
    let mut rss = 0;
    let mut nspid = Vec::new();
    for line in text.lines() {
        if let Some(v) = line.strip_prefix("VmRSS:") {
            rss = v
                .split_whitespace()
                .next()
                .and_then(|n| n.parse().ok())
                .unwrap_or(0);
        } else if let Some(v) = line.strip_prefix("NSpid:") {
            nspid = v
                .split_whitespace()
                .filter_map(|n| n.parse().ok())
                .collect();
        }
    }
    (rss, nspid)
}

/// NUL-separated arguments as one line.
fn parse_cmdline(bytes: &[u8]) -> String {
    let text = String::from_utf8_lossy(bytes);
    let joined = text
        .split('\0')
        .filter(|a| !a.is_empty())
        .collect::<Vec<_>>()
        .join(" ");
    joined.chars().take(MAX_COMMAND).collect()
}

/// Pids in `cgroup.procs` of `dir` and of every cgroup below it.
fn cgroup_pids(dir: &Path, out: &mut Vec<u32>) {
    if let Ok(text) = std::fs::read_to_string(dir.join("cgroup.procs")) {
        out.extend(text.lines().filter_map(|l| l.trim().parse::<u32>().ok()));
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        if entry.file_type().is_ok_and(|t| t.is_dir()) {
            cgroup_pids(&entry.path(), out);
        }
    }
}

fn read_raw(proc_root: &Path, pid: u32) -> Option<(Raw, String)> {
    let dir = proc_root.join(pid.to_string());
    let (pid, comm, state, ppid, ticks) =
        parse_stat(&std::fs::read_to_string(dir.join("stat")).ok()?)?;
    let (rss_kb, nspid) = std::fs::read_to_string(dir.join("status"))
        .map(|t| parse_status(&t))
        .unwrap_or_default();
    let cmdline = std::fs::read(dir.join("cmdline"))
        .map(|b| parse_cmdline(&b))
        .unwrap_or_default();
    Some((
        Raw {
            pid,
            ppid,
            state,
            comm,
            ticks,
            rss_kb,
            nspid,
        },
        cmdline,
    ))
}

/// Turns raw process data into what the agent sees (see the module docs).
fn present(raw: Vec<(Raw, String)>) -> Vec<ProcessInfo> {
    let nested = raw.iter().any(|(r, _)| r.nspid.len() >= 2);
    let visible: Vec<&(Raw, String)> = raw
        .iter()
        .filter(|(r, _)| !nested || r.nspid.len() >= 2)
        .collect();
    // Host pid → pid inside the sandbox's namespace.
    let inner: HashMap<u32, u32> = visible
        .iter()
        .map(|(r, _)| (r.pid, if nested { r.nspid[1] } else { r.pid }))
        .collect();
    let mut out: Vec<ProcessInfo> = visible
        .into_iter()
        .map(|(r, cmdline)| ProcessInfo {
            pid: inner.get(&r.pid).copied().unwrap_or(r.pid),
            // A parent outside the namespace shows up as 0, as it does
            // inside the sandbox.
            ppid: match inner.get(&r.ppid) {
                Some(p) => *p,
                None if nested => 0,
                None => r.ppid,
            },
            state: r.state.clone(),
            command: if cmdline.is_empty() {
                format!("[{}]", r.comm)
            } else {
                cmdline.clone()
            },
            rss_bytes: r.rss_kb.saturating_mul(1024),
            cpu_seconds: r.ticks as f64 / CLOCK_TICKS,
        })
        .collect();
    out.sort_by_key(|p| p.pid);
    out
}

/// The processes of the cgroup at `cgroup_dir`, read from `proc_root`.
/// An absent cgroup (the agent is not running) gives an empty list.
pub fn list(cgroup_dir: &Path, proc_root: &Path) -> Vec<ProcessInfo> {
    let mut pids = Vec::new();
    cgroup_pids(cgroup_dir, &mut pids);
    pids.sort_unstable();
    pids.dedup();
    pids.truncate(MAX_PROCESSES);
    // A process may exit between the two reads; it is skipped.
    let raw = pids
        .into_iter()
        .filter_map(|pid| read_raw(proc_root, pid))
        .collect();
    present(raw)
}

/// The host pid of the process in the cgroup at `cgroup_dir` whose pid in
/// the sandbox's namespace (the second `NSpid` level, as in [`list`]) is
/// `ns_pid`. As in [`list`], processes outside that namespace are ignored
/// when there is one; without nested namespaces, host pids are matched.
pub fn host_pid(cgroup_dir: &Path, proc_root: &Path, ns_pid: u32) -> Option<u32> {
    let mut pids = Vec::new();
    cgroup_pids(cgroup_dir, &mut pids);
    pids.sort_unstable();
    pids.dedup();
    let nspids: Vec<(u32, Vec<u32>)> = pids
        .into_iter()
        .map(|pid| {
            let status = std::fs::read_to_string(proc_root.join(pid.to_string()).join("status"));
            (pid, status.map(|t| parse_status(&t).1).unwrap_or_default())
        })
        .collect();
    let nested = nspids.iter().any(|(_, ns)| ns.len() >= 2);
    nspids
        .into_iter()
        .find(|(pid, ns)| match ns.as_slice() {
            [_, inner, ..] => *inner == ns_pid,
            _ => !nested && *pid == ns_pid,
        })
        .map(|(pid, _)| pid)
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn stat(pid: u32, comm: &str, state: &str, ppid: u32, utime: u64, stime: u64) -> String {
        format!(
            "{pid} ({comm}) {state} {ppid} 1 1 0 -1 4194560 100 0 0 0 {utime} {stime} 0 0 20 0 1 0 100 1000 50"
        )
    }

    #[test]
    fn stat_with_odd_command_names() {
        let s = stat(42, "a (b) c", "S", 7, 150, 50);
        assert_eq!(
            parse_stat(&s),
            Some((42, "a (b) c".into(), "S".into(), 7, 200))
        );
        assert_eq!(parse_stat("garbage"), None);
    }

    #[test]
    fn status_fields() {
        let (rss, ns) = parse_status("Name:\tx\nVmRSS:\t  2048 kB\nNSpid:\t4312\t5\n");
        assert_eq!((rss, ns), (2048, vec![4312, 5]));
        assert_eq!(parse_status("Name: kthread\n"), (0, vec![]));
    }

    #[test]
    fn cmdline_joins_arguments() {
        assert_eq!(
            parse_cmdline(b"cargo\0build\0--release\0"),
            "cargo build --release"
        );
        assert_eq!(parse_cmdline(b""), "");
    }

    fn write_proc(
        root: &Path,
        host: u32,
        ns: Option<u32>,
        ppid: u32,
        cmdline: &[u8],
    ) -> std::io::Result<()> {
        let dir = root.join(host.to_string());
        std::fs::create_dir_all(&dir)?;
        std::fs::write(dir.join("stat"), stat(host, "bash", "R", ppid, 250, 50))?;
        let nspid = match ns {
            Some(ns) => format!("{host}\t{ns}"),
            None => host.to_string(),
        };
        std::fs::write(
            dir.join("status"),
            format!("Name:\tbash\nVmRSS:\t1000 kB\nNSpid:\t{nspid}\n"),
        )?;
        std::fs::write(dir.join("cmdline"), cmdline)
    }

    #[test]
    fn lists_the_sandbox_namespace_only() -> TestResult {
        let dir = tempfile::tempdir()?;
        let cg = dir.path().join("cg/neurox-wt-a.scope");
        let proc_root = dir.path().join("proc");
        std::fs::create_dir_all(cg.join("sub"))?;
        // 100: shim (outside), 101: bwrap init (ns pid 1), 102: agent (ns
        // pid 2) in a sub-cgroup, 999: listed but already gone.
        std::fs::write(cg.join("cgroup.procs"), "100\n101\n999\n")?;
        std::fs::write(cg.join("sub/cgroup.procs"), "102\n")?;
        write_proc(&proc_root, 100, None, 1, b"agentd\0shim\0")?;
        write_proc(&proc_root, 101, Some(1), 100, b"bwrap\0")?;
        write_proc(&proc_root, 102, Some(2), 101, b"")?;

        let procs = list(&cg, &proc_root);
        assert_eq!(procs.len(), 2);
        assert_eq!((procs[0].pid, procs[0].ppid), (1, 0));
        assert_eq!(procs[0].command, "bwrap");
        assert_eq!((procs[1].pid, procs[1].ppid), (2, 1));
        assert_eq!(procs[1].command, "[bash]");
        assert_eq!(procs[1].state, "R");
        assert_eq!(procs[1].rss_bytes, 1000 * 1024);
        assert!((procs[1].cpu_seconds - 3.0).abs() < 1e-9);
        Ok(())
    }

    #[test]
    fn host_pid_by_sandbox_pid() -> TestResult {
        let dir = tempfile::tempdir()?;
        let cg = dir.path().join("cg");
        let proc_root = dir.path().join("proc");
        std::fs::create_dir_all(cg.join("sub"))?;
        std::fs::write(cg.join("cgroup.procs"), "100\n101\n")?;
        std::fs::write(cg.join("sub/cgroup.procs"), "140\n")?;
        write_proc(&proc_root, 100, None, 1, b"shim\0")?;
        write_proc(&proc_root, 101, Some(1), 100, b"bwrap\0")?;
        write_proc(&proc_root, 140, Some(17), 101, b"Xvfb\0:0\0")?;
        assert_eq!(host_pid(&cg, &proc_root, 17), Some(140));
        assert_eq!(host_pid(&cg, &proc_root, 1), Some(101));
        // A host pid is not mistaken for a sandbox pid.
        assert_eq!(host_pid(&cg, &proc_root, 140), None);
        // Nor is a process outside the sandbox's namespace (the shim).
        assert_eq!(host_pid(&cg, &proc_root, 100), None);
        assert_eq!(host_pid(&cg, &proc_root, 18), None);
        assert_eq!(host_pid(&dir.path().join("nope"), &proc_root, 17), None);
        Ok(())
    }

    #[test]
    fn host_pids_without_namespaces_and_missing_cgroup() -> TestResult {
        let dir = tempfile::tempdir()?;
        let cg = dir.path().join("cg");
        let proc_root = dir.path().join("proc");
        std::fs::create_dir_all(&cg)?;
        std::fs::write(cg.join("cgroup.procs"), "7\n")?;
        write_proc(&proc_root, 7, None, 3, b"sleep\x0010\0")?;
        let procs = list(&cg, &proc_root);
        assert_eq!(procs.len(), 1);
        assert_eq!((procs[0].pid, procs[0].ppid), (7, 3));
        assert_eq!(procs[0].command, "sleep 10");
        assert!(list(&dir.path().join("nope"), &proc_root).is_empty());
        Ok(())
    }
}
