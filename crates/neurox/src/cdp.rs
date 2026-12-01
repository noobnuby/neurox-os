//! A minimal Chrome DevTools Protocol client (ADR 0010 "Browser"): JSON
//! commands over one WebSocket, answers matched by id, events broadcast.
//! Plus the two HTTP endpoints of the DevTools server we need, over a plain
//! loopback TCP connection.
//!
//! Only ever talks to `127.0.0.1` inside the worktree's network namespace.

use std::collections::HashMap;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::{SinkExt, StreamExt};
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::TcpStream;
use tokio::sync::{broadcast, mpsc, oneshot};
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::WebSocketStream;

/// How long one command may take.
pub const COMMAND_TIMEOUT: Duration = Duration::from_secs(60);
/// Largest HTTP answer read from the DevTools server.
const MAX_HTTP: usize = 4 << 20;

#[derive(Debug, thiserror::Error)]
pub enum CdpError {
    #[error("{method}: {message}")]
    Protocol { method: String, message: String },
    #[error("the browser connection closed")]
    Closed,
    #[error("{method}: no answer within {timeout:?}")]
    Timeout { method: String, timeout: Duration },
    #[error("connecting to the browser: {0}")]
    Connect(String),
    #[error("DevTools HTTP: {0}")]
    Http(String),
}

/// An event (`{"method", "params"}` without an id).
#[derive(Debug, Clone, PartialEq)]
pub struct Event {
    pub method: String,
    pub params: Value,
}

type Pending = Arc<Mutex<Option<HashMap<u64, oneshot::Sender<Result<Value, String>>>>>>;

/// One CDP connection (to a page target).
#[derive(Debug)]
pub struct Cdp {
    out: mpsc::UnboundedSender<String>,
    pending: Pending,
    events: broadcast::Sender<Event>,
    next_id: AtomicU64,
}

impl Cdp {
    /// Connects to a `ws://` DevTools URL.
    pub async fn connect(url: &str) -> Result<Self, CdpError> {
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .map_err(|e| CdpError::Connect(e.to_string()))?;
        Ok(Self::from_stream(ws))
    }

    /// Runs the connection on an established WebSocket.
    pub fn from_stream<S>(ws: WebSocketStream<S>) -> Self
    where
        S: AsyncRead + AsyncWrite + Unpin + Send + 'static,
    {
        let (mut sink, mut stream) = ws.split();
        let (out, mut rx) = mpsc::unbounded_channel::<String>();
        let pending: Pending = Arc::new(Mutex::new(Some(HashMap::new())));
        let (events, _) = broadcast::channel(1024);
        tokio::spawn(async move {
            while let Some(text) = rx.recv().await {
                if sink.send(Message::text(text)).await.is_err() {
                    return;
                }
            }
            let _ = sink.close().await;
        });
        let reader_pending = Arc::clone(&pending);
        let reader_events = events.clone();
        tokio::spawn(async move {
            while let Some(Ok(message)) = stream.next().await {
                let text = match &message {
                    Message::Text(t) => t.as_str(),
                    Message::Close(_) => break,
                    _ => continue,
                };
                dispatch(text, &reader_pending, &reader_events);
            }
            // Fail everything still waiting, and refuse new commands.
            if let Ok(mut p) = reader_pending.lock() {
                p.take();
            }
        });
        Self {
            out,
            pending,
            events,
            next_id: AtomicU64::new(1),
        }
    }

    /// Events from now on.
    pub fn subscribe(&self) -> broadcast::Receiver<Event> {
        self.events.subscribe()
    }

    /// Sends a command and waits for its result.
    pub async fn call(&self, method: &str, params: Value) -> Result<Value, CdpError> {
        self.call_timeout(method, params, COMMAND_TIMEOUT).await
    }

