//! Network proxy: the only way out of a worktree (docs/spec.md §11, ADR 0004).
//!
//! Each worktree gets its own Unix socket, so the proxy knows which worktree
//! a connection belongs to. Requests are `CONNECT host:port` (TLS is not
//! decrypted) or absolute-form plain HTTP. The decision uses the host name;
//! the proxy resolves it itself, so DNS never leaves the sandbox.

use std::net::{IpAddr, SocketAddr};
use std::sync::Arc;

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};
use tokio::net::{TcpStream, UnixListener};

/// Largest request head we read before deciding.
const MAX_HEAD: usize = 16 * 1024;

/// Allow-list decision.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    Allow(String),
    Deny(String),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Policy {
    exact: Vec<String>,
    suffixes: Vec<String>,
}

impl Policy {
    /// Entries are exact host names or `*.suffix` (subdomains only).
    pub fn new(entries: &[String]) -> Self {
        let mut exact = Vec::new();
        let mut suffixes = Vec::new();
        for entry in entries {
            let entry = normalize_host(entry);
            match entry.strip_prefix("*.") {
                Some(suffix) => suffixes.push(format!(".{suffix}")),
                None => exact.push(entry),
            }
        }
        Self { exact, suffixes }
    }

    pub fn check(&self, host: &str) -> Decision {
        let host = normalize_host(host);
        if host.is_empty() {
            return Decision::Deny("empty host".to_owned());
        }
        if self.exact.contains(&host) {
            return Decision::Allow(format!("{host} is in the allow list"));
        }
        if let Some(s) = self.suffixes.iter().find(|s| host.ends_with(s.as_str())) {
            return Decision::Allow(format!("{host} matches *{s}"));
        }
        Decision::Deny(format!("{host} is not in the network allow list"))
    }
}

fn normalize_host(host: &str) -> String {
    host.trim()
        .trim_start_matches('[')
        .trim_end_matches(']')
        .trim_end_matches('.')
        .to_ascii_lowercase()
}

/// Destinations never reachable through the proxy, even for allowed names:
/// the host itself and link-local (cloud metadata) addresses.
pub fn is_forbidden_addr(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            v4.is_loopback()
                || v4.is_link_local()
                || v4.is_unspecified()
                || v4.is_multicast()
                || v4.is_broadcast()
        }
        IpAddr::V6(v6) => {
            if let Some(v4) = v6.to_ipv4_mapped() {
                return is_forbidden_addr(IpAddr::V4(v4));
            }
            v6.is_loopback()
                || v6.is_unspecified()
                || v6.is_multicast()
                || (v6.segments()[0] & 0xffc0) == 0xfe80
        }
    }
}

/// The parsed first line of a proxy request.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Target {
    pub connect: bool,
    pub host: String,
    pub port: u16,
}

/// Parses `CONNECT host:port HTTP/1.1` or `GET http://host[:port]/… HTTP/1.1`.
pub fn parse_request_line(line: &str) -> Result<Target, String> {
    let mut parts = line.split_ascii_whitespace();
    let (Some(method), Some(target), Some(version)) = (parts.next(), parts.next(), parts.next())
    else {
        return Err("malformed request line".to_owned());
    };
    if !version.starts_with("HTTP/1.") {
        return Err(format!("unsupported protocol {version}"));
    }
    if method.eq_ignore_ascii_case("CONNECT") {
        let (host, port) = split_host_port(target, None)?;
        return Ok(Target {
            connect: true,
            host,
            port,
        });
    }
    let rest = target
        .strip_prefix("http://")
        .ok_or_else(|| "only http:// URLs and CONNECT are supported".to_owned())?;
    let authority = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let authority = authority.rsplit('@').next().unwrap_or(authority);
    let (host, port) = split_host_port(authority, Some(80))?;
    Ok(Target {
        connect: false,
        host,
        port,
    })
}

