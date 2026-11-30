//! Inside the sandbox: `sandbox-init` (proxy forwarder, signal shield) and
//! `sandbox-exec` (Landlock + seccomp, then exec).

use std::collections::BTreeMap;
use std::net::SocketAddr;
use std::os::unix::process::CommandExt;
use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use landlock::{
    path_beneath_rules, Access, AccessFs, Ruleset, RulesetAttr, RulesetCreatedAttr, RulesetStatus,
    ABI,
};
use seccompiler::{BpfProgram, SeccompAction, SeccompFilter, TargetArch};
use tokio::net::{TcpListener, UnixStream};

/// `sandbox-init`: forwards `listen` to the proxy socket and runs `argv`.
/// Returns the exit code of `argv`.
pub async fn sandbox_init(
    proxy_socket: PathBuf,
    listen: SocketAddr,
    argv: Vec<String>,
) -> anyhow::Result<i32> {
    let (program, args) = argv.split_first().context("no command given")?;
    // Keyboard signals belong to the agent; without this, Ctrl-C on the
    // terminal would kill this process and with it the whole sandbox.
    // Handlers are reset on exec, so the agent keeps default behaviour.
    // Registering a tokio handler replaces the default action for the life of
    // the process; the deliveries are simply never read.
    let mut _shields = Vec::new();
    for sig in [libc::SIGINT, libc::SIGQUIT, libc::SIGTSTP] {
        _shields.push(tokio::signal::unix::signal(
            tokio::signal::unix::SignalKind::from_raw(sig),
        )?);
    }

    let listener = TcpListener::bind(listen)
        .await
        .with_context(|| format!("listening on {listen}"))?;
    tokio::spawn(async move {
        loop {
            let Ok((mut tcp, _)) = listener.accept().await else {
                continue;
            };
            let socket = proxy_socket.clone();
            tokio::spawn(async move {
                match UnixStream::connect(&socket).await {
                    Ok(mut unix) => {
                        let _ = tokio::io::copy_bidirectional(&mut tcp, &mut unix).await;
                    }
                    Err(e) => eprintln!("neurox: proxy unavailable: {e}"),
                }
            });
        }
    });

    let status = tokio::process::Command::new(program)
        .args(args)
        .status()
        .await
        .with_context(|| format!("starting {program}"))?;
    Ok(exit_code(status))
}

/// Exit code in shell convention (128 + signal).
pub fn exit_code(status: std::process::ExitStatus) -> i32 {
    use std::os::unix::process::ExitStatusExt;
    status
        .code()
        .or_else(|| status.signal().map(|s| 128 + s))
        .unwrap_or(1)
}

/// `sandbox-exec`: restricts this process and execs `argv`. Only returns on
/// error.
pub fn sandbox_exec(rw: &[PathBuf], ro: &[PathBuf], argv: &[String]) -> anyhow::Error {
    let (program, args) = match argv.split_first() {
        Some(split) => split,
        None => return anyhow::anyhow!("no command given"),
    };
    if let Err(e) = restrict_paths(rw, ro) {
        return e.context("applying Landlock");
    }
    if let Err(e) = restrict_syscalls() {
        return e.context("applying seccomp");
    }
    let err = std::process::Command::new(program).args(args).exec();
    anyhow::Error::new(err).context(format!("executing {program}"))
}

fn existing(paths: &[PathBuf]) -> Vec<&Path> {
    paths
        .iter()
        .map(PathBuf::as_path)
        .filter(|p| p.exists())
        .collect()
}

/// Landlock: write only below `rw`, read/execute below `ro`, nothing else.
pub fn restrict_paths(rw: &[PathBuf], ro: &[PathBuf]) -> anyhow::Result<()> {
    let abi = ABI::V3;
    let status = Ruleset::default()
        .handle_access(AccessFs::from_all(abi))?
        .create()?
        .add_rules(path_beneath_rules(existing(rw), AccessFs::from_all(abi)))?
        .add_rules(path_beneath_rules(existing(ro), AccessFs::from_read(abi)))?
        .restrict_self()?;
    if status.ruleset == RulesetStatus::NotEnforced {
        bail!("the kernel does not enforce Landlock; refusing to start the agent");
    }
    Ok(())
}

/// System calls an agent never needs (docs/spec.md §5).
pub fn denied_syscalls() -> Vec<i64> {
    let mut calls = vec![
        libc::SYS_mount,
        libc::SYS_umount2,
        libc::SYS_pivot_root,
        libc::SYS_open_tree,
        libc::SYS_move_mount,
        libc::SYS_fsopen,
        libc::SYS_fsconfig,
        libc::SYS_fsmount,
        libc::SYS_fspick,
        libc::SYS_mount_setattr,
        libc::SYS_kexec_load,
        libc::SYS_kexec_file_load,
        libc::SYS_init_module,
        libc::SYS_finit_module,
        libc::SYS_delete_module,
        libc::SYS_bpf,
        libc::SYS_perf_event_open,
        libc::SYS_ptrace,
        libc::SYS_keyctl,
        libc::SYS_add_key,
        libc::SYS_request_key,
        libc::SYS_swapon,
        libc::SYS_swapoff,
        libc::SYS_reboot,
    ];
    #[cfg(target_arch = "x86_64")]
    calls.extend([libc::SYS_iopl, libc::SYS_ioperm]);
    calls
}

pub fn seccomp_program() -> anyhow::Result<BpfProgram> {
    let rules: BTreeMap<i64, Vec<seccompiler::SeccompRule>> = denied_syscalls()
        .into_iter()
        .map(|nr| (nr, Vec::new()))
        .collect();
    let arch = TargetArch::try_from(std::env::consts::ARCH)
        .map_err(|e| anyhow::anyhow!("unsupported architecture: {e:?}"))?;
    let filter = SeccompFilter::new(
        rules,
        SeccompAction::Allow,
        SeccompAction::Errno(libc::EPERM as u32),
        arch,
    )?;
    Ok(filter.try_into()?)
}

/// seccomp: the denied calls fail with `EPERM`.
pub fn restrict_syscalls() -> anyhow::Result<()> {
    seccompiler::apply_filter(&seccomp_program()?)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seccomp_program_compiles_and_covers_spec_examples() -> anyhow::Result<()> {
        let program = seccomp_program()?;
        assert!(!program.is_empty());
        let denied = denied_syscalls();
        for nr in [libc::SYS_mount, libc::SYS_kexec_load, libc::SYS_init_module] {
            assert!(denied.contains(&nr));
        }
        Ok(())
    }
}
