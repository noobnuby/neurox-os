//! Builds the sandbox command line (ADR 0004).
//!
//! `setsid -c` makes the PTY the controlling terminal, `bwrap` creates the
//! namespaces and mounts, `agentd sandbox-init` runs the proxy forwarder and
//! `agentd sandbox-exec` applies Landlock and seccomp before exec'ing the
//! agent.

use std::path::{Path, PathBuf};

/// Where the worktree's proxy directory appears inside the sandbox.
pub const SANDBOX_PROXY_DIR: &str = "/run/neurox/proxy";
/// Proxy socket file name inside that directory.
pub const PROXY_SOCKET_NAME: &str = "proxy.sock";
/// Address the in-sandbox forwarder listens on.
pub const PROXY_LISTEN: &str = "127.0.0.1:3128";
/// Where the worktree's dependency profile appears (ADR 0008).
pub const SANDBOX_PROFILE_DIR: &str = "/run/neurox/profile";

/// System paths mounted read-only.
pub const RO_SYSTEM: &[&str] = &["/nix", "/etc", "/run/current-system", "/bin", "/usr"];

/// Paths of the repository's common git directory that must stay read-only,
/// because writing them runs code outside the sandbox (hooks, config).
pub const GIT_RO_ENTRIES: &[&str] = &["config", "hooks", "modules", "info"];

#[derive(Debug, Clone)]
pub struct SandboxPlan {
    /// Worktree id (used as host name).
    pub id: String,
    /// The worktree's btrfs subvolume.
    pub worktree_dir: PathBuf,
    /// Working directory of the agent.
    pub src_dir: PathBuf,
    /// Common git directory of the main repository.
    pub gitdir: PathBuf,
    /// Host directory holding the worktree's proxy socket.
    pub proxy_dir: PathBuf,
    /// Host directory holding the worktree's agent socket (ADR 0006).
    pub agent_dir: PathBuf,
    /// The project's dependency profile, if it has `[deps]` (ADR 0008).
    pub profile: Option<PathBuf>,
    /// GPU assigned by the queue (ADR 0012): its device nodes are bound in.
    pub gpu: Option<u32>,
    /// The agentd executable (in the Nix store, visible inside).
    pub exe: PathBuf,
    /// The agent's argv.
    pub command: Vec<String>,
}

fn s(p: &Path) -> String {
    p.to_string_lossy().into_owned()
}

impl SandboxPlan {
    /// Paths the agent may write (Landlock).
    pub fn rw_paths(&self) -> Vec<PathBuf> {
        vec![
            self.worktree_dir.clone(),
            self.gitdir.clone(),
            PathBuf::from("/tmp"),
            PathBuf::from("/dev"),
        ]
    }

    /// Paths the agent may read and execute (Landlock).
    pub fn ro_paths(&self) -> Vec<PathBuf> {
        let mut paths: Vec<PathBuf> = RO_SYSTEM.iter().map(PathBuf::from).collect();
        paths.push(PathBuf::from("/proc"));
        paths.push(PathBuf::from(SANDBOX_PROFILE_DIR));
        if self.gpu.is_some() {
            // The user-space driver (libcuda). Device nodes are under /dev,
            // which is already writable: bwrap's /dev holds only what is
            // bound into it.
            paths.push(PathBuf::from(crate::gpu::DRIVER_DIR));
        }
        paths
    }

