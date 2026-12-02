//! `screen.view`: x11vnc in its own sandbox, relayed to the host loopback.
//!
//! **보안 경계 변경** (ADR 0010, part B). Pieces, all per session:
//!
//! - a host directory `<screen_dir>/<id>-<n>` owned by the human user,
//!   mode 0700, so only agentd (root) and the human uid reach it;
//! - `x11/X0` in it: a socket agentd listens on and relays, connection by
//!   connection, to the worktree's X server (opened without following
//!   symlinks, see [`super::XSocket`]). It is mounted read-only at
//!   `/tmp/.X11-unix` in the x11vnc sandbox, so x11vnc sees display `:0`
//!   but nothing else of the worktree;
//! - `vnc/`: where x11vnc creates its Unix socket (`-rfbport 0`: no TCP);
//! - x11vnc runs in a transient scope with fixed limits, as the human user
//!   without supplementary groups, in `bwrap` with new user/pid/net/uts/ipc
//!   namespaces (no network at all), Landlock and seccomp
//!   (`agentd sandbox-exec`), like an MCP server (ADR 0009);
//! - a TCP listener on `127.0.0.1:<ephemeral>` relaying to x11vnc's socket.
//!
//! Everything is torn down when the [`Session`] is dropped: when the CLI's
//! connection closes, or when x11vnc exits.

use std::io;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use tokio::net::{TcpListener, UnixListener, UnixStream};
use tokio::process::Child;
use tokio::task::JoinHandle;

use crate::sandbox::RO_SYSTEM;

/// Where the session's `vnc/` directory appears inside the x11vnc sandbox.
pub const SANDBOX_VNC_DIR: &str = "/run/neurox/vnc";
/// x11vnc's socket file name.
pub const VNC_SOCKET: &str = "vnc.sock";
/// Resource limits of the x11vnc scope.
pub const MEMORY_MAX: &str = "512M";
pub const TASKS_MAX: u32 = 64;
pub const CPU_QUOTA: &str = "100%";
/// How long x11vnc may take to create its socket.
const START_TIMEOUT: Duration = Duration::from_secs(15);

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// What one x11vnc sandbox needs.
#[derive(Debug, Clone)]
pub struct ViewSpec {
    /// Transient scope unit.
    pub unit: String,
    /// Worktree name, for the description and host name.
    pub worktree: String,
    /// Session directory (holds `x11/` and `vnc/`).
    pub dir: PathBuf,
    /// The x11vnc executable (a Nix store path).
    pub x11vnc: PathBuf,
    /// Allow keyboard and mouse input.
    pub control: bool,
}

/// x11vnc's own arguments.
pub fn x11vnc_args(control: bool) -> Vec<String> {
    let mut a: Vec<String> = [
        "-display",
        ":0",
        // No TCP port; the Unix socket only.
        "-rfbport",
        "0",
        "-unixsock",
    ]
    .map(str::to_owned)
    .to_vec();
    a.push(format!("{SANDBOX_VNC_DIR}/{VNC_SOCKET}"));
    // Shared memory does not cross the IPC namespace boundary to Xvfb.
    a.extend(["-noshm", "-shared", "-forever", "-nopw", "-quiet"].map(str::to_owned));
    if !control {
        a.push("-viewonly".to_owned());
    }
    a
}

/// `systemd-run --scope … -- setpriv … -- bwrap … -- agentd sandbox-exec …
/// -- x11vnc …`.
pub fn argv(spec: &ViewSpec, exe: &Path, uid: u32, gid: u32) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "systemd-run".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        "--unit".into(),
        spec.unit.clone(),
        format!("--description=neurox screen view of {}", spec.worktree),
        format!("--property=MemoryMax={MEMORY_MAX}"),
        format!("--property=TasksMax={TASKS_MAX}"),
        format!("--property=CPUQuota={CPU_QUOTA}"),
        "--".into(),
        "setpriv".into(),
        format!("--reuid={uid}"),
        format!("--regid={gid}"),
        "--clear-groups".into(),
        "--".into(),
        "bwrap".into(),
        "--unshare-user".into(),
        "--unshare-pid".into(),
        "--unshare-net".into(),
        "--unshare-uts".into(),
        "--unshare-ipc".into(),
        "--unshare-cgroup-try".into(),
        "--die-with-parent".into(),
        "--new-session".into(),
        "--hostname".into(),
        "screen-view".into(),
    ];
    for p in RO_SYSTEM {
        a.extend(["--ro-bind-try".to_owned(), (*p).to_owned(), (*p).to_owned()]);
    }
    a.extend(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"].map(str::to_owned));
    a.extend([
        "--ro-bind".to_owned(),
        s(&spec.dir.join("x11")),
        "/tmp/.X11-unix".to_owned(),
        "--bind".to_owned(),
        s(&spec.dir.join("vnc")),
        SANDBOX_VNC_DIR.to_owned(),
        "--chdir".to_owned(),
        "/tmp".to_owned(),
        "--".to_owned(),
        s(exe),
        "sandbox-exec".to_owned(),
        "--rw".to_owned(),
        "/tmp".to_owned(),
        "--rw".to_owned(),
        "/dev".to_owned(),
        "--rw".to_owned(),
        SANDBOX_VNC_DIR.to_owned(),
    ]);
    for p in RO_SYSTEM.iter().copied().chain(["/proc"]) {
        a.extend(["--ro".to_owned(), p.to_owned()]);
    }
    a.push("--".to_owned());
    a.push(s(&spec.x11vnc));
    a.extend(x11vnc_args(spec.control));
    a
}

