//! `neurox`: command line client for agentd (docs/spec.md §12).

mod client;

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use clap::{CommandFactory, Parser};
use neurox_core::api::{Version, VersionInfo};
use neurox_core::exit;
use neurox_core::paths::{resolve_socket_path, SOCKET_ENV};
use serde::Serialize;

/// How long to wait for agentd before reporting it unreachable.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

/// Neurox OS command line.
#[derive(Debug, Parser)]
#[command(name = "neurox", about, disable_version_flag = true)]
struct Cli {
    /// Print the version of neurox and of the running agentd.
    #[arg(short = 'V', long)]
    version: bool,

    /// Print machine-readable JSON instead of tables.
    #[arg(long, global = true)]
    json: bool,

    /// Path of the agentd API socket.
    #[arg(long, global = true, env = SOCKET_ENV)]
    socket: Option<PathBuf>,
}

/// Output of `neurox --version`.
#[derive(Debug, Serialize)]
struct VersionReport {
    neurox: VersionInfo,
    /// `None` when agentd is unreachable; see `agentd_error`.
    agentd: Option<VersionInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agentd_error: Option<String>,
}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.version {
        return print_version(&cli).await;
    }
    // No command given: show usage.
    let _ = Cli::command().print_help();
    exit::ExitCode::Usage.into()
}

async fn print_version(cli: &Cli) -> ExitCode {
    let socket = resolve_socket_path(cli.socket.as_deref(), None);
    let (agentd, agentd_error) = match query_agentd_version(&socket).await {
        Ok(info) => (Some(info), None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let report = VersionReport {
        neurox: VersionInfo::current(),
        agentd,
        agentd_error,
    };
    if cli.json {
        match serde_json::to_string(&report) {
            Ok(json) => println!("{json}"),
            Err(e) => {
                eprintln!("neurox: {e}");
                return exit::ExitCode::Failure.into();
            }
        }
    } else {
        println!(
            "neurox {} (api {})",
            report.neurox.version, report.neurox.api_version
        );
        match (&report.agentd, &report.agentd_error) {
            (Some(info), _) => println!("agentd {} (api {})", info.version, info.api_version),
            (None, Some(error)) => println!("agentd unreachable: {error}"),
            (None, None) => println!("agentd unreachable"),
        }
    }
    // `--version` describes this binary; an unreachable daemon is reported,
    // not treated as a failure.
    exit::ExitCode::Success.into()
}

async fn query_agentd_version(socket: &std::path::Path) -> anyhow::Result<VersionInfo> {
    let work = async {
        let mut client = client::connect(socket)
            .await
            .map_err(|e| anyhow::anyhow!("cannot connect to {}: {e}", socket.display()))?;
        client.call::<Version>(()).await
    };
    tokio::time::timeout(CONNECT_TIMEOUT, work)
        .await
        .map_err(|_| anyhow::anyhow!("timed out after {CONNECT_TIMEOUT:?}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[tokio::test]
    async fn client_talks_to_agentd_server() -> anyhow::Result<()> {
        let (client_end, server_end) = tokio::io::duplex(4096);
        let server = tokio::spawn(agentd::server::serve_connection(server_end));
        let mut client = client::Client::new(client_end);
        assert_eq!(client.call::<Version>(()).await?, VersionInfo::current());
        assert_eq!(client.call::<Version>(()).await?, VersionInfo::current());
        drop(client);
        server.await??;
        Ok(())
    }
}