/// The request head to send to the origin server: the request target in
/// origin form (`GET /path?q HTTP/1.1`, RFC 9112 §3.2.1; servers need not
/// accept the absolute form from a client), `Connection: close` instead of
/// any connection options, and no `Proxy-*` headers. Closing after one
/// request means every request on the client side opens a new connection
/// and passes the policy again.
pub fn origin_form_head(head: &[u8]) -> Vec<u8> {
    let text = String::from_utf8_lossy(head);
    let mut lines = text.split("\r\n");
    let first = lines.next().unwrap_or_default();
    let mut parts = first.splitn(3, ' ');
    let (method, target, version) = (
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
        parts.next().unwrap_or_default(),
    );
    let after_scheme = target.strip_prefix("http://").unwrap_or(target);
    let path = match after_scheme.find(['/', '?']) {
        Some(i) if after_scheme[i..].starts_with('/') => after_scheme[i..].to_owned(),
        Some(i) => format!("/{}", &after_scheme[i..]),
        None => "/".to_owned(),
    };
    let path = path.split('#').next().unwrap_or("/");
    let mut out = format!("{method} {path} {version}\r\n");
    for line in lines {
        if line.is_empty() {
            continue;
        }
        let name = line.split(':').next().unwrap_or_default().trim();
        let drop = [
            "connection",
            "keep-alive",
            "proxy-connection",
            "proxy-authorization",
        ]
        .iter()
        .any(|h| name.eq_ignore_ascii_case(h));
        if !drop {
            out.push_str(line);
            out.push_str("\r\n");
        }
    }
    out.push_str("Connection: close\r\n\r\n");
    out.into_bytes()
}

fn split_host_port(authority: &str, default_port: Option<u16>) -> Result<(String, u16), String> {
    let (host, port) = if let Some(rest) = authority.strip_prefix('[') {
        let (host, after) = rest.split_once(']').ok_or("unterminated IPv6 address")?;
        (host, after.strip_prefix(':'))
    } else {
        match authority.rsplit_once(':') {
            Some((h, p)) => (h, Some(p)),
            None => (authority, None),
        }
    };
    let port = match (port, default_port) {
        (Some(p), _) => p.parse().map_err(|_| format!("invalid port {p:?}"))?,
        (None, Some(d)) => d,
        (None, None) => return Err("CONNECT needs host:port".to_owned()),
    };
    if host.is_empty() {
        return Err("empty host".to_owned());
    }
    Ok((normalize_host(host), port))
}

/// Receives a record for every request.
pub type NetLogger = Arc<dyn Fn(crate::db::NetRecord) + Send + Sync>;

/// Decides whether a host may be reached: project rules, the allow list and,
/// for `ask`, a human (ADR 0007). Built by the daemon per worktree.
pub type NetworkGate = Arc<
    dyn Fn(String, u16) -> std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>
        + Send
        + Sync,
>;

/// A gate that only consults a fixed allow list (tests, M1 behaviour).
pub fn policy_gate(policy: Arc<Policy>) -> NetworkGate {
    Arc::new(move |host, _port| {
        let decision = policy.check(&host);
        Box::pin(async move { decision })
    })
}

/// Serves one worktree's proxy socket until the task is aborted.
pub async fn serve(listener: UnixListener, worktree: String, gate: NetworkGate, log: NetLogger) {
    loop {
        match listener.accept().await {
            Ok((stream, _)) => {
                let worktree = worktree.clone();
                let gate = gate.clone();
                let log = log.clone();
                tokio::spawn(async move {
                    let record = handle(stream, &worktree, &gate).await;
                    log(record);
                });
            }
            Err(e) => {
                tracing::warn!(%worktree, error = %e, "proxy accept failed");
                tokio::time::sleep(std::time::Duration::from_millis(100)).await;
            }
        }
    }
}

