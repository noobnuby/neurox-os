//! JSON-RPC 2.0 messages and newline-delimited framing (docs/decisions/0001).
//!
//! One message per line. `serde_json` escapes newlines inside strings, so a
//! compact serialization never contains a raw `\n`.

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufRead, AsyncBufReadExt, AsyncReadExt, AsyncWrite, AsyncWriteExt};

/// The only JSON-RPC version we speak.
pub const JSONRPC_VERSION: &str = "2.0";

/// Maximum size of one frame, excluding the trailing newline. agentd is a
/// security boundary, so unbounded reads are not allowed.
pub const MAX_FRAME_BYTES: usize = 1024 * 1024;

/// Request identifier.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(untagged)]
pub enum Id {
    Num(i64),
    Str(String),
}

/// A JSON-RPC request. Notifications (requests without `id`) are not part of
/// API v1, so `id` is required.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Request {
    pub jsonrpc: String,
    pub method: String,
    #[serde(default, skip_serializing_if = "Value::is_null")]
    pub params: Value,
    pub id: Id,
}

impl Request {
    pub fn new(id: Id, method: impl Into<String>, params: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            method: method.into(),
            params,
            id,
        }
    }
}

/// A JSON-RPC response. Exactly one of `result` and `error` is set.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Response {
    pub jsonrpc: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub result: Option<Value>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub error: Option<RpcError>,
    /// `null` when the request id could not be determined.
    pub id: Option<Id>,
}

impl Response {
    pub fn ok(id: Id, result: Value) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            result: Some(result),
            error: None,
            id: Some(id),
        }
    }

    pub fn err(id: Option<Id>, error: RpcError) -> Self {
        Self {
            jsonrpc: JSONRPC_VERSION.to_owned(),
            result: None,
            error: Some(error),
            id,
        }
    }
}

/// A JSON-RPC error object.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize, thiserror::Error)]
#[error("rpc error {code}: {message}")]
pub struct RpcError {
    pub code: i32,
    pub message: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub data: Option<Value>,
}

impl RpcError {
    pub const PARSE_ERROR: i32 = -32700;
    pub const INVALID_REQUEST: i32 = -32600;
    pub const METHOD_NOT_FOUND: i32 = -32601;
    pub const INVALID_PARAMS: i32 = -32602;
    pub const INTERNAL_ERROR: i32 = -32603;

    pub fn new(code: i32, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            data: None,
        }
    }
}

/// Framing errors.
#[derive(Debug, thiserror::Error)]
pub enum FrameError {
    #[error("frame exceeds {MAX_FRAME_BYTES} bytes")]
    TooLarge,
    #[error("i/o error: {0}")]
    Io(#[from] std::io::Error),
    #[error("json error: {0}")]
    Json(#[from] serde_json::Error),
}

/// Serializes `msg` as one frame, including the trailing newline.
pub fn encode_frame<T: Serialize>(msg: &T) -> Result<Vec<u8>, FrameError> {
    let mut bytes = serde_json::to_vec(msg)?;
    if bytes.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge);
    }
    bytes.push(b'\n');
    Ok(bytes)
}

/// Writes one frame and flushes.
pub async fn write_frame<W, T>(writer: &mut W, msg: &T) -> Result<(), FrameError>
where
    W: AsyncWrite + Unpin,
    T: Serialize,
{
    writer.write_all(&encode_frame(msg)?).await?;
    writer.flush().await?;
    Ok(())
}

/// Reads one frame into `buf` (without the trailing newline).
///
/// Returns `Ok(false)` on a clean end of stream. A final frame without a
/// trailing newline is accepted. A frame longer than [`MAX_FRAME_BYTES`]
/// yields [`FrameError::TooLarge`]; the stream is then out of sync and the
/// caller must close it.
pub async fn read_frame<R>(reader: &mut R, buf: &mut Vec<u8>) -> Result<bool, FrameError>
where
    R: AsyncBufRead + Unpin,
{
    buf.clear();
    let limit = MAX_FRAME_BYTES as u64 + 1;
    let n = (&mut *reader).take(limit).read_until(b'\n', buf).await?;
    if n == 0 {
        return Ok(false);
    }
    if buf.last() == Some(&b'\n') {
        buf.pop();
    } else if buf.len() > MAX_FRAME_BYTES {
        return Err(FrameError::TooLarge);
    }
    Ok(true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn request_serialization_omits_null_params() -> Result<(), serde_json::Error> {
        let req = Request::new(Id::Num(1), "agentd.version", Value::Null);
        let json = serde_json::to_value(&req)?;
        assert_eq!(
            json,
            json!({"jsonrpc": "2.0", "method": "agentd.version", "id": 1})
        );
        assert_eq!(serde_json::from_value::<Request>(json)?, req);
        Ok(())
    }

    #[test]
    fn request_requires_id() {
        let res = serde_json::from_value::<Request>(json!({"jsonrpc": "2.0", "method": "x"}));
        assert!(res.is_err());
    }

    #[test]
    fn string_ids_are_supported() -> Result<(), serde_json::Error> {
        let req: Request =
            serde_json::from_value(json!({"jsonrpc": "2.0", "method": "x", "id": "a"}))?;
        assert_eq!(req.id, Id::Str("a".into()));
        Ok(())
    }

    #[test]
    fn error_response_keeps_null_id() -> Result<(), serde_json::Error> {
        let resp = Response::err(None, RpcError::new(RpcError::PARSE_ERROR, "bad"));
        let json = serde_json::to_value(&resp)?;
        assert_eq!(
            json,
            json!({"jsonrpc": "2.0", "error": {"code": -32700, "message": "bad"}, "id": null})
        );
        Ok(())
    }

    #[test]
    fn frames_contain_exactly_one_newline() -> Result<(), FrameError> {
        let req = Request::new(Id::Num(1), "m", json!({"text": "a\nb"}));
        let frame = encode_frame(&req)?;
        assert_eq!(frame.iter().filter(|&&b| b == b'\n').count(), 1);
        assert_eq!(frame.last(), Some(&b'\n'));
        Ok(())
    }

    #[tokio::test]
    async fn read_frame_splits_lines_and_reports_eof() -> Result<(), FrameError> {
        let mut input: &[u8] = b"{\"a\":1}\n{\"b\":2}";
        let mut buf = Vec::new();
        assert!(read_frame(&mut input, &mut buf).await?);
        assert_eq!(buf, b"{\"a\":1}");
        assert!(read_frame(&mut input, &mut buf).await?);
        assert_eq!(buf, b"{\"b\":2}");
        assert!(!read_frame(&mut input, &mut buf).await?);
        Ok(())
    }

    #[tokio::test]
    async fn read_frame_accepts_max_size_and_rejects_larger() -> Result<(), FrameError> {
        let mut exact = vec![b'x'; MAX_FRAME_BYTES];
        exact.push(b'\n');
        let mut input: &[u8] = &exact;
        let mut buf = Vec::new();
        assert!(read_frame(&mut input, &mut buf).await?);
        assert_eq!(buf.len(), MAX_FRAME_BYTES);

        let too_big = vec![b'x'; MAX_FRAME_BYTES + 10];
        let mut input: &[u8] = &too_big;
        assert!(matches!(
            read_frame(&mut input, &mut buf).await,
            Err(FrameError::TooLarge)
        ));
        Ok(())
    }
}