/// Environment of x11vnc: nothing of agentd's.
pub fn env() -> Vec<(String, String)> {
    vec![
        (
            "PATH".into(),
            "/run/current-system/sw/bin:/bin:/usr/bin".into(),
        ),
        ("HOME".into(), "/tmp".into()),
        ("TMPDIR".into(), "/tmp".into()),
        ("LANG".into(), "C.UTF-8".into()),
    ]
}

/// x11vnc from the worktree's dependency profile (`x11vnc` in `[deps]`),
/// else from the system `PATH`, resolved to its real (store) path so the
/// sandbox can run it.
pub fn find_x11vnc(profile: Option<&Path>, path_env: &str) -> Option<PathBuf> {
    let candidates = profile
        .map(|p| p.join("bin/x11vnc"))
        .into_iter()
        .chain(std::env::split_paths(path_env).map(|d| d.join("x11vnc")));
    for candidate in candidates {
        let Ok(real) = std::fs::canonicalize(&candidate) else {
            continue;
        };
        let executable = std::fs::metadata(&real)
            .map(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
            .unwrap_or(false);
        if executable {
            return Some(real);
        }
    }
    None
}

/// Accepts TCP connections and relays each to the Unix socket `target`.
pub async fn tcp_relay(listener: TcpListener, target: PathBuf) {
    loop {
        let Ok((mut tcp, peer)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        tracing::info!(%peer, "screen view client connected");
        let target = target.clone();
        tokio::spawn(async move {
            match UnixStream::connect(&target).await {
                Ok(mut unix) => {
                    let _ = tokio::io::copy_bidirectional(&mut tcp, &mut unix).await;
                }
                Err(e) => tracing::warn!(error = %e, "screen view: x11vnc unreachable"),
            }
        });
    }
}

/// Accepts Unix connections and relays each to a fresh connection from
/// `connect`.
pub async fn unix_relay<F>(listener: UnixListener, connect: F)
where
    F: Fn() -> io::Result<std::os::unix::net::UnixStream> + Send + Sync + 'static,
{
    let connect = std::sync::Arc::new(connect);
    loop {
        let Ok((mut client, _)) = listener.accept().await else {
            tokio::time::sleep(Duration::from_millis(50)).await;
            continue;
        };
        let connect = std::sync::Arc::clone(&connect);
        tokio::spawn(async move {
            let upstream = tokio::task::spawn_blocking(move || connect())
                .await
                .map_err(io::Error::other)
                .and_then(|r| r)
                .and_then(|s| {
                    s.set_nonblocking(true)?;
                    UnixStream::from_std(s)
                });
            match upstream {
                Ok(mut upstream) => {
                    let _ = tokio::io::copy_bidirectional(&mut client, &mut upstream).await;
                }
                Err(e) => tracing::warn!(error = %e, "screen view: X server unreachable"),
            }
        });
    }
}

/// A running view. Dropping it stops everything.
pub struct Session {
    pub(crate) child: Option<Child>,
    pub(crate) tasks: Vec<JoinHandle<()>>,
    pub(crate) dir: PathBuf,
    /// Scope to stop on drop (none in tests).
    pub(crate) unit: Option<String>,
}

impl Session {
    /// Resolves when x11vnc exits.
    pub async fn wait(&mut self) {
        match self.child.as_mut() {
            Some(child) => {
                let status = child.wait().await;
                tracing::info!(?status, "screen view: x11vnc exited");
            }
            None => std::future::pending().await,
        }
    }
}

impl Drop for Session {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(child) = self.child.as_mut() {
            let _ = child.start_kill();
        }
        if let Some(unit) = self.unit.take() {
            if let Ok(handle) = tokio::runtime::Handle::try_current() {
                handle.spawn(async move {
                    let mut cmd = tokio::process::Command::new("systemctl");
                    cmd.args(["stop", &unit]);
                    let _ = crate::util::run(cmd, "systemctl stop").await;
                });
            }
        }
        let _ = std::fs::remove_dir_all(&self.dir);
        tracing::info!(dir = %self.dir.display(), "screen view closed");
    }
}

/// Waits until x11vnc created its socket, or fails with its log.
pub async fn wait_for_socket(child: &mut Child, socket: &Path, log: &Path) -> Result<(), String> {
    let deadline = tokio::time::Instant::now() + START_TIMEOUT;
    loop {
        if socket.exists() {
            return Ok(());
        }
        if let Ok(Some(status)) = child.try_wait() {
            return Err(format!(
                "x11vnc exited ({status}): {}",
                crate::util::tail(log, 1000)
            ));
        }
        if tokio::time::Instant::now() >= deadline {
            return Err(format!(
                "x11vnc did not start within {START_TIMEOUT:?}: {}",
                crate::util::tail(log, 1000)
            ));
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
}

/// Starts the command of `argv` with x11vnc's environment and its output
/// in `log`.
pub fn spawn(argv: &[String], log: &Path) -> io::Result<Child> {
    let (program, args) = argv
        .split_first()
        .ok_or_else(|| io::Error::other("empty command"))?;
    let out = std::fs::File::create(log)?;
    let err = out.try_clone()?;
    let mut cmd = tokio::process::Command::new(program);
    cmd.args(args)
        .env_clear()
        .envs(env())
        // systemd-run, setpriv and bwrap come from agentd's PATH.
        .env(
            "PATH",
            std::env::var_os("PATH").unwrap_or_else(|| "/run/current-system/sw/bin".into()),
        )
        .stdin(Stdio::null())
        .stdout(out)
        .stderr(err)
        .kill_on_drop(true);
    cmd.spawn()
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    fn spec(control: bool) -> ViewSpec {
        ViewSpec {
            unit: "neurox-view-a-1.scope".into(),
            worktree: "a".into(),
            dir: "/run/neurox-screen/a-1".into(),
            x11vnc: "/nix/store/v-x11vnc/bin/x11vnc".into(),
            control,
        }
    }

    fn position(argv: &[String], window: &[&str]) -> Option<usize> {
        argv.windows(window.len())
            .position(|w| w.iter().zip(window).all(|(a, b)| a == b))
    }

    #[test]
    fn x11vnc_runs_without_network_as_the_human() {
        let a = argv(
            &spec(false),
            Path::new("/nix/store/y/bin/agentd"),
            1000,
            100,
        );
        assert_eq!(
            &a[..6],
            [
                "systemd-run",
                "--scope",
                "--quiet",
                "--collect",
                "--unit",
                "neurox-view-a-1.scope"
            ]
        );
        assert!(position(
            &a,
            &["setpriv", "--reuid=1000", "--regid=100", "--clear-groups"]
        )
        .is_some());
        for flag in [
            "--unshare-user",
            "--unshare-pid",
            "--unshare-net",
            "--die-with-parent",
        ] {
            assert!(a.iter().any(|x| x == flag), "{flag}");
        }
        // The only host paths: the X relay (read-only) and the VNC dir.
        assert!(position(
            &a,
            &["--ro-bind", "/run/neurox-screen/a-1/x11", "/tmp/.X11-unix"]
        )
        .is_some());
        let binds: Vec<&String> = a
            .windows(2)
            .filter(|w| w[0] == "--bind")
            .map(|w| &w[1])
            .collect();
        assert_eq!(binds, ["/run/neurox-screen/a-1/vnc"]);
        assert!(!a
            .iter()
            .any(|x| x.contains("neurox-agent") || x.contains("neurox-proxy")));
        assert!(position(&a, &["/nix/store/y/bin/agentd", "sandbox-exec"]).is_some());
        let x = position(&a, &["--", "/nix/store/v-x11vnc/bin/x11vnc"]).unwrap_or(0);
        assert!(x > 0);
        let tail = &a[x + 2..];
        assert!(position(tail, &["-rfbport", "0"]).is_some());
        assert!(position(tail, &["-unixsock", "/run/neurox/vnc/vnc.sock"]).is_some());
        assert!(tail.iter().any(|x| x == "-viewonly"));
        let control = argv(&spec(true), Path::new("/a"), 1, 1);
        assert!(!control.iter().any(|x| x == "-viewonly"));
    }

    #[test]
    fn x11vnc_is_found_in_the_profile_first() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let profile = dir.path().join("profile");
        let sys = dir.path().join("sys");
        std::fs::create_dir_all(profile.join("bin"))?;
        std::fs::create_dir_all(&sys)?;
        assert_eq!(find_x11vnc(Some(&profile), &s(&sys)), None);
        let bin = sys.join("x11vnc");
        std::fs::write(&bin, "#!/bin/sh\n")?;
        // Not executable: not found.
        assert_eq!(find_x11vnc(Some(&profile), &s(&sys)), None);
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755))?;
        assert_eq!(
            find_x11vnc(Some(&profile), &s(&sys)),
            Some(std::fs::canonicalize(&bin)?)
        );
        let own = profile.join("bin/x11vnc");
        std::fs::write(&own, "#!/bin/sh\n")?;
        std::fs::set_permissions(&own, std::fs::Permissions::from_mode(0o755))?;
        assert_eq!(
            find_x11vnc(Some(&profile), &s(&sys)),
            Some(std::fs::canonicalize(&own)?)
        );
        Ok(())
    }

    /// An echo server on a Unix socket.
    fn echo(listener: UnixListener) -> JoinHandle<()> {
        tokio::spawn(async move {
            while let Ok((mut stream, _)) = listener.accept().await {
                tokio::spawn(async move {
                    let mut buf = [0u8; 64];
                    while let Ok(n) = stream.read(&mut buf).await {
                        if n == 0 || stream.write_all(&buf[..n]).await.is_err() {
                            break;
                        }
                    }
                });
            }
        })
    }

    #[tokio::test]
    async fn relays_tcp_and_unix_to_the_target() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let target = dir.path().join("vnc.sock");
        let _echo = echo(UnixListener::bind(&target)?);

        let tcp = TcpListener::bind("127.0.0.1:0").await?;
        let port = tcp.local_addr()?.port();
        let relay = tokio::spawn(tcp_relay(tcp, target.clone()));
        let mut c = tokio::net::TcpStream::connect(("127.0.0.1", port)).await?;
        c.write_all(b"RFB").await?;
        let mut got = [0u8; 3];
        c.read_exact(&mut got).await?;
        assert_eq!(&got, b"RFB");

        let front = dir.path().join("X0");
        let target2 = target.clone();
        let unix = tokio::spawn(unix_relay(UnixListener::bind(&front)?, move || {
            std::os::unix::net::UnixStream::connect(&target2)
        }));
        let mut c = UnixStream::connect(&front).await?;
        c.write_all(b"x11").await?;
        c.read_exact(&mut got).await?;
        assert_eq!(&got, b"x11");
        relay.abort();
        unix.abort();
        Ok(())
    }

    #[tokio::test]
    async fn dropping_a_session_cleans_up() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let session_dir = dir.path().join("a-1");
        std::fs::create_dir_all(session_dir.join("vnc"))?;
        let child = tokio::process::Command::new("sleep")
            .arg("30")
            .kill_on_drop(true)
            .spawn()?;
        let pid = child.id().ok_or("no pid")?;
        let task = tokio::spawn(std::future::pending::<()>());
        let session = Session {
            child: Some(child),
            tasks: vec![task],
            dir: session_dir.clone(),
            unit: None,
        };
        drop(session);
        assert!(!session_dir.exists());
        // The child is killed (and reaped by tokio).
        for _ in 0..50 {
            let state = std::fs::read_to_string(format!("/proc/{pid}/stat")).unwrap_or_default();
            if state.is_empty() || state.contains(") Z") {
                return Ok(());
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err("child still running".into())
    }

    #[tokio::test]
    async fn a_failing_x11vnc_reports_its_log() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let log = dir.path().join("log");
        let argv: Vec<String> = ["sh", "-c", "echo 'cannot open display' >&2; exit 1"]
            .map(str::to_owned)
            .to_vec();
        let mut child = spawn(&argv, &log)?;
        let err = wait_for_socket(&mut child, &dir.path().join("vnc.sock"), &log)
            .await
            .err()
            .ok_or("expected an error")?;
        assert!(err.contains("cannot open display"), "{err}");
        Ok(())
    }
}
