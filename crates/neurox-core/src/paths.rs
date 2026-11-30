//! Well-known filesystem locations.

use std::ffi::OsString;
use std::path::{Path, PathBuf};

/// Default agentd API socket. Created by systemd's `RuntimeDirectory=agentd`.
pub const DEFAULT_SOCKET_PATH: &str = "/run/agentd/agentd.sock";

/// Environment variable overriding the socket path.
pub const SOCKET_ENV: &str = "NEUROX_SOCKET";

/// Resolves the socket path: explicit value, then environment, then default.
pub fn resolve_socket_path(explicit: Option<&Path>, env: Option<OsString>) -> PathBuf {
    match (explicit, env) {
        (Some(path), _) => path.to_path_buf(),
        (None, Some(value)) if !value.is_empty() => PathBuf::from(value),
        _ => PathBuf::from(DEFAULT_SOCKET_PATH),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn explicit_wins() {
        let path = resolve_socket_path(Some(Path::new("/a")), Some("/b".into()));
        assert_eq!(path, PathBuf::from("/a"));
    }

    #[test]
    fn env_then_default() {
        assert_eq!(
            resolve_socket_path(None, Some("/b".into())),
            PathBuf::from("/b")
        );
        assert_eq!(
            resolve_socket_path(None, Some("".into())),
            PathBuf::from(DEFAULT_SOCKET_PATH)
        );
        assert_eq!(
            resolve_socket_path(None, None),
            PathBuf::from(DEFAULT_SOCKET_PATH)
        );
    }
}
