//! Transport-independent request handling.

use neurox_core::api::{Method, Version, VersionInfo};
use neurox_core::rpc::{self, FrameError, Id, Request, Response, RpcError};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};

/// Serves one client connection until it closes.
///
/// An oversized frame gets an error response and closes the connection,
/// because the stream can no longer be split into frames reliably.
pub async fn serve_connection<S>(stream: S) -> Result<(), FrameError>
where
    S: AsyncRead + AsyncWrite,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        match rpc::read_frame(&mut reader, &mut buf).await {
            Ok(false) => return Ok(()),
            Ok(true) => {
                if let Some(response) = handle_frame(&buf) {
                    rpc::write_frame(&mut writer, &response).await?;
                }
            }
            Err(FrameError::TooLarge) => {
                let error = RpcError::new(RpcError::INVALID_REQUEST, "frame too large");
                rpc::write_frame(&mut writer, &Response::err(None, error)).await?;
                return Ok(());
            }
            Err(e) => return Err(e),
        }
    }
}

/// Handles one frame. Returns `None` for blank lines, which are ignored.
pub fn handle_frame(frame: &[u8]) -> Option<Response> {
    if frame.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let value: Value = match serde_json::from_slice(frame) {
        Ok(value) => value,
        Err(e) => {
            let error = RpcError::new(RpcError::PARSE_ERROR, format!("parse error: {e}"));
            return Some(Response::err(None, error));
        }
    };
    let id = value
        .get("id")
        .and_then(|id| serde_json::from_value::<Id>(id.clone()).ok());
    let request: Request = match serde_json::from_value(value) {
        Ok(request) => request,
        Err(e) => {
            let error = RpcError::new(RpcError::INVALID_REQUEST, format!("invalid request: {e}"));
            return Some(Response::err(id, error));
        }
    };
    if request.jsonrpc != rpc::JSONRPC_VERSION {
        let error = RpcError::new(RpcError::INVALID_REQUEST, "jsonrpc must be \"2.0\"");
        return Some(Response::err(Some(request.id), error));
    }
    Some(dispatch(request))
}

fn dispatch(request: Request) -> Response {
    tracing::debug!(method = %request.method, "request");
    match request.method.as_str() {
        Version::NAME => call::<Version>(request, |()| Ok(VersionInfo::current())),
        _ => {
            let message = format!("method not found: {}", request.method);
            Response::err(
                Some(request.id),
                RpcError::new(RpcError::METHOD_NOT_FOUND, message),
            )
        }
    }
}

/// Decodes typed params, runs the handler and encodes the typed result.
fn call<M: Method>(
    request: Request,
    handler: impl FnOnce(M::Params) -> Result<M::Result, RpcError>,
) -> Response {
    let params = match serde_json::from_value::<M::Params>(request.params) {
        Ok(params) => params,
        Err(e) => {
            let error = RpcError::new(RpcError::INVALID_PARAMS, format!("invalid params: {e}"));
            return Response::err(Some(request.id), error);
        }
    };
    let result = handler(params).and_then(|result| {
        serde_json::to_value(result)
            .map_err(|e| RpcError::new(RpcError::INTERNAL_ERROR, e.to_string()))
    });
    match result {
        Ok(result) => Response::ok(request.id, result),
        Err(error) => Response::err(Some(request.id), error),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn respond(frame: &str) -> Response {
        match handle_frame(frame.as_bytes()) {
            Some(response) => response,
            None => panic!("expected a response for {frame:?}"),
        }
    }

    fn error_code(response: &Response) -> Option<i32> {
        response.error.as_ref().map(|e| e.code)
    }

    #[test]
    fn version_returns_current_version() {
        let response = respond(r#"{"jsonrpc":"2.0","method":"agentd.version","id":7}"#);
        assert_eq!(response.id, Some(Id::Num(7)));
        assert_eq!(
            response.result,
            Some(json!({"version": neurox_core::VERSION, "api_version": neurox_core::API_VERSION}))
        );
        assert!(response.error.is_none());
    }

    #[test]
    fn malformed_json_is_a_parse_error_with_null_id() {
        let response = respond("{not json");
        assert_eq!(error_code(&response), Some(RpcError::PARSE_ERROR));
        assert_eq!(response.id, None);
    }

    #[test]
    fn missing_method_is_invalid_request_and_keeps_id() {
        let response = respond(r#"{"jsonrpc":"2.0","id":"x"}"#);
        assert_eq!(error_code(&response), Some(RpcError::INVALID_REQUEST));
        assert_eq!(response.id, Some(Id::Str("x".into())));
    }

    #[test]
    fn wrong_jsonrpc_version_is_rejected() {
        let response = respond(r#"{"jsonrpc":"1.0","method":"agentd.version","id":1}"#);
        assert_eq!(error_code(&response), Some(RpcError::INVALID_REQUEST));
    }

    #[test]
    fn unknown_method_is_reported() {
        let response = respond(r#"{"jsonrpc":"2.0","method":"nope","id":1}"#);
        assert_eq!(error_code(&response), Some(RpcError::METHOD_NOT_FOUND));
    }

    #[test]
    fn unexpected_params_are_rejected() {
        let response =
            respond(r#"{"jsonrpc":"2.0","method":"agentd.version","params":{"x":1},"id":1}"#);
        assert_eq!(error_code(&response), Some(RpcError::INVALID_PARAMS));
    }

    #[test]
    fn blank_lines_are_ignored() {
        assert!(handle_frame(b"  \r").is_none());
    }
}
