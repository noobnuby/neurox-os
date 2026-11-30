use std::path::PathBuf;

use clap::Parser;
use neurox_core::paths::{DEFAULT_SOCKET_PATH, SOCKET_ENV};

/// Neurox OS daemon.
#[derive(Debug, Parser)]
#[command(name = "agentd", version, about)]
struct Args {
    /// Path of the API socket.
    #[arg(long, env = SOCKET_ENV, default_value = DEFAULT_SOCKET_PATH)]
    socket: PathBuf,
}

#[tokio::main]
async fn main() -> anyhow::Result<()> {
    tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    run(args).await
}

#[cfg(unix)]
async fn run(args: Args) -> anyhow::Result<()> {
    agentd::listener::run(&args.socket, shutdown_signal()).await?;
    Ok(())
}

#[cfg(not(unix))]
async fn run(args: Args) -> anyhow::Result<()> {
    anyhow::bail!(
        "agentd runs only on Linux (requested socket {})",
        args.socket.display()
    )
}

#[cfg(unix)]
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