/// Handles one client connection and returns what to record.
pub async fn handle<S>(mut client: S, worktree: &str, gate: &NetworkGate) -> crate::db::NetRecord
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let mut record = crate::db::NetRecord {
        worktree: worktree.to_owned(),
        ts: crate::util::now(),
        host: String::new(),
        port: 0,
        allowed: false,
        reason: String::new(),
        bytes_up: 0,
        bytes_down: 0,
    };
    let head = match read_head(&mut client).await {
        Ok(head) => head,
        Err(reason) => {
            record.reason = reason;
            let _ = respond(&mut client, 400, "Bad Request", &record.reason).await;
            return record;
        }
    };
    let first_line = String::from_utf8_lossy(&head)
        .lines()
        .next()
        .unwrap_or_default()
        .to_owned();
    let target = match parse_request_line(&first_line) {
        Ok(target) => target,
        Err(reason) => {
            record.reason = reason;
            let _ = respond(&mut client, 400, "Bad Request", &record.reason).await;
            return record;
        }
    };
    record.host = target.host.clone();
    record.port = target.port;
    // While an `ask` is pending (possibly for minutes), notice the client
    // hanging up and record the request as refused (ADR 0007). Bytes the
    // client sends meanwhile (a request body, an eager TLS hello) are kept
    // and forwarded once connected.
    let mut early = Vec::new();
    let decision = match decide_watching(
        &mut client,
        gate(target.host.clone(), target.port),
        &mut early,
    )
    .await
    {
        Ok(decision) => decision,
        Err(reason) => {
            tracing::info!(%worktree, host = %target.host, port = target.port, %reason, "proxy request abandoned");
            record.reason = reason;
            return record;
        }
    };
    match decision {
        Decision::Deny(reason) => {
            record.reason = reason;
            let _ = respond(&mut client, 403, "Forbidden", &record.reason).await;
            return record;
        }
        Decision::Allow(reason) => record.reason = reason,
    }
    let mut upstream = match connect_upstream(&target.host, target.port).await {
        Ok(stream) => stream,
        Err(reason) => {
            record.reason = reason;
            let _ = respond(&mut client, 502, "Bad Gateway", &record.reason).await;
            return record;
        }
    };
    record.allowed = true;
    let setup = if target.connect {
        client
            .write_all(b"HTTP/1.1 200 Connection Established\r\n\r\n")
            .await
    } else {
        // Plain HTTP: forward the request head (origin form, one request
        // per connection); the server answers directly.
        upstream.write_all(&origin_form_head(&head)).await
    };
    let setup = match setup {
        Ok(()) if !early.is_empty() => upstream.write_all(&early).await,
        other => other,
    };
    if let Err(e) = setup {
        record.reason = format!("{}; {e}", record.reason);
        return record;
    }
    match tokio::io::copy_bidirectional(&mut client, &mut upstream).await {
        Ok((up, down)) => {
            let sent_before =
                early.len() as u64 + if target.connect { 0 } else { head.len() as u64 };
            record.bytes_up = up + sent_before;
            record.bytes_down = down;
        }
        Err(e) => tracing::debug!(error = %e, "proxied connection ended with error"),
    }
    record
}

/// Awaits `decision` while watching the client. A CONNECT client normally
/// sends nothing until it gets the 200; a plain-HTTP client may send its
/// request body. Such bytes are appended to `early` (up to [`MAX_EARLY`],
/// after which the client is no longer read until the decision). `Err` with
/// the reason when the client closes the connection first.
async fn decide_watching<S, F>(
    client: &mut S,
    decision: F,
    early: &mut Vec<u8>,
) -> Result<Decision, String>
where
    S: AsyncRead + Unpin,
    F: std::future::Future<Output = Decision>,
{
    tokio::pin!(decision);
    let mut byte = [0u8; 1];
    loop {
        let watching = early.len() < MAX_EARLY;
        tokio::select! {
            d = &mut decision => return Ok(d),
            // `read` is cancel-safe: a byte is never lost when the decision wins.
            r = client.read(&mut byte), if watching => match r {
                Ok(0) => return Err(CLIENT_GONE.to_owned()),
                Ok(_) => early.push(byte[0]),
                Err(e) => return Err(format!("{CLIENT_GONE} ({e})")),
            },
        }
    }
}

