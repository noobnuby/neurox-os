//! The restricted per-worktree agent socket (ADR 0006).
//!
//! Each live worktree gets `/run/neurox-agent/<id>/agent.sock`, mounted
//! read-only at `/run/neurox/agent` inside its sandbox. The worktree is
//! identified by the socket, never by the request, and only the
//! `neurox_core::agent_api` methods exist here.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use neurox_core::agent_api::{
    BuiltinCallLog, Checkpoint, CheckpointResult, ChildCreate, ChildStatus, CommandAck,
    CommandFinishedNotify, Context, PrCreate, Processes, Push, RequestApproval, ShellInfo,
    SnapshotCreate, SnapshotList, SnapshotRollback, SystemEventsGet, SystemState, VerifyOutcome,
    VerifyReportSubmit, VerifySpecGet, AGENT_SOCKET_NAME,
};
use neurox_core::api::{Method, Severity, WtStatus};
use neurox_core::names::WtName;
use neurox_core::rpc::{self, FrameError, Id, Request, Response, RpcError};
use serde_json::Value;
use tokio::io::{AsyncRead, AsyncWrite, BufReader};
use tokio::net::UnixListener;

use crate::daemon::Daemon;
use crate::snapshot::CreateOptions;
use crate::util::{self, io_failed};

/// Exit codes that are not failures worth reporting (Ctrl-C, Ctrl-Z).
const IGNORED_EXIT_CODES: &[i32] = &[130, 148];

/// Binds the worktree's agent socket and serves it until stopped.
pub fn start(daemon: &Arc<Daemon>, name: &WtName) -> Result<(), RpcError> {
    let id = name.id();
    let dir = daemon.cfg.wt_agent_dir(&id);
    std::fs::create_dir_all(&dir).map_err(io_failed("creating agent socket dir"))?;
    std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
        .map_err(io_failed("chmod"))?;
    let socket = dir.join(AGENT_SOCKET_NAME);
    let _ = std::fs::remove_file(&socket);
    let listener = UnixListener::bind(&socket).map_err(io_failed("binding agent socket"))?;
    // The sandbox user (the human uid) must be able to connect.
    std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o666))
        .map_err(io_failed("chmod"))?;
    let handle = tokio::spawn({
        let daemon = Arc::clone(daemon);
        let name = name.clone();
        async move {
            loop {
                match listener.accept().await {
                    Ok((stream, _)) => {
                        let daemon = Arc::clone(&daemon);
                        let name = name.clone();
                        tokio::spawn(async move {
                            if let Err(e) = serve(stream, &daemon, &name).await {
                                tracing::debug!(%name, error = %e, "agent connection ended");
                            }
                        });
                    }
                    Err(e) => {
                        tracing::warn!(%name, error = %e, "agent socket accept failed");
                        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
                    }
                }
            }
        }
    });
    let mut servers = daemon
        .agent_servers
        .lock()
        .map_err(|_| RpcError::new(RpcError::INTERNAL_ERROR, "lock poisoned"))?;
    if let Some(old) = servers.insert(id, handle) {
        old.abort();
    }
    Ok(())
}

async fn serve<S>(stream: S, daemon: &Arc<Daemon>, name: &WtName) -> Result<(), FrameError>
where
    S: AsyncRead + AsyncWrite + Unpin,
{
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut buf = Vec::new();
    while rpc::read_frame(&mut reader, &mut buf).await? {
        let response = match serde_json::from_slice::<Request>(&buf) {
            Ok(request) => dispatch(daemon, name, request).await,
            Err(e) => Response::err(
                None,
                RpcError::new(RpcError::INVALID_REQUEST, format!("invalid request: {e}")),
            ),
        };
        rpc::write_frame(&mut writer, &response).await?;
    }
    Ok(())
}

fn params<M: Method>(value: Value) -> Result<M::Params, RpcError> {
    serde_json::from_value(value)
        .map_err(|e| RpcError::new(RpcError::INVALID_PARAMS, format!("invalid params: {e}")))
}

