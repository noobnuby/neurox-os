//! The worktree's virtual display (ADR 0010 "Display per worktree").
//!
//! Started by `neurox mcp serve` the first time a GUI tool needs it, inside
//! the sandbox, detached from the MCP server (own process group, output to
//! log files), so it outlives a restarted MCP server. What is running is
//! recorded in `~/.neurox/display/state.json`; the next server reuses it.
//!
//! - Xvfb `:0` (required): the socket is the sandbox's private
//!   `/tmp/.X11-unix/X0`.
//! - A session D-Bus with our own config (the system's `session.conf`
//!   lives under `/etc`, which the sandbox may not have), listening on
//!   `~/.neurox/display/bus`.
//! - The AT-SPI bus launcher, so GUI toolkits expose their accessibility
//!   tree.
//! - A `fonts.conf` naming the fonts of the project profile, for every
//!   program started on the display (`FONTCONFIG_FILE`).
//!
//! Programs come from `PATH` (the project profile first). A missing one is
//! an error naming the `[deps]` entry that provides it.
//!
//! Synchronous code; callers run it on a blocking thread.

use std::fs::{File, OpenOptions};
use std::io::Read;
use std::os::unix::net::UnixStream;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};

/// The display number every worktree uses (its `/tmp` is private).
pub const DISPLAY: u32 = 0;
/// Screen geometry of Xvfb.
pub const SCREEN: &str = "1280x800x24";
/// How long a daemon may take to open its socket.
const START_TIMEOUT: Duration = Duration::from_secs(60);

#[derive(Debug, thiserror::Error)]
pub enum DisplayError {
    #[error(
        "{program} is not installed in this worktree; add `{dep} = \"*\"` to [deps] in \
project.toml (ask the human, or request_approval with kind system_change)"
    )]
    Missing {
        program: &'static str,
        dep: &'static str,
    },
    #[error("{program} did not start: {detail}")]
    Start { program: String, detail: String },
    #[error("{0}")]
    Io(String),
}

fn io(context: &str) -> impl Fn(std::io::Error) -> DisplayError + '_ {
    move |e| DisplayError::Io(format!("{context}: {e}"))
}

/// What is running, as recorded on disk.
#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DisplayState {
    #[serde(default)]
    pub xvfb_pid: Option<u32>,
    #[serde(default)]
    pub dbus_pid: Option<u32>,
    #[serde(default)]
    pub dbus_address: Option<String>,
    #[serde(default)]
    pub atspi_pid: Option<u32>,
}

/// A display that is up.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Display {
    pub number: u32,
    /// Xvfb's pid, if we know it (we started it, now or earlier).
    pub xvfb_pid: Option<u32>,
    /// Whether this call started Xvfb.
    pub started: bool,
    /// Environment for programs on this display.
    pub env: Vec<(String, String)>,
    /// Parts that could not be started (the display works without them).
    pub warnings: Vec<String>,
}

/// Where things are; the defaults are the sandbox's.
#[derive(Debug, Clone)]
pub struct DisplayConfig {
    /// `$HOME`; state lives in `$HOME/.neurox/display`.
    pub home: PathBuf,
    /// Directory of X sockets (`/tmp/.X11-unix`).
    pub x11_dir: PathBuf,
    /// Directories searched for programs (`PATH`).
    pub path: Vec<PathBuf>,
}

impl DisplayConfig {
    /// From `HOME` and `PATH`.
    pub fn from_env() -> Self {
        let home = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/tmp"));
        let path = std::env::var_os("PATH")
            .map(|p| std::env::split_paths(&p).collect())
            .unwrap_or_default();
        Self {
            home,
            x11_dir: PathBuf::from("/tmp/.X11-unix"),
            path,
        }
    }

    pub fn dir(&self) -> PathBuf {
        self.home.join(".neurox").join("display")
    }

    pub fn x_socket(&self) -> PathBuf {
        self.x11_dir.join(format!("X{DISPLAY}"))
    }

    fn state_file(&self) -> PathBuf {
        self.dir().join("state.json")
    }

    fn bus_socket(&self) -> PathBuf {
        self.dir().join("bus")
    }