/// Reason recorded when the client hangs up before the gate decides.
const CLIENT_GONE: &str = "client disconnected while waiting for approval";
/// Most bytes buffered from the client while the gate decides.
const MAX_EARLY: usize = 64 * 1024;

/// Reads up to the end of the request head (`\r\n\r\n`).
async fn read_head<S: AsyncRead + Unpin>(client: &mut S) -> Result<Vec<u8>, String> {
    let mut head = Vec::with_capacity(1024);
    let mut byte = [0u8; 1];
    // Byte-wise so nothing after the head is consumed; heads are small.
    while !head.ends_with(b"\r\n\r\n") {
        if head.len() >= MAX_HEAD {
            return Err("request head too large".to_owned());
        }
        match client.read(&mut byte).await {
            Ok(0) => return Err("connection closed before request".to_owned()),
            Ok(_) => head.push(byte[0]),
            Err(e) => return Err(e.to_string()),
        }
    }
    Ok(head)
}

async fn connect_upstream(host: &str, port: u16) -> Result<TcpStream, String> {
    let addrs: Vec<SocketAddr> = tokio::net::lookup_host((host, port))
        .await
        .map_err(|e| format!("cannot resolve {host}: {e}"))?
        .collect();
    let allowed: Vec<SocketAddr> = addrs
        .iter()
        .copied()
        .filter(|a| !is_forbidden_addr(a.ip()))
        .collect();
    if allowed.is_empty() {
        return Err(if addrs.is_empty() {
            format!("{host} has no addresses")
        } else {
            format!("{host} resolves only to forbidden addresses (loopback/link-local)")
        });
    }
    let mut last = String::new();
    for addr in allowed {
        match TcpStream::connect(addr).await {
            Ok(stream) => return Ok(stream),
            Err(e) => last = format!("connecting to {addr}: {e}"),
        }
    }
    Err(last)
}

