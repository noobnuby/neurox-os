//! Starting external MCP servers.
//!
//! [`SandboxLauncher`] (agentd): each server runs in its own transient
//! scope `neurox-mcp-<worktree id>-<server>.scope` with fixed resource
//! limits, as the human user without supplementary groups, inside `bwrap`
//! with new user/pid/net/uts/ipc namespaces and Landlock + seccomp
//! (`agentd sandbox-exec`), like the agent (ADR 0004). What it sees:
//!
//! - the system read-only (`/nix`, `/etc`, ...);
//! - the worktree's checkout and the repository's git directory read-only;
//! - an empty tmpfs `/tmp`, which is also its `HOME`;
//! - the worktree's proxy socket: its only way out (`sandbox-init` forwards
//!   `127.0.0.1:3128` to it), so the worktree's network policy and log
//!   apply to the server too;
//! - not the agent socket, the worktree's home or anything else.
//!
//! Its secrets are environment variables of that process only: never argv,
//! files or logs.

use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::Arc;

use neurox_core::rpc::RpcError;

use super::{BoxFuture, LaunchSpec, Launcher, ServerConfig};
use crate::config::Config;
use crate::deps::NixBackend;
use crate::project::lock::LockedMcp;
use crate::sandbox::{PROXY_LISTEN, PROXY_SOCKET_NAME, RO_SYSTEM, SANDBOX_PROXY_DIR};

/// Resource limits of one server's scope.
pub const MEMORY_MAX: &str = "1G";
pub const TASKS_MAX: u32 = 256;
pub const CPU_QUOTA: &str = "100%";

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

