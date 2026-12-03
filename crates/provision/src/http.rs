//! A minimal plain-HTTP/1.0 client for the link-local metadata service
//! (`169.254.169.254`). No TLS, no redirects, no chunked encoding: the
//! metadata endpoints answer HTTP/1.0 requests with a plain body.

use std::io::{Read, Write};
use std::net::{SocketAddr, TcpStream};
use std::time::Duration;

/// EC2-style metadata service.
pub const METADATA_ADDR: &str = "169.254.169.254:80";

#[derive(Debug, thiserror::Error)]
pub enum HttpError {
    #[error("connecting to {addr}: {source}")]
    Connect {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("talking to {addr}: {source}")]
    Io {
        addr: SocketAddr,
        source: std::io::Error,
    },
    #[error("malformed HTTP response from {0}")]
    Malformed(SocketAddr),
    #[error("response from {0} is larger than {1} bytes")]
    TooLarge(SocketAddr, usize),
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Response {
    pub status: u16,
    pub body: Vec<u8>,
}

/// Sends one request and reads the whole response (at most `max` bytes of
/// body). `timeout` bounds the connect and each read or write.
pub fn request(
    addr: SocketAddr,
    method: &str,
    path: &str,
    headers: &[(&str, &str)],
    timeout: Duration,
    max: usize,
) -> Result<Response, HttpError> {
    let mut stream = TcpStream::connect_timeout(&addr, timeout)
        .map_err(|source| HttpError::Connect { addr, source })?;
    let io = |source| HttpError::Io { addr, source };
    stream.set_read_timeout(Some(timeout)).map_err(io)?;
    stream.set_write_timeout(Some(timeout)).map_err(io)?;
    let mut req = format!("{method} {path} HTTP/1.0\r\nHost: {}\r\n", addr.ip());
    for (name, value) in headers {
        req.push_str(&format!("{name}: {value}\r\n"));
    }
    req.push_str("Content-Length: 0\r\nConnection: close\r\n\r\n");
    stream.write_all(req.as_bytes()).map_err(io)?;

    let mut raw = Vec::new();
    // Headers plus body; one more byte detects oversize bodies.
    let limit = u64::try_from(max.saturating_add(16 * 1024)).unwrap_or(u64::MAX);
    (&mut stream)
        .take(limit + 1)
        .read_to_end(&mut raw)
        .map_err(io)?;
    let response = parse_response(&raw).ok_or(HttpError::Malformed(addr))?;
    if response.body.len() > max {
        return Err(HttpError::TooLarge(addr, max));
    }
    Ok(response)
}

fn parse_response(raw: &[u8]) -> Option<Response> {
    let split = raw.windows(4).position(|w| w == b"\r\n\r\n")?;
    let head = std::str::from_utf8(&raw[..split]).ok()?;
    let status_line = head.lines().next()?;
    let mut parts = status_line.split_whitespace();
    let version = parts.next()?;
    if !version.starts_with("HTTP/1.") {
        return None;
    }
    let status = parts.next()?.parse().ok()?;
    let chunked = head.lines().any(|l| {
        l.to_ascii_lowercase()
            .replace(' ', "")
            .starts_with("transfer-encoding:chunked")
    });
    if chunked {
        // Not sent in reply to HTTP/1.0 requests.
        return None;
    }
    Some(Response {
        status,
        body: raw[split + 4..].to_vec(),
    })
}

/// Fetches EC2-style user data: IMDSv2 (session token) first, then a plain
/// IMDSv1 GET. `Ok(None)` when the service answers that there is none.
pub fn fetch_user_data(addr: SocketAddr, timeout: Duration) -> Result<Option<Vec<u8>>, HttpError> {
    let max = crate::userdata::MAX_USER_DATA;
    let token = request(
        addr,
        "PUT",
        "/latest/api/token",
        &[("X-aws-ec2-metadata-token-ttl-seconds", "60")],
        timeout,
        4096,
    )
    .ok()
    .filter(|r| r.status == 200)
    .and_then(|r| String::from_utf8(r.body).ok())
    .map(|t| t.trim().to_owned())
    .filter(|t| !t.is_empty() && t.chars().all(|c| c.is_ascii_graphic()));
    let headers: Vec<(&str, &str)> = match &token {
        Some(t) => vec![("X-aws-ec2-metadata-token", t.as_str())],
        None => Vec::new(),
    };
    let response = request(addr, "GET", "/latest/user-data", &headers, timeout, max)?;
    match response.status {
        200 => Ok(Some(response.body)),
        404 => Ok(None),
        _ => Err(HttpError::Malformed(addr)),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::net::TcpListener;
    use std::sync::{Arc, Mutex};

    /// Serves canned responses, one per connection, and records requests.
    fn server(
        responses: Vec<&'static str>,
    ) -> std::io::Result<(SocketAddr, Arc<Mutex<Vec<String>>>)> {
        let listener = TcpListener::bind("127.0.0.1:0")?;
        let addr = listener.local_addr()?;
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = Arc::clone(&seen);
        std::thread::spawn(move || {
            for response in responses {
                let Ok((mut conn, _)) = listener.accept() else {
                    return;
                };
                let mut buf = [0u8; 4096];
                let n = conn.read(&mut buf).unwrap_or(0);
                if let Ok(mut log) = log.lock() {
                    log.push(String::from_utf8_lossy(&buf[..n]).into_owned());
                }
                let _ = conn.write_all(response.as_bytes());
            }
        });
        Ok((addr, seen))
    }

    const T: Duration = Duration::from_secs(5);

    #[test]
    fn imdsv2_token_is_used() -> Result<(), Box<dyn std::error::Error>> {
        let (addr, seen) = server(vec![
            "HTTP/1.0 200 OK\r\n\r\nTOKEN123",
            "HTTP/1.0 200 OK\r\nContent-Type: text/plain\r\n\r\n#neurox-config\n[user]\n",
        ])?;
        let data = fetch_user_data(addr, T)?;
        assert_eq!(data.as_deref(), Some(&b"#neurox-config\n[user]\n"[..]));
        let seen = seen.lock().map_err(|_| "poisoned")?;
        assert!(seen[0].starts_with("PUT /latest/api/token HTTP/1.0\r\n"));
        assert!(seen[0].contains("X-aws-ec2-metadata-token-ttl-seconds: 60\r\n"));
        assert!(seen[1].starts_with("GET /latest/user-data HTTP/1.0\r\n"));
        assert!(seen[1].contains("X-aws-ec2-metadata-token: TOKEN123\r\n"));
        Ok(())
    }

    #[test]
    fn falls_back_to_imdsv1_and_handles_404() -> Result<(), Box<dyn std::error::Error>> {
        let (addr, seen) = server(vec![
            "HTTP/1.0 405 Method Not Allowed\r\n\r\n",
            "HTTP/1.0 404 Not Found\r\n\r\n",
        ])?;
        assert_eq!(fetch_user_data(addr, T)?, None);
        let seen = seen.lock().map_err(|_| "poisoned")?;
        assert!(!seen[1].contains("metadata-token:"));
        Ok(())
    }

    #[test]
    fn nothing_listening_is_a_connect_error() -> Result<(), Box<dyn std::error::Error>> {
        let addr = TcpListener::bind("127.0.0.1:0")?.local_addr()?;
        // The listener is dropped: the port refuses connections.
        assert!(matches!(
            request(addr, "GET", "/", &[], T, 10),
            Err(HttpError::Connect { .. })
        ));
        Ok(())
    }

    #[test]
    fn oversized_bodies_are_refused() -> Result<(), Box<dyn std::error::Error>> {
        let (addr, _) = server(vec!["HTTP/1.0 200 OK\r\n\r\n0123456789"])?;
        assert!(matches!(
            request(addr, "GET", "/", &[], T, 5),
            Err(HttpError::TooLarge(..))
        ));
        Ok(())
    }

    #[test]
    fn parses_responses() {
        assert_eq!(
            parse_response(b"HTTP/1.1 200 OK\r\nA: b\r\n\r\nbody"),
            Some(Response {
                status: 200,
                body: b"body".to_vec()
            })
        );
        assert_eq!(parse_response(b"garbage"), None);
        assert_eq!(parse_response(b"SSH-2.0\r\n\r\n"), None);
        assert_eq!(
            parse_response(b"HTTP/1.1 200 OK\r\nTransfer-Encoding: chunked\r\n\r\n4\r\nbody"),
            None
        );
    }
}