fn encode<T: serde::Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::new(RpcError::INTERNAL_ERROR, e.to_string()))
}

async fn dispatch(daemon: &Arc<Daemon>, name: &WtName, request: Request) -> Response {
    let id: Id = request.id;
    let p = request.params;
    let result = match request.method.as_str() {
        Context::NAME => context(daemon, name, None).await.and_then(encode),
        CommandFinishedNotify::NAME => match params::<CommandFinishedNotify>(p) {
            Ok(p) => command_finished(daemon, name, p).await.and_then(encode),
            Err(e) => Err(e),
        },
        Checkpoint::NAME => match params::<Checkpoint>(p) {
            Ok(p) => checkpoint(daemon, name, &p.reason, p.force)
                .await
                .and_then(encode),
            Err(e) => Err(e),
        },
        // From the trusted copy at the base commit (ADR 0008).
        VerifySpecGet::NAME => match daemon
            .db()
            .and_then(|db| db.get(name).map_err(RpcError::from))
        {
            Ok(rec) => daemon.verify_spec(&rec).await.and_then(encode),
            Err(e) => Err(e),
        },
        RequestApproval::NAME => match params::<RequestApproval>(p) {
            Ok(p) => daemon
                .agent_request_approval(name, p)
                .await
                .and_then(encode),
            Err(e) => Err(e),
        },
        Push::NAME => match params::<Push>(p) {
            Ok(p) => daemon.agent_push(name, p.reason).await.and_then(encode),
            Err(e) => Err(e),
        },
        PrCreate::NAME => match params::<PrCreate>(p) {
            Ok(p) => daemon.agent_pr_create(name, p).await.and_then(encode),
            Err(e) => Err(e),
        },
        VerifyReportSubmit::NAME => match params::<VerifyReportSubmit>(p) {
            Ok(p) => verify_report(daemon, name, &p.results)
                .await
                .and_then(encode),
            Err(e) => Err(e),
        },
        // Built-in MCP tools (ADR 0009).
        SystemState::NAME => daemon.agent_system_state(name).and_then(encode),
        SystemEventsGet::NAME => match params::<SystemEventsGet>(p) {
            Ok(p) => daemon.agent_system_events(name, &p).and_then(encode),
            Err(e) => Err(e),
        },
        Processes::NAME => daemon.agent_processes(name).await.and_then(encode),
        SnapshotCreate::NAME => match params::<SnapshotCreate>(p) {
            Ok(p) => daemon
                .agent_snapshot_create(name, p.reason)
                .await
                .and_then(encode),
            Err(e) => Err(e),
        },
        SnapshotList::NAME => daemon.agent_snapshot_list(name).and_then(encode),
        SnapshotRollback::NAME => match params::<SnapshotRollback>(p) {
            Ok(p) => daemon
                .agent_snapshot_rollback(name, p.snapshot)
                .await
                .and_then(encode),
            Err(e) => Err(e),
        },
        ChildCreate::NAME => match params::<ChildCreate>(p) {
            Ok(p) => daemon.agent_wt_create(name, p).await.and_then(encode),
            Err(e) => Err(e),
        },
        ChildStatus::NAME => match params::<ChildStatus>(p) {
            Ok(p) => daemon.agent_wt_status(name, p).await.and_then(encode),
            Err(e) => Err(e),
        },
        BuiltinCallLog::NAME => match params::<BuiltinCallLog>(p) {
            Ok(p) => daemon.agent_mcp_log(name, p).and_then(encode),
            Err(e) => Err(e),
        },
        // Virtual display (ADR 0010).
        neurox_core::agent_api::DisplayStarted::NAME => {
            match params::<neurox_core::agent_api::DisplayStarted>(p) {
                Ok(p) => daemon.agent_display_started(name, p).await.and_then(encode),
                Err(e) => Err(e),
            }
        }
        neurox_core::agent_api::GatewayTools::NAME => {
            daemon.gateway_tools(name).await.and_then(encode)
        }
        neurox_core::agent_api::GatewayCall::NAME => {
            match params::<neurox_core::agent_api::GatewayCall>(p) {
                Ok(p) => daemon.gateway_call(name, p).await.and_then(encode),
                Err(e) => Err(e),
            }
        }
        other => Err(RpcError::new(
            RpcError::METHOD_NOT_FOUND,
            format!("method not available to agents: {other}"),
        )),
    };
    match result {
        Ok(value) => Response::ok(id, value),
        Err(error) => Response::err(Some(id), error),
    }
}

