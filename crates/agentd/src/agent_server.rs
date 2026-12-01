//! The restricted per-worktree agent socket (ADR 0006).
//!
//! Each live worktree gets `/run/neurox-agent/<id>/agent.sock`, mounted
//! read-only at `/run/neurox/agent` inside its sandbox. The worktree is
//! identified by the socket, never by the request, and only the
//! `neurox_core::agent_api` methods exist here.

use std::os::unix::fs::PermissionsExt;
use std::sync::Arc;

use neurox_core::agent_api::{
    Checkpoint, CheckpointResult, CommandAck, CommandFinishedNotify, Context, PrCreate, Push,
    RequestApproval, ShellInfo, VerifyOutcome, VerifyReportSubmit, VerifySpecGet,
    AGENT_SOCKET_NAME,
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
        Ok(())
    }
}
