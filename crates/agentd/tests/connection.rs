//! End-to-end tests of the connection loop over an in-memory stream.

use std::sync::Arc;

use agentd::daemon::Daemon;
use neurox_core::rpc::{self, Id, Request, Response, RpcError, MAX_FRAME_BYTES};
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader};

type TestResult = Result<(), Box<dyn std::error::Error>>;

fn daemon(dir: &std::path::Path) -> Result<Arc<Daemon>, Box<dyn std::error::Error>> {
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
    Ok(Arc::new(Daemon::new(
        cfg,
        agentd::db::Db::open_in_memory()?,
        human,
        "/bin/false".into(),
    )))
}

async fn read_response<R>(reader: &mut R) -> Result<Response, Box<dyn std::error::Error>>
where
    R: tokio::io::AsyncBufRead + Unpin,
{
    let mut buf = Vec::new();
    assert!(rpc::read_frame(reader, &mut buf).await?, "unexpected eof");
    Ok(serde_json::from_slice(&buf)?)
}

#[tokio::test]
async fn serves_multiple_requests_on_one_connection() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (client, server) = tokio::io::duplex(4096);
    let task = tokio::spawn(agentd::server::serve_connection(
        server,
        daemon(dir.path())?,
    ));
    let (reader, mut writer) = tokio::io::split(client);
    let mut reader = BufReader::new(reader);

    for id in 1..=3 {
        let request = Request::new(Id::Num(id), "agentd.version", Value::Null);
        rpc::write_frame(&mut writer, &request).await?;
        let response = read_response(&mut reader).await?;
        assert_eq!(response.id, Some(Id::Num(id)));
        assert!(response.error.is_none());
    }
    drop(writer);
    drop(reader);
    task.await??;
    Ok(())
}

#[tokio::test]
async fn oversized_frame_gets_error_and_closes() -> TestResult {
    let dir = tempfile::tempdir()?;
    let (client, server) = tokio::io::duplex(64 * 1024);
    let task = tokio::spawn(agentd::server::serve_connection(
        server,
        daemon(dir.path())?,
    ));
    let (reader, mut writer) = tokio::io::split(client);
    let mut reader = BufReader::new(reader);

    let junk = vec![b'x'; MAX_FRAME_BYTES + 1];
    let write = tokio::spawn(async move {
        // The server may close before reading everything; ignore write errors.
        let _ = writer.write_all(&junk).await;
    });
    let response = read_response(&mut reader).await?;
    assert_eq!(
        response.error.map(|e| e.code),
        Some(RpcError::INVALID_REQUEST)
    );
    task.await??;
    drop(reader);
    write.await?;
    Ok(())
}
