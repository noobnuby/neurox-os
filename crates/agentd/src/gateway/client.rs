//! agentd's MCP client of one external server over stdio (newline-delimited
//! JSON-RPC 2.0, MCP "stdio" transport): `initialize` →
//! `notifications/initialized` → `tools/list` / `tools/call`.
//!
//! Every request has a timeout. A server that exits fails the requests in
//! flight; the gateway starts a new one on next use.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, AtomicI64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use neurox_core::mcp::{self, CallToolResult, InitializeResult, ListToolsResult, Tool};
use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

use super::redact::Redactor;

/// Longest line accepted from a server.
pub const MAX_LINE_BYTES: usize = 8 * 1024 * 1024;
/// Most `tools/list` pages followed.
const MAX_PAGES: usize = 50;

#[derive(Debug, Clone, PartialEq, Eq, thiserror::Error)]
pub enum ClientError {
    #[error("the MCP server exited")]
    Exited,
    #[error("no answer to {0} within {1}s")]
    Timeout(String, u64),
    #[error("MCP protocol error: {0}")]
    Protocol(String),
    #[error("the MCP server returned error {code}: {message}")]
    Rpc { code: i64, message: String },
    #[error("talking to the MCP server: {0}")]
    Io(String),
}

type Reply = Result<Value, ClientError>;
type Pending = Arc<Mutex<HashMap<i64, oneshot::Sender<Reply>>>>;

pub struct McpClient {
    server: String,
    stdin: Arc<tokio::sync::Mutex<ChildStdin>>,
    pending: Pending,
    next_id: AtomicI64,
    alive: Arc<AtomicBool>,
    /// Set when the server says its tool list changed.
    tools_changed: Arc<AtomicBool>,
    child: Mutex<Option<Child>>,
    tasks: Vec<JoinHandle<()>>,
}

impl std::fmt::Debug for McpClient {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "McpClient({})", self.server)
    }
}

fn lock<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(std::sync::PoisonError::into_inner)
}

/// Reads one `\n`-terminated line of at most [`MAX_LINE_BYTES`]. `Ok(false)`
/// at end of stream.
async fn read_line<R: AsyncRead + Unpin>(
    reader: &mut BufReader<R>,
    buf: &mut Vec<u8>,
) -> Result<bool, ClientError> {
    buf.clear();
    let limit = (MAX_LINE_BYTES + 1) as u64;
    let n = (&mut *reader)
        .take(limit)
        .read_until(b'\n', buf)
        .await
        .map_err(|e| ClientError::Io(e.to_string()))?;
    if n == 0 {
        return Ok(false);
    }
    if buf.len() > MAX_LINE_BYTES {
        return Err(ClientError::Protocol(format!(
            "a message is longer than {MAX_LINE_BYTES} bytes"
        )));
    }
    Ok(true)
}

async fn write_message(
    stdin: &tokio::sync::Mutex<ChildStdin>,
    message: &Value,
) -> Result<(), ClientError> {
    let mut line = serde_json::to_vec(message).map_err(|e| ClientError::Io(e.to_string()))?;
    line.push(b'\n');
    let mut w = stdin.lock().await;
    w.write_all(&line).await.map_err(|_| ClientError::Exited)?;
    w.flush().await.map_err(|_| ClientError::Exited)
}

fn rpc_error(v: &Value) -> ClientError {
    ClientError::Rpc {
        code: v.get("code").and_then(Value::as_i64).unwrap_or(0),
        message: v
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("")
            .chars()
            .take(2000)
            .collect(),
    }
}