    pub fn fonts_conf(&self) -> PathBuf {
        self.dir().join("fonts.conf")
    }

    /// `name` in `PATH`.
    pub fn find(&self, name: &str) -> Option<PathBuf> {
        self.path
            .iter()
            .map(|d| d.join(name))
            .find(|p| is_executable(p))
    }

    /// Prefixes of `PATH` entries (`/run/neurox/profile` for
    /// `/run/neurox/profile/bin`) that exist.
    fn prefixes(&self) -> Vec<PathBuf> {
        let mut out: Vec<PathBuf> = Vec::new();
        for d in &self.path {
            if d.file_name().is_some_and(|n| n == "bin") {
                if let Some(parent) = d.parent() {
                    if parent.is_dir() && !out.iter().any(|p| p == parent) {
                        out.push(parent.to_path_buf());
                    }
                }
            }
        }
        out
    }

    /// The AT-SPI bus launcher: in `PATH`, else the `Exec=` of the
    /// `org.a11y.Bus` D-Bus service of a profile (it lives in `libexec`,
    /// which profiles do not merge).
    pub fn find_atspi_launcher(&self) -> Option<PathBuf> {
        if let Some(p) = self.find("at-spi-bus-launcher") {
            return Some(p);
        }
        self.prefixes().into_iter().find_map(|prefix| {
            let service = prefix.join("share/dbus-1/services/org.a11y.Bus.service");
            let text = std::fs::read_to_string(service).ok()?;
            let exec = service_exec(&text)?;
            is_executable(&exec).then_some(exec)
        })
    }

    /// Font directories of the profiles in `PATH`.
    fn font_dirs(&self) -> Vec<PathBuf> {
        self.prefixes()
            .into_iter()
            .map(|p| p.join("share/fonts"))
            .filter(|p| p.is_dir())
            .collect()
    }

