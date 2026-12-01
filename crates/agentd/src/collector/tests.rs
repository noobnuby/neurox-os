use std::fs;
use std::path::Path;

use super::*;

type R = Result<(), Box<dyn std::error::Error>>;

const MEMINFO: &str =
    "MemTotal:       16303428 kB\nMemFree:          812344 kB\nMemAvailable:    1414660 kB\n";

fn name(s: &str) -> WtName {
    WtName::parse(s).unwrap_or_else(|e| panic!("{e}"))
}

struct Fixture {
    dir: tempfile::TempDir,
    collector: Collector,
}

impl Fixture {
    fn new() -> Result<Self, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let proc_root = dir.path().join("proc");
        fs::create_dir_all(proc_root.join("pressure"))?;
        fs::write(proc_root.join("meminfo"), MEMINFO)?;
        fs::write(
            proc_root.join("stat"),
            "cpu  1000 0 500 8000 500 0 0 0 0 0\n",
        )?;
        for r in ["cpu", "memory", "io"] {
            fs::write(
                proc_root.join("pressure").join(r),
                "some avg10=1.00 avg60=0.50 avg300=0.10 total=10\nfull avg10=0.00 avg60=0.00 avg300=0.00 total=0\n",
            )?;
        }
        fs::create_dir_all(dir.path().join("cgroup"))?;
        let sources = Sources {
            cgroup_root: dir.path().join("cgroup"),
            proc_root,
            kmsg: dir.path().join("kmsg"),
            disks: vec![dir.path().to_path_buf(), dir.path().join("proc")],
            nvidia_smi: dir.path().join("no-nvidia-smi"),
        };
        let collector = Collector::with_sources(dir.path().join("agentd.db"), sources);
        Ok(Self { dir, collector })
    }

    fn proc(&self) -> std::path::PathBuf {
        self.dir.path().join("proc")
    }

    fn set_oom(&self, unit: &str, count: u64) -> R {
        let dir = self.dir.path().join("cgroup").join(unit);
        fs::create_dir_all(&dir)?;
        fs::write(
            dir.join("memory.events"),
            format!("low 0\nhigh 0\nmax 12\noom 1\noom_kill {count}\noom_group_kill 0\n"),
        )?;
        Ok(())
    }

    fn all(&self) -> Result<Vec<SysEvent>, RpcError> {
        self.collector.events(&SysEventsParams {
            since: Some(0),
            worktree: None,
            limit: Some(MAX_LIMIT),
        })
    }
}

#[test]
fn schema_runs_with_the_main_database() -> R {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("agentd.db");
    let _db = crate::db::Db::open(&path)?;
    let c = Collector::with_sources(path.clone(), Sources::system(&Config::default()));
    let e = c.record(None, "disk", Severity::Warning, "disk / exceeded 90%")?;
    assert_eq!(e.id, 1);
    // Opening again (and running SCHEMA again) keeps the data.
    let _db = crate::db::Db::open(&path)?;
    let c = Collector::with_sources(path, Sources::system(&Config::default()));
    assert_eq!(c.events(&SysEventsParams::default())?.len(), 1);
    Ok(())
}

#[test]
fn agent_views_are_scoped_to_the_worktree() -> R {
    let f = Fixture::new()?;
    let c = &f.collector;
    c.record(
        Some(&name("a")),
        "oom_kill",
        Severity::Error,
        "OOM kill in a",
    )?;
    c.record(
        Some(&name("b")),
        "oom_kill",
        Severity::Error,
        "OOM kill in b",
    )?;
    c.record(None, "disk", Severity::Warning, "disk / exceeded 90%")?;
    c.record(Some(&name("a")), "budget", Severity::Info, "info in a")?;

    let scoped = c.agent_events(
        &name("a"),
        &AgentEventsParams {
            since: Some(0),
            ..Default::default()
        },
    )?;
    let messages: Vec<&str> = scoped.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(
        messages,
        ["OOM kill in a", "disk / exceeded 90%", "info in a"]
    );
    let all = c.agent_events(
        &name("a"),
        &AgentEventsParams {
            since: Some(0),
            limit: Some(2),
            all: true,
        },
    )?;
    assert_eq!(all.len(), 2, "limit keeps the newest");
    assert_eq!(all[1].message, "info in a");

    let status = c.status_for(&name("a"))?;
    let recent: Vec<&str> = status.recent.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(recent, ["OOM kill in a", "disk / exceeded 90%"]);
    assert!(status.memory_total_bytes > 0);
    Ok(())
}