/// The command line: `systemd-run --scope … -- setpriv … -- bwrap … --
/// agentd sandbox-init … -- agentd sandbox-exec … -- <bin> <args>`.
pub fn argv(spec: &LaunchSpec, exe: &Path, uid: u32, gid: u32) -> Vec<String> {
    let mut a: Vec<String> = vec![
        "systemd-run".into(),
        "--scope".into(),
        "--quiet".into(),
        "--collect".into(),
        "--unit".into(),
        spec.unit.clone(),
        format!(
            "--description=neurox MCP server {} of {}",
            spec.server, spec.worktree
        ),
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
        format!("mcp-{}", spec.server),
    ];
    for p in RO_SYSTEM {
        a.extend(["--ro-bind-try".to_owned(), (*p).to_owned(), (*p).to_owned()]);
    }
    a.extend(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"].map(str::to_owned));
    let src = s(&spec.src_dir);
    let git = s(&spec.gitdir);
    a.extend(["--ro-bind".to_owned(), src.clone(), src.clone()]);
    a.extend(["--ro-bind-try".to_owned(), git.clone(), git.clone()]);
    a.extend([
        "--ro-bind".to_owned(),
        s(&spec.proxy_dir),
        SANDBOX_PROXY_DIR.to_owned(),
        "--chdir".to_owned(),
        src.clone(),
        "--".to_owned(),
    ]);
    let exe = s(exe);
    a.extend([
        exe.clone(),
        "sandbox-init".to_owned(),
        "--proxy-socket".to_owned(),
        format!("{SANDBOX_PROXY_DIR}/{PROXY_SOCKET_NAME}"),
        "--listen".to_owned(),
        PROXY_LISTEN.to_owned(),
        "--".to_owned(),
        exe,
        "sandbox-exec".to_owned(),
        "--rw".to_owned(),
        "/tmp".to_owned(),
        "--rw".to_owned(),
        "/dev".to_owned(),
    ]);
    let mut ro: Vec<String> = RO_SYSTEM.iter().map(|p| (*p).to_owned()).collect();
    ro.extend(["/proc".to_owned(), src, git]);
    for p in ro {
        a.extend(["--ro".to_owned(), p]);
    }
    a.push("--".to_owned());
    a.push(s(&spec.bin));
    a.extend(spec.args.iter().cloned());
    a
}

/// Environment without secrets: the server's own `bin/` first, the proxy,
/// an empty home.
pub fn base_env(bin: &Path) -> Vec<(String, String)> {
    let bin_dir = bin.parent().map(s).unwrap_or_default();
    let proxy = format!("http://{PROXY_LISTEN}");
    let mut env: Vec<(String, String)> = vec![
        (
            "PATH".into(),
            format!("{bin_dir}:/run/current-system/sw/bin:/bin:/usr/bin"),
        ),
        ("HOME".into(), "/tmp".into()),
        ("TMPDIR".into(), "/tmp".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("NO_PROXY".into(), "localhost,127.0.0.1,::1".into()),
        ("no_proxy".into(), "localhost,127.0.0.1,::1".into()),
    ];
    for var in [
        "HTTP_PROXY",
        "HTTPS_PROXY",
        "ALL_PROXY",
        "http_proxy",
        "https_proxy",
        "all_proxy",
    ] {
        env.push((var.into(), proxy.clone()));
    }
    env
}

pub struct SandboxLauncher {
    nix: NixBackend,
    exe: PathBuf,
    uid: u32,
    gid: u32,
}

impl SandboxLauncher {
    pub fn new(cfg: &Config, exe: &Path, uid: u32, gid: u32) -> Self {
        Self {
            nix: NixBackend::new(cfg),
            exe: exe.to_path_buf(),
            uid,
            gid,
        }
    }
}

impl Launcher for SandboxLauncher {
    fn install<'a>(&'a self, cfg: &'a ServerConfig) -> BoxFuture<'a, Result<LockedMcp, RpcError>> {
        Box::pin(async move {
            let locked = match &cfg.locked {
                Some(l) => l.clone(),
                None => {
                    // Not pinned by the trusted lock: resolve from the
                    // system's nixpkgs now (nothing is written).
                    let one = std::iter::once((
                        cfg.name.clone(),
                        crate::project::manifest::McpServer {
                            package: cfg.package.clone(),
                            ..Default::default()
                        },
                    ))
                    .collect();
                    self.nix
                        .resolve_mcp(&one)
                        .await?
                        .pop()
                        .ok_or_else(|| crate::util::failed("resolving the MCP server failed"))?
                }
            };
            self.nix.realize_mcp(&locked).await?;
            Ok(locked)
        })
    }

    fn spawn(&self, spec: &LaunchSpec) -> std::io::Result<tokio::process::Child> {
        let argv = argv(spec, &self.exe, self.uid, self.gid);
        let (program, args) = argv
            .split_first()
            .ok_or_else(|| std::io::Error::other("empty command"))?;
        let mut cmd = tokio::process::Command::new(program);
        cmd.args(args)
            .env_clear()
            .envs(base_env(&spec.bin))
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.expose())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            // systemd-run, setpriv and bwrap are found through this PATH
            // (it includes /run/current-system/sw/bin), as in final verify.
            .kill_on_drop(true);
        cmd.spawn()
    }

    fn stop<'a>(&'a self, unit: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async move {
            let mut cmd = tokio::process::Command::new("systemctl");
            cmd.args(["stop", unit]);
            let _ = crate::util::run(cmd, "systemctl stop").await;
        })
    }
}

/// For tests: runs the given executable directly, without Nix, systemd or
/// bwrap, with only the secrets (and `PATH`) in its environment.
pub struct DirectLauncher {
    /// Server name → executable (overrides the lock's `bin`).
    pub bins: std::collections::HashMap<String, PathBuf>,
    /// Extra arguments per server.
    pub args: std::collections::HashMap<String, Vec<String>>,
    pub spawned: std::sync::Mutex<Vec<String>>,
}

impl DirectLauncher {
    pub fn new(bins: impl IntoIterator<Item = (String, PathBuf)>) -> Arc<Self> {
        Arc::new(Self {
            bins: bins.into_iter().collect(),
            args: std::collections::HashMap::new(),
            spawned: std::sync::Mutex::new(Vec::new()),
        })
    }
}

impl Launcher for DirectLauncher {
    fn install<'a>(&'a self, cfg: &'a ServerConfig) -> BoxFuture<'a, Result<LockedMcp, RpcError>> {
        Box::pin(async move {
            let bin = self
                .bins
                .get(&cfg.name)
                .ok_or_else(|| crate::util::failed(format!("no test binary for {}", cfg.name)))?;
            let mut l = cfg.locked.clone().unwrap_or(LockedMcp {
                name: cfg.name.clone(),
                package: cfg.package.clone(),
                version: "0".into(),
                attr: "test".into(),
                store_path: "/nix/store/00000000000000000000000000000000-test".into(),
                bin: String::new(),
            });
            l.bin = s(bin);
            Ok(l)
        })
    }