    fn load_state(&self) -> DisplayState {
        std::fs::read(self.state_file())
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    fn save_state(&self, state: &DisplayState) -> Result<(), DisplayError> {
        let tmp = self.dir().join(".state.json.tmp");
        let bytes = serde_json::to_vec_pretty(state)
            .map_err(|e| DisplayError::Io(format!("encoding display state: {e}")))?;
        std::fs::write(&tmp, bytes).map_err(io("writing display state"))?;
        std::fs::rename(&tmp, self.state_file()).map_err(io("writing display state"))
    }

    /// Makes sure the display is up and returns it. Idempotent; one caller
    /// at a time per worktree (a lock file).
    pub fn ensure(&self) -> Result<Display, DisplayError> {
        let dir = self.dir();
        std::fs::create_dir_all(&dir).map_err(io("creating ~/.neurox/display"))?;
        let lock = File::create(dir.join("lock")).map_err(io("display lock"))?;
        rustix::fs::flock(&lock, rustix::fs::FlockOperation::LockExclusive)
            .map_err(|e| DisplayError::Io(format!("display lock: {e}")))?;

        let mut state = self.load_state();
        let mut warnings = Vec::new();
        let x_socket = self.x_socket();

        // X server.
        let mut started = false;
        if answers(&x_socket) {
            if !state.xvfb_pid.is_some_and(|p| process_alive(p, "Xvfb")) {
                state.xvfb_pid = None;
            }
        } else {
            let xvfb = self.find("Xvfb").ok_or(DisplayError::Missing {
                program: "Xvfb",
                dep: "xvfb",
            })?;
            let mut cmd = Command::new(&xvfb);
            cmd.args([
                format!(":{DISPLAY}"),
                "-screen".into(),
                "0".into(),
                SCREEN.into(),
                "-nolisten".into(),
                "tcp".into(),
                "-ac".into(),
            ]);
            let pid = spawn_detached(cmd, &dir.join("xvfb.log"), &[])?;
            wait_for_socket(&x_socket, pid, "Xvfb", &dir.join("xvfb.log"))?;
            eprintln!("neurox mcp: started Xvfb (pid {pid})");
            state.xvfb_pid = Some(pid);
            started = true;
        }
        let display = format!(":{DISPLAY}");

        // Fonts for everything started on the display.
        let fonts = self.fonts_conf();
        std::fs::write(
            &fonts,
            fonts_conf(&self.font_dirs(), &dir.join("fontcache")),
        )
        .map_err(io("writing fonts.conf"))?;

        // Session bus.
        let bus = self.bus_socket();
        let address = format!("unix:path={}", bus.display());
        if !answers(&bus) {
            state.dbus_pid = None;
            state.dbus_address = None;
            match self.find("dbus-daemon") {
                None => warnings.push(
                    "no session D-Bus: add `dbus = \"*\"` to [deps] for desktop apps (app_tree)"
                        .to_owned(),
                ),
                Some(daemon) => {
                    let conf = dir.join("session.conf");
                    let services: Vec<PathBuf> = self
                        .prefixes()
                        .into_iter()
                        .map(|p| p.join("share/dbus-1/services"))
                        .filter(|p| p.is_dir())
                        .collect();
                    std::fs::write(&conf, session_conf(&bus, &services))
                        .map_err(io("writing session.conf"))?;
                    let _ = std::fs::remove_file(&bus);
                    let mut cmd = Command::new(daemon);
                    cmd.arg(format!("--config-file={}", conf.display()))
                        .arg("--nofork")
                        .arg("--nopidfile");
                    let log = dir.join("dbus.log");
                    let pid = spawn_detached(cmd, &log, &[("DISPLAY", display.as_str())])?;
                    wait_for_socket(&bus, pid, "dbus-daemon", &log)?;
                    state.dbus_pid = Some(pid);
                    state.dbus_address = Some(address.clone());
                    state.atspi_pid = None;
                }
            }
        }
        let bus_up = state.dbus_address.is_some();

        // Accessibility bus.
        if bus_up && !state.atspi_pid.is_some_and(|p| process_alive(p, "at-spi")) {
            state.atspi_pid = None;
            match self.find_atspi_launcher() {
                None => warnings.push(
                    "no accessibility bus: add `at-spi2-core = \"*\"` to [deps] for app_tree"
                        .to_owned(),
                ),
                Some(launcher) => {
                    let mut cmd = Command::new(launcher);
                    cmd.arg("--launch-immediately");
                    let env = [
                        ("DISPLAY", display.as_str()),
                        ("DBUS_SESSION_BUS_ADDRESS", address.as_str()),
                    ];
                    let pid = spawn_detached(cmd, &dir.join("at-spi.log"), &env)?;
                    state.atspi_pid = Some(pid);
                }
            }
        }

        self.save_state(&state)?;
        let mut env = vec![
            ("DISPLAY".to_owned(), display),
            (
                "FONTCONFIG_FILE".to_owned(),
                fonts.to_string_lossy().into_owned(),
            ),
            // Chromium (and GTK) turn their AT-SPI bridge on only when told
            // assistive technology is in use; app_tree needs it.
            ("ACCESSIBILITY_ENABLED".to_owned(), "1".to_owned()),
        ];
        if bus_up {
            env.push(("DBUS_SESSION_BUS_ADDRESS".to_owned(), address));
        }
        Ok(Display {
            number: DISPLAY,
            xvfb_pid: state.xvfb_pid,
            started,
            env,
            warnings,
        })
    }
}

fn is_executable(p: &Path) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}

/// Whether something accepts connections on a Unix socket.
pub fn answers(socket: &Path) -> bool {
    UnixStream::connect(socket).is_ok()
}

/// Whether `pid` is a live (not zombie) process whose command line
/// mentions `name`. Guards against reused pids.
pub fn process_alive(pid: u32, name: &str) -> bool {
    let proc = PathBuf::from(format!("/proc/{pid}"));
    let Ok(stat) = std::fs::read_to_string(proc.join("stat")) else {
        return false;
    };
    // `pid (comm) S ...`: the state follows the last ')'.
    let state = stat
        .rfind(')')
        .and_then(|i| stat[i + 1..].split_whitespace().next());
    if matches!(state, Some("Z" | "X") | None) {
        return false;
    }
    std::fs::read(proc.join("cmdline"))
        .map(|c| String::from_utf8_lossy(&c).contains(name))
        .unwrap_or(false)
}

