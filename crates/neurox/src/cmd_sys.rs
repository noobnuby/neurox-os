//! `neurox sys status` and `neurox sys events`.
//!
//! OWNER: M2 subagent "events" (human-readable output).

use neurox_core::api::{
    GcReport, Severity, SysBackup, SysBackupParams, SysEvent, SysEvents, SysEventsParams, SysGc,
    SysGcParams, SysStatus, SystemStatus,
};
use neurox_core::names::WtName;

use crate::format::timestamp;
use crate::Client;

pub async fn status(json: bool, c: &mut Client) -> anyhow::Result<()> {
    let status = c.call::<SysStatus>(()).await?;
    if json {
        return crate::print_json(&status);
    }
    print!("{}", status_text(&status));
    Ok(())
}

pub async fn events(
    json: bool,
    c: &mut Client,
    since: Option<&str>,
    worktree: Option<WtName>,
    limit: Option<u32>,
) -> anyhow::Result<()> {
    let since = since.map(crate::cmd_usage::parse_time).transpose()?;
    let events = c
        .call::<SysEvents>(SysEventsParams {
            since,
            worktree,
            limit,
        })
        .await?;
    if json {
        return crate::print_json(&events);
    }
    if events.is_empty() {
        println!("no events");
    }
    for event in &events {
        println!("{}", event_line(event));
    }
    Ok(())
}

/// `neurox sys gc [--dry-run]`.
pub async fn gc(json: bool, c: &mut Client, dry_run: bool) -> anyhow::Result<()> {
    let report = c.call::<SysGc>(SysGcParams { dry_run }).await?;
    if json {
        return crate::print_json(&report);
    }
    print!("{}", gc_text(&report));
    Ok(())
}

fn gc_text(r: &GcReport) -> String {
    let verb = if r.dry_run { "would remove" } else { "removed" };
    let mut out = String::new();
    for (what, list) in [
        ("snapshot", &r.snapshots),
        ("leftover", &r.worktrees),
        ("profile", &r.profiles),
    ] {
        for item in list {
            out.push_str(&format!("{verb} {what} {item}\n"));
        }
    }
    out.push_str(&format!(
        "{} snapshots, {} leftovers of removed worktrees, {} profiles {verb}\n",
        r.snapshots.len(),
        r.worktrees.len(),
        r.profiles.len()
    ));
    if r.dry_run {
        out.push_str("Nix store: not collected in a dry run\n");
    } else {
        out.push_str(&format!(
            "Nix store: {:.1} MiB freed\nDISK  / {:.0}% -> {:.0}%\n",
            r.store_bytes_freed as f64 / (1024.0 * 1024.0),
            r.disk_percent_before,
            r.disk_percent_after
        ));
    }
    out
}

/// `neurox sys backup --to DIR [--snapshots] [--include-secrets]`.
pub async fn backup(
    json: bool,
    c: &mut Client,
    to: &std::path::Path,
    snapshots: bool,
    include_secrets: bool,
) -> anyhow::Result<()> {
    // agentd has another working directory.
    let to = std::path::absolute(to)?;
    let report = c
        .call::<SysBackup>(SysBackupParams {
            to,
            snapshots,
            include_secrets,
        })
        .await?;
    if json {
        return crate::print_json(&report);
    }
    for w in &report.warnings {
        eprintln!("warning: {w}");
    }
    println!(
        "{} files, {:.1} MiB written to {}",
        report.files.len(),
        report.bytes as f64 / (1024.0 * 1024.0),
        report.path.display()
    );
    Ok(())
}

const GIB: f64 = 1024.0 * 1024.0 * 1024.0;

fn gb(used: u64, total: u64) -> String {
    format!("{:.1}/{:.1} GB", used as f64 / GIB, total as f64 / GIB)
}

fn percent(used: u64, total: u64) -> f64 {
    if total == 0 {
        0.0
    } else {
        used as f64 * 100.0 / total as f64
    }
}

fn severity(s: Severity) -> &'static str {
    match s {
        Severity::Info => "info",
        Severity::Warning => "warning",
        Severity::Error => "error",
    }
}

/// `2026-11-30 00:48:12  error    login-fix  oom_kill  OOM kill: ...`
fn event_line(e: &SysEvent) -> String {
    let wt = e
        .worktree
        .as_ref()
        .map_or_else(|| "-".to_owned(), ToString::to_string);
    format!(
        "{}  {:<7}  {:<12}  {:<11}  {}",
        timestamp(e.ts),
        severity(e.severity),
        wt,
        e.kind,
        e.message
    )
    .trim_end()
    .to_owned()
}

