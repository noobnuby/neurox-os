//! `agentd hook <kind>`: the in-sandbox client of the agent socket
//! (ADR 0006). Hooks must never break the agent's work: apart from `verify`
//! and `context`, failures are swallowed and the exit code is 0.

use std::io::{BufRead, BufReader, Read, Write};
use std::path::PathBuf;
use std::process::{Command, Stdio};
use std::time::Duration;

use neurox_core::agent_api::{
    self, AgentContext, Checkpoint, CheckpointParams, CommandFinished, CommandFinishedNotify,
    Context, VerifyReport, VerifyReportSubmit, VerifyResult, VerifySpecGet,
};
use neurox_core::api::Method;
use neurox_core::rpc::{self, Id, Request, Response};
use serde_json::Value;
use tokio::io::BufReader as AsyncBufReader;
use tokio::net::UnixStream;

/// How long a hook may wait for agentd before giving up silently.
const TIMEOUT: Duration = Duration::from_secs(20);
/// Longer than agentd's own wait for a human (30 min).
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(31 * 60);
/// Output lines kept per verify step.
const TAIL_LINES: usize = 40;

#[derive(Debug, clap::Subcommand)]
pub enum HookCmd {
    /// Bash PROMPT_COMMAND: report the last command.
    Shell {
        #[arg(long, allow_hyphen_values = true)]
        exit_code: i32,
        #[arg(long)]
        cwd: String,
        #[arg(last = true)]
        command: Vec<String>,
    },
    /// Claude Code PreToolUse: checkpoint before changes.
    ClaudePreTool,
    /// Claude Code PostToolUse (Bash): add context after failures.
    ClaudePostTool,
    /// Run the `[verify]` commands and report them.
    Verify,
    /// Print the system context.
    Context,
    /// Ask a human for permission; exit 3 when denied (ADR 0007).
    RequestApproval {
        /// git_push, pr_create, merge, network, mcp_add, skill_change,
        /// system_change or budget_raise.
        #[arg(long)]
        kind: String,
        #[arg(long)]
        summary: String,
        #[arg(long)]
        reason: String,
    },
    /// Push this worktree's branch after approval; exit 3 when denied.
    Push {
        #[arg(long)]
        reason: String,
    },
    /// Push and open a pull request after approval; exit 3 when denied.
    Pr {
        #[arg(long)]
        title: String,
        #[arg(long)]
        body: String,
        #[arg(long)]
        draft: bool,
    },
}

/// Exit code for a failed request: 3 when a human denied it (spec §12).
fn exit_for(e: &anyhow::Error) -> i32 {
    match e
        .downcast_ref::<neurox_core::rpc::RpcError>()
        .map(|r| r.code)
    {
        Some(neurox_core::api::error_code::APPROVAL_DENIED) => 3,
        Some(neurox_core::api::error_code::BUDGET_EXCEEDED) => 4,
        _ => 1,
    }
}

fn report<T: serde::Serialize>(result: anyhow::Result<T>) -> i32 {
    match result {
        Ok(value) => {
            println!(
                "{}",
                serde_json::to_string_pretty(&value).unwrap_or_default()
            );
            0
        }
        Err(e) => {
            eprintln!("neurox: {e:#}");
            exit_for(&e)
        }
    }
}

pub(crate) fn socket_path() -> PathBuf {
    std::env::var_os("NEUROX_AGENT_SOCKET")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(agent_api::sandbox_socket_path()))
}

pub(crate) async fn call<M: Method>(params: M::Params) -> anyhow::Result<M::Result> {
    let work = async {
        let stream = UnixStream::connect(socket_path()).await?;
        let (reader, mut writer) = tokio::io::split(stream);
        let mut reader = AsyncBufReader::new(reader);
        let request = Request::new(Id::Num(1), M::NAME, serde_json::to_value(params)?);
        rpc::write_frame(&mut writer, &request).await?;
        let mut buf = Vec::new();
        if !rpc::read_frame(&mut reader, &mut buf).await? {
            anyhow::bail!("agentd closed the connection");
        }
        let response: Response = serde_json::from_slice(&buf)?;
        if let Some(error) = response.error {
            return Err(error.into());
        }
        Ok(serde_json::from_value(
            response.result.unwrap_or(Value::Null),
        )?)
    };
    // Requests that wait for a human may take as long as agentd lets them.
    let limit = match M::NAME {
        "agent.request_approval" | "agent.push" | "agent.pr_create" => APPROVAL_TIMEOUT,
        _ => TIMEOUT,
    };
    tokio::time::timeout(limit, work)
        .await
        .map_err(|_| anyhow::anyhow!("agentd did not answer within {limit:?}"))?
}