/// The `Exec=` program of a D-Bus service file.
pub fn service_exec(text: &str) -> Option<PathBuf> {
    text.lines()
        .find_map(|l| l.trim().strip_prefix("Exec="))
        .and_then(|cmd| cmd.split_whitespace().next())
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
}

/// Starts `cmd` detached: its own process group, stdin from /dev/null,
/// output appended to `log`, `env` added. A thread reaps it when it exits,
/// so a dead daemon is never mistaken for a live one.
pub fn spawn_detached(
    mut cmd: Command,
    log: &Path,
    env: &[(&str, &str)],
) -> Result<u32, DisplayError> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = OpenOptions::new()
        .create(true)
        .append(true)
        .open(log)
        .map_err(io("opening a display log"))?;
    let err = out.try_clone().map_err(io("opening a display log"))?;
    cmd.stdin(Stdio::null())
        .stdout(Stdio::from(out))
        .stderr(Stdio::from(err))
        .process_group(0);
    for (k, v) in env {
        cmd.env(k, v);
    }
    let mut child = cmd.spawn().map_err(|e| DisplayError::Start {
        program: program.clone(),
        detail: e.to_string(),
    })?;
    let pid = child.id();
    let spawned = std::thread::Builder::new()
        .name(format!("reap-{pid}"))
        .spawn(move || {
            let _ = child.wait();
        });
    if spawned.is_err() {
        eprintln!("neurox mcp: cannot start a reaper thread for pid {pid}");
    }
    Ok(pid)
}