    pub async fn call_timeout(
        &self,
        method: &str,
        params: Value,
        timeout: Duration,
    ) -> Result<Value, CdpError> {
        let id = self.next_id.fetch_add(1, Ordering::Relaxed);
        let (tx, rx) = oneshot::channel();
        {
            let mut guard = self.pending.lock().map_err(|_| CdpError::Closed)?;
            let map = guard.as_mut().ok_or(CdpError::Closed)?;
            map.insert(id, tx);
        }
        let frame = json!({"id": id, "method": method, "params": params}).to_string();
        if self.out.send(frame).is_err() {
            self.forget(id);
            return Err(CdpError::Closed);
        }
        match tokio::time::timeout(timeout, rx).await {
            Ok(Ok(Ok(value))) => Ok(value),
            Ok(Ok(Err(message))) => Err(CdpError::Protocol {
                method: method.to_owned(),
                message,
            }),
            Ok(Err(_)) => Err(CdpError::Closed),
            Err(_) => {
                self.forget(id);
                Err(CdpError::Timeout {
                    method: method.to_owned(),
                    timeout,
                })
            }
        }
    }

    fn forget(&self, id: u64) {
        if let Ok(mut guard) = self.pending.lock() {
            if let Some(map) = guard.as_mut() {
                map.remove(&id);
            }
        }
    }

    /// Whether the connection is still open.
    pub fn is_open(&self) -> bool {
        self.pending.lock().map(|p| p.is_some()).unwrap_or(false)
    }
}

fn dispatch(text: &str, pending: &Pending, events: &broadcast::Sender<Event>) {
    let Ok(value) = serde_json::from_str::<Value>(text) else {
        eprintln!("neurox mcp: cdp: ignoring a frame that is not JSON");
        return;
    };
    if let Some(id) = value.get("id").and_then(Value::as_u64) {
        let waiter = pending
            .lock()
            .ok()
            .and_then(|mut p| p.as_mut().and_then(|m| m.remove(&id)));
        if let Some(waiter) = waiter {
            let result = match value.get("error") {
                Some(error) => Err(error
                    .get("message")
                    .and_then(Value::as_str)
                    .map(str::to_owned)
                    .unwrap_or_else(|| error.to_string())),
                None => Ok(value.get("result").cloned().unwrap_or(Value::Null)),
            };
            let _ = waiter.send(result);
        }
        return;
    }
    if let Some(method) = value.get("method").and_then(Value::as_str) {
        let _ = events.send(Event {
            method: method.to_owned(),
            params: value.get("params").cloned().unwrap_or(Value::Null),
        });
    }
}

/// Waits for the first event satisfying `want`, up to `timeout`.
pub async fn wait_event<F>(
    rx: &mut broadcast::Receiver<Event>,
    timeout: Duration,
    mut want: F,
) -> Option<Event>
where
    F: FnMut(&Event) -> bool,
{
    let work = async {
        loop {
            match rx.recv().await {
                Ok(event) if want(&event) => return Some(event),
                Ok(_) | Err(broadcast::error::RecvError::Lagged(_)) => {}
                Err(broadcast::error::RecvError::Closed) => return None,
            }
        }
    };
    tokio::time::timeout(timeout, work).await.ok().flatten()
}

// --------------------------------------------------------- DevTools HTTP

/// `method path` on the DevTools HTTP server at `127.0.0.1:port`; the
/// body as JSON. HTTP/1.1 with `Connection: close`.
pub async fn http_json(port: u16, method: &str, path: &str) -> Result<Value, CdpError> {
    let work = async {
        let mut stream = TcpStream::connect(("127.0.0.1", port))
            .await
            .map_err(|e| CdpError::Http(format!("127.0.0.1:{port}: {e}")))?;
        let request = format!(
            "{method} {path} HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
        );
        stream
            .write_all(request.as_bytes())
            .await
            .map_err(|e| CdpError::Http(e.to_string()))?;
        // Chromium may keep the connection open after answering, so stop
        // as soon as the whole answer (by Content-Length) is in.
        let mut raw = Vec::new();
        let mut buf = [0u8; 8192];
        while !response_complete(&raw) && raw.len() < MAX_HTTP {
            let n = stream
                .read(&mut buf)
                .await
                .map_err(|e| CdpError::Http(e.to_string()))?;
            if n == 0 {
                break;
            }
            raw.extend_from_slice(buf.get(..n).unwrap_or_default());
        }
        parse_http(&raw)
    };
    tokio::time::timeout(Duration::from_secs(10), work)
        .await
        .map_err(|_| CdpError::Http(format!("{method} {path}: no answer")))?
}

