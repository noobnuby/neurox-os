//! A one-call agentd API client (the CLI's client lives in the `neurox`
//! crate; first boot only needs `config.set`).

use std::path::Path;
use std::time::Duration;

use neurox_core::api::Method;
use neurox_core::rpc::{self, Id, Request, Response, RpcError};
use tokio::io::BufReader;
use tokio::net::UnixStream;

#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    #[error("connecting to agentd at {path}: {source}")]
    Connect {
        path: String,
        source: std::io::Error,
    },
    #[error("talking to agentd: {0}")]
    Frame(#[from] rpc::FrameError),
    #[error("agentd closed the connection")]
    Closed,
    #[error("decoding agentd's answer: {0}")]
    Decode(#[from] serde_json::Error),
    #[error("agentd: {}", .0.message)]
    Api(RpcError),
}

/// Calls one method on a fresh connection.
pub async fn call<M: Method>(socket: &Path, params: M::Params) -> Result<M::Result, ClientError> {
    let stream = UnixStream::connect(socket)
        .await
        .map_err(|source| ClientError::Connect {
            path: socket.display().to_string(),
            source,
        })?;
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let request = Request::new(Id::Num(1), M::NAME, serde_json::to_value(params)?);
    rpc::write_frame(&mut writer, &request).await?;
    let mut buf = Vec::new();
    if !rpc::read_frame(&mut reader, &mut buf).await? {
        return Err(ClientError::Closed);
    }
    let response: Response = serde_json::from_slice(&buf)?;
    if let Some(error) = response.error {
        return Err(ClientError::Api(error));
    }
    Ok(serde_json::from_value(
        response.result.unwrap_or(serde_json::Value::Null),
    )?)
}

/// Retries `call` while agentd is (re)starting: connection errors only.
pub async fn call_when_up<M: Method>(
    socket: &Path,
    params: M::Params,
    wait: Duration,
) -> Result<M::Result, ClientError>
where
    M::Params: Clone,
{
    let deadline = tokio::time::Instant::now() + wait;
    loop {
        match call::<M>(socket, params.clone()).await {
            Err(ClientError::Connect { .. }) | Err(ClientError::Closed)
                if tokio::time::Instant::now() < deadline =>
            {
                tokio::time::sleep(Duration::from_millis(500)).await;
            }
            other => return other,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::{ConfigEntry, ConfigSet, ConfigSetParams};
    use tokio::net::UnixListener;

    #[tokio::test]
    async fn config_set_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let socket = dir.path().join("agentd.sock");
        let listener = UnixListener::bind(&socket)?;
        let server = tokio::spawn(async move {
            let (stream, _) = listener.accept().await?;
            let (reader, mut writer) = tokio::io::split(stream);
            let mut reader = BufReader::new(reader);
            let mut buf = Vec::new();
            rpc::read_frame(&mut reader, &mut buf).await?;
            let req: Request = serde_json::from_slice(&buf)?;
            assert_eq!(req.method, "config.set");
            let entry = ConfigEntry {
                key: "agent.default".to_owned(),
                value: "codex".to_owned(),
                description: String::new(),
            };
            let response = Response::ok(Id::Num(1), serde_json::to_value(entry)?);
            rpc::write_frame(&mut writer, &response).await?;
            Ok::<_, Box<dyn std::error::Error + Send + Sync>>(())
        });
        let entry = call_when_up::<ConfigSet>(
            &socket,
            ConfigSetParams {
                key: "agent.default".to_owned(),
                value: "codex".to_owned(),
            },
            Duration::from_secs(5),
        )
        .await?;
        assert_eq!(entry.value, "codex");
        server.await?.map_err(|e| e.to_string())?;
        Ok(())
    }

    #[tokio::test]
    async fn gives_up_when_agentd_stays_down() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let result = call_when_up::<ConfigSet>(
            &dir.path().join("missing.sock"),
            ConfigSetParams {
                key: "k".to_owned(),
                value: "v".to_owned(),
            },
            Duration::from_millis(600),
        )
        .await;
        assert!(matches!(result, Err(ClientError::Connect { .. })));
        Ok(())
    }
}
