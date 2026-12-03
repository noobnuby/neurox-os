use std::net::SocketAddr;
use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use anyhow::Context;
use clap::{Parser, Subcommand};
use neurox_core::paths::{DEFAULT_SOCKET_PATH, SOCKET_ENV};

/// Neurox OS daemon.
#[derive(Debug, Parser)]
#[command(name = "agentd", version, about)]
struct Args {
    #[command(subcommand)]
    command: Option<Cmd>,

    /// Path of the API socket.
    #[arg(long, env = SOCKET_ENV, default_value = DEFAULT_SOCKET_PATH)]
    socket: PathBuf,

    /// Configuration file.
    #[arg(long, default_value = agentd::config::DEFAULT_CONFIG_PATH)]
    config: PathBuf,

    /// Settings derived from neurox.toml at first boot, layered over --config.
    #[arg(long, default_value = agentd::config::DEFAULT_LOCAL_CONFIG_PATH)]
    local_config: PathBuf,
}

#[derive(Debug, Subcommand)]
enum Cmd {
    /// Serve the API (default).
    Serve,
    /// Internal: per-worktree PTY supervisor.
    #[command(hide = true)]
    Shim {
        #[arg(long)]
        spec: PathBuf,
    },
    /// Internal: first process inside the sandbox.
    #[command(hide = true)]
    SandboxInit {
        #[arg(long)]
        proxy_socket: PathBuf,
        #[arg(long)]
        listen: SocketAddr,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
    /// In-sandbox hooks for agents (talk to the agent socket).
    Hook {
        #[command(subcommand)]
        kind: agentd::hook::HookCmd,
    },
    /// Internal: skill files, run as the human user (JSON on stdin/stdout).
    #[command(hide = true)]
    Skills,
    /// Boot health check after an update (neurox-boot-check.service, ADR 0012).
    BootCheck {
        /// agentd's state directory (holds `update/pending.json`).
        #[arg(long, default_value = "/var/lib/neurox")]
        state_dir: PathBuf,
        /// Seconds agentd and the required units get to come up.
        #[arg(long, default_value_t = 300)]
        timeout: u64,
        /// A unit that must be active (repeatable), e.g. sshd.service.
        #[arg(long = "require-unit")]
        units: Vec<String>,
    },
    /// Internal: applies Landlock and seccomp, then execs the agent.
    #[command(hide = true)]
    SandboxExec {
        #[arg(long)]
        rw: Vec<PathBuf>,
        #[arg(long)]
        ro: Vec<PathBuf>,
        #[arg(last = true, required = true)]
        argv: Vec<String>,
    },
}

fn init_tracing() {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
}

fn runtime() -> anyhow::Result<tokio::runtime::Runtime> {
    Ok(tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()?)
}

fn main() -> ExitCode {
    let args = Args::parse();
    match args.command {
        // Must stay single-threaded: Landlock and seccomp apply per thread.
        Some(Cmd::SandboxExec { rw, ro, argv }) => {
            let err = agentd::confine::sandbox_exec(&rw, &ro, &argv);
            eprintln!("agentd sandbox-exec: {err:#}");
            ExitCode::from(126)
        }
        Some(Cmd::SandboxInit {
            proxy_socket,
            listen,
            argv,
        }) => {
            let result = runtime().and_then(|rt| {
                rt.block_on(agentd::confine::sandbox_init(proxy_socket, listen, argv))
            });
            match result {
                Ok(code) => ExitCode::from(u8::try_from(code).unwrap_or(1)),
                Err(e) => {
                    eprintln!("agentd sandbox-init: {e:#}");
                    ExitCode::from(126)
                }
            }
        }
        Some(Cmd::Hook { kind }) => {
            let code = tokio::runtime::Builder::new_current_thread()
                .enable_all()
                .build()
                .map(|rt| rt.block_on(agentd::hook::run(kind)))
                .unwrap_or(0);
            ExitCode::from(u8::try_from(code).unwrap_or(1))
        }
        Some(Cmd::Skills) => match agentd::skills::child_main() {
            Ok(()) => ExitCode::SUCCESS,
            Err(e) => {
                eprintln!("agentd skills: {e:#}");
                ExitCode::FAILURE
            }
        },
        Some(Cmd::BootCheck {
            state_dir,
            timeout,
            units,
        }) => {
            init_tracing();
            report(runtime().and_then(|rt| rt.block_on(boot_check(state_dir, timeout, units))))
        }
        Some(Cmd::Shim { spec }) => {
            init_tracing();
            report(runtime().and_then(|rt| rt.block_on(agentd::shim::run(&spec))))
        }
        Some(Cmd::Serve) | None => {
            init_tracing();
            report(
                runtime()
                    .and_then(|rt| rt.block_on(serve(args.socket, args.config, args.local_config))),
            )
        }
    }
}

fn report(result: anyhow::Result<()>) -> ExitCode {
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            tracing::error!("{e:#}");
            ExitCode::FAILURE
        }
    }
}

async fn serve(socket: PathBuf, config: PathBuf, local_config: PathBuf) -> anyhow::Result<()> {
    let cfg = agentd::config::Config::load_layered(&config, &local_config)?;
    let human = agentd::util::HumanUser::lookup(&cfg.user)?;
    // Credentials the installer left behind (ADR 0012).
    let import = agentd::secrets::SecretStore::new(&cfg.secrets_dir())
        .import_credentials(&cfg.state_dir.join("import"), |agent| {
            neurox_adapters::get(agent).is_some_and(|a| a.needs_login())
        });
    if let Err(e) = import {
        tracing::error!(error = %e, "importing installer credentials failed");
    }
    let exe = std::env::current_exe().context("locating agentd executable")?;
    std::fs::create_dir_all(&cfg.state_dir)?;
    let db = agentd::db::Db::open(&cfg.db_path())?;
    let daemon = Arc::new(agentd::daemon::Daemon::new(cfg, db, human, exe));
    daemon.prepare_dirs().context("preparing directories")?;
    if let Err(e) = daemon.recover().await {
        tracing::error!(error = %e.message, "recovery incomplete");
    }
    daemon.start_background();
    daemon.start_update_watch();
    agentd::listener::run(&socket, daemon, shutdown_signal()).await?;
    Ok(())
}

async fn boot_check(state_dir: PathBuf, timeout: u64, units: Vec<String>) -> anyhow::Result<()> {
    use agentd::update::check::{BootCheck, Outcome};
    let exe = std::env::current_exe().context("locating agentd executable")?;
    let check = BootCheck {
        runner: Arc::new(agentd::deps::SystemRunner),
        paths: agentd::update::system::SystemPaths::new(&state_dir),
        neurox: exe.with_file_name("neurox"),
        units,
        timeout: std::time::Duration::from_secs(timeout),
        poll: std::time::Duration::from_secs(2),
        boot_id: agentd::util::boot_id(),
    };
    match check.check().await {
        Outcome::Failed { entry, message } => {
            anyhow::bail!("boot check of {entry} failed: {message}; rebooting")
        }
        _ => Ok(()),
    }
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let (mut term, mut int) = match (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) {
        (Ok(term), Ok(int)) => (term, int),
        (Err(e), _) | (_, Err(e)) => {
            tracing::error!(error = %e, "cannot install signal handlers; stopping");
            return;
        }
    };
    tokio::select! {
        _ = term.recv() => tracing::info!("SIGTERM received"),
        _ = int.recv() => tracing::info!("SIGINT received"),
    }
}
