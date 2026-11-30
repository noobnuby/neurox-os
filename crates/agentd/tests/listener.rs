//! Unix socket listener tests.

use std::os::unix::fs::PermissionsExt;
use std::time::Duration;

use agentd::listener::{self, ListenerError, SOCKET_MODE};
use tokio::sync::oneshot;

type TestResult = Result<(), Box<dyn std::error::Error>>;
fn daemon(
    dir: &std::path::Path,
) -> Result<std::sync::Arc<agentd::daemon::Daemon>, Box<dyn std::error::Error>> {
    let cfg = agentd::config::Config {
        state_dir: dir.join("state"),
        run_dir: dir.join("run"),
        proxy_dir: dir.join("proxy"),
        ..Default::default()
    };
    let human = agentd::util::HumanUser {
        name: "test".into(),
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        home: dir.to_path_buf(),
    };
    Ok(std::sync::Arc::new(agentd::daemon::Daemon::new(
        cfg,
        agentd::db::Db::open_in_memory()?,
        human,
        "/bin/false".into(),
    )))
}

#[tokio::test]
async fn binds_with_restricted_mode_and_cleans_up() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("agentd.sock");
    let (stop, stopped) = oneshot::channel::<()>();
    let server = tokio::spawn({
        let path = path.clone();
        let daemon = daemon(dir.path())?;
        async move {
            listener::run(&path, daemon, async {
                let _ = stopped.await;
            })
            .await
        }
    });

    for _ in 0..200 {
        if path.exists() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    let mode = std::fs::metadata(&path)?.permissions().mode() & 0o777;
    assert_eq!(mode, SOCKET_MODE);

    // A second daemon must not steal the socket of a live one.
    assert!(matches!(
        listener::bind(&path).await,
        Err(ListenerError::AlreadyRunning(_))
    ));

    let _ = stop.send(());
    server.await??;
    assert!(!path.exists());
    Ok(())
}

#[tokio::test]
async fn replaces_stale_socket_but_not_regular_files() -> TestResult {
    let dir = tempfile::tempdir()?;
    let path = dir.path().join("agentd.sock");
    drop(std::os::unix::net::UnixListener::bind(&path)?); // leaves a stale socket
    assert!(listener::bind(&path).await.is_ok());

    let file = dir.path().join("file");
    std::fs::write(&file, b"x")?;
    assert!(matches!(
        listener::bind(&file).await,
        Err(ListenerError::NotASocket(_))
    ));
    Ok(())
}