/// Runs a hook; returns the process exit code.
pub async fn run(cmd: HookCmd) -> i32 {
    match cmd {
        HookCmd::Shell {
            exit_code,
            cwd,
            command,
        } => {
            shell(exit_code, cwd, command.join(" ")).await;
            0
        }
        HookCmd::ClaudePreTool => {
            claude_pre_tool().await;
            0
        }
        HookCmd::ClaudePostTool => {
            claude_post_tool().await;
            0
        }
        HookCmd::Verify => verify().await,
        HookCmd::RequestApproval {
            kind,
            summary,
            reason,
        } => {
            let Some(kind) = neurox_core::api::ApprovalKind::parse(&kind) else {
                eprintln!("neurox: unknown approval kind {kind:?}");
                return 2;
            };
            let answer = call::<agent_api::RequestApproval>(agent_api::ApprovalRequest {
                kind,
                summary,
                reason,
                details: None,
            })
            .await;
            match answer {
                Ok(a) if a.status == neurox_core::api::ApprovalStatus::Approved => report(Ok(a)),
                Ok(a) => {
                    eprintln!("neurox: request #{} was {}", a.id, a.status);
                    3
                }
                Err(e) => report::<()>(Err(e)),
            }
        }
        HookCmd::Push { reason } => {
            report(call::<agent_api::Push>(agent_api::PushParams { reason }).await)
        }
        HookCmd::Pr { title, body, draft } => report(
            call::<agent_api::PrCreate>(agent_api::PrCreateParams { title, body, draft }).await,
        ),
        HookCmd::Context => match call::<Context>(()).await {
            Ok(ctx) => {
                println!("{}", serde_json::to_string_pretty(&ctx).unwrap_or_default());
                0
            }
            Err(e) => {
                eprintln!("neurox: {e:#}");
                1
            }
        },
    }
}

fn describe_failure(exit_code: i32, ctx: &AgentContext, retry_limit_reached: bool) -> String {
    let mut text = format!(
        "[neurox] command failed (exit {exit_code}). System context:\n{}",
        serde_json::to_string_pretty(ctx).unwrap_or_default()
    );
    if retry_limit_reached {
        text.push_str(
            "\n[neurox] The same failure repeated too often; this worktree is being stopped for a human.",
        );
    }
    text
}

async fn shell(exit_code: i32, cwd: String, command: String) {
    let params = CommandFinished {
        command,
        exit_code,
        cwd,
    };
    if let Ok(ack) = call::<CommandFinishedNotify>(params).await {
        if let Some(ctx) = ack.context {
            eprintln!(
                "{}",
                describe_failure(exit_code, &ctx, ack.retry_limit_reached)
            );
        }
    }
}

fn read_stdin_json() -> Option<Value> {
    let mut input = String::new();
    std::io::stdin()
        .take(4 * 1024 * 1024)
        .read_to_string(&mut input)
        .ok()?;
    serde_json::from_str(&input).ok()
}

/// Tools that change files (or may: Bash).
const CHANGING_TOOLS: &[&str] = &["Edit", "Write", "MultiEdit", "NotebookEdit", "Bash"];

async fn claude_pre_tool() {
    let Some(input) = read_stdin_json() else {
        return;
    };
    let tool = input["tool_name"].as_str().unwrap_or_default();
    if !CHANGING_TOOLS.contains(&tool) {
        return;
    }
    let params = CheckpointParams {
        reason: format!("before {tool}"),
        force: false,
    };
    let _ = call::<Checkpoint>(params).await;
}

/// The exit code reported for a Bash tool call, if the response has one.
pub fn tool_exit_code(response: &Value) -> Option<i32> {
    ["exit_code", "exitCode", "returnCode", "return_code", "code"]
        .iter()
        .find_map(|key| response.get(*key).and_then(Value::as_i64))
        .and_then(|code| i32::try_from(code).ok())
}

/// Claude Code PostToolUse output that adds text to the model's context.
pub fn additional_context(text: &str) -> Value {
    serde_json::json!({
        "hookSpecificOutput": {
            "hookEventName": "PostToolUse",
            "additionalContext": text,
        }
    })
}