    /// Full argv, starting with `setsid`.
    pub fn argv(&self) -> Vec<String> {
        let mut a: Vec<String> = [
            "setsid",
            "-c",
            "bwrap",
            "--unshare-user",
            "--uid",
            "0",
            "--gid",
            "0",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--unshare-ipc",
            "--unshare-cgroup-try",
            "--die-with-parent",
            "--hostname",
        ]
        .iter()
        .map(|x| (*x).to_owned())
        .collect();
        a.push(self.id.clone());
        for p in RO_SYSTEM {
            a.extend(["--ro-bind-try".to_owned(), (*p).to_owned(), (*p).to_owned()]);
        }
        a.extend(["--proc", "/proc", "--dev", "/dev", "--tmpfs", "/tmp"].map(str::to_owned));
        if let Some(gpu) = self.gpu {
            // Only the assigned GPU's node plus the shared control nodes,
            // each only if the host has it (ADR 0012).
            for node in crate::gpu::device_nodes(gpu) {
                a.extend(["--dev-bind-try".to_owned(), node.clone(), node]);
            }
            let driver = crate::gpu::DRIVER_DIR.to_owned();
            a.extend(["--ro-bind-try".to_owned(), driver.clone(), driver]);
        }
        let wt = s(&self.worktree_dir);
        a.extend(["--bind".to_owned(), wt.clone(), wt]);
        let git = s(&self.gitdir);
        a.extend(["--bind".to_owned(), git.clone(), git]);
        for entry in GIT_RO_ENTRIES {
            let p = s(&self.gitdir.join(entry));
            a.extend(["--ro-bind-try".to_owned(), p.clone(), p]);
        }
        a.extend([
            "--ro-bind".to_owned(),
            s(&self.proxy_dir),
            SANDBOX_PROXY_DIR.to_owned(),
            "--ro-bind".to_owned(),
            s(&self.agent_dir),
            neurox_core::agent_api::SANDBOX_AGENT_DIR.to_owned(),
        ]);
        if let Some(profile) = &self.profile {
            a.extend([
                "--ro-bind".to_owned(),
                s(profile),
                SANDBOX_PROFILE_DIR.to_owned(),
            ]);
        }
        a.extend(["--chdir".to_owned(), s(&self.src_dir), "--".to_owned()]);
        let exe = s(&self.exe);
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
        ]);
        for p in self.rw_paths() {
            a.extend(["--rw".to_owned(), s(&p)]);
        }
        for p in self.ro_paths() {
            a.extend(["--ro".to_owned(), s(&p)]);
        }
        a.push("--".to_owned());
        a.extend(self.command.iter().cloned());
        a
    }

    /// argv for a run without a terminal (final verify): no `setsid -c`.
    pub fn argv_no_tty(&self) -> Vec<String> {
        self.argv().into_iter().skip(2).collect()
    }
}