/// Handles one message from the server.
async fn handle_incoming(
    v: Value,
    pending: &Pending,
    stdin: &tokio::sync::Mutex<ChildStdin>,
    tools_changed: &AtomicBool,
    server: &str,
) {
    let method = v.get("method").and_then(Value::as_str);
    let id = v.get("id").cloned();
    match (method, id) {
        // A response to one of our requests.
        (None, Some(id)) => {
            let Some(id) = id.as_i64() else {
                tracing::debug!(server, "response with an unknown id");
                return;
            };
            let reply = match (v.get("result"), v.get("error")) {
                (_, Some(e)) => Err(rpc_error(e)),
                (Some(r), None) => Ok(r.clone()),
                (None, None) => Err(ClientError::Protocol("response without result".into())),
            };
            if let Some(tx) = lock(pending).remove(&id) {
                let _ = tx.send(reply);
            }
        }
        // A request from the server: only `ping` is answered; agentd offers
        // no client capabilities (no sampling, roots or elicitation).
        (Some(method), Some(id)) => {
            let reply = if method == "ping" {
                json!({"jsonrpc": "2.0", "id": id, "result": {}})
            } else {
                json!({"jsonrpc": "2.0", "id": id,
                       "error": {"code": -32601, "message": format!("method not supported by the Neurox gateway: {method}")}})
            };
            let _ = write_message(stdin, &reply).await;
        }
        (Some(method), None) => {
            if method == "notifications/tools/list_changed" {
                tools_changed.store(true, Ordering::SeqCst);
            }
        }
        (None, None) => tracing::debug!(server, "message that is neither request nor response"),
    }
}

impl McpClient {
    /// Takes over a started server (stdin, stdout and stderr piped) and runs
    /// the MCP handshake.
    pub async fn start(
        server: &str,
        mut child: Child,
        redactor: Arc<Redactor>,
        init_timeout: Duration,
    ) -> Result<(Self, InitializeResult), ClientError> {
        let stdin = child
            .stdin
            .take()
            .ok_or_else(|| ClientError::Io("no stdin".into()))?;
        let stdout = child
            .stdout
            .take()
            .ok_or_else(|| ClientError::Io("no stdout".into()))?;
        let stdin = Arc::new(tokio::sync::Mutex::new(stdin));
        let pending: Pending = Arc::new(Mutex::new(HashMap::new()));
        let alive = Arc::new(AtomicBool::new(true));
        let tools_changed = Arc::new(AtomicBool::new(false));
        let mut tasks = Vec::new();
        tasks.push(tokio::spawn({
            let (stdin, pending, alive, tools_changed) = (
                Arc::clone(&stdin),
                Arc::clone(&pending),
                Arc::clone(&alive),
                Arc::clone(&tools_changed),
            );
            let server = server.to_owned();
            async move {
                let mut reader = BufReader::new(stdout);
                let mut buf = Vec::new();
                loop {
                    match read_line(&mut reader, &mut buf).await {
                        Ok(true) => {}
                        Ok(false) => break,
                        Err(e) => {
                            tracing::warn!(server, error = %e, "MCP server output unreadable");
                            break;
                        }
                    }
                    if buf.iter().all(u8::is_ascii_whitespace) {
                        continue;
                    }
                    match serde_json::from_slice::<Value>(&buf) {
                        Ok(v) => {
                            handle_incoming(v, &pending, &stdin, &tools_changed, &server).await
                        }
                        Err(e) => {
                            tracing::debug!(server, error = %e, "non-JSON line from MCP server")
                        }
                    }
                }
                alive.store(false, Ordering::SeqCst);
                for (_, tx) in lock(&pending).drain() {
                    let _ = tx.send(Err(ClientError::Exited));
                }
            }
        }));
        if let Some(stderr) = child.stderr.take() {
            let server = server.to_owned();
            tasks.push(tokio::spawn(async move {
                let mut reader = BufReader::new(stderr);
                let mut buf = Vec::new();
                while let Ok(true) = read_line(&mut reader, &mut buf).await {
                    let line = String::from_utf8_lossy(&buf);
                    let line: String = redactor.text(line.trim_end()).chars().take(500).collect();
                    tracing::debug!(server, "stderr: {line}");
                }
            }));
        }
        let client = Self {
            server: server.to_owned(),
            stdin,
            pending,
            next_id: AtomicI64::new(1),
            alive,
            tools_changed,
            child: Mutex::new(Some(child)),
            tasks,
        };
        let params = json!({
            "protocolVersion": mcp::PROTOCOL_VERSIONS[0],
            "capabilities": {},
            "clientInfo": {"name": "neurox-agentd", "version": neurox_core::VERSION},
        });
        let init = client
            .request("initialize", params, init_timeout)
            .await
            .and_then(|v| {
                serde_json::from_value::<InitializeResult>(v)
                    .map_err(|e| ClientError::Protocol(format!("initialize result: {e}")))
            });
        let init = match init {
            Ok(init) => init,
            Err(e) => {
                client.kill();
                return Err(e);
            }
        };
        if !mcp::PROTOCOL_VERSIONS.contains(&init.protocol_version.as_str()) {
            client.kill();
            return Err(ClientError::Protocol(format!(
                "unsupported protocol version {:?}",
                init.protocol_version
            )));
        }
        client
            .notify("notifications/initialized", json!({}))
            .await?;
        Ok((client, init))
    }