async fn claude_post_tool() {
    let Some(input) = read_stdin_json() else {
        return;
    };
    if input["tool_name"].as_str() != Some("Bash") {
        return;
    }
    let command = input["tool_input"]["command"]
        .as_str()
        .unwrap_or_default()
        .to_owned();
    let response = &input["tool_response"];
    let text = match tool_exit_code(response) {
        Some(0) => return,
        Some(exit_code) => {
            let params = CommandFinished {
                command,
                exit_code,
                cwd: std::env::current_dir()
                    .map(|p| p.display().to_string())
                    .unwrap_or_default(),
            };
            match call::<CommandFinishedNotify>(params).await {
                Ok(ack) => match ack.context {
                    Some(ctx) => describe_failure(exit_code, &ctx, ack.retry_limit_reached),
                    None => return,
                },
                Err(_) => return,
            }
        }
        // No exit code in the response: only speak up about anomalies.
        None => match call::<Context>(()).await {
            Ok(ctx) if !ctx.events.is_empty() => format!(
                "[neurox] Recent system events:\n{}",
                serde_json::to_string_pretty(&ctx).unwrap_or_default()
            ),
            _ => return,
        },
    };
    println!("{}", additional_context(&text));
}

/// Runs one step with `sh -c`, streaming output and keeping its tail.
fn run_step(command: &str) -> (i32, String) {
    let child = Command::new("sh")
        .arg("-c")
        // Redirect first, so stderr of every part of the command is captured.
        .arg(format!("exec 2>&1\n{command}"))
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .spawn();
    let mut child = match child {
        Ok(child) => child,
        Err(e) => return (127, format!("cannot start sh: {e}")),
    };
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    if let Some(out) = child.stdout.take() {
        let mut stdout = std::io::stdout();
        for line in BufReader::new(out).lines().map_while(Result::ok) {
            let _ = writeln!(stdout, "{line}");
            tail.push_back(line);
            if tail.len() > TAIL_LINES {
                tail.pop_front();
            }
        }
    }
    let code = child.wait().map(crate::confine::exit_code).unwrap_or(1);
    (code, tail.into_iter().collect::<Vec<_>>().join("\n"))
}

async fn verify() -> i32 {
    let spec = match call::<VerifySpecGet>(()).await {
        Ok(spec) => spec,
        Err(e) => {
            eprintln!("neurox verify: {e:#}");
            return 1;
        }
    };
    if spec.steps.is_empty() {
        println!("[verify] no [verify] commands in project.toml; nothing to check");
    }
    let mut results = Vec::new();
    for step in &spec.steps {
        println!("[verify] {}: {}", step.name, step.command);
        // Blocking is fine: this process does nothing else meanwhile.
        let (exit_code, output_tail) = run_step(&step.command);
        println!(
            "[verify] {}: {}",
            step.name,
            if exit_code == 0 {
                "ok".to_owned()
            } else {
                format!("FAILED (exit {exit_code})")
            }
        );
        results.push(VerifyResult {
            name: step.name.clone(),
            command: step.command.clone(),
            exit_code,
            output_tail,
        });
        if exit_code != 0 {
            break; // later steps usually depend on earlier ones
        }
    }
    let passed = results.iter().all(|r| r.exit_code == 0);
    match call::<VerifyReportSubmit>(VerifyReport { results }).await {
        Ok(outcome) if outcome.retry_limit_reached => {
            println!("[verify] FAILED — the same failure repeated too often; stopping for a human");
        }
        Ok(_) => println!("[verify] {}", if passed { "passed" } else { "FAILED" }),
        Err(e) => eprintln!("neurox verify: reporting failed: {e:#}"),
    }
    i32::from(!passed)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn finds_exit_codes_in_tool_responses() {
        assert_eq!(
            tool_exit_code(&serde_json::json!({"exit_code": 2})),
            Some(2)
        );
        assert_eq!(
            tool_exit_code(&serde_json::json!({"exitCode": 137, "stdout": ""})),
            Some(137)
        );
        assert_eq!(tool_exit_code(&serde_json::json!({"stdout": "x"})), None);
    }

    #[test]
    fn post_tool_output_shape() {
        let out = additional_context("hello");
        assert_eq!(out["hookSpecificOutput"]["hookEventName"], "PostToolUse");
        assert_eq!(out["hookSpecificOutput"]["additionalContext"], "hello");
    }

    #[test]
    fn steps_report_exit_code_and_tail() {
        let (code, tail) = run_step("echo one; echo two >&2; exit 3");
        assert_eq!(code, 3);
        assert!(tail.contains("one") && tail.contains("two"), "{tail}");
    }
}
