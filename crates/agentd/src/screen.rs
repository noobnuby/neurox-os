//! Virtual displays of worktrees, as agentd sees them (ADR 0010).
//!
//! The built-in MCP server starts Xvfb inside the worktree's sandbox and
//! reports its pid (`agent.display_started`). That pid is in the sandbox's
//! pid namespace; agentd finds the host pid among the processes of the
//! worktree's cgroup (`NSpid`) and records both, in memory and in the
//! worktree's root-only state directory (so a restarted agentd still knows).
//! The record goes away when the worktree stops.
//!
//! agentd reaches the X server through `/proc/<host pid>/root`, the
//! sandbox's own root, at `tmp/.X11-unix/X<n>`. Those paths are under the
//! agent's control, so they are opened one component at a time without
//! following symlinks ([`XSocket`]), and the socket is reached through
//! `/proc/self/fd`.

pub mod capture;
pub mod view;

use std::collections::HashMap;
use std::os::fd::{AsRawFd, OwnedFd};
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use neurox_core::agent_api::DisplayInfo;
use neurox_core::api::{error_code, ScreenImage, ScreenViewInfo, ScreenViewParams};
use neurox_core::names::WtName;
use neurox_core::rpc::{RpcError, MAX_FRAME_BYTES};
use rustix::fs::{FileType, Mode, OFlags};
use serde::{Deserialize, Serialize};

use crate::config::Config;
use crate::daemon::{api_err, Daemon};
use crate::util::{self, io_failed};

/// File in the worktree's state directory.
const STATE_FILE: &str = "display.json";
/// Room for the rest of the response around the base64 PNG.
const FRAME_OVERHEAD: usize = 4096;

/// A worktree's display as recorded by agentd.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayRecord {
    /// Xvfb's pid in the sandbox's pid namespace (as reported).
    pub ns_pid: u32,
    /// The same process on the host.
    pub host_pid: u32,
    /// X display number.
    pub display: u32,
}

/// Displays of live worktrees.
pub struct Displays {
    state_root: PathBuf,
    map: Mutex<HashMap<String, DisplayRecord>>,
}

impl Displays {
    pub fn new(cfg: &Config) -> Self {
        Self {
            state_root: cfg.state_dir.join("state"),
            map: Mutex::new(HashMap::new()),
        }
    }