/// Waits until `socket` answers, failing early if `pid` dies.
fn wait_for_socket(socket: &Path, pid: u32, program: &str, log: &Path) -> Result<(), DisplayError> {
    let deadline = Instant::now() + START_TIMEOUT;
    loop {
        if answers(socket) {
            return Ok(());
        }
        let dead = !Path::new(&format!("/proc/{pid}")).exists() || !process_running(pid);
        if dead || Instant::now() >= deadline {
            let why = if dead {
                "it exited"
            } else {
                "no socket in time"
            };
            return Err(DisplayError::Start {
                program: program.to_owned(),
                detail: format!("{why}; {}", log_tail(log)),
            });
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Not a zombie.
fn process_running(pid: u32) -> bool {
    std::fs::read_to_string(format!("/proc/{pid}/stat"))
        .ok()
        .and_then(|s| {
            s.rfind(')')
                .and_then(|i| s[i + 1..].split_whitespace().next().map(str::to_owned))
        })
        .is_some_and(|st| st != "Z" && st != "X")
}

/// The last lines of a log, for an error message.
fn log_tail(log: &Path) -> String {
    let mut text = String::new();
    if let Ok(mut f) = File::open(log) {
        let _ = f.read_to_string(&mut text);
    }
    let lines: Vec<&str> = text.lines().rev().take(5).collect();
    if lines.is_empty() {
        format!("see {}", log.display())
    } else {
        let mut lines = lines;
        lines.reverse();
        format!("{} (log {})", lines.join(" | "), log.display())
    }
}

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

/// A fontconfig file: the profiles' fonts, then the system's config if any.
pub fn fonts_conf(dirs: &[PathBuf], cache: &Path) -> String {
    let mut out = String::from(
        "<?xml version=\"1.0\"?>\n<!DOCTYPE fontconfig SYSTEM \"fonts.dtd\">\n<fontconfig>\n",
    );
    for d in dirs {
        out.push_str(&format!(
            "  <dir>{}</dir>\n",
            xml_escape(&d.to_string_lossy())
        ));
    }
    out.push_str(&format!(
        "  <cachedir>{}</cachedir>\n",
        xml_escape(&cache.to_string_lossy())
    ));
    out.push_str("  <include ignore_missing=\"yes\">/etc/fonts/fonts.conf</include>\n");
    out.push_str("</fontconfig>\n");
    out
}

/// A session bus config: like dbus's `session.conf`, listening on `socket`
/// only, with the profiles' service directories.
pub fn session_conf(socket: &Path, services: &[PathBuf]) -> String {
    let mut out = String::from(
        "<!DOCTYPE busconfig PUBLIC \"-//freedesktop//DTD D-Bus Bus Configuration 1.0//EN\"\n \
\"http://www.freedesktop.org/standards/dbus/1.0/busconfig.dtd\">\n<busconfig>\n  <type>session</type>\n",
    );
    out.push_str(&format!(
        "  <listen>unix:path={}</listen>\n",
        xml_escape(&socket.to_string_lossy())
    ));
    out.push_str("  <auth>EXTERNAL</auth>\n");
    for s in services {
        out.push_str(&format!(
            "  <servicedir>{}</servicedir>\n",
            xml_escape(&s.to_string_lossy())
        ));
    }
    out.push_str(
        "  <policy context=\"default\">\n    <allow send_destination=\"*\" eavesdrop=\"true\"/>\n    \
<allow eavesdrop=\"true\"/>\n    <allow own=\"*\"/>\n  </policy>\n</busconfig>\n",
    );
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;
    use std::os::unix::net::UnixListener;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    struct Fixture {
        _tmp: tempfile::TempDir,
        cfg: DisplayConfig,
        bin: PathBuf,
    }

    fn fixture() -> Result<Fixture, Box<dyn std::error::Error>> {
        let tmp = tempfile::tempdir()?;
        let home = tmp.path().join("home");
        let x11 = tmp.path().join("x11");
        let profile = tmp.path().join("profile");
        let bin = profile.join("bin");
        std::fs::create_dir_all(&home)?;
        std::fs::create_dir_all(&x11)?;
        std::fs::create_dir_all(&bin)?;
        let cfg = DisplayConfig {
            home,
            x11_dir: x11,
            path: vec![bin.clone()],
        };
        Ok(Fixture {
            _tmp: tmp,
            cfg,
            bin,
        })
    }

    fn script(path: &Path, body: &str) -> TestResult {
        std::fs::write(path, format!("#!/bin/sh\n{body}\n"))?;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
        Ok(())
    }

    #[test]
    fn missing_xvfb_names_the_dependency() -> TestResult {
        let f = fixture()?;
        let err = f.cfg.ensure().err().ok_or("expected an error")?;
        let text = err.to_string();
        assert!(text.contains("xvfb = \"*\""), "{text}");
        assert!(matches!(err, DisplayError::Missing { dep: "xvfb", .. }));
        Ok(())
    }

    #[test]
    fn a_running_x_server_is_reused() -> TestResult {
        let f = fixture()?;
        // Something already answers on X0 (a display from an earlier MCP
        // server); no Xvfb in PATH is needed then.
        let _x = UnixListener::bind(f.cfg.x_socket())?;
        // A recorded pid that is not an Xvfb is dropped.
        std::fs::create_dir_all(f.cfg.dir())?;
        std::fs::write(
            f.cfg.dir().join("state.json"),
            serde_json::to_vec(&DisplayState {
                xvfb_pid: Some(std::process::id()),
                ..DisplayState::default()
            })?,
        )?;
        let d = f.cfg.ensure()?;
        assert!(!d.started);
        assert_eq!(d.xvfb_pid, None);
        assert!(d.env.contains(&("DISPLAY".to_owned(), ":0".to_owned())));
        // No dbus-daemon, no at-spi: warnings, not errors.
        assert!(
            d.warnings.iter().any(|w| w.contains("dbus = \"*\"")),
            "{:?}",
            d.warnings
        );
        assert!(!d.env.iter().any(|(k, _)| k == "DBUS_SESSION_BUS_ADDRESS"));
        let fonts = std::fs::read_to_string(f.cfg.fonts_conf())?;
        assert!(fonts.contains("<fontconfig>"));
        Ok(())
    }

    #[test]
    fn xvfb_is_started_detached_and_recorded() -> TestResult {
        let f = fixture()?;
        // A fake Xvfb that records its arguments and stays up; the test
        // plays the X server by binding the socket once the fake runs.
        let args = f.cfg.home.join("xvfb-args");
        script(
            &f.bin.join("Xvfb"),
            &format!("echo \"$@\" > {}\nexec sleep 30", args.display()),
        )?;
        let socket = f.cfg.x_socket();
        let args_seen = args.clone();
        let binder = std::thread::spawn(move || {
            for _ in 0..200 {
                if args_seen.exists() {
                    return UnixListener::bind(&socket).ok();
                }
                std::thread::sleep(Duration::from_millis(20));
            }
            None
        });
        let d = f.cfg.ensure()?;
        let _listener = binder.join().map_err(|_| "binder panicked")?;
        assert!(d.started);
        let pid = d.xvfb_pid.ok_or("no pid")?;
        assert_eq!(
            std::fs::read_to_string(&args)?.trim(),
            ":0 -screen 0 1280x800x24 -nolisten tcp -ac"
        );
        // Own process group: not ours.
        let stat = std::fs::read_to_string(format!("/proc/{pid}/stat"))?;
        let fields: Vec<&str> = stat[stat.rfind(')').ok_or("bad stat")? + 2..]
            .split_whitespace()
            .collect();
        assert_eq!(fields[2], pid.to_string(), "pgrp is the child itself");
        let state: DisplayState =
            serde_json::from_slice(&std::fs::read(f.cfg.dir().join("state.json"))?)?;
        assert_eq!(state.xvfb_pid, Some(pid));
        if let Some(p) = i32::try_from(pid)
            .ok()
            .and_then(rustix::process::Pid::from_raw)
        {
            let _ = rustix::process::kill_process(p, rustix::process::Signal::TERM);
        }
        Ok(())
    }

    #[test]
    fn an_xvfb_that_exits_is_reported_with_its_log() -> TestResult {
        let f = fixture()?;
        script(
            &f.bin.join("Xvfb"),
            "echo 'Fatal server error: no screens' >&2\nexit 1",
        )?;
        let err = f.cfg.ensure().err().ok_or("expected an error")?;
        let text = err.to_string();
        assert!(text.contains("Xvfb did not start"), "{text}");
        assert!(text.contains("no screens"), "{text}");
        Ok(())
    }

    #[test]
    fn helpers() {
        assert_eq!(
            service_exec("[D-BUS Service]\nName=org.a11y.Bus\nExec=/nix/store/x-at-spi2-core/libexec/at-spi-bus-launcher --x\n"),
            Some(PathBuf::from("/nix/store/x-at-spi2-core/libexec/at-spi-bus-launcher"))
        );
        assert_eq!(service_exec("Exec=relative"), None);
        let conf = fonts_conf(
            &[PathBuf::from("/run/neurox/profile/share/fonts")],
            Path::new("/h/c"),
        );
        assert!(conf.contains("<dir>/run/neurox/profile/share/fonts</dir>"));
        assert!(conf.contains("<cachedir>/h/c</cachedir>"));
        let bus = session_conf(
            Path::new("/h/bus"),
            &[PathBuf::from("/p/share/dbus-1/services")],
        );
        assert!(bus.contains("<listen>unix:path=/h/bus</listen>"));
        assert!(bus.contains("<servicedir>/p/share/dbus-1/services</servicedir>"));
        assert!(!process_alive(u32::MAX, "x"));
        assert!(process_alive(std::process::id(), ""));
    }

    #[test]
    fn atspi_launcher_from_the_service_file() -> TestResult {
        let f = fixture()?;
        let prefix = f.bin.parent().ok_or("no parent")?.to_path_buf();
        let libexec = prefix.join("libexec");
        std::fs::create_dir_all(&libexec)?;
        let launcher = libexec.join("at-spi-bus-launcher");
        script(&launcher, "exit 0")?;
        let services = prefix.join("share/dbus-1/services");
        std::fs::create_dir_all(&services)?;
        std::fs::write(
            services.join("org.a11y.Bus.service"),
            format!(
                "[D-BUS Service]\nName=org.a11y.Bus\nExec={}\n",
                launcher.display()
            ),
        )?;
        assert_eq!(f.cfg.find_atspi_launcher(), Some(launcher));
        Ok(())
    }
}