/// Whether `raw` holds the headers and a body as long as its
/// `Content-Length` (without that header, only EOF ends the answer).
pub fn response_complete(raw: &[u8]) -> bool {
    let Some(split) = raw.windows(4).position(|w| w == b"\r\n\r\n") else {
        return false;
    };
    let head = String::from_utf8_lossy(raw.get(..split).unwrap_or_default());
    head.split("\r\n")
        .filter_map(|l| l.split_once(':'))
        .find(|(name, _)| name.trim().eq_ignore_ascii_case("content-length"))
        .and_then(|(_, v)| v.trim().parse::<usize>().ok())
        .is_some_and(|len| raw.len() >= split + 4 + len)
}

/// Status line, headers and body of an HTTP/1.1 response; the body as
/// JSON. `Content-Length` is honored when present.
pub fn parse_http(raw: &[u8]) -> Result<Value, CdpError> {
    let split = raw
        .windows(4)
        .position(|w| w == b"\r\n\r\n")
        .ok_or_else(|| CdpError::Http("incomplete response".to_owned()))?;
    let head = String::from_utf8_lossy(&raw[..split]);
    let mut body = &raw[split + 4..];
    let mut lines = head.split("\r\n");
    let status = lines.next().unwrap_or_default();
    let code = status.split_whitespace().nth(1).unwrap_or_default();
    if code != "200" {
        return Err(CdpError::Http(format!("unexpected answer: {status}")));
    }
    for line in lines {
        if let Some((name, value)) = line.split_once(':') {
            if name.trim().eq_ignore_ascii_case("content-length") {
                if let Ok(len) = value.trim().parse::<usize>() {
                    body = &body[..len.min(body.len())];
                }
            }
            if name.trim().eq_ignore_ascii_case("transfer-encoding")
                && value.trim().eq_ignore_ascii_case("chunked")
            {
                return Err(CdpError::Http("chunked answers are not supported".into()));
            }
        }
    }
    serde_json::from_slice(body).map_err(|e| CdpError::Http(format!("bad JSON: {e}")))
}

#[cfg(test)]
pub(crate) mod fake {
    //! A fake DevTools WebSocket endpoint for tests.

    use super::*;
    use tokio::net::TcpListener;

    pub type Responder = Arc<dyn Fn(&str, &Value) -> Result<Value, String> + Send + Sync>;

    /// A responder result meaning "never answer".
    pub const SILENT: &str = "__silent__";
    /// Key of a result object listing events to send after the answer.
    pub const THEN: &str = "__then";

    /// Records every command; answers with `respond`; can push events.
    pub struct FakeCdp {
        pub url: String,
        pub calls: Arc<Mutex<Vec<(String, Value)>>>,
        pub push: mpsc::UnboundedSender<Value>,
    }