#[test]
fn processes_of_a_scope_unit() -> R {
    let f = Fixture::new()?;
    let unit = "neurox-wt-a.scope";
    let cg = f.dir.path().join("cgroup").join(unit);
    fs::create_dir_all(&cg)?;
    fs::write(cg.join("cgroup.procs"), "77\n")?;
    let pdir = f.proc().join("77");
    fs::create_dir_all(&pdir)?;
    fs::write(
        pdir.join("stat"),
        "77 (sleep) S 1 1 1 0 -1 0 0 0 0 0 10 10 0 0 20 0 1 0 1 1 1",
    )?;
    fs::write(pdir.join("status"), "VmRSS:\t4 kB\nNSpid:\t77\n")?;
    fs::write(pdir.join("cmdline"), b"sleep\x00100\x00")?;
    let procs = f.collector.processes(unit);
    assert_eq!(procs.len(), 1);
    assert_eq!(procs[0].command, "sleep 100");
    assert!(f.collector.processes("neurox-wt-missing.scope").is_empty());
    Ok(())
}

#[test]
fn record_returns_the_stored_event() -> R {
    let f = Fixture::new()?;
    let wt = name("login-fix");
    let e = f
        .collector
        .record(Some(&wt), "budget", Severity::Warning, "80% of budget used")?;
    assert_eq!(e.worktree, Some(wt));
    assert_eq!(e.kind, "budget");
    assert!(e.ts > 0);
    assert_eq!(f.all()?, vec![e]);
    Ok(())
}

#[test]
fn events_filters_and_orders() -> R {
    let f = Fixture::new()?;
    let a = name("a");
    let b = name("b");
    let now = util::now();
    let c = &f.collector;
    c.record_at(now - 7200, Some(&a), "k", Severity::Info, "old")?;
    c.record_at(now - 30, Some(&a), "k", Severity::Info, "a1")?;
    c.record_at(now - 20, Some(&b), "k", Severity::Error, "b1")?;
    c.record_at(now - 10, None, "k", Severity::Warning, "sys")?;
    c.record_at(now - 5, Some(&a), "k", Severity::Info, "a2")?;

    let msgs = |v: Vec<SysEvent>| v.into_iter().map(|e| e.message).collect::<Vec<_>>();
    // Default: the last hour, newest last.
    assert_eq!(
        msgs(c.events(&SysEventsParams::default())?),
        ["a1", "b1", "sys", "a2"]
    );
    assert_eq!(
        msgs(c.events(&SysEventsParams {
            worktree: Some(a.clone()),
            ..Default::default()
        })?),
        ["a1", "a2"]
    );
    assert_eq!(
        msgs(c.events(&SysEventsParams {
            since: Some(0),
            worktree: Some(a),
            limit: None,
        })?),
        ["old", "a1", "a2"]
    );
    // The limit keeps the newest ones.
    assert_eq!(
        msgs(c.events(&SysEventsParams {
            limit: Some(2),
            ..Default::default()
        })?),
        ["sys", "a2"]
    );
    assert_eq!(
        c.events(&SysEventsParams {
            limit: Some(0),
            ..Default::default()
        })?
        .len(),
        1
    );
    Ok(())
}

#[test]
fn status_reads_the_sources() -> R {
    let f = Fixture::new()?;
    let c = &f.collector;
    let now = util::now();
    c.record_at(now - 60, None, "disk", Severity::Warning, "recent")?;
    c.record_at(now - 60, None, "info", Severity::Info, "not an anomaly")?;
    c.record_at(now - 3000, None, "disk", Severity::Error, "too old")?;
    fs::write(
        f.proc().join("pressure/io"),
        "some avg10=12.50 avg60=1.00 avg300=0.00 total=5\n",
    )?;

    let s = c.status()?;
    assert_eq!(s.memory_total_bytes, 16_303_428 * 1024);
    assert_eq!(s.memory_used_bytes, (16_303_428 - 1_414_660) * 1024);
    assert_eq!(s.pressure.io, 12.5);
    assert_eq!(s.pressure.cpu, 1.0);
    // The two disk paths are on the same file system: reported once.
    assert_eq!(s.disks.len(), 1);
    assert_eq!(s.disks[0].mount, f.dir.path().display().to_string());
    assert!(s.disks[0].total_bytes >= s.disks[0].used_bytes);
    assert!(s.gpus.is_empty());
    let recent: Vec<_> = s.recent.iter().map(|e| e.message.as_str()).collect();
    assert_eq!(recent, ["recent"]);
    Ok(())
}

