//! agentd API client. The CLI keeps no state of its own (docs/spec.md §12).

use anyhow::{bail, Context};
use neurox_core::api::Method;
use neurox_core::rpc::{self, Id, Request, Response};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, BufReader, ReadHalf, WriteHalf};

pub struct Client<S> {
    reader: BufReader<ReadHalf<S>>,
    writer: WriteHalf<S>,
    next_id: i64,
}

impl<S: AsyncRead + AsyncWrite> Client<S> {
    pub fn new(stream: S) -> Self {
        let (reader, writer) = tokio::io::split(stream);
        Self {
            reader: BufReader::new(reader),
            writer,
            next_id: 1,
        }
    }

    /// Calls a typed API method and waits for its response. API errors are
    /// returned as [`neurox_core::rpc::RpcError`] inside the `anyhow::Error`.
    pub async fn call<M: Method>(&mut self, params: M::Params) -> anyhow::Result<M::Result> {
        let id = Id::Num(self.next_id);
        self.next_id += 1;
        let params = serde_json::to_value(params).context("encoding params")?;
        let request = Request::new(id.clone(), M::NAME, params);
        rpc::write_frame(&mut self.writer, &request)
            .await
            .context("sending request to agentd")?;

        let mut buf = Vec::new();
        if !rpc::read_frame(&mut self.reader, &mut buf)
            .await
            .context("reading response from agentd")?
        {
            bail!("agentd closed the connection");
        }
        let response: Response =
            serde_json::from_slice(&buf).context("decoding agentd response")?;
        if response.id.as_ref() != Some(&id) {
            bail!("agentd answered a different request: {:?}", response.id);
        }
        if let Some(error) = response.error {
            return Err(error.into());
        }
        let result = response.result.unwrap_or(Value::Null);
        serde_json::from_value(result).with_context(|| format!("decoding {} result", M::NAME))
    }

    /// The raw connection, after an upgrading call such as `wt.attach`.
    pub fn into_parts(self) -> (BufReader<ReadHalf<S>>, WriteHalf<S>) {
        (self.reader, self.writer)
    }
}

pub async fn connect(path: &std::path::Path) -> std::io::Result<Client<tokio::net::UnixStream>> {
    Ok(Client::new(tokio::net::UnixStream::connect(path).await?))
}