    fn file(&self, name: &WtName) -> PathBuf {
        self.state_root.join(name.id()).join(STATE_FILE)
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, DisplayRecord>> {
        self.map
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    pub fn set(&self, name: &WtName, rec: DisplayRecord) -> Result<(), RpcError> {
        let file = self.file(name);
        if let Some(dir) = file.parent() {
            std::fs::create_dir_all(dir).map_err(io_failed("creating the state dir"))?;
        }
        let json = serde_json::to_vec(&rec).map_err(|e| util::failed(e.to_string()))?;
        std::fs::write(&file, json).map_err(io_failed("recording the display"))?;
        self.lock().insert(name.id(), rec);
        Ok(())
    }

    pub fn get(&self, name: &WtName) -> Option<DisplayRecord> {
        if let Some(rec) = self.lock().get(&name.id()) {
            return Some(*rec);
        }
        let rec: DisplayRecord =
            serde_json::from_slice(&std::fs::read(self.file(name)).ok()?).ok()?;
        self.lock().insert(name.id(), rec);
        Some(rec)
    }

    pub fn clear(&self, name: &WtName) {
        self.lock().remove(&name.id());
        let _ = std::fs::remove_file(self.file(name));
    }
}

/// An X server socket inside a sandbox, opened without following symlinks
/// (`O_PATH`); connect through [`XSocket::path`] while it is alive.
pub struct XSocket {
    fd: OwnedFd,
}

impl XSocket {
    /// `<proc_root>/<pid>/root/tmp/.X11-unix/X<display>`.
    pub fn open(proc_root: &Path, pid: u32, display: u32) -> std::io::Result<Self> {
        let root = rustix::fs::open(
            proc_root.join(pid.to_string()).join("root"),
            OFlags::PATH | OFlags::DIRECTORY | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let dir_flags = OFlags::PATH | OFlags::DIRECTORY | OFlags::NOFOLLOW | OFlags::CLOEXEC;
        let tmp = rustix::fs::openat(&root, "tmp", dir_flags, Mode::empty())?;
        let x11 = rustix::fs::openat(&tmp, ".X11-unix", dir_flags, Mode::empty())?;
        let fd = rustix::fs::openat(
            &x11,
            format!("X{display}"),
            OFlags::PATH | OFlags::NOFOLLOW | OFlags::CLOEXEC,
            Mode::empty(),
        )?;
        let stat = rustix::fs::fstat(&fd)?;
        if FileType::from_raw_mode(stat.st_mode) != FileType::Socket {
            return Err(std::io::Error::other("the X display is not a socket"));
        }
        Ok(Self { fd })
    }

    /// A path that reaches the socket.
    pub fn path(&self) -> PathBuf {
        PathBuf::from(format!("/proc/self/fd/{}", self.fd.as_raw_fd()))
    }

    pub fn connect(&self) -> std::io::Result<std::os::unix::net::UnixStream> {
        std::os::unix::net::UnixStream::connect(self.path())
    }
}

/// Numbers view sessions (unit and directory names).
static SESSIONS: AtomicU64 = AtomicU64::new(1);

fn no_display(name: &WtName) -> RpcError {
    api_err(
        error_code::INVALID_STATE,
        format!(
            "{name} has no display; it starts when the agent first uses a GUI tool \
(browser_open, app_tree, screen_capture)"
        ),
    )
}

impl Daemon {
    /// `agent.display_started`: record the worktree's Xvfb.
    pub(crate) async fn agent_display_started(
        &self,
        name: &WtName,
        info: DisplayInfo,
    ) -> Result<(), RpcError> {
        if info.display != 0 {
            return Err(RpcError::new(
                RpcError::INVALID_PARAMS,
                "only display :0 is supported",
            ));
        }
        let collector = Arc::clone(&self.collector);
        let unit = name.unit();
        let ns_pid = info.pid;
        let host_pid = tokio::task::spawn_blocking(move || collector.host_pid(&unit, ns_pid))
            .await
            .map_err(|e| util::failed(format!("looking up the pid: {e}")))?
            .ok_or_else(|| {
                RpcError::new(
                    RpcError::INVALID_PARAMS,
                    format!("pid {ns_pid} is not a process of this worktree"),
                )
            })?;
        self.displays.set(
            name,
            DisplayRecord {
                ns_pid,
                host_pid,
                display: info.display,
            },
        )?;
        tracing::info!(%name, ns_pid, host_pid, "display started");
        Ok(())
    }

    /// The live display of a live worktree.
    async fn live_display(&self, name: &WtName) -> Result<DisplayRecord, RpcError> {
        self.require_live(name)?;
        let rec = self.displays.get(name).ok_or_else(|| no_display(name))?;
        let collector = Arc::clone(&self.collector);
        let unit = name.unit();
        let found = tokio::task::spawn_blocking(move || collector.host_pid(&unit, rec.ns_pid))
            .await
            .map_err(|e| util::failed(format!("looking up the display: {e}")))?;
        if found != Some(rec.host_pid) {
            self.displays.clear(name);
            return Err(no_display(name));
        }
        Ok(rec)
    }

    /// `screen.capture`. Any member of the `neurox` group may call it (the
    /// control socket is the human's, ADR 0002); agents cannot.
    pub async fn screen_capture(&self, name: &WtName) -> Result<ScreenImage, RpcError> {
        let rec = self.live_display(name).await?;
        let proc_root = self.collector.proc_root().to_path_buf();
        let max_png = (MAX_FRAME_BYTES - FRAME_OVERHEAD) / 4 * 3;
        let (png, width, height) = tokio::task::spawn_blocking(move || {
            let socket = XSocket::open(&proc_root, rec.host_pid, rec.display)
                .map_err(|e| util::failed(format!("opening the X display: {e}")))?;
            let image =
                capture::capture_rgb(&socket.path()).map_err(|e| util::failed(e.to_string()))?;
            capture::fit(image, max_png).map_err(|e| util::failed(e.to_string()))
        })
        .await
        .map_err(|e| util::failed(format!("capturing: {e}")))??;
        tracing::info!(%name, width, height, bytes = png.len(), "screen captured");
        Ok(ScreenImage {
            width,
            height,
            png_base64: crate::github::base64(&png),
        })
    }

    /// `screen.view`: starts x11vnc for the worktree's display and a relay
    /// on the host loopback. The returned session lives as long as the
    /// requesting connection (see `server::Outcome::Hold`).
    pub async fn screen_view(
        &self,
        p: &ScreenViewParams,
    ) -> Result<(ScreenViewInfo, view::Session), RpcError> {
        let name = &p.name;
        let wt = self.require_live(name)?;
        let rec = self.live_display(name).await?;
        let path_env = std::env::var("PATH").unwrap_or_default();
        let x11vnc =
            view::find_x11vnc(self.profile_for(&wt).as_deref(), &path_env).ok_or_else(|| {
                util::failed(
                    "x11vnc is not installed: add it to the project's [deps] \
(`neurox project deps add x11vnc`) or to the system",
                )
            })?;

        let n = SESSIONS.fetch_add(1, Ordering::Relaxed);
        let id = format!("{}-{n}", name.id());
        let dir = self.cfg.screen_dir.join(&id);
        let mut session = view::Session {
            child: None,
            tasks: Vec::new(),
            dir: dir.clone(),
            unit: None,
        };
        let (uid, gid) = (self.human.uid, self.human.gid);
        let mkdir = |d: &Path, owner: bool, mode: u32| -> Result<(), RpcError> {
            std::fs::create_dir_all(d).map_err(io_failed("creating the view directory"))?;
            if owner {
                std::os::unix::fs::chown(d, Some(uid), Some(gid)).map_err(io_failed("chown"))?;
            }
            std::fs::set_permissions(d, std::fs::Permissions::from_mode(mode))
                .map_err(io_failed("chmod"))
        };
        mkdir(&dir, true, 0o700)?;
        mkdir(&dir.join("x11"), false, 0o755)?;
        mkdir(&dir.join("vnc"), true, 0o700)?;

        // X relay: x11vnc's only way to the worktree.
        let x0 = dir.join("x11/X0");
        let listener = tokio::net::UnixListener::bind(&x0).map_err(io_failed("binding X0"))?;
        std::fs::set_permissions(&x0, std::fs::Permissions::from_mode(0o666))
            .map_err(io_failed("chmod"))?;
        let proc_root = self.collector.proc_root().to_path_buf();
        session
            .tasks
            .push(tokio::spawn(view::unix_relay(listener, move || {
                XSocket::open(&proc_root, rec.host_pid, rec.display)?.connect()
            })));

        let unit = format!("neurox-view-{id}.scope");
        let spec = view::ViewSpec {
            unit: unit.clone(),
            worktree: name.to_string(),
            dir: dir.clone(),
            x11vnc,
            control: p.control,
        };
        let argv = view::argv(&spec, &self.exe, uid, gid);
        let log = dir.join("x11vnc.log");
        let child = view::spawn(&argv, &log).map_err(io_failed("starting x11vnc"))?;
        session.unit = Some(unit);
        let child = session.child.insert(child);
        let vnc = dir.join("vnc").join(view::VNC_SOCKET);
        view::wait_for_socket(child, &vnc, &log)
            .await
            .map_err(util::failed)?;

        let tcp = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(io_failed("listening on the loopback"))?;
        let port = tcp
            .local_addr()
            .map_err(io_failed("listening on the loopback"))?
            .port();
        session.tasks.push(tokio::spawn(view::tcp_relay(tcp, vnc)));
        tracing::info!(%name, port, control = p.control, "screen view started");
        Ok((
            ScreenViewInfo {
                host: "127.0.0.1".to_owned(),
                port,
            },
            session,
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[test]
    fn records_survive_a_restart_and_clear() -> TestResult {
        let dir = tempfile::tempdir()?;
        let cfg = Config {
            state_dir: dir.path().to_path_buf(),
            ..Default::default()
        };
        let name = WtName::parse("a/b")?;
        let rec = DisplayRecord {
            ns_pid: 17,
            host_pid: 4242,
            display: 0,
        };
        Displays::new(&cfg).set(&name, rec)?;
        // A new agentd reads the file.
        let fresh = Displays::new(&cfg);
        assert_eq!(fresh.get(&name), Some(rec));
        fresh.clear(&name);
        assert_eq!(fresh.get(&name), None);
        assert_eq!(Displays::new(&cfg).get(&name), None);
        Ok(())
    }

    #[test]
    fn x_socket_is_opened_without_following_symlinks() -> TestResult {
        let dir = tempfile::tempdir()?;
        let proc_root = dir.path().join("proc");
        let root = proc_root.join("42/root");
        std::fs::create_dir_all(root.join("tmp/.X11-unix"))?;
        // Missing.
        assert!(XSocket::open(&proc_root, 42, 0).is_err());
        // A regular file is not a display.
        std::fs::write(root.join("tmp/.X11-unix/X0"), "")?;
        assert!(XSocket::open(&proc_root, 42, 0).is_err());
        std::fs::remove_file(root.join("tmp/.X11-unix/X0"))?;
        let _server = std::os::unix::net::UnixListener::bind(root.join("tmp/.X11-unix/X0"))?;
        let socket = XSocket::open(&proc_root, 42, 0)?;
        socket.connect()?;

        // A symlink planted by the agent (here: to another socket) is refused,
        // at the socket and at a directory.
        let outside = dir.path().join("outside.sock");
        let _other = std::os::unix::net::UnixListener::bind(&outside)?;
        std::os::unix::fs::symlink(&outside, root.join("tmp/.X11-unix/X1"))?;
        assert!(XSocket::open(&proc_root, 42, 1).is_err());
        let root2 = proc_root.join("43/root");
        std::fs::create_dir_all(&root2)?;
        std::os::unix::fs::symlink(root.join("tmp"), root2.join("tmp"))?;
        assert!(XSocket::open(&proc_root, 43, 0).is_err());
        Ok(())
    }
}