    impl FakeCdp {
        pub async fn start(respond: Responder) -> std::io::Result<Self> {
            let listener = TcpListener::bind("127.0.0.1:0").await?;
            let url = format!("ws://{}/devtools/page/T1", listener.local_addr()?);
            let calls: Arc<Mutex<Vec<(String, Value)>>> = Arc::default();
            let (push, mut push_rx) = mpsc::unbounded_channel::<Value>();
            let recorded = Arc::clone(&calls);
            tokio::spawn(async move {
                let Ok((tcp, _)) = listener.accept().await else {
                    return;
                };
                let Ok(ws) = tokio_tungstenite::accept_async(tcp).await else {
                    return;
                };
                let (mut sink, mut stream) = ws.split();
                loop {
                    tokio::select! {
                        msg = stream.next() => {
                            let Some(Ok(Message::Text(text))) = msg else { return };
                            let Ok(v) = serde_json::from_str::<Value>(text.as_str()) else { continue };
                            let method = v["method"].as_str().unwrap_or_default().to_owned();
                            let params = v["params"].clone();
                            if let Ok(mut c) = recorded.lock() {
                                c.push((method.clone(), params.clone()));
                            }
                            let mut then = Vec::new();
                            let answer = match respond(&method, &params) {
                                Ok(v) if v == json!(SILENT) => continue,
                                Ok(mut result) => {
                                    // A responder may ask for events after the answer.
                                    if let Some(events) = result.as_object_mut().and_then(|o| o.remove(THEN)) {
                                        then = events.as_array().cloned().unwrap_or_default();
                                    }
                                    json!({"id": v["id"], "result": result})
                                }
                                Err(message) => json!({"id": v["id"], "error": {"code": -32000, "message": message}}),
                            };
                            if sink.send(Message::text(answer.to_string())).await.is_err() {
                                return;
                            }
                            for ev in then {
                                if sink.send(Message::text(ev.to_string())).await.is_err() {
                                    return;
                                }
                            }
                        }
                        ev = push_rx.recv() => {
                            let Some(ev) = ev else { return };
                            if sink.send(Message::text(ev.to_string())).await.is_err() {
                                return;
                            }
                        }
                    }
                }
            });
            Ok(Self { url, calls, push })
        }

        pub fn methods(&self) -> Vec<String> {
            self.calls
                .lock()
                .map(|c| c.iter().map(|(m, _)| m.clone()).collect())
                .unwrap_or_default()
        }

        pub fn params(&self, method: &str) -> Vec<Value> {
            self.calls
                .lock()
                .map(|c| {
                    c.iter()
                        .filter(|(m, _)| m == method)
                        .map(|(_, p)| p.clone())
                        .collect()
                })
                .unwrap_or_default()
        }
    }
}