/// Environment of every sandboxed agent (the adapter adds its own).
/// `hook` is the agentd binary, reachable inside through `/nix`.
pub fn base_env(name: &str, home: &Path, hook: &Path) -> Vec<(String, String)> {
    let proxy = format!("http://{PROXY_LISTEN}");
    let mut env: Vec<(String, String)> = vec![
        ("NEUROX_HOOK".into(), s(hook)),
        ("HOME".into(), s(home)),
        (
            "PATH".into(),
            // Project dependencies first, then the system (ADR 0008).
            "/run/neurox/profile/bin:/run/current-system/sw/bin:/bin:/usr/bin".into(),
        ),
        ("TERM".into(), "xterm-256color".into()),
        ("LANG".into(), "C.UTF-8".into()),
        ("NEUROX_WORKTREE".into(), name.into()),
        // The worktree's virtual display (ADR 0010); started on first use.
        ("DISPLAY".into(), ":0".into()),
        // NixOS bash sources /etc/bashrc before ~/.bashrc, and its
        // set-environment would replace PATH (dropping the profile). The
        // environment here is complete, so mark it as already set.
        ("__NIXOS_SET_ENVIRONMENT_DONE".into(), "1".into()),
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

#[cfg(test)]
mod tests {
    use super::*;

    fn plan() -> SandboxPlan {
        SandboxPlan {
            id: "a".into(),
            worktree_dir: "/var/lib/neurox/worktrees/a".into(),
            src_dir: "/var/lib/neurox/worktrees/a/src".into(),
            gitdir: "/home/u/repo/.git".into(),
            proxy_dir: "/run/neurox-proxy/a".into(),
            agent_dir: "/run/neurox-agent/a".into(),
            profile: Some("/var/lib/neurox/profiles/abc".into()),
            gpu: None,
            exe: "/nix/store/x/bin/agentd".into(),
            command: vec!["bash".into(), "-i".into()],
        }
    }

    fn position(argv: &[String], window: &[&str]) -> Option<usize> {
        argv.windows(window.len())
            .position(|w| w.iter().zip(window).all(|(a, b)| a == b))
    }

    #[test]
    fn unshares_every_namespace_and_maps_root() {
        let argv = plan().argv();
        assert_eq!(&argv[..3], ["setsid", "-c", "bwrap"]);
        for flag in [
            "--unshare-user",
            "--unshare-pid",
            "--unshare-net",
            "--unshare-uts",
            "--unshare-ipc",
        ] {
            assert!(argv.iter().any(|a| a == flag), "missing {flag}");
        }
        assert!(position(&argv, &["--uid", "0"]).is_some());
        assert!(position(&argv, &["--die-with-parent"]).is_some());
    }

    #[test]
    fn git_control_files_are_read_only_after_the_rw_bind() -> Result<(), String> {
        let argv = plan().argv();
        let rw = position(&argv, &["--bind", "/home/u/repo/.git", "/home/u/repo/.git"])
            .ok_or("no git bind")?;
        let ro = position(
            &argv,
            &[
                "--ro-bind-try",
                "/home/u/repo/.git/hooks",
                "/home/u/repo/.git/hooks",
            ],
        )
        .ok_or("no hooks ro-bind")?;
        assert!(ro > rw, "later mounts must override the rw bind");
        assert!(position(
            &argv,
            &[
                "--ro-bind-try",
                "/home/u/repo/.git/config",
                "/home/u/repo/.git/config"
            ]
        )
        .is_some());
        Ok(())
    }

    #[test]
    fn nothing_else_of_the_host_is_writable() {
        let argv = plan().argv();
        let rw_binds: Vec<&String> = argv
            .windows(2)
            .filter(|w| w[0] == "--bind")
            .map(|w| &w[1])
            .collect();
        assert_eq!(
            rw_binds,
            ["/var/lib/neurox/worktrees/a", "/home/u/repo/.git"]
        );
    }

    #[test]
    fn agent_command_runs_last_through_init_and_exec() -> Result<(), String> {
        let argv = plan().argv();
        let init =
            position(&argv, &["/nix/store/x/bin/agentd", "sandbox-init"]).ok_or("no init")?;
        let exec =
            position(&argv, &["/nix/store/x/bin/agentd", "sandbox-exec"]).ok_or("no exec")?;
        assert!(init < exec);
        assert_eq!(&argv[argv.len() - 3..], ["--", "bash", "-i"]);
        assert!(position(&argv, &["--rw", "/var/lib/neurox/worktrees/a"]).is_some());
        assert!(position(&argv, &["--ro", "/nix"]).is_some());
        Ok(())
    }

    #[test]
    fn only_the_assigned_gpu_is_bound() -> Result<(), String> {
        let argv = plan().argv();
        assert!(!argv.iter().any(|a| a.starts_with("/dev/nvidia")));
        let mut p = plan();
        p.gpu = Some(1);
        let argv = p.argv();
        let dev = position(&argv, &["--dev", "/dev"]).ok_or("no /dev")?;
        let gpu = position(&argv, &["--dev-bind-try", "/dev/nvidia1", "/dev/nvidia1"])
            .ok_or("no GPU bind")?;
        assert!(gpu > dev, "device binds must come after the fresh /dev");
        assert!(position(
            &argv,
            &["--dev-bind-try", "/dev/nvidiactl", "/dev/nvidiactl"]
        )
        .is_some());
        assert!(!argv.iter().any(|a| a == "/dev/nvidia0"));
        let dev_binds = argv.iter().filter(|a| *a == "--dev-bind-try").count();
        assert_eq!(dev_binds, 4, "the GPU node and three shared nodes");
        assert!(p.ro_paths().contains(&PathBuf::from("/run/opengl-driver")));
        assert!(!plan()
            .ro_paths()
            .contains(&PathBuf::from("/run/opengl-driver")));
        Ok(())
    }

    #[test]
    fn proxy_env_points_to_forwarder() {
        let env = base_env("a", Path::new("/h"), Path::new("/nix/store/x/bin/agentd"));
        assert!(env.contains(&("NEUROX_HOOK".into(), "/nix/store/x/bin/agentd".into())));
        assert!(env.contains(&("HTTPS_PROXY".into(), "http://127.0.0.1:3128".into())));
        assert!(env.contains(&("HOME".into(), "/h".into())));
        assert!(env.contains(&("__NIXOS_SET_ENVIRONMENT_DONE".into(), "1".into())));
        let path = env
            .iter()
            .find(|(k, _)| k == "PATH")
            .map(|(_, v)| v.as_str());
        assert!(path.is_some_and(|p| p.starts_with("/run/neurox/profile/bin:")));
    }
}