fn status_text(s: &SystemStatus) -> String {
    let mut out = String::new();
    out.push_str(&format!("CPU   {:.0}%\n", s.cpu_percent));
    out.push_str(&format!(
        "MEM   {} ({:.0}%)\n",
        gb(s.memory_used_bytes, s.memory_total_bytes),
        percent(s.memory_used_bytes, s.memory_total_bytes)
    ));
    for d in &s.disks {
        out.push_str(&format!(
            "DISK  {} {:.0}% ({})\n",
            d.mount,
            percent(d.used_bytes, d.total_bytes),
            gb(d.used_bytes, d.total_bytes)
        ));
    }
    for g in &s.gpus {
        let util = g
            .utilization_percent
            .map(|u| format!(", {u:.0}% busy"))
            .unwrap_or_default();
        let index = g.index.map(|i| format!("{i}: ")).unwrap_or_default();
        let owner = g
            .worktree
            .as_ref()
            .map(|w| format!(" -> {w}"))
            .unwrap_or_default();
        out.push_str(&format!(
            "GPU   {index}{} {}{util}{owner}\n",
            g.name,
            gb(g.memory_used_bytes, g.memory_total_bytes)
        ));
    }
    out.push_str(&format!(
        "PSI   cpu {:.1}%  memory {:.1}%  io {:.1}%\n",
        s.pressure.cpu, s.pressure.memory, s.pressure.io
    ));
    if s.recent.is_empty() {
        out.push_str("\nno warnings in the last 10 minutes\n");
    } else {
        out.push_str("\nrecent:\n");
        for e in &s.recent {
            out.push_str(&event_line(e));
            out.push('\n');
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::{DiskUsage, GpuStatus, Pressure};

    fn event(worktree: Option<&str>) -> Result<SysEvent, neurox_core::names::NameError> {
        Ok(SysEvent {
            id: 1,
            ts: 1_795_963_614,
            worktree: worktree.map(WtName::parse).transpose()?,
            kind: "oom_kill".into(),
            severity: Severity::Error,
            message: "OOM kill: rustc (pid 4312, worktree login-fix)".into(),
        })
    }

    #[test]
    fn event_lines() -> Result<(), Box<dyn std::error::Error>> {
        let line = event_line(&event(Some("login-fix"))?);
        assert!(line.starts_with("2026-11-29 14:46:54  error    login-fix"));
        assert!(line.ends_with("oom_kill     OOM kill: rustc (pid 4312, worktree login-fix)"));
        let line = event_line(&event(None)?);
        assert!(line.contains("  error    -  "), "{line}");
        Ok(())
    }

    #[test]
    fn status_block() -> Result<(), Box<dyn std::error::Error>> {
        const G: u64 = 1024 * 1024 * 1024;
        let s = SystemStatus {
            cpu_percent: 23.4,
            memory_used_bytes: 14 * G,
            memory_total_bytes: 16 * G,
            disks: vec![DiskUsage {
                mount: "/".into(),
                used_bytes: 91 * G,
                total_bytes: 100 * G,
            }],
            gpus: vec![GpuStatus {
                name: "NVIDIA GeForce RTX 4090".into(),
                memory_used_bytes: 22 * G,
                memory_total_bytes: 24 * G,
                utilization_percent: Some(87.0),
                index: Some(0),
                worktree: Some(WtName::parse("train")?),
            }],
            pressure: Pressure {
                cpu: 1.5,
                memory: 61.0,
                io: 0.0,
            },
            recent: vec![event(Some("login-fix"))?],
        };
        let text = status_text(&s);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "CPU   23%");
        assert_eq!(lines[1], "MEM   14.0/16.0 GB (88%)");
        assert_eq!(lines[2], "DISK  / 91% (91.0/100.0 GB)");
        assert_eq!(
            lines[3],
            "GPU   0: NVIDIA GeForce RTX 4090 22.0/24.0 GB, 87% busy -> train"
        );
        assert_eq!(lines[4], "PSI   cpu 1.5%  memory 61.0%  io 0.0%");
        assert_eq!(lines[6], "recent:");
        assert!(lines[7].contains("OOM kill: rustc"));

        let quiet = SystemStatus {
            recent: vec![],
            gpus: vec![],
            ..s
        };
        assert!(status_text(&quiet).ends_with("no warnings in the last 10 minutes\n"));
        Ok(())
    }

    #[test]
    fn gc_summary() {
        let r = GcReport {
            dry_run: true,
            snapshots: vec!["a/100-1".into()],
            ..Default::default()
        };
        let text = gc_text(&r);
        assert!(
            text.starts_with("would remove snapshot a/100-1\n"),
            "{text}"
        );
        assert!(text.contains("1 snapshots, 0 leftovers"), "{text}");
        let done = gc_text(&GcReport {
            dry_run: false,
            store_bytes_freed: 3 * 1024 * 1024,
            disk_percent_before: 90.0,
            disk_percent_after: 70.0,
            ..Default::default()
        });
        assert!(done.contains("3.0 MiB freed\nDISK  / 90% -> 70%"), "{done}");
    }
}