async fn context(
    daemon: &Arc<Daemon>,
    name: &WtName,
    shell: Option<ShellInfo>,
) -> Result<neurox_core::agent_api::AgentContext, RpcError> {
    // A fresh look at the cgroup, so an OOM kill that just happened shows up.
    daemon.collector.scan_worktree(name, &name.unit()).await;
    daemon.collector.context(name, shell)
}

fn retry_limit(daemon: &Daemon) -> u32 {
    daemon
        .db()
        .and_then(|db| db.setting("wt.retry_limit").map_err(RpcError::from))
        .ok()
        .and_then(|e| e.value.parse().ok())
        .unwrap_or(5)
}

/// Counts a failure; at the limit, stops the worktree for a human.
async fn count_failure(daemon: &Arc<Daemon>, name: &WtName, signature: &str, what: &str) -> bool {
    let count = match daemon.retry.record_failure(name, signature, util::now()) {
        Ok(count) => count,
        Err(e) => {
            tracing::warn!(%name, error = %e.message, "recording failure");
            return false;
        }
    };
    let limit = retry_limit(daemon);
    if count < limit {
        return false;
    }
    let message =
        format!("the same failure happened {count} times in a row: {what}; stopped for a human");
    daemon.raise(name, "retry_limit", Severity::Error, &message);
    // Stopping kills the agent, including the hook waiting for this reply;
    // do it after the reply had a chance to go out.
    let daemon = Arc::clone(daemon);
    let name = name.clone();
    tokio::spawn(async move {
        tokio::time::sleep(std::time::Duration::from_millis(500)).await;
        if let Err(e) = daemon.stop_for(&name, WtStatus::Failed, &message).await {
            tracing::warn!(%name, error = %e.message, "stopping at retry limit");
        }
    });
    true
}

async fn command_finished(
    daemon: &Arc<Daemon>,
    name: &WtName,
    p: neurox_core::agent_api::CommandFinished,
) -> Result<CommandAck, RpcError> {
    if p.exit_code == 0 || IGNORED_EXIT_CODES.contains(&p.exit_code) {
        return Ok(CommandAck {
            context: None,
            retry_limit_reached: false,
        });
    }
    let command: String = p.command.chars().take(500).collect();
    if let Ok(mut db) = daemon.db() {
        let _ = db.add_event(
            name,
            util::now(),
            "command_failed",
            &format!("exit {}: {command}", p.exit_code),
        );
    }
    let shell = ShellInfo {
        cwd: p.cwd,
        last_cmd: command.clone(),
        exit_code: p.exit_code,
    };
    let ctx = context(daemon, name, Some(shell)).await?;
    let signature = crate::verify::command_signature(&command, p.exit_code);
    let retry_limit_reached = count_failure(daemon, name, &signature, &command).await;
    Ok(CommandAck {
        context: Some(ctx),
        retry_limit_reached,
    })
}

async fn checkpoint(
    daemon: &Arc<Daemon>,
    name: &WtName,
    reason: &str,
    force: bool,
) -> Result<CheckpointResult, RpcError> {
    let rec = daemon.db()?.get(name)?;
    let reason: String = reason.chars().take(200).collect();
    let opts = CreateOptions {
        auto: true,
        dedup: !force,
    };
    let dir = daemon.wt_dir(name);
    match daemon
        .snapshots
        .create(&daemon.git, &rec, &dir, &reason, opts)
        .await?
    {
        Some(snap) => Ok(CheckpointResult {
            snapshot: Some(snap.id),
            skipped_reason: None,
        }),
        None => Ok(CheckpointResult {
            snapshot: None,
            skipped_reason: Some(
                "no changes since the last checkpoint, or it is too recent".to_owned(),
            ),
        }),
    }
}