    pub fn is_alive(&self) -> bool {
        self.alive.load(Ordering::SeqCst)
    }

    /// Whether the server announced a new tool list since the last call.
    pub fn take_tools_changed(&self) -> bool {
        self.tools_changed.swap(false, Ordering::SeqCst)
    }

    /// Kills the server process (the sandbox dies with it).
    pub fn kill(&self) {
        self.alive.store(false, Ordering::SeqCst);
        if let Some(mut child) = lock(&self.child).take() {
            let _ = child.start_kill();
            tokio::spawn(async move {
                let _ = child.wait().await;
            });
        }
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), ClientError> {
        write_message(
            &self.stdin,
            &json!({"jsonrpc": "2.0", "method": method, "params": params}),
        )
        .await
    }

    pub async fn request(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, ClientError> {
        if !self.is_alive() {
            return Err(ClientError::Exited);
        }
        let id = self.next_id.fetch_add(1, Ordering::SeqCst);
        let (tx, rx) = oneshot::channel();
        lock(&self.pending).insert(id, tx);
        // The reader may have drained the map just before the insert.
        if !self.is_alive() {
            lock(&self.pending).remove(&id);
            return Err(ClientError::Exited);
        }
        let message = json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params});
        if let Err(e) = write_message(&self.stdin, &message).await {
            lock(&self.pending).remove(&id);
            return Err(e);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(reply)) => reply,
            Ok(Err(_)) => Err(ClientError::Exited),
            Err(_) => {
                lock(&self.pending).remove(&id);
                let _ = self
                    .notify(
                        "notifications/cancelled",
                        json!({"requestId": id, "reason": "timeout"}),
                    )
                    .await;
                Err(ClientError::Timeout(method.to_owned(), timeout.as_secs()))
            }
        }
    }

    /// Every tool, following `nextCursor`.
    pub async fn list_tools(&self, timeout: Duration) -> Result<Vec<Tool>, ClientError> {
        let mut tools = Vec::new();
        let mut cursor: Option<String> = None;
        for _ in 0..MAX_PAGES {
            let params = match &cursor {
                Some(c) => json!({ "cursor": c }),
                None => json!({}),
            };
            let page: ListToolsResult =
                serde_json::from_value(self.request("tools/list", params, timeout).await?)
                    .map_err(|e| ClientError::Protocol(format!("tools/list result: {e}")))?;
            tools.extend(page.tools);
            match page.next_cursor {
                Some(next) if !next.is_empty() => cursor = Some(next),
                _ => return Ok(tools),
            }
        }
        Ok(tools)
    }

    pub async fn call_tool(
        &self,
        name: &str,
        arguments: Value,
        timeout: Duration,
    ) -> Result<CallToolResult, ClientError> {
        let v = self
            .request(
                "tools/call",
                json!({"name": name, "arguments": arguments}),
                timeout,
            )
            .await?;
        serde_json::from_value(v)
            .map_err(|e| ClientError::Protocol(format!("tools/call result: {e}")))
    }
}

impl Drop for McpClient {
    fn drop(&mut self) {
        for task in &self.tasks {
            task.abort();
        }
        if let Some(mut child) = lock(&self.child).take() {
            let _ = child.start_kill();
        }
    }
}
