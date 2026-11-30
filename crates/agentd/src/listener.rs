//! Unix socket listener.

use std::future::Future;
use std::io;
use std::os::unix::fs::{FileTypeExt, PermissionsExt};
use std::path::{Path, PathBuf};

use tokio::net::{UnixListener, UnixStream};

/// Socket mode: owner (root) and the `neurox` group only. Agent processes are
/// never members of that group, so they cannot reach the control API.
pub const SOCKET_MODE: u32 = 0o660;

#[derive(Debug, thiserror::Error)]
pub enum ListenerError {
    #[error("another agentd is already listening on {0}")]
    AlreadyRunning(PathBuf),
    #[error("{0} exists and is not a socket")]
    NotASocket(PathBuf),
    #[error("socket {path}: {source}")]
    Io {
        path: PathBuf,
        #[source]
        source: io::Error,
    },
}

impl ListenerError {
    fn io(path: &Path, source: io::Error) -> Self {
        Self::Io {
            path: path.to_path_buf(),
            source,
        }
    }
}

/// Binds the socket, removing a stale one left by a crashed daemon but never
/// stealing the socket of a live one.
pub async fn bind(path: &Path) -> Result<UnixListener, ListenerError> {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if !meta.file_type().is_socket() => {
            return Err(ListenerError::NotASocket(path.to_path_buf()));
        }
        Ok(_) => {
            if UnixStream::connect(path).await.is_ok() {
                return Err(ListenerError::AlreadyRunning(path.to_path_buf()));
            }
            tracing::warn!(path = %path.display(), "removing stale socket");
            std::fs::remove_file(path).map_err(|e| ListenerError::io(path, e))?;
        }
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(ListenerError::io(path, e)),
    }
    let listener = UnixListener::bind(path).map_err(|e| ListenerError::io(path, e))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(SOCKET_MODE))
        .map_err(|e| ListenerError::io(path, e))?;
    Ok(listener)
}

/// Accepts connections until `shutdown` resolves, then removes the socket.
pub async fn run(
    path: &Path,
    daemon: std::sync::Arc<crate::daemon::Daemon>,
    shutdown: impl Future<Output = ()>,
) -> Result<(), ListenerError> {
    let listener = bind(path).await?;
    tracing::info!(path = %path.display(), "agentd listening");
    tokio::pin!(shutdown);
    loop {
        tokio::select! {
            accepted = listener.accept() => match accepted {
                Ok((stream, _)) => {
                    let daemon = daemon.clone();
                    tokio::spawn(async move {
                        if let Err(e) = crate::server::serve_connection(stream, daemon).await {
                            tracing::warn!(error = %e, "connection error");
                        }
                    });
                }
                Err(e) => tracing::warn!(error = %e, "accept failed"),
            },
            () = &mut shutdown => break,
        }
    }
    drop(listener);
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(e) if e.kind() == io::ErrorKind::NotFound => {}
        Err(e) => return Err(ListenerError::io(path, e)),
    }
    tracing::info!("agentd stopped");
    Ok(())
}