#[test]
fn cpu_percent_uses_the_previous_sample() -> R {
    let f = Fixture::new()?;
    assert_eq!(f.collector.sample_cpu(), None);
    std::thread::sleep(Duration::from_millis(150));
    fs::write(
        f.proc().join("stat"),
        "cpu  1200 0 530 8700 570 0 0 0 0 0\n",
    )?;
    let pct = f.collector.cpu_percent();
    assert!((pct - 23.0).abs() < 0.01, "{pct}");
    // Right after, the same value is returned without a new sample.
    assert_eq!(f.collector.cpu_percent(), pct);
    Ok(())
}

#[test]
fn context_matches_the_spec_shape() -> R {
    let f = Fixture::new()?;
    let c = &f.collector;
    let me = name("login-fix");
    let other = name("other");
    let now = util::now();
    c.record_at(
        now - 2000,
        Some(&me),
        "oom_kill",
        Severity::Error,
        "too old",
    )?;
    c.record_at(
        now - 300,
        Some(&me),
        "oom_kill",
        Severity::Error,
        "OOM kill: rustc (pid 4312, worktree login-fix)",
    )?;
    c.record_at(
        now - 200,
        None,
        "disk",
        Severity::Warning,
        "disk / exceeded 90%",
    )?;
    c.record_at(
        now - 100,
        Some(&other),
        "oom_kill",
        Severity::Error,
        "not mine",
    )?;
    c.record_at(
        now - 50,
        Some(&me),
        "note",
        Severity::Info,
        "info is not an anomaly",
    )?;

    let shell = ShellInfo {
        cwd: "~/projects/myapp".into(),
        last_cmd: "cargo build".into(),
        exit_code: 137,
    };
    let ctx = c.context(&me, Some(shell.clone()))?;
    assert_eq!(ctx.shell, Some(shell));
    assert_eq!(ctx.system.mem, "14.2/16 GB");
    assert!(ctx.system.cpu.ends_with('%'), "{}", ctx.system.cpu);
    let mount = f.dir.path().display().to_string();
    assert!(
        ctx.system.disk.starts_with(&format!("{mount} ")),
        "{}",
        ctx.system.disk
    );
    assert!(ctx.system.disk.ends_with('%'));
    assert_eq!(ctx.gpu, None);
    assert_eq!(
        ctx.events,
        [
            format!(
                "{} OOM kill: rustc (pid 4312, worktree login-fix)",
                parse::hh_mm(now - 300)
            ),
            format!("{} disk / exceeded 90%", parse::hh_mm(now - 200)),
        ]
    );
    Ok(())
}

#[test]
fn context_keeps_the_ten_newest_events_oldest_first() -> R {
    let f = Fixture::new()?;
    let now = util::now();
    for i in 0..15 {
        f.collector.record_at(
            now - 100 + i,
            None,
            "kernel",
            Severity::Error,
            &format!("e{i}"),
        )?;
    }
    let ctx = f.collector.context(&name("x"), None)?;
    assert_eq!(ctx.events.len(), CONTEXT_MAX_EVENTS);
    assert!(ctx.events[0].ends_with(" e5"));
    assert!(ctx.events[9].ends_with(" e14"));
    Ok(())
}

#[tokio::test]
async fn oom_counter_without_kmsg_is_recorded() -> R {
    let f = Fixture::new()?;
    let wt = name("login-fix");
    let unit = wt.unit();
    f.set_oom(&unit, 2)?;
    // First reading is a baseline (kills before agentd looked).
    f.collector.scan_worktree(&wt, &unit).await;
    assert!(f.all()?.is_empty());

    f.set_oom(&unit, 3)?;
    f.collector.scan_worktree(&wt, &unit).await;
    let events = f.all()?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].kind, "oom_kill");
    assert_eq!(events[0].severity, Severity::Error);
    assert_eq!(events[0].worktree, Some(wt.clone()));
    assert_eq!(
        events[0].message,
        "OOM kill in worktree login-fix (memory limit reached)"
    );

    // No change, no new event.
    f.collector.scan_worktree(&wt, &unit).await;
    assert_eq!(f.all()?.len(), 1);
    Ok(())
}

#[tokio::test]
async fn kmsg_oom_is_preferred_over_the_counter() -> R {
    let f = Fixture::new()?;
    let wt = name("login-fix");
    let unit = wt.unit();
    f.set_oom(&unit, 0)?;
    f.collector.scan_worktree(&wt, &unit).await;

    let map = HashMap::from([(unit.clone(), wt.clone())]);
    for line in [
        "3,1092,48213456789,-;oom-kill:constraint=CONSTRAINT_MEMCG,nodemask=(null),cpuset=/,mems_allowed=0,oom_memcg=/system.slice/neurox-wt-login-fix.scope,task_memcg=/system.slice/neurox-wt-login-fix.scope,task=rustc,pid=4312,uid=1000",
        "3,1093,48213456800,-;Memory cgroup out of memory: Killed process 4312 (rustc) total-vm:2398812kB, anon-rss:1048576kB",
    ] {
        let rec = parse::parse_kmsg(line).ok_or("parse")?;
        let event = parse::classify_kmsg(&rec, &map).ok_or("classify")?;
        f.collector.handle_kernel_event(event, util::now());
    }
    f.set_oom(&unit, 1)?;
    f.collector.scan_worktree(&wt, &unit).await;

    let events = f.all()?;
    assert_eq!(events.len(), 1, "{events:?}");
    assert_eq!(
        events[0].message,
        "OOM kill: rustc (pid 4312, worktree login-fix)"
    );
    assert_eq!(events[0].worktree, Some(wt));
    Ok(())
}

