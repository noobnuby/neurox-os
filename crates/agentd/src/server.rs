//! API request handling.

use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;

use neurox_core::api::*;
use neurox_core::rpc::{self, FrameError, Id, Request, Response, RpcError};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, BufReader};
use tokio::net::UnixStream;

use crate::daemon::{self, Daemon};

/// What to do after a request.
pub enum Outcome {
    Reply(Response),
    /// Send the response, then relay the connection to a shim (`wt.attach`).
    Attach(Response, UnixStream),
    /// Send the response, then keep the connection open until the client
    /// closes it or the future ends (`screen.view`); dropping the future
    /// releases what it holds. Further input is discarded.
    Hold(Response, Pin<Box<dyn Future<Output = ()> + Send>>),
}

/// Waits for `until` or for the end of the client's input, whichever is
/// first.
async fn hold<R>(reader: &mut R, until: Pin<Box<dyn Future<Output = ()> + Send>>)
where
    R: AsyncRead + Unpin,
{
    let drain = async {
        let mut sink = [0u8; 512];
        while let Ok(n) = reader.read(&mut sink).await {
            if n == 0 {
                break;
            }
        }
    };
    tokio::select! {
        () = until => {}
        () = drain => {}
    }
}

/// Serves one client connection until it closes.
///
/// An oversized frame gets an error response and closes the connection,
/// because the stream can no longer be split into frames reliably.
pub async fn serve_connection<S>(stream: S, daemon: Arc<Daemon>) -> Result<(), FrameError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    loop {
        match rpc::read_frame(&mut reader, &mut buf).await {
            Ok(false) => return Ok(()),
            Ok(true) => match handle_frame(&daemon, &buf).await {
                None => {}
                Some(Outcome::Reply(response)) => rpc::write_frame(&mut writer, &response).await?,
                Some(Outcome::Attach(response, shim)) => {
                    rpc::write_frame(&mut writer, &response).await?;
                    daemon::relay(tokio::io::join(reader, writer), shim).await;
                    return Ok(());
                }
                Some(Outcome::Hold(response, until)) => {
                    rpc::write_frame(&mut writer, &response).await?;
                    hold(&mut reader, until).await;
                    return Ok(());
                }
            },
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
pub async fn handle_frame(daemon: &Arc<Daemon>, frame: &[u8]) -> Option<Outcome> {
    if frame.iter().all(u8::is_ascii_whitespace) {
        return None;
    }
    let value: Value = match serde_json::from_slice(frame) {
        Ok(value) => value,
        Err(e) => {
            let error = RpcError::new(RpcError::PARSE_ERROR, format!("parse error: {e}"));
            return Some(Outcome::Reply(Response::err(None, error)));
        }
    };
    let id = value
        .get("id")
        .and_then(|id| serde_json::from_value::<Id>(id.clone()).ok());
    let request: Request = match serde_json::from_value(value) {
        Ok(request) => request,
        Err(e) => {
            let error = RpcError::new(RpcError::INVALID_REQUEST, format!("invalid request: {e}"));
            return Some(Outcome::Reply(Response::err(id, error)));
        }
    };
    if request.jsonrpc != rpc::JSONRPC_VERSION {
        let error = RpcError::new(RpcError::INVALID_REQUEST, "jsonrpc must be \"2.0\"");
        return Some(Outcome::Reply(Response::err(Some(request.id), error)));
    }
    Some(dispatch(daemon, request).await)
}

fn params<M: Method>(value: Value) -> Result<M::Params, RpcError> {
    serde_json::from_value(value)
        .map_err(|e| RpcError::new(RpcError::INVALID_PARAMS, format!("invalid params: {e}")))
}

/// Decodes typed params, runs the handler and encodes the typed result.
async fn call<M, F, Fut>(value: Value, handler: F) -> Result<Value, RpcError>
where
    M: Method,
    F: FnOnce(M::Params) -> Fut,
    Fut: Future<Output = Result<M::Result, RpcError>>,
{
    let result = handler(params::<M>(value)?).await?;
    serde_json::to_value(result).map_err(|e| RpcError::new(RpcError::INTERNAL_ERROR, e.to_string()))
}

async fn dispatch(daemon: &Arc<Daemon>, request: Request) -> Outcome {
    tracing::debug!(method = %request.method, "request");
    let id = request.id;
    let p = request.params;
    let d = daemon;
    let result = match request.method.as_str() {
        Version::NAME => call::<Version, _, _>(p, |()| async { Ok(VersionInfo::current()) }).await,
        WtCreate::NAME => call::<WtCreate, _, _>(p, |p| d.create(p)).await,
        WtList::NAME => call::<WtList, _, _>(p, |()| d.list()).await,
        WtSend::NAME => {
            call::<WtSend, _, _>(p, |p| async move { d.send(&p.name, p.message).await }).await
        }
        WtLogs::NAME => call::<WtLogs, _, _>(p, |p| d.logs(p)).await,
        WtStop::NAME => call::<WtStop, _, _>(p, |p| async move { d.stop(&p.name).await }).await,
        WtResume::NAME => {
            call::<WtResume, _, _>(p, |p| async move {
                d.resume_with_budget(&p.name, p.budget).await
            })
            .await
        }
        WtRm::NAME => call::<WtRm, _, _>(p, |p| async move { d.rm(&p.name).await }).await,
        WtAttach::NAME => match params::<WtAttach>(p) {
            Ok(p) => match d.attach(&p.name, p.rows, p.cols).await {
                Ok(shim) => return Outcome::Attach(Response::ok(id, Value::Null), shim),
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        },
        AgentLogin::NAME => {
            call::<AgentLogin, _, _>(p, |p| async move { d.agent_login(&p.agent, &p.credential) })
                .await
        }
        AgentLogout::NAME => {
            call::<AgentLogout, _, _>(p, |p| async move { d.agent_logout(&p.agent) }).await
        }
        AgentList::NAME => call::<AgentList, _, _>(p, |()| async { d.agent_list() }).await,
        ConfigGet::NAME => {
            call::<ConfigGet, _, _>(p, |p| async move { d.config_get(p.key.as_deref()) }).await
        }
        ConfigSet::NAME => {
            call::<ConfigSet, _, _>(p, |p| async move { d.config_set(&p.key, &p.value) }).await
        }
        SysStatus::NAME => call::<SysStatus, _, _>(p, |()| async { d.sys_status() }).await,
        SysEvents::NAME => call::<SysEvents, _, _>(p, |p| async move { d.sys_events(&p) }).await,
        SysUsage::NAME => call::<SysUsage, _, _>(p, |p| async move { d.sys_usage(&p) }).await,
        SysGc::NAME => call::<SysGc, _, _>(p, |p| d.sys_gc(p)).await,
        SysBackup::NAME => call::<SysBackup, _, _>(p, |p| d.sys_backup(p)).await,
        SysUpdate::NAME => call::<SysUpdate, _, _>(p, |p| d.sys_update(p)).await,
        SysUpdateStatus::NAME => call::<SysUpdateStatus, _, _>(p, |()| d.sys_update_status()).await,
        SysRollback::NAME => call::<SysRollback, _, _>(p, |p| d.sys_rollback(p)).await,
        SnapList::NAME => call::<SnapList, _, _>(p, |p| async move { d.snap_list(&p.name) }).await,
        SnapCreate::NAME => {
            call::<SnapCreate, _, _>(p, |p| async move { d.snap_create(&p.name, p.reason).await })
                .await
        }
        SnapRollback::NAME => {
            call::<SnapRollback, _, _>(
                p,
                |p| async move { d.snap_rollback(&p.name, p.snapshot).await },
            )
            .await
        }
        ReviewDiffGet::NAME => {
            call::<ReviewDiffGet, _, _>(p, |p| async move { d.review_diff(&p.name).await }).await
        }
        ReviewComment::NAME => call::<ReviewComment, _, _>(p, |p| d.review_comment(p)).await,
        ReviewPr::NAME => call::<ReviewPr, _, _>(p, |p| d.review_pr(p)).await,
        ProjectInit::NAME => {
            call::<ProjectInit, _, _>(p, |p| async move { d.project_init(&p.repo, p.write).await })
                .await
        }
        ProjectDepsAdd::NAME => {
            call::<ProjectDepsAdd, _, _>(p, |p| async move {
                d.deps_add(&p.repo, &p.name, p.version.as_deref()).await
            })
            .await
        }
        ProjectDepsRm::NAME => {
            call::<ProjectDepsRm, _, _>(p, |p| async move { d.deps_rm(&p.repo, &p.name).await })
                .await
        }
        ProjectDepsList::NAME => {
            call::<ProjectDepsList, _, _>(p, |p| async move { d.deps_list(&p.repo).await }).await
        }
        ProjectDepsLock::NAME => {
            call::<ProjectDepsLock, _, _>(p, |p| async move { d.deps_lock(&p.repo).await }).await
        }
        ProjectSkillAdd::NAME => {
            call::<ProjectSkillAdd, _, _>(
                p,
                |p| async move { d.skill_add(&p.repo, &p.source).await },
            )
            .await
        }
        ProjectSkillRm::NAME => {
            call::<ProjectSkillRm, _, _>(p, |p| async move { d.skill_rm(&p.repo, &p.name).await })
                .await
        }
        ProjectSkillList::NAME => {
            call::<ProjectSkillList, _, _>(p, |p| async move { d.skill_list(&p.repo).await }).await
        }
        ProjectMcpAdd::NAME => call::<ProjectMcpAdd, _, _>(p, |p| d.mcp_add(p)).await,
        ProjectMcpRm::NAME => {
            call::<ProjectMcpRm, _, _>(p, |p| async move { d.mcp_rm(&p.repo, &p.name).await }).await
        }
        ProjectMcpList::NAME => {
            call::<ProjectMcpList, _, _>(p, |p| async move { d.mcp_list(&p.repo).await }).await
        }
        ReviewMerge::NAME => call::<ReviewMerge, _, _>(p, |p| d.review_merge(p)).await,
        ApproveList::NAME => {
            call::<ApproveList, _, _>(p, |p| async move { d.approve_list(p.all) }).await
        }
        ApproveShow::NAME => {
            call::<ApproveShow, _, _>(p, |p| async move { d.approve_show(p.id) }).await
        }
        ApproveYes::NAME => {
            call::<ApproveYes, _, _>(p, |p| async move { d.approve_decide(p.id, true, p.note) })
                .await
        }
        ApproveNo::NAME => {
            call::<ApproveNo, _, _>(p, |p| async move { d.approve_decide(p.id, false, p.note) })
                .await
        }
        ApprovePolicyGet::NAME => {
            call::<ApprovePolicyGet, _, _>(p, |()| async { d.policy_get() }).await
        }
        ApprovePolicySet::NAME => {
            call::<ApprovePolicySet, _, _>(p, |p| async move { d.policy_set(p) }).await
        }
        SecretSet::NAME => {
            call::<SecretSet, _, _>(p, |p| async move { d.secret_set(&p.name, &p.value) }).await
        }
        SecretRm::NAME => call::<SecretRm, _, _>(p, |p| async move { d.secret_rm(&p.name) }).await,
        SecretList::NAME => call::<SecretList, _, _>(p, |()| async { d.secret_list() }).await,
        ProjectNetworkSet::NAME => {
            call::<ProjectNetworkSet, _, _>(p, |p| async move {
                d.project_network_set(&p.repo, &p.pattern, p.decision).await
            })
            .await
        }
        ProjectNetworkList::NAME => {
            call::<ProjectNetworkList, _, _>(
                p,
                |p| async move { d.project_network_list(&p.repo).await },
            )
            .await
        }
        McpCalls::NAME => call::<McpCalls, _, _>(p, |p| async move { d.mcp_calls(&p) }).await,
        ScreenCapture::NAME => {
            call::<ScreenCapture, _, _>(p, |p| async move { d.screen_capture(&p.name).await }).await
        }
        ScreenView::NAME => match params::<ScreenView>(p) {
            Ok(p) => match d.screen_view(&p).await {
                Ok((info, mut session)) => match serde_json::to_value(info) {
                    Ok(value) => {
                        let until = Box::pin(async move { session.wait().await });
                        return Outcome::Hold(Response::ok(id, value), until);
                    }
                    Err(e) => Err(RpcError::new(RpcError::INTERNAL_ERROR, e.to_string())),
                },
                Err(e) => Err(e),
            },
            Err(e) => Err(e),
        },
        other => Err(RpcError::new(
            RpcError::METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    };
    Outcome::Reply(match result {
        Ok(value) => Response::ok(id, value),
        Err(error) => Response::err(Some(id), error),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    pub(crate) fn test_daemon(dir: &std::path::Path) -> Arc<Daemon> {
        let cfg = crate::config::Config {
            state_dir: dir.join("state"),
            run_dir: dir.join("run"),
            proxy_dir: dir.join("proxy"),
            ..Default::default()
        };
        let db = match crate::db::Db::open_in_memory() {
            Ok(db) => db,
            Err(e) => panic!("db: {e}"),
        };
        let human = crate::util::HumanUser {
            name: "test".into(),
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            home: dir.to_path_buf(),
        };
        Arc::new(Daemon::new(cfg, db, human, "/bin/false".into()))
    }

    async fn respond(frame: &str) -> Response {
        let dir = match tempfile::tempdir() {
            Ok(dir) => dir,
            Err(e) => panic!("tempdir: {e}"),
        };
        let daemon = test_daemon(dir.path());
        match handle_frame(&daemon, frame.as_bytes()).await {
            Some(Outcome::Reply(response)) => response,
            Some(Outcome::Attach(..) | Outcome::Hold(..)) => panic!("unexpected upgrade"),
            None => panic!("expected a response for {frame:?}"),
        }
    }

    fn error_code(response: &Response) -> Option<i32> {
        response.error.as_ref().map(|e| e.code)
    }

    #[tokio::test]
    async fn version_returns_current_version() {
        let response = respond(r#"{"jsonrpc":"2.0","method":"agentd.version","id":7}"#).await;
        assert_eq!(response.id, Some(Id::Num(7)));
        assert_eq!(
            response.result,
            Some(json!({"version": neurox_core::VERSION, "api_version": neurox_core::API_VERSION}))
        );
    }

    #[tokio::test]
    async fn protocol_errors() {
        let r = respond("{not json").await;
        assert_eq!((error_code(&r), r.id), (Some(RpcError::PARSE_ERROR), None));
        let r = respond(r#"{"jsonrpc":"2.0","id":"x"}"#).await;
        assert_eq!(error_code(&r), Some(RpcError::INVALID_REQUEST));
        assert_eq!(r.id, Some(Id::Str("x".into())));
        let r = respond(r#"{"jsonrpc":"1.0","method":"agentd.version","id":1}"#).await;
        assert_eq!(error_code(&r), Some(RpcError::INVALID_REQUEST));
        let r = respond(r#"{"jsonrpc":"2.0","method":"nope","id":1}"#).await;
        assert_eq!(error_code(&r), Some(RpcError::METHOD_NOT_FOUND));
        let r =
            respond(r#"{"jsonrpc":"2.0","method":"agentd.version","params":{"x":1},"id":1}"#).await;
        assert_eq!(error_code(&r), Some(RpcError::INVALID_PARAMS));
    }

    #[tokio::test]
    async fn invalid_worktree_names_are_rejected_as_params() {
        let r =
            respond(r#"{"jsonrpc":"2.0","method":"wt.stop","params":{"name":"Bad_Name"},"id":1}"#)
                .await;
        assert_eq!(error_code(&r), Some(RpcError::INVALID_PARAMS));
        let r =
            respond(r#"{"jsonrpc":"2.0","method":"wt.stop","params":{"name":"missing"},"id":1}"#)
                .await;
        assert_eq!(error_code(&r), Some(error_code::NOT_FOUND));
    }

    #[tokio::test]
    async fn screen_methods_need_an_existing_worktree() {
        let r = respond(
            r#"{"jsonrpc":"2.0","method":"screen.capture","params":{"name":"missing"},"id":1}"#,
        )
        .await;
        assert_eq!(error_code(&r), Some(error_code::NOT_FOUND));
        let r = respond(
            r#"{"jsonrpc":"2.0","method":"screen.view","params":{"name":"missing","control":true},"id":1}"#,
        )
        .await;
        assert_eq!(error_code(&r), Some(error_code::NOT_FOUND));
    }

    /// Drops a flag when dropped.
    struct DropFlag(Option<tokio::sync::oneshot::Sender<()>>);

    impl Drop for DropFlag {
        fn drop(&mut self) {
            if let Some(tx) = self.0.take() {
                let _ = tx.send(());
            }
        }
    }

    #[tokio::test]
    async fn hold_ends_when_the_client_closes_or_the_session_ends(
    ) -> Result<(), Box<dyn std::error::Error>> {
        // The client closes: the held session is dropped.
        let (tx, rx) = tokio::sync::oneshot::channel();
        let flag = DropFlag(Some(tx));
        let until = Box::pin(async move {
            let _flag = flag;
            std::future::pending::<()>().await
        });
        let (client, server) = tokio::io::duplex(64);
        let task = tokio::spawn(async move {
            let mut server = server;
            hold(&mut server, until).await;
        });
        let mut client = client;
        tokio::io::AsyncWriteExt::write_all(&mut client, b"ignored\n").await?;
        drop(client);
        tokio::time::timeout(std::time::Duration::from_secs(5), rx).await??;
        task.await?;

        // The session ends: hold returns although the client is still there.
        let (_client, mut server) = tokio::io::duplex(64);
        tokio::time::timeout(
            std::time::Duration::from_secs(5),
            hold(&mut server, Box::pin(async {})),
        )
        .await?;
        Ok(())
    }

    #[tokio::test]
    async fn config_and_agents_round_trip() {
        let r = respond(
            r#"{"jsonrpc":"2.0","method":"config.get","params":{"key":"agent.default"},"id":1}"#,
        )
        .await;
        assert_eq!(
            r.result.as_ref().map(|v| v[0]["value"].clone()),
            Some(json!("claude"))
        );
        let r = respond(r#"{"jsonrpc":"2.0","method":"config.set","params":{"key":"agent.default","value":"gpt"},"id":1}"#).await;
        assert_eq!(error_code(&r), Some(RpcError::INVALID_PARAMS));
        let r = respond(r#"{"jsonrpc":"2.0","method":"agent.list","id":1}"#).await;
        let names: Vec<_> = r
            .result
            .and_then(|v| v.as_array().cloned())
            .unwrap_or_default()
            .iter()
            .map(|a| a["name"].clone())
            .collect();
        assert_eq!(names, [json!("claude"), json!("codex"), json!("shell")]);
    }

    #[tokio::test]
    async fn login_stores_and_logout_removes() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let daemon = test_daemon(dir.path());
        let info = daemon.agent_login("claude", &Secret::new("sk-ant-api-test"))?;
        assert!(info.logged_in);
        assert!(daemon.agent_login("shell", &Secret::new("x")).is_err());
        assert!(daemon
            .agent_login("claude", &Secret::new("has space"))
            .is_err());
        assert!(!daemon.agent_logout("claude")?.logged_in);
        Ok(())
    }

    #[tokio::test]
    async fn mcp_calls_lists_the_log() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("state"))?;
        let daemon = test_daemon(dir.path());
        let conn = crate::mcplog::open(&daemon.config().db_path())?;
        crate::mcplog::insert(
            &conn,
            &crate::mcplog::NewCall {
                worktree: neurox_core::names::WtName::parse("a")?,
                server: "github".into(),
                tool: "create_pr".into(),
                arguments: "{}".into(),
                decision: Decision::Ask,
                approval_id: Some(3),
                outcome: "pending".into(),
            },
        )?;
        let frame =
            r#"{"jsonrpc":"2.0","method":"mcp.calls","params":{"worktree":"a","limit":10},"id":1}"#;
        let response = match handle_frame(&daemon, frame.as_bytes()).await {
            Some(Outcome::Reply(r)) => r,
            _ => return Err("expected a reply".into()),
        };
        let calls: Vec<McpCallRecord> =
            serde_json::from_value(response.result.ok_or("no result")?)?;
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].tool, "create_pr");
        assert_eq!(calls[0].approval_id, Some(3));
        Ok(())
    }

    #[tokio::test]
    async fn create_requires_login() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let daemon = test_daemon(dir.path());
        let err = daemon
            .create(WtCreateParams {
                name: neurox_core::names::WtName::parse("a")?,
                prompt: None,
                agent: Some("claude".into()),
                from: None,
                budget: None,
                repo: dir.path().to_path_buf(),
            })
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, error_code::NOT_LOGGED_IN);
        Ok(())
    }
}