    fn spawn(&self, spec: &LaunchSpec) -> std::io::Result<tokio::process::Child> {
        if let Ok(mut s) = self.spawned.lock() {
            s.push(spec.unit.clone());
        }
        let mut cmd = tokio::process::Command::new(&spec.bin);
        cmd.args(&spec.args)
            .args(self.args.get(&spec.server).into_iter().flatten())
            .env_clear()
            // The caller's PATH: tests run under cargo and in the Nix build
            // sandbox, which has no /usr/bin.
            .env(
                "PATH",
                std::env::var_os("PATH").unwrap_or_else(|| "/usr/bin:/bin".into()),
            )
            .envs(spec.env.iter().map(|(k, v)| (k.as_str(), v.expose())))
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true);
        cmd.spawn()
    }

    fn stop<'a>(&'a self, _unit: &'a str) -> BoxFuture<'a, ()> {
        Box::pin(async {})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::Secret;
    use neurox_core::names::WtName;

    fn spec() -> Result<LaunchSpec, Box<dyn std::error::Error>> {
        Ok(LaunchSpec {
            worktree: WtName::parse("a")?,
            server: "github".into(),
            unit: "neurox-mcp-a-github.scope".into(),
            bin: "/nix/store/x-gh/bin/github-mcp-server".into(),
            args: vec!["stdio".into()],
            env: vec![("GITHUB_TOKEN".into(), Secret::new("ghp_secretvalue"))],
            src_dir: "/var/lib/neurox/worktrees/a/src".into(),
            gitdir: "/home/u/repo/.git".into(),
            proxy_dir: "/run/neurox-proxy/a".into(),
        })
    }

    fn position(argv: &[String], window: &[&str]) -> Option<usize> {
        argv.windows(window.len())
            .position(|w| w.iter().zip(window).all(|(a, b)| a == b))
    }

    #[test]
    fn server_runs_in_its_own_sandbox_and_scope() -> Result<(), Box<dyn std::error::Error>> {
        let spec = spec()?;
        let a = argv(&spec, Path::new("/nix/store/y/bin/agentd"), 1000, 100);
        assert_eq!(
            &a[..6],
            [
                "systemd-run",
                "--scope",
                "--quiet",
                "--collect",
                "--unit",
                "neurox-mcp-a-github.scope"
            ]
        );
        assert!(a.contains(&"--property=MemoryMax=1G".to_owned()));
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
            "--new-session",
        ] {
            assert!(a.iter().any(|x| x == flag), "{flag}");
        }
        // Nothing of the host is writable.
        assert!(!a.iter().any(|x| x == "--bind"), "{a:?}");
        let src = "/var/lib/neurox/worktrees/a/src";
        assert!(position(&a, &["--ro-bind", src, src]).is_some());
        assert!(position(
            &a,
            &["--ro-bind", "/run/neurox-proxy/a", "/run/neurox/proxy"]
        )
        .is_some());
        assert!(
            !a.iter().any(|x| x.contains("neurox-agent")),
            "no agent socket"
        );
        assert!(!a.iter().any(|x| x.ends_with("/home")), "no agent home");
        assert!(position(&a, &["--rw", "/tmp", "--rw", "/dev", "--ro"]).is_some());
        assert_eq!(
            &a[a.len() - 3..],
            ["--", "/nix/store/x-gh/bin/github-mcp-server", "stdio"]
        );
        // Secret values never reach the command line.
        assert!(!a.iter().any(|x| x.contains("ghp_secretvalue")));
        Ok(())
    }

    #[test]
    fn environment_has_proxy_and_empty_home() {
        let env = base_env(Path::new("/nix/store/x-gh/bin/github-mcp-server"));
        assert!(env.contains(&("HOME".into(), "/tmp".into())));
        assert!(env.contains(&("HTTPS_PROXY".into(), "http://127.0.0.1:3128".into())));
        assert!(env
            .iter()
            .any(|(k, v)| k == "PATH" && v.starts_with("/nix/store/x-gh/bin:")));
    }
}