async fn respond<S: AsyncWrite + Unpin>(
    client: &mut S,
    code: u16,
    text: &str,
    reason: &str,
) -> std::io::Result<()> {
    let body = format!("neurox: {reason}\n");
    let response = format!(
        "HTTP/1.1 {code} {text}\r\nContent-Type: text/plain\r\nX-Neurox-Reason: {}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
        reason.replace(['\r', '\n'], " "),
        body.len()
    );
    client.write_all(response.as_bytes()).await?;
    client.shutdown().await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::{Ipv4Addr, Ipv6Addr};

    fn policy() -> Policy {
        Policy::new(&[
            "GitHub.com".to_owned(),
            "*.githubusercontent.com".to_owned(),
            "web".to_owned(),
        ])
    }

    #[test]
    fn exact_and_wildcard_matching() {
        let p = policy();
        assert!(matches!(p.check("github.com"), Decision::Allow(_)));
        assert!(matches!(p.check("GITHUB.COM."), Decision::Allow(_)));
        assert!(matches!(
            p.check("raw.githubusercontent.com"),
            Decision::Allow(_)
        ));
        assert!(matches!(
            p.check("githubusercontent.com"),
            Decision::Deny(_)
        ));
        assert!(matches!(p.check("evilgithub.com"), Decision::Deny(_)));
        assert!(matches!(p.check("github.com.evil.net"), Decision::Deny(_)));
        assert!(matches!(p.check("api.github.com"), Decision::Deny(_)));
        assert!(matches!(p.check(""), Decision::Deny(_)));
    }

    #[test]
    fn parses_request_lines() {
        assert_eq!(
            parse_request_line("CONNECT github.com:443 HTTP/1.1"),
            Ok(Target {
                connect: true,
                host: "github.com".into(),
                port: 443
            })
        );
        assert_eq!(
            parse_request_line("GET http://web/index.html HTTP/1.1"),
            Ok(Target {
                connect: false,
                host: "web".into(),
                port: 80
            })
        );
        assert_eq!(
            parse_request_line("GET http://user@Web:8080?x HTTP/1.0"),
            Ok(Target {
                connect: false,
                host: "web".into(),
                port: 8080
            })
        );
        assert_eq!(
            parse_request_line("CONNECT [::1]:443 HTTP/1.1"),
            Ok(Target {
                connect: true,
                host: "::1".into(),
                port: 443
            })
        );
        assert!(parse_request_line("CONNECT github.com HTTP/1.1").is_err());
        assert!(parse_request_line("GET /relative HTTP/1.1").is_err());
        assert!(parse_request_line("GET https://x/ HTTP/1.1").is_err());
        assert!(parse_request_line("CONNECT x:99999 HTTP/1.1").is_err());
        assert!(parse_request_line("garbage").is_err());
    }

    #[test]
    fn plain_http_goes_out_in_origin_form_and_closes() {
        let head = b"GET http://web/login?x=1#frag HTTP/1.1\r\nHost: web\r\n\
                     Proxy-Connection: keep-alive\r\nConnection: keep-alive\r\n\
                     Keep-Alive: 300\r\nAccept: */*\r\n\r\n";
        let out = String::from_utf8(origin_form_head(head)).unwrap_or_default();
        assert_eq!(
            out,
            "GET /login?x=1 HTTP/1.1\r\nHost: web\r\nAccept: */*\r\nConnection: close\r\n\r\n"
        );
        let bare = String::from_utf8(origin_form_head(b"GET http://web HTTP/1.1\r\n\r\n"))
            .unwrap_or_default();
        assert!(bare.starts_with("GET / HTTP/1.1\r\n"), "{bare}");
        let query = String::from_utf8(origin_form_head(b"GET http://web?q HTTP/1.0\r\n\r\n"))
            .unwrap_or_default();
        assert!(query.starts_with("GET /?q HTTP/1.0\r\n"), "{query}");
    }

    #[test]
    fn forbidden_addresses() {
        assert!(is_forbidden_addr(IpAddr::V4(Ipv4Addr::LOCALHOST)));
        assert!(is_forbidden_addr(IpAddr::V4(Ipv4Addr::new(
            169, 254, 169, 254
        ))));
        assert!(is_forbidden_addr(IpAddr::V4(Ipv4Addr::UNSPECIFIED)));
        assert!(is_forbidden_addr(IpAddr::V6(Ipv6Addr::LOCALHOST)));
        assert!(is_forbidden_addr(IpAddr::V6(
            Ipv4Addr::LOCALHOST.to_ipv6_mapped()
        )));
        assert!(is_forbidden_addr(
            "fe80::1".parse().unwrap_or(IpAddr::V6(Ipv6Addr::LOCALHOST))
        ));
        assert!(!is_forbidden_addr(IpAddr::V4(Ipv4Addr::new(
            192, 168, 1, 2
        ))));
        assert!(!is_forbidden_addr(IpAddr::V4(Ipv4Addr::new(
            140, 82, 112, 3
        ))));
    }

    async fn exchange(request: &[u8], policy: &Policy) -> (String, crate::db::NetRecord) {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let gate = policy_gate(Arc::new(policy.clone()));
        let task = tokio::spawn(async move { handle(server, "wt", &gate).await });
        let _ = client.write_all(request).await;
        let mut response = String::new();
        let _ = client.read_to_string(&mut response).await;
        let record = match task.await {
            Ok(record) => record,
            Err(e) => panic!("proxy task panicked: {e}"),
        };
        (response, record)
    }

    #[tokio::test]
    async fn denied_hosts_get_403_and_are_recorded() {
        let (response, record) = exchange(
            b"CONNECT blocked.example:443 HTTP/1.1\r\nHost: x\r\n\r\n",
            &policy(),
        )
        .await;
        assert!(response.starts_with("HTTP/1.1 403"), "{response}");
        assert!(!record.allowed);
        assert_eq!(record.host, "blocked.example");
        assert_eq!(record.port, 443);
        assert_eq!(record.worktree, "wt");
    }

    #[tokio::test]
    async fn allowed_loopback_names_are_refused() {
        let p = Policy::new(&["localhost".to_owned()]);
        let (response, record) = exchange(b"CONNECT localhost:22 HTTP/1.1\r\n\r\n", &p).await;
        assert!(response.starts_with("HTTP/1.1 502"), "{response}");
        assert!(!record.allowed);
    }

    type GateFuture = std::pin::Pin<Box<dyn std::future::Future<Output = Decision> + Send>>;

    /// A gate that never decides, like an `ask` nobody answers.
    fn pending_gate() -> NetworkGate {
        Arc::new(|_host: String, _port: u16| -> GateFuture {
            Box::pin(std::future::pending::<Decision>())
        })
    }

    /// Sends `request`, hangs up, and returns what `handle` recorded.
    async fn hang_up_while_pending(request: &[u8]) -> crate::db::NetRecord {
        let (mut client, server) = tokio::io::duplex(64 * 1024);
        let gate = pending_gate();
        let task = tokio::spawn(async move { handle(server, "wt", &gate).await });
        let _ = client.write_all(request).await;
        drop(client);
        match tokio::time::timeout(std::time::Duration::from_secs(5), task).await {
            Ok(Ok(record)) => record,
            Ok(Err(e)) => panic!("proxy task panicked: {e}"),
            Err(_) => panic!("handle kept waiting after the client hung up"),
        }
    }

    #[tokio::test]
    async fn connect_client_hanging_up_during_ask_is_refused() {
        let record = hang_up_while_pending(b"CONNECT slow.example:443 HTTP/1.1\r\n\r\n").await;
        assert!(!record.allowed);
        assert_eq!(record.reason, CLIENT_GONE);
        assert_eq!(record.host, "slow.example");
        assert_eq!(record.port, 443);
    }

    #[tokio::test]
    async fn http_client_with_body_hanging_up_during_ask_is_refused() {
        let record = hang_up_while_pending(
            b"POST http://slow.example/x HTTP/1.1\r\nContent-Length: 5\r\n\r\nhello",
        )
        .await;
        assert!(!record.allowed);
        assert_eq!(record.reason, CLIENT_GONE);
        assert_eq!(record.port, 80);
    }

    #[tokio::test]
    async fn bytes_sent_while_waiting_are_kept() {
        let (mut client, mut server) = tokio::io::duplex(1024);
        let _ = client.write_all(b"body").await;
        let decision = async {
            tokio::time::sleep(std::time::Duration::from_millis(50)).await;
            Decision::Allow("ok".to_owned())
        };
        let mut early = Vec::new();
        let result = decide_watching(&mut server, decision, &mut early).await;
        assert_eq!(result, Ok(Decision::Allow("ok".to_owned())));
        assert_eq!(early, b"body");
        // The client is still connected and can keep talking.
        let _ = client.write_all(b"!").await;
        let mut byte = [0u8; 1];
        assert_eq!(server.read(&mut byte).await.ok(), Some(1));
        assert_eq!(&byte, b"!");
    }

    #[tokio::test]
    async fn decision_before_any_client_data_returns_immediately() {
        let (_client, mut server) = tokio::io::duplex(1024);
        let mut early = Vec::new();
        let result = decide_watching(
            &mut server,
            async { Decision::Deny("no".to_owned()) },
            &mut early,
        )
        .await;
        assert_eq!(result, Ok(Decision::Deny("no".to_owned())));
        assert!(early.is_empty());
    }

    #[tokio::test]
    async fn malformed_requests_get_400() {
        let (response, _) = exchange(b"HELLO\r\n\r\n", &policy()).await;
        assert!(response.starts_with("HTTP/1.1 400"), "{response}");
    }
}