#[test]
fn kernel_errors_are_rate_limited() -> R {
    let f = Fixture::new()?;
    let ev = |sector: u32| KernelEvent::Error {
        kind: "kernel",
        message: format!("I/O error, dev sda, sector {sector}"),
    };
    f.collector.handle_kernel_event(ev(1), 1000);
    f.collector.handle_kernel_event(ev(2), 1010);
    f.collector.handle_kernel_event(ev(3), 1070);
    let events = f.all()?;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].severity, Severity::Error);
    assert_eq!(events[0].worktree, None);
    Ok(())
}

#[test]
fn pressure_warnings_are_rate_limited() -> R {
    let f = Fixture::new()?;
    fs::write(
        f.proc().join("pressure/memory"),
        "some avg10=75.30 avg60=40.00 avg300=10.00 total=99\n",
    )?;
    f.collector.check_pressure(1000);
    f.collector.check_pressure(1010);
    f.collector.check_pressure(1000 + 301);
    let events = f.all()?;
    assert_eq!(events.len(), 2);
    assert_eq!(events[0].kind, "pressure");
    assert_eq!(events[0].severity, Severity::Warning);
    assert_eq!(events[0].message, "memory pressure 75% (avg10)");
    Ok(())
}

#[test]
fn poll_checks_live_units() -> R {
    let f = Fixture::new()?;
    let wt = name("a");
    let unit = wt.unit();
    f.set_oom(&unit, 0)?;
    let lister: UnitLister = {
        let (wt, unit) = (wt.clone(), unit.clone());
        Arc::new(move || vec![(wt.clone(), unit.clone())])
    };
    f.collector.poll(1, &lister);
    f.set_oom(&unit, 1)?;
    f.collector.poll(2, &lister);
    // Pending: waits for the kmsg line during the grace second.
    assert!(f.all()?.is_empty());
    f.collector.settle_pending(util::now() + 2, false);
    let events = f.all()?;
    assert_eq!(events.len(), 1);
    assert_eq!(events[0].worktree, Some(wt));
    Ok(())
}

#[test]
fn missing_sources_do_not_fail() -> R {
    let dir = tempfile::tempdir()?;
    let sources = Sources {
        cgroup_root: dir.path().join("none"),
        proc_root: dir.path().join("none"),
        kmsg: dir.path().join("none"),
        disks: vec![dir.path().join("none")],
        nvidia_smi: Path::new("definitely-not-installed-nvidia-smi").to_path_buf(),
    };
    let c = Collector::with_sources(dir.path().join("db"), sources);
    let s = c.status()?;
    assert_eq!(s.memory_total_bytes, 0);
    assert!(s.disks.is_empty());
    assert!(s.gpus.is_empty());
    let ctx = c.context(&name("x"), None)?;
    assert_eq!(ctx.system.disk, "");
    assert!(ctx.events.is_empty());
    Ok(())
}

#[test]
fn fake_nvidia_smi_is_used() -> R {
    use std::os::unix::fs::PermissionsExt;
    let f = Fixture::new()?;
    let script = f.dir.path().join("nvidia-smi");
    fs::write(
        &script,
        "#!/bin/sh\necho 'NVIDIA GeForce RTX 4090, 22630, 24564, 87'\n",
    )?;
    fs::set_permissions(&script, fs::Permissions::from_mode(0o755))?;
    let mut sources = f.collector.sources.clone();
    sources.nvidia_smi = script;
    let c = Collector::with_sources(f.dir.path().join("db2"), sources);
    let gpus = c.status()?.gpus;
    assert_eq!(gpus.len(), 1);
    assert_eq!(gpus[0].utilization_percent, Some(87.0));
    let ctx = c.context(&name("x"), None)?;
    assert_eq!(
        ctx.gpu,
        Some(GpuSummary {
            name: "RTX 4090".into(),
            vram: "22.1/24 GB".into(),
        })
    );
    Ok(())
}