#[cfg(test)]
mod tests {
    use super::fake::FakeCdp;
    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    #[tokio::test]
    async fn commands_get_their_own_answers() -> TestResult {
        let fake = FakeCdp::start(Arc::new(|method, params| match method {
            "Echo.it" => Ok(json!({"echo": params["x"]})),
            _ => Err(format!("'{method}' wasn't found")),
        }))
        .await?;
        let cdp = Arc::new(Cdp::connect(&fake.url).await?);
        // Concurrent commands are matched by id.
        let mut tasks = Vec::new();
        for i in 0..20 {
            let cdp = Arc::clone(&cdp);
            tasks.push(tokio::spawn(async move {
                cdp.call("Echo.it", json!({"x": i})).await
            }));
        }
        for (i, t) in tasks.into_iter().enumerate() {
            assert_eq!(t.await??, json!({"echo": i}));
        }
        let err = cdp.call("No.such", json!({})).await;
        match err {
            Err(CdpError::Protocol { method, message }) => {
                assert_eq!(method, "No.such");
                assert!(message.contains("wasn't found"));
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(fake.methods().len(), 21);
        Ok(())
    }

    #[tokio::test]
    async fn events_are_broadcast() -> TestResult {
        let fake = FakeCdp::start(Arc::new(|_, _| Ok(json!({})))).await?;
        let cdp = Cdp::connect(&fake.url).await?;
        let mut rx = cdp.subscribe();
        // Make sure the connection is up before pushing.
        cdp.call("Page.enable", json!({})).await?;
        fake.push
            .send(json!({"method": "Page.frameNavigated", "params": {"n": 1}}))?;
        fake.push
            .send(json!({"method": "Page.loadEventFired", "params": {"timestamp": 1.0}}))?;
        let ev = wait_event(&mut rx, Duration::from_secs(5), |e| {
            e.method == "Page.loadEventFired"
        })
        .await
        .ok_or("no event")?;
        assert_eq!(ev.params["timestamp"], 1.0);
        // Nothing more: times out.
        let none = wait_event(&mut rx, Duration::from_millis(50), |_| true).await;
        assert!(none.is_none());
        Ok(())
    }

    #[tokio::test]
    async fn closed_connections_fail_fast() -> TestResult {
        let fake = FakeCdp::start(Arc::new(|_, _| Ok(json!({})))).await?;
        let cdp = Cdp::connect(&fake.url).await?;
        cdp.call("A.b", json!({})).await?;
        // Dropping the push side ends the fake's loop, closing the socket.
        drop(fake);
        for _ in 0..100 {
            if !cdp.is_open() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(!cdp.is_open());
        assert!(matches!(
            cdp.call("A.b", json!({})).await,
            Err(CdpError::Closed)
        ));
        Ok(())
    }

    #[tokio::test]
    async fn unanswered_commands_time_out() -> TestResult {
        let fake = FakeCdp::start(Arc::new(|method, _| match method {
            "Slow.never" => Ok(json!(super::fake::SILENT)),
            _ => Ok(json!({"ok": true})),
        }))
        .await?;
        let cdp = Cdp::connect(&fake.url).await?;
        let r = cdp
            .call_timeout("Slow.never", json!({}), Duration::from_millis(100))
            .await;
        assert!(matches!(r, Err(CdpError::Timeout { .. })), "{r:?}");
        // The connection is still usable afterwards.
        assert_eq!(cdp.call("A.b", json!({})).await?, json!({"ok": true}));
        Ok(())
    }

    #[test]
    fn http_parsing() -> TestResult {
        let raw = b"HTTP/1.1 200 OK\r\nContent-Type: application/json\r\nContent-Length: 13\r\n\r\n{\"a\": [1, 2]}trailing";
        assert_eq!(parse_http(raw)?, json!({"a": [1, 2]}));
        let raw = b"HTTP/1.1 200 OK\r\n\r\n[]";
        assert_eq!(parse_http(raw)?, json!([]));
        assert!(parse_http(b"HTTP/1.1 404 Not Found\r\n\r\n").is_err());
        assert!(parse_http(b"HTTP/1.1 200 OK\r\n").is_err());
        Ok(())
    }

    #[tokio::test]
    async fn http_get_over_tcp() -> TestResult {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let n = s.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]).to_string();
                let body = json!({"request": req.lines().next()}).to_string();
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(answer.as_bytes()).await;
            }
        });
        let v = http_json(port, "PUT", "/json/new?about:blank").await?;
        assert_eq!(v["request"], "PUT /json/new?about:blank HTTP/1.1");
        Ok(())
    }

    /// Like Chromium: answers, then keeps the connection open.
    #[tokio::test]
    async fn http_answer_ends_at_content_length() -> TestResult {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await?;
        let port = listener.local_addr()?.port();
        tokio::spawn(async move {
            if let Ok((mut s, _)) = listener.accept().await {
                let mut buf = [0u8; 1024];
                let _ = s.read(&mut buf).await;
                let body = r#"{"Browser":"Chrome"}"#;
                let answer = format!(
                    "HTTP/1.1 200 OK\r\nContent-Length: {}\r\n\r\n{body}",
                    body.len()
                );
                let _ = s.write_all(answer.as_bytes()).await;
                tokio::time::sleep(Duration::from_secs(60)).await;
            }
        });
        let started = std::time::Instant::now();
        let v = http_json(port, "GET", "/json/version").await?;
        assert_eq!(v["Browser"], "Chrome");
        assert!(started.elapsed() < Duration::from_secs(5));
        Ok(())
    }

    #[test]
    fn completeness_follows_content_length() {
        assert!(!response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nab"
        ));
        assert!(response_complete(
            b"HTTP/1.1 200 OK\r\nContent-Length: 4\r\n\r\nabcd"
        ));
        assert!(!response_complete(b"HTTP/1.1 200 OK\r\n\r\nabcd"));
        assert!(!response_complete(b"HTTP/1.1 200"));
    }
}