async fn verify_report(
    daemon: &Arc<Daemon>,
    name: &WtName,
    results: &[neurox_core::agent_api::VerifyResult],
) -> Result<VerifyOutcome, RpcError> {
    let failed = results.iter().find(|r| r.exit_code != 0);
    let (message, retry_limit_reached) = match failed {
        None => {
            daemon.retry.clear(name)?;
            ("verify passed".to_owned(), false)
        }
        Some(r) => {
            let signature = crate::verify::verify_signature(r);
            let what = format!("verify step {} exited {}", r.name, r.exit_code);
            let reached = count_failure(daemon, name, &signature, &what).await;
            (what, reached)
        }
    };
    daemon
        .db()?
        .add_event(name, util::now(), "verify", &message)?;
    Ok(VerifyOutcome {
        passed: failed.is_none(),
        retry_limit_reached,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::agent_api::{CommandFinished, VerifySpec};
    use neurox_core::api::{WtInfo, WtStatus};

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn daemon(dir: &std::path::Path) -> Result<Arc<Daemon>, Box<dyn std::error::Error>> {
        let cfg = crate::config::Config {
            state_dir: dir.join("state"),
            run_dir: dir.join("run"),
            proxy_dir: dir.join("proxy"),
            agent_dir: dir.join("agent"),
            ..Default::default()
        };
        let human = crate::util::HumanUser {
            name: "test".into(),
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            home: dir.to_path_buf(),
        };
        let db = crate::db::Db::open(&dir.join("agentd.db"))?;
        Ok(Arc::new(Daemon::new(cfg, db, human, "/bin/false".into())))
    }

    fn record(name: &WtName, src: &std::path::Path) -> crate::db::WtRecord {
        crate::db::WtRecord {
            info: WtInfo {
                name: name.clone(),
                agent: "shell".into(),
                status: WtStatus::Running,
                repo: src.to_path_buf(),
                branch: name.branch(),
                base: "base".into(),
                path: src.to_path_buf(),
                budget: None,
                created_at: 0,
                updated_at: 0,
                finished_at: None,
                exit_code: None,
                error: None,
            },
            gitdir: src.join(".git"),
            prompt: None,
            boot_id: None,
        }
    }

    #[tokio::test]
    async fn socket_identifies_the_worktree_and_restricts_methods() -> TestResult {
        let dir = tempfile::tempdir()?;
        let daemon = daemon(dir.path())?;
        let name = WtName::parse("a")?;
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src)?;
        daemon.db()?.insert(&record(&name, &src))?;
        start(&daemon, &name)?;
        let socket = daemon.cfg.wt_agent_dir("a").join(AGENT_SOCKET_NAME);
        assert_eq!(
            std::fs::metadata(&socket)?.permissions().mode() & 0o777,
            0o666
        );
        std::env::set_var("NEUROX_AGENT_SOCKET", &socket);

        // A successful command needs no context.
        let ack = crate::hook::call::<CommandFinishedNotify>(CommandFinished {
            command: "true".into(),
            exit_code: 0,
            cwd: "/".into(),
        })
        .await?;
        assert_eq!(ack.context, None);

        // The worktree's own [verify] (none here).
        let spec = crate::hook::call::<VerifySpecGet>(()).await?;
        assert_eq!(spec, VerifySpec::default());

        // Control-API methods do not exist on the agent socket.
        let err = crate::hook::call::<neurox_core::api::WtList>(())
            .await
            .err()
            .ok_or("expected an error")?;
        let rpc = err
            .downcast_ref::<RpcError>()
            .ok_or("expected an rpc error")?;
        assert_eq!(rpc.code, RpcError::METHOD_NOT_FOUND);

        // mcp_call approvals come only from the gateway (ADR 0009).
        let err = crate::hook::call::<RequestApproval>(neurox_core::agent_api::ApprovalRequest {
            kind: neurox_core::api::ApprovalKind::McpCall,
            summary: "fake.create_thing".into(),
            reason: "pretend".into(),
            details: None,
        })
        .await
        .err()
        .ok_or("expected an error")?;
        let rpc = err
            .downcast_ref::<RpcError>()
            .ok_or("expected an rpc error")?;
        assert_eq!(rpc.code, RpcError::INVALID_PARAMS);
        Ok(())
    }

    #[tokio::test]
    async fn display_reports_and_screen_states() -> TestResult {
        use neurox_core::agent_api::{DisplayInfo, DisplayStarted};
        use neurox_core::api::error_code;

        let dir = tempfile::tempdir()?;
        let daemon = daemon(dir.path())?;
        let name = WtName::parse("a")?;
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src)?;
        daemon.db()?.insert(&record(&name, &src))?;
        start(&daemon, &name)?;
        let socket = daemon.cfg.wt_agent_dir("a").join(AGENT_SOCKET_NAME);

        // No scope here: no process of the worktree has that pid.
        let err = call_at::<DisplayStarted>(&socket, DisplayInfo { pid: 7, display: 0 })
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(rpc_code(err.as_ref()), Some(RpcError::INVALID_PARAMS));
        let err = call_at::<DisplayStarted>(&socket, DisplayInfo { pid: 7, display: 3 })
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(rpc_code(err.as_ref()), Some(RpcError::INVALID_PARAMS));

        // No display yet.
        let err = daemon
            .screen_capture(&name)
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, error_code::INVALID_STATE);

        // A record whose process is gone is dropped.
        let rec = crate::screen::DisplayRecord {
            ns_pid: 7,
            host_pid: 4_000_000,
            display: 0,
        };
        daemon.displays.set(&name, rec)?;
        let err = daemon
            .screen_capture(&name)
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(err.code, error_code::INVALID_STATE);
        assert_eq!(daemon.displays.get(&name), None);

        // Stopping the worktree forgets the display.
        daemon.displays.set(&name, rec)?;
        daemon.stop_tasks(&name);
        assert_eq!(daemon.displays.get(&name), None);
        Ok(())
    }

    /// One request on an explicit socket (no process-wide env var).
    async fn call_at<M: Method>(
        socket: &std::path::Path,
        params: M::Params,
    ) -> Result<M::Result, Box<dyn std::error::Error>> {
        let stream = tokio::net::UnixStream::connect(socket).await?;
        let (reader, mut writer) = tokio::io::split(stream);
        let mut reader = BufReader::new(reader);
        let request = Request::new(Id::Num(1), M::NAME, serde_json::to_value(params)?);
        rpc::write_frame(&mut writer, &request).await?;
        let mut buf = Vec::new();
        rpc::read_frame(&mut reader, &mut buf).await?;
        let response: Response = serde_json::from_slice(&buf)?;
        if let Some(error) = response.error {
            return Err(error.into());
        }
        Ok(serde_json::from_value(
            response.result.unwrap_or(Value::Null),
        )?)
    }

    fn rpc_code(e: &(dyn std::error::Error + 'static)) -> Option<i32> {
        e.downcast_ref::<RpcError>().map(|r| r.code)
    }

    #[tokio::test]
    async fn builtin_tool_methods() -> TestResult {
        use neurox_core::agent_api::{
            AgentEventsParams, BuiltinCallReport, ChildCreateParams, ChildStatusParams,
            SnapshotRollbackParams,
        };
        use neurox_core::api::McpCallsParams;

        let dir = tempfile::tempdir()?;
        std::fs::create_dir_all(dir.path().join("state"))?;
        let daemon = daemon(dir.path())?;
        let name = WtName::parse("a")?;
        let src = dir.path().join("src");
        std::fs::create_dir_all(&src)?;
        let mut rec = record(&name, &src);
        rec.info.budget = Some("1usd".into());
        daemon.db()?.insert(&rec)?;
        let mut other = record(&WtName::parse("b")?, &src);
        other.info.branch = "neurox/b".into();
        daemon.db()?.insert(&other)?;
        start(&daemon, &name)?;
        let socket = daemon.cfg.wt_agent_dir("a").join(AGENT_SOCKET_NAME);

        daemon
            .collector
            .record(Some(&name), "oom_kill", Severity::Error, "OOM kill in a")?;
        daemon.collector.record(
            Some(&WtName::parse("b")?),
            "oom_kill",
            Severity::Error,
            "OOM kill in b",
        )?;

        let state = call_at::<SystemState>(&socket, ()).await?;
        let recent: Vec<_> = state.recent.iter().map(|e| e.message.as_str()).collect();
        assert_eq!(recent, ["OOM kill in a"]);

        let events = call_at::<SystemEventsGet>(&socket, AgentEventsParams::default()).await?;
        assert_eq!(events.len(), 1);
        let all = call_at::<SystemEventsGet>(
            &socket,
            AgentEventsParams {
                all: true,
                ..Default::default()
            },
        )
        .await?;
        assert_eq!(all.len(), 2);

        // No scope unit in the test: no processes.
        assert!(call_at::<Processes>(&socket, ()).await?.is_empty());
        assert!(call_at::<SnapshotList>(&socket, ()).await?.is_empty());
        let err = call_at::<SnapshotRollback>(&socket, SnapshotRollbackParams::default())
            .await
            .err()
            .ok_or("expected an error")?;
        assert_eq!(
            rpc_code(err.as_ref()),
            Some(neurox_core::api::error_code::NOT_FOUND)
        );

        // wt_status: self (and children), never siblings.
        let status = call_at::<ChildStatus>(&socket, ChildStatusParams::default()).await?;
        let names: Vec<_> = status.iter().map(|s| s.info.name.to_string()).collect();
        assert_eq!(names, ["a"]);
        let err = call_at::<ChildStatus>(
            &socket,
            ChildStatusParams {
                name: Some("nope".into()),
            },
        )
        .await
        .err()
        .ok_or("expected an error")?;
        assert_eq!(
            rpc_code(err.as_ref()),
            Some(neurox_core::api::error_code::NOT_FOUND)
        );

        // wt_create: over the parent's budget, or a nested name, is refused
        // before anything is created.
        let err = call_at::<ChildCreate>(
            &socket,
            ChildCreateParams {
                name: "c".into(),
                prompt: None,
                agent: None,
                budget: Some("2usd".into()),
            },
        )
        .await
        .err()
        .ok_or("expected an error")?;
        assert_eq!(rpc_code(err.as_ref()), Some(RpcError::INVALID_PARAMS));
        let err = call_at::<ChildCreate>(
            &socket,
            ChildCreateParams {
                name: "c/d".into(),
                prompt: None,
                agent: None,
                budget: None,
            },
        )
        .await
        .err()
        .ok_or("expected an error")?;
        assert_eq!(rpc_code(err.as_ref()), Some(RpcError::INVALID_PARAMS));

        // agent.mcp_log lands in the call log, attributed by socket.
        call_at::<BuiltinCallLog>(
            &socket,
            BuiltinCallReport {
                tool: "system_state".into(),
                arguments: Some(serde_json::json!({})),
                is_error: false,
                result: "{\"cpu_percent\":1}".into(),
                duration_ms: 4,
            },
        )
        .await?;
        call_at::<BuiltinCallLog>(
            &socket,
            BuiltinCallReport {
                tool: "snapshot_rollback".into(),
                arguments: None,
                is_error: true,
                result: "no snapshots".into(),
                duration_ms: 2,
            },
        )
        .await?;
        let calls = daemon.mcp_calls(&McpCallsParams::default())?;
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].tool, "snapshot_rollback");
        assert_eq!(calls[0].outcome, "error");
        assert_eq!(calls[0].error.as_deref(), Some("no snapshots"));
        assert_eq!(calls[0].arguments, "null");
        assert_eq!(calls[1].worktree, name);
        assert_eq!(calls[1].server, neurox_core::mcp::BUILTIN_SERVER);
        assert_eq!(calls[1].decision, neurox_core::api::Decision::Allow);
        assert_eq!(calls[1].duration_ms, Some(4));
        Ok(())
    }
}
