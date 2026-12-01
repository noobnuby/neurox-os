//! `neurox mcp serve`: the built-in MCP server (docs/spec.md §9, ADR 0009).
//!
//! Runs inside the sandbox, started by the agent from its MCP config, and
//! speaks MCP over stdio: newline-delimited JSON-RPC 2.0. It is a thin
//! client of the **agent socket** (ADR 0006): every tool call becomes one
//! `agent.*` request, and agentd knows the worktree from the socket. The
//! control API is never reachable from here.
//!
//! Tools of the project's external MCP servers are listed as
//! `<server>__<tool>` and forwarded to agentd's gateway (`agent.mcp_call`),
//! which applies the policy, asks for approval and logs the call. Built-in
//! calls are logged by reporting them with `agent.mcp_log`.
//!
//! Requests are handled concurrently, so a call waiting for a human (an
//! approval) does not block `ping` or other tools. stdout carries only
//! protocol messages; diagnostics go to stderr.

use std::path::PathBuf;
use std::sync::Arc;
use std::time::{Duration, Instant};

use neurox_core::agent_api::{self, AgentEventsParams, BuiltinCallReport, GatewayTool};
use neurox_core::api::{ApprovalKind, Decision, Method};
use neurox_core::mcp::{
    self, CallToolParams, CallToolResult, Content, Implementation, InitializeResult,
    ListToolsResult, Tool,
};
use neurox_core::rpc::{self, FrameError, Id, RpcError};
use serde::de::DeserializeOwned;
use serde::Serialize;
use serde_json::{json, Value};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt, BufReader};
use tokio::net::UnixStream;
use tokio::sync::mpsc;

use crate::client::Client;
use crate::display::DisplayConfig;

mod gui;

/// Environment variable overriding the agent socket path (tests).
pub const SOCKET_ENV: &str = "NEUROX_AGENT_SOCKET";

/// How long an ordinary agentd request may take.
const TIMEOUT: Duration = Duration::from_secs(60);
/// Creating a child worktree may build its dependency profile.
const CREATE_TIMEOUT: Duration = Duration::from_secs(15 * 60);
/// Longer than agentd's own wait for a human (30 min).
const APPROVAL_TIMEOUT: Duration = Duration::from_secs(31 * 60);
/// After stdin closes, how long answers still in flight may take.
const DRAIN: Duration = Duration::from_secs(5);
/// Longest result text reported to the call log (agentd shortens further).
const LOG_RESULT_LEN: usize = 2000;
/// Tool names agents accept: `^[a-zA-Z0-9_-]{1,64}$`.
const MAX_TOOL_NAME: usize = 64;

const INSTRUCTIONS: &str = "Neurox OS tools for this worktree. Check system_state first when \
a command fails unexpectedly (OOM kills, full disks and pressure show up there). Take a \
snapshot_create before risky changes and use snapshot_rollback to undo them. Split work with \
wt_create. Anything with an outside effect needs request_approval. Tools named \
<server>__<tool> belong to the project's external MCP servers. For web UIs use browser_open, \
browser_snapshot and browser_act (an accessibility tree with refs, no pixels); screen_capture \
is the last resort.";

/// The agent socket, one connection per request (like `agentd hook`).
#[derive(Debug, Clone)]
pub struct AgentLink {
    socket: PathBuf,
}

/// Why an agentd request failed.
#[derive(Debug)]
enum CallError {
    /// agentd answered with an error.
    Rpc(RpcError),
    /// agentd could not be reached or answered garbage.
    Transport(String),
}

impl std::fmt::Display for CallError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            CallError::Rpc(e) => f.write_str(&e.message),
            CallError::Transport(e) => write!(f, "agentd is not reachable: {e}"),
        }
    }
}

impl AgentLink {
    pub fn new(socket: PathBuf) -> Self {
        Self { socket }
    }

    /// `NEUROX_AGENT_SOCKET`, else the sandbox path.
    pub fn from_env() -> Self {
        Self::new(
            std::env::var_os(SOCKET_ENV)
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from(agent_api::sandbox_socket_path())),
        )
    }

    async fn call<M: Method>(&self, params: M::Params) -> Result<M::Result, CallError> {
        let limit = match M::NAME {
            agent_api::RequestApproval::NAME | agent_api::GatewayCall::NAME => APPROVAL_TIMEOUT,
            agent_api::ChildCreate::NAME => CREATE_TIMEOUT,
            _ => TIMEOUT,
        };
        let work = async {
            let stream = UnixStream::connect(&self.socket)
                .await
                .map_err(|e| CallError::Transport(format!("{}: {e}", self.socket.display())))?;
            let mut client = Client::new(stream);
            client
                .call::<M>(params)
                .await
                .map_err(|e| match e.downcast::<RpcError>() {
                    Ok(rpc) => CallError::Rpc(rpc),
                    Err(e) => CallError::Transport(format!("{e:#}")),
                })
        };
        tokio::time::timeout(limit, work)
            .await
            .map_err(|_| CallError::Transport(format!("no answer within {limit:?}")))?
    }
}

// ------------------------------------------------------------------ tools

/// One built-in tool.
struct Builtin {
    name: &'static str,
    description: &'static str,
    schema: fn() -> Value,
}

fn no_args() -> Value {
    json!({"type": "object", "properties": {}, "additionalProperties": false})
}

const BUILTINS: &[Builtin] = &[
    Builtin {
        name: "system_state",
        description: "Current state of the machine this worktree runs on: CPU %, memory, disk \
usage per mount, GPUs (memory, utilization), pressure (PSI) and the warnings and errors of the \
last 10 minutes that concern this worktree or the whole system (OOM kills, full disks, kernel \
and hardware errors, budget warnings). Call this first when a command fails in a way the error \
message does not explain (exit 137, 'Killed', I/O errors, slowness).",
        schema: no_args,
    },
    Builtin {
        name: "system_events",
        description: "Events over a period, oldest first: OOM kills, disk, pressure, kernel, \
hardware, budget and retry-limit events. By default only this worktree's events and \
system-wide ones of the last hour.",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "since": {
                        "type": ["integer", "string"],
                        "description": "Start: Unix seconds, or a duration ago such as \"30m\", \"2h\", \"1d\". Default: 1 hour ago."
                    },
                    "limit": {
                        "type": "integer", "minimum": 1, "maximum": 1000,
                        "description": "Most events to return (the newest). Default 200."
                    },
                    "all": {
                        "type": "boolean",
                        "description": "Also include events of other worktrees. Default false."
                    }
                },
                "additionalProperties": false
            })
        },
    },
    Builtin {
        name: "processes",
        description: "Processes of this worktree (its sandbox), with pid and parent pid as seen \
inside the sandbox, state (R running, S sleeping, D disk wait, Z zombie), command line, \
resident memory in bytes and CPU seconds used. Use it to find runaway or leftover processes \
(servers still holding a port, stuck builds).",
        schema: no_args,
    },
    Builtin {
        name: "snapshot_create",
        description: "Take a checkpoint of this worktree now: every file of the checkout \
including untracked and ignored ones (build outputs), plus git HEAD and index. Do this before \
a risky change; snapshot_rollback returns to it.",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "reason": {
                        "type": "string", "maxLength": 200,
                        "description": "Why, e.g. \"before upgrading tokio\"."
                    }
                },
                "additionalProperties": false
            })
        },
    },
    Builtin {
        name: "snapshot_list",
        description: "Snapshots of this worktree, oldest first: id, time, reason, git HEAD, \
whether it was automatic. Use an id with snapshot_rollback.",
        schema: no_args,
    },
    Builtin {
        name: "snapshot_rollback",
        description: "Restore the checkout to a snapshot: files, build outputs, git HEAD and \
index become exactly what they were. Changes made since are lost from the checkout, but the \
current state is checkpointed first, so a rollback can itself be undone. Your home directory \
(session, settings) is not touched. Processes keep running; restart servers or watchers that \
read changed files.",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "snapshot": {
                        "type": "string",
                        "description": "Snapshot id from snapshot_list. Default: the latest."
                    }
                },
                "additionalProperties": false
            })
        },
    },
    Builtin {
        name: "wt_create",
        description: "Start a child worktree <this worktree>/<name> with its own agent, to split \
work (e.g. one child writes tests while you fix the code). It starts from this worktree's \
branch at its last commit (commit first if the child needs your current changes), in its own \
sandbox, with the same network policy, and a budget within what is left of yours. Check on it \
with wt_status.",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string", "pattern": "^[a-z0-9]([a-z0-9-]*[a-z0-9])?$",
                        "description": "Last name segment of the child: lowercase letters, digits and '-'."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "The child's task, written so it can be done without asking you."
                    },
                    "agent": {
                        "type": "string",
                        "description": "Agent adapter, e.g. \"claude\" or \"codex\". Default: the same as yours."
                    },
                    "budget": {
                        "type": "string",
                        "description": "Cost limit in USD such as \"2usd\". Default: what is left of your budget. Cannot exceed it."
                    }
                },
                "required": ["name"],
                "additionalProperties": false
            })
        },
    },
    Builtin {
        name: "wt_status",
        description: "Status of this worktree and its children: agent, status (running, done, \
failed, paused, waiting_approval, budget_exceeded...), changed lines, cost, budget and files \
also changed by other worktrees.",
        schema: || {
            json!({
                "type": "object",
                "properties": {
                    "name": {
                        "type": "string",
                        "description": "One child's last name segment. Default: this worktree and all children."
                    }
                },
                "additionalProperties": false
            })
        },
    },
    Builtin {
        name: "request_approval",
        description: "Ask the human for permission before anything with an outside effect or \
that changes how agents behave, and wait for the answer (up to 30 minutes). Returns the \
request id and its status: approved, denied or expired, with the human's note. Only proceed \
when approved. Pushing and opening pull requests have their own commands that ask by \
themselves.",
        schema: || {
            let kinds: Vec<&str> = requestable_kinds().map(ApprovalKind::as_str).collect();
            json!({
                "type": "object",
                "properties": {
                    "kind": {
                        "type": "string", "enum": kinds,
                        "description": "network: reach a host the policy does not allow; mcp_add: add an external MCP server; skill_change: add or change a skill; system_change: change something outside this worktree; budget_raise: more budget; git_push, pr_create, merge: publishing changes."
                    },
                    "summary": {
                        "type": "string",
                        "description": "What will happen, in one line, e.g. \"connect to api.stripe.com\"."
                    },
                    "reason": {
                        "type": "string",
                        "description": "Why it is needed for the task."
                    },
                    "details": {
                        "type": "string",
                        "description": "Optional longer details the human can review (a diff, a config)."
                    }
                },
                "required": ["kind", "summary", "reason"],
                "additionalProperties": false
            })
        },
    },
    Builtin {
        name: "browser_open",
        description: gui::OPEN,
        schema: gui::open_schema,
    },
    Builtin {
        name: "browser_snapshot",
        description: gui::SNAPSHOT,
        schema: gui::snapshot_schema,
    },
    Builtin {
        name: "browser_act",
        description: gui::ACT,
        schema: gui::act_schema,
    },
    Builtin {
        name: "browser_tabs",
        description: gui::TABS,
        schema: no_args,
    },
    Builtin {
        name: "screen_capture",
        description: gui::SCREEN,
        schema: no_args,
    },
];

/// Kinds an agent may ask for directly. `mcp_call` approvals are created by
/// the gateway for one specific call, never by request.
fn requestable_kinds() -> impl Iterator<Item = ApprovalKind> {
    ApprovalKind::ALL
        .into_iter()
        .filter(|k| *k != ApprovalKind::McpCall)
}

fn builtin_tools() -> Vec<Tool> {
    BUILTINS
        .iter()
        .map(|b| Tool {
            name: b.name.to_owned(),
            description: Some(b.description.to_owned()),
            input_schema: (b.schema)(),
            output_schema: None,
        })
        // Desktop apps over AT-SPI (ADR 0010).
        .chain(crate::atspi::tools())
        .collect()
}

fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'_' || b == b'-')
}

/// External tools as agents see them; denied tools are not listed.
fn gateway_listing(tools: Vec<GatewayTool>) -> Vec<Tool> {
    tools
        .into_iter()
        .filter(|t| t.decision != Decision::Deny)
        .filter_map(|t| {
            let name = format!("{}{}{}", t.server, mcp::TOOL_SEPARATOR, t.tool.name);
            if !valid_tool_name(&name) {
                eprintln!("neurox mcp: skipping external tool with an unusable name: {name:?}");
                return None;
            }
            let mut description = t.tool.description.unwrap_or_default();
            if !description.is_empty() {
                description.push(' ');
            }
            description.push_str(&format!("(MCP server {}", t.server));
            if t.decision == Decision::Ask {
                description.push_str("; needs human approval, the call waits for it");
            }
            description.push(')');
            Some(Tool {
                name,
                description: Some(description),
                input_schema: t.tool.input_schema,
                output_schema: t.tool.output_schema,
            })
        })
        .collect()
}

// --------------------------------------------------------------- the server

/// What a message asks for.
enum Incoming {
    Request {
        id: Id,
        method: String,
        params: Value,
    },
    Notification,
    /// A response to a request of ours (we send none) or garbage to drop.
    Ignored,
    Invalid(Option<Id>, RpcError),
}

fn classify(frame: &[u8]) -> Incoming {
    let value: Value = match serde_json::from_slice(frame) {
        Ok(v) => v,
        Err(e) => {
            return Incoming::Invalid(
                None,
                RpcError::new(RpcError::PARSE_ERROR, format!("parse error: {e}")),
            )
        }
    };
    let Value::Object(map) = value else {
        return Incoming::Invalid(
            None,
            RpcError::new(RpcError::INVALID_REQUEST, "expected one JSON-RPC object"),
        );
    };
    let id = map
        .get("id")
        .and_then(|id| serde_json::from_value::<Id>(id.clone()).ok());
    let Some(method) = map.get("method") else {
        return Incoming::Ignored;
    };
    let Some(method) = method.as_str() else {
        return match id {
            Some(id) => Incoming::Invalid(
                Some(id),
                RpcError::new(RpcError::INVALID_REQUEST, "method must be a string"),
            ),
            None => Incoming::Ignored,
        };
    };
    let Some(id) = id else {
        // Notifications (`notifications/initialized`, `.../cancelled`)
        // never get an answer.
        return Incoming::Notification;
    };
    if map.get("jsonrpc").and_then(Value::as_str) != Some(rpc::JSONRPC_VERSION) {
        return Incoming::Invalid(
            Some(id),
            RpcError::new(RpcError::INVALID_REQUEST, "jsonrpc must be \"2.0\""),
        );
    }
    Incoming::Request {
        id,
        method: method.to_owned(),
        params: map.get("params").cloned().unwrap_or(Value::Null),
    }
}

fn reply(id: Id, result: Result<Value, RpcError>) -> rpc::Response {
    match result {
        Ok(value) => rpc::Response::ok(id, value),
        Err(e) => rpc::Response::err(Some(id), e),
    }
}

fn encode<T: Serialize>(value: T) -> Result<Value, RpcError> {
    serde_json::to_value(value).map_err(|e| RpcError::new(RpcError::INTERNAL_ERROR, e.to_string()))
}

fn initialize(params: &Value) -> Result<Value, RpcError> {
    let requested = params.get("protocolVersion").and_then(Value::as_str);
    encode(InitializeResult {
        protocol_version: mcp::negotiate_version(requested).to_owned(),
        capabilities: json!({"tools": {"listChanged": false}}),
        server_info: Implementation {
            name: mcp::BUILTIN_SERVER.to_owned(),
            version: neurox_core::VERSION.to_owned(),
        },
        instructions: Some(INSTRUCTIONS.to_owned()),
    })
}

async fn list_tools(link: &AgentLink) -> Result<Value, RpcError> {
    let mut tools = builtin_tools();
    match link.call::<agent_api::GatewayTools>(()).await {
        Ok(external) => tools.extend(gateway_listing(external)),
        Err(CallError::Rpc(e)) if e.code == RpcError::METHOD_NOT_FOUND => {}
        Err(e) => eprintln!("neurox mcp: external tools unavailable: {e}"),
    }
    encode(ListToolsResult {
        tools,
        next_cursor: None,
    })
}

/// Arguments decoded into a request's params; a mistake is the agent's to
/// fix, so it is a tool error.
fn args<T: DeserializeOwned>(arguments: &Value) -> Result<T, CallToolResult> {
    serde_json::from_value(arguments.clone())
        .map_err(|e| CallToolResult::error(format!("invalid arguments: {e}")))
}

fn outcome<T: Serialize>(result: Result<T, CallError>) -> CallToolResult {
    match result {
        Ok(value) => match serde_json::to_value(value) {
            Ok(value) => CallToolResult::structured(value),
            Err(e) => CallToolResult::error(format!("encoding the result: {e}")),
        },
        Err(e) => CallToolResult::error(e.to_string()),
    }
}

/// `since` as Unix seconds or a duration ago.
fn since_arg(value: Option<&Value>) -> Result<Option<i64>, CallToolResult> {
    match value {
        None | Some(Value::Null) => Ok(None),
        Some(Value::Number(n)) => n
            .as_i64()
            .map(Some)
            .ok_or_else(|| CallToolResult::error("since must be a whole number of seconds")),
        Some(Value::String(s)) => crate::cmd_usage::parse_time(s)
            .map(Some)
            .map_err(|e| CallToolResult::error(format!("since: {e:#}"))),
        Some(_) => Err(CallToolResult::error(
            "since must be Unix seconds or a duration such as \"30m\"",
        )),
    }
}

/// What request handlers share.
struct Ctx {
    link: AgentLink,
    gui: tokio::sync::Mutex<gui::Gui>,
}

/// Runs a built-in tool; `None` if `name` is not one.
async fn call_builtin(ctx: &Ctx, name: &str, a: &Value) -> Option<CallToolResult> {
    use agent_api as api;
    if gui::TOOLS.contains(&name) {
        return Some(ctx.gui.lock().await.call(&ctx.link, name, a).await);
    }
    let link = &ctx.link;
    let result = async {
        Ok::<_, CallToolResult>(match name {
            "system_state" => outcome(link.call::<api::SystemState>(()).await),
            "system_events" => {
                let p = AgentEventsParams {
                    since: since_arg(a.get("since"))?,
                    limit: args(a.get("limit").unwrap_or(&Value::Null))?,
                    all: args::<Option<bool>>(a.get("all").unwrap_or(&Value::Null))?
                        .unwrap_or(false),
                };
                outcome(link.call::<api::SystemEventsGet>(p).await)
            }
            "processes" => outcome(link.call::<api::Processes>(()).await),
            "snapshot_create" => outcome(link.call::<api::SnapshotCreate>(args(a)?).await),
            "snapshot_list" => outcome(link.call::<api::SnapshotList>(()).await),
            "snapshot_rollback" => outcome(link.call::<api::SnapshotRollback>(args(a)?).await),
            "wt_create" => outcome(link.call::<api::ChildCreate>(args(a)?).await),
            "wt_status" => outcome(link.call::<api::ChildStatus>(args(a)?).await),
            "request_approval" => {
                let req: api::ApprovalRequest = args(a)?;
                if req.kind == ApprovalKind::McpCall {
                    return Err(CallToolResult::error(
                        "mcp_call approvals are requested by calling the external tool itself",
                    ));
                }
                outcome(link.call::<api::RequestApproval>(req).await)
            }
            other => CallToolResult::error(format!("unknown tool: {other}")),
        })
    };
    if !BUILTINS.iter().any(|b| b.name == name) {
        return None;
    }
    Some(result.await.unwrap_or_else(|e| e))
}

/// Text of a result for the call log.
fn result_text(result: &CallToolResult) -> String {
    let text = result
        .content
        .iter()
        .map(|c| match c {
            Content::Text { text, .. } => text.clone(),
            // Not the pixels: a description.
            Content::Other(v) if v["type"] == "image" => format!(
                "[image {}, {} bytes base64]",
                v["mimeType"].as_str().unwrap_or("?"),
                v["data"].as_str().map(str::len).unwrap_or(0)
            ),
            Content::Other(v) => v.to_string(),
        })
        .collect::<Vec<_>>()
        .join("\n");
    text.chars().take(LOG_RESULT_LEN).collect()
}

/// Reports a built-in call to the log; best effort.
async fn log_builtin(
    link: &AgentLink,
    tool: &str,
    arguments: Option<Value>,
    result: &CallToolResult,
    elapsed: Duration,
) {
    let report = BuiltinCallReport {
        tool: tool.to_owned(),
        arguments,
        is_error: result.is_error,
        result: result_text(result),
        duration_ms: i64::try_from(elapsed.as_millis()).unwrap_or(i64::MAX),
    };
    if let Err(e) = link.call::<agent_api::BuiltinCallLog>(report).await {
        eprintln!("neurox mcp: recording the {tool} call failed: {e}");
    }
}

async fn call_tool(ctx: &Ctx, params: Value) -> Result<Value, RpcError> {
    let link = &ctx.link;
    let p: CallToolParams = serde_json::from_value(params)
        .map_err(|e| RpcError::new(RpcError::INVALID_PARAMS, format!("invalid params: {e}")))?;
    let arguments = p.arguments.clone().unwrap_or_else(|| json!({}));
    if !arguments.is_object() {
        return encode(CallToolResult::error("arguments must be a JSON object"));
    }
    let started = Instant::now();
    let builtin = match crate::atspi::call(&p.name, &arguments).await {
        Some(result) => Some(result),
        None => call_builtin(ctx, &p.name, &arguments).await,
    };
    if let Some(result) = builtin {
        log_builtin(link, &p.name, p.arguments, &result, started.elapsed()).await;
        return encode(result);
    }
    let Some((server, tool)) = mcp::split_tool_name(&p.name) else {
        return Err(RpcError::new(
            RpcError::INVALID_PARAMS,
            format!("unknown tool: {}", p.name),
        ));
    };
    // The gateway applies the policy and records the call itself.
    let result = link
        .call::<agent_api::GatewayCall>(agent_api::GatewayCallParams {
            server: server.to_owned(),
            tool: tool.to_owned(),
            arguments: p.arguments,
        })
        .await
        .unwrap_or_else(|e| CallToolResult::error(e.to_string()));
    encode(result)
}

async fn handle(ctx: &Ctx, method: &str, params: Value) -> Result<Value, RpcError> {
    match method {
        "initialize" => initialize(&params),
        "ping" => Ok(json!({})),
        "tools/list" => list_tools(&ctx.link).await,
        "tools/call" => call_tool(ctx, params).await,
        other => Err(RpcError::new(
            RpcError::METHOD_NOT_FOUND,
            format!("method not found: {other}"),
        )),
    }
}

async fn write_loop<W>(mut output: W, mut rx: mpsc::UnboundedReceiver<rpc::Response>)
where
    W: AsyncWrite + Unpin,
{
    while let Some(response) = rx.recv().await {
        let frame = match rpc::encode_frame(&response) {
            Ok(frame) => frame,
            Err(FrameError::TooLarge) => {
                let error = RpcError::new(RpcError::INTERNAL_ERROR, "result too large");
                match response
                    .id
                    .clone()
                    .map(|id| rpc::encode_frame(&rpc::Response::err(Some(id), error)))
                {
                    Some(Ok(frame)) => frame,
                    _ => continue,
                }
            }
            Err(e) => {
                eprintln!("neurox mcp: encoding a response: {e}");
                continue;
            }
        };
        if output.write_all(&frame).await.is_err() || output.flush().await.is_err() {
            return;
        }
    }
}

/// Serves MCP on `input`/`output` until `input` closes; GUI tools use the
/// display described by `display`.
pub async fn serve<R, W>(
    input: R,
    output: W,
    link: AgentLink,
    display: DisplayConfig,
) -> anyhow::Result<()>
where
    R: AsyncRead + Unpin,
    W: AsyncWrite + Unpin + Send + 'static,
{
    let ctx = Arc::new(Ctx {
        link,
        gui: tokio::sync::Mutex::new(gui::Gui::new(display)),
    });
    let (tx, rx) = mpsc::unbounded_channel();
    let writer = tokio::spawn(write_loop(output, rx));
    let mut reader = BufReader::new(input);
    let mut buf = Vec::new();
    loop {
        match rpc::read_frame(&mut reader, &mut buf).await {
            Ok(false) => break,
            Ok(true) => {}
            Err(FrameError::TooLarge) => {
                let error = RpcError::new(RpcError::INVALID_REQUEST, "message too large");
                let _ = tx.send(rpc::Response::err(None, error));
                // The stream can no longer be split into messages.
                break;
            }
            Err(e) => return Err(e.into()),
        }
        if buf.iter().all(u8::is_ascii_whitespace) {
            continue;
        }
        match classify(&buf) {
            Incoming::Request { id, method, params } => {
                let tx = tx.clone();
                let ctx = Arc::clone(&ctx);
                tokio::spawn(async move {
                    let result = handle(&ctx, &method, params).await;
                    let _ = tx.send(reply(id, result));
                });
            }
            Incoming::Notification | Incoming::Ignored => {}
            Incoming::Invalid(id, error) => {
                let _ = tx.send(rpc::Response::err(id, error));
            }
        }
    }
    drop(tx);
    // The client is gone; give answers in flight a moment, not 30 minutes.
    let _ = tokio::time::timeout(DRAIN, writer).await;
    Ok(())
}

/// `neurox mcp serve` on stdin/stdout.
pub async fn run() -> anyhow::Result<()> {
    serve(
        tokio::io::stdin(),
        tokio::io::stdout(),
        AgentLink::from_env(),
        DisplayConfig::from_env(),
    )
    .await
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;
    use tokio::io::{AsyncBufReadExt, DuplexStream, Lines};
    use tokio::net::UnixListener;

    type TestResult = Result<(), Box<dyn std::error::Error>>;
    type Calls = Arc<Mutex<Vec<(String, Value)>>>;
    type Responder = fn(&str, &Value) -> Result<Value, RpcError>;

    /// A fake agentd on a Unix socket: records requests, answers with
    /// `respond`.
    struct FakeAgentd {
        _dir: tempfile::TempDir,
        socket: PathBuf,
        calls: Calls,
    }

    impl FakeAgentd {
        fn start(respond: Responder) -> Result<Self, Box<dyn std::error::Error>> {
            let dir = tempfile::tempdir()?;
            let socket = dir.path().join("agent.sock");
            let listener = UnixListener::bind(&socket)?;
            let calls: Calls = Arc::default();
            let recorded = Arc::clone(&calls);
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let recorded = Arc::clone(&recorded);
                    tokio::spawn(async move {
                        let (reader, mut writer) = tokio::io::split(stream);
                        let mut reader = BufReader::new(reader);
                        let mut buf = Vec::new();
                        while let Ok(true) = rpc::read_frame(&mut reader, &mut buf).await {
                            let Ok(req) = serde_json::from_slice::<rpc::Request>(&buf) else {
                                return;
                            };
                            if let Ok(mut c) = recorded.lock() {
                                c.push((req.method.clone(), req.params.clone()));
                            }
                            let response = reply(req.id, respond(&req.method, &req.params));
                            if rpc::write_frame(&mut writer, &response).await.is_err() {
                                return;
                            }
                        }
                    });
                }
            });
            Ok(Self {
                _dir: dir,
                socket,
                calls,
            })
        }

        fn methods(&self) -> Vec<String> {
            self.calls
                .lock()
                .map(|c| c.iter().map(|(m, _)| m.clone()).collect())
                .unwrap_or_default()
        }

        fn params_of(&self, method: &str) -> Option<Value> {
            self.calls
                .lock()
                .ok()?
                .iter()
                .find(|(m, _)| m == method)
                .map(|(_, p)| p.clone())
        }

        /// Waits for a request that is sent after the reply (the log).
        async fn wait_for(&self, method: &str) -> Option<Value> {
            for _ in 0..100 {
                if let Some(p) = self.params_of(method) {
                    return Some(p);
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
            None
        }
    }

    /// An MCP client session over in-memory streams.
    struct Session {
        input: DuplexStream,
        output: Lines<BufReader<DuplexStream>>,
    }

    impl Session {
        fn start(fake: &FakeAgentd) -> Self {
            let (input, server_in) = tokio::io::duplex(1 << 20);
            let (server_out, output) = tokio::io::duplex(1 << 20);
            let link = AgentLink::new(fake.socket.clone());
            // No programs: GUI tools fail cleanly.
            let display = DisplayConfig {
                home: fake._dir.path().join("home"),
                x11_dir: fake._dir.path().join("x11"),
                path: Vec::new(),
            };
            tokio::spawn(async move {
                if let Err(e) = serve(server_in, server_out, link, display).await {
                    eprintln!("serve: {e:#}");
                }
            });
            Self {
                input,
                output: BufReader::new(output).lines(),
            }
        }

        async fn send(&mut self, message: Value) -> TestResult {
            self.input.write_all(message.to_string().as_bytes()).await?;
            self.input.write_all(b"\n").await?;
            Ok(())
        }

        async fn send_raw(&mut self, line: &str) -> TestResult {
            self.input.write_all(line.as_bytes()).await?;
            self.input.write_all(b"\n").await?;
            Ok(())
        }

        async fn recv(&mut self) -> Result<Value, Box<dyn std::error::Error>> {
            let line = tokio::time::timeout(Duration::from_secs(10), self.output.next_line())
                .await??
                .ok_or("server closed stdout")?;
            Ok(serde_json::from_str(&line)?)
        }

        async fn request(
            &mut self,
            id: i64,
            method: &str,
            params: Value,
        ) -> Result<Value, Box<dyn std::error::Error>> {
            self.send(json!({"jsonrpc": "2.0", "id": id, "method": method, "params": params}))
                .await?;
            let response = self.recv().await?;
            assert_eq!(response["id"], id, "{response}");
            Ok(response)
        }

        async fn call(
            &mut self,
            id: i64,
            name: &str,
            arguments: Value,
        ) -> Result<Value, Box<dyn std::error::Error>> {
            let r = self
                .request(
                    id,
                    "tools/call",
                    json!({"name": name, "arguments": arguments}),
                )
                .await?;
            Ok(r["result"].clone())
        }
    }

    fn system_status() -> Value {
        json!({
            "cpu_percent": 12.0, "memory_used_bytes": 1, "memory_total_bytes": 2,
            "disks": [], "gpus": [], "pressure": {"cpu": 0.0, "memory": 0.0, "io": 0.0},
            "recent": []
        })
    }

    fn agentd(method: &str, params: &Value) -> Result<Value, RpcError> {
        match method {
            "agent.system_state" => Ok(system_status()),
            "agent.system_events" | "agent.processes" => Ok(json!([])),
            "agent.snapshot_rollback" => Err(RpcError::new(1001, "no snapshots of a")),
            "agent.mcp_log" => Ok(Value::Null),
            "agent.mcp_tools" => Ok(json!([
                {"server": "github", "decision": "allow",
                 "tool": {"name": "create_pr", "description": "Open a PR.", "inputSchema": {"type": "object"}}},
                {"server": "github", "decision": "ask",
                 "tool": {"name": "merge", "inputSchema": {"type": "object"}}},
                {"server": "github", "decision": "deny",
                 "tool": {"name": "delete_repo", "inputSchema": {"type": "object"}}},
                {"server": "bad.server", "decision": "allow",
                 "tool": {"name": "x", "inputSchema": {"type": "object"}}}
            ])),
            "agent.mcp_call" => Ok(json!({
                "content": [{"type": "text", "text": format!("called {}", params["tool"])}]
            })),
            other => Err(RpcError::new(RpcError::METHOD_NOT_FOUND, other)),
        }
    }

    fn old_agentd(method: &str, _: &Value) -> Result<Value, RpcError> {
        match method {
            "agent.mcp_log" => Ok(Value::Null),
            other => Err(RpcError::new(RpcError::METHOD_NOT_FOUND, other)),
        }
    }

    #[tokio::test]
    async fn initialize_negotiates_the_version() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        let r = s
            .request(
                1,
                "initialize",
                json!({"protocolVersion": "2025-03-26", "capabilities": {},
                       "clientInfo": {"name": "test", "version": "1"}}),
            )
            .await?;
        assert_eq!(r["result"]["protocolVersion"], "2025-03-26");
        assert_eq!(r["result"]["serverInfo"]["name"], "neurox");
        assert_eq!(r["result"]["capabilities"]["tools"]["listChanged"], false);
        let r = s
            .request(2, "initialize", json!({"protocolVersion": "1999-01-01"}))
            .await?;
        assert_eq!(r["result"]["protocolVersion"], mcp::PROTOCOL_VERSIONS[0]);
        Ok(())
    }

    #[tokio::test]
    async fn notifications_get_no_reply_and_errors_are_protocol_errors() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        s.send(json!({"jsonrpc": "2.0", "method": "notifications/initialized"}))
            .await?;
        s.send(json!({"jsonrpc": "2.0", "method": "no/such/notification"}))
            .await?;
        let r = s.request(5, "ping", json!({})).await?;
        assert_eq!(r["result"], json!({}));
        let r = s.request(6, "resources/list", json!({})).await?;
        assert_eq!(r["error"]["code"], RpcError::METHOD_NOT_FOUND);
        let r = s
            .request(7, "tools/call", json!({"name": "no_such_tool"}))
            .await?;
        assert_eq!(r["error"]["code"], RpcError::INVALID_PARAMS);
        s.send_raw("{not json").await?;
        let r = s.recv().await?;
        assert_eq!(r["error"]["code"], RpcError::PARSE_ERROR);
        assert_eq!(r["id"], Value::Null);
        Ok(())
    }

    #[tokio::test]
    async fn tools_list_has_builtins_and_gateway_tools() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        let r = s.request(1, "tools/list", json!({})).await?;
        let tools = r["result"]["tools"].as_array().ok_or("no tools")?;
        let names: Vec<&str> = tools.iter().filter_map(|t| t["name"].as_str()).collect();
        for b in BUILTINS {
            assert!(names.contains(&b.name), "{names:?}");
        }
        for t in tools {
            assert_eq!(t["inputSchema"]["type"], "object", "{t}");
            assert!(
                t["description"].as_str().is_some_and(|d| d.len() > 20),
                "{t}"
            );
        }
        assert!(names.contains(&"github__create_pr"));
        assert!(names.contains(&"github__merge"));
        assert!(
            !names.iter().any(|n| n.contains("delete_repo")),
            "denied tools are hidden"
        );
        assert!(!names.iter().any(|n| n.contains("bad.server")));
        let merge = tools
            .iter()
            .find(|t| t["name"] == "github__merge")
            .ok_or("no merge")?;
        assert!(merge["description"]
            .as_str()
            .is_some_and(|d| d.contains("needs human approval")));
        let create = tools
            .iter()
            .find(|t| t["name"] == "github__create_pr")
            .ok_or("no create_pr")?;
        assert!(!create["description"]
            .as_str()
            .is_some_and(|d| d.contains("approval")));
        // request_approval never offers mcp_call.
        let kinds = tools
            .iter()
            .find(|t| t["name"] == "request_approval")
            .map(|t| t["inputSchema"]["properties"]["kind"]["enum"].clone())
            .ok_or("no request_approval")?;
        assert!(!kinds
            .as_array()
            .is_some_and(|k| k.contains(&json!("mcp_call"))));
        assert!(kinds
            .as_array()
            .is_some_and(|k| k.contains(&json!("network"))));
        Ok(())
    }

    #[tokio::test]
    async fn without_a_gateway_only_builtins_are_listed() -> TestResult {
        let fake = FakeAgentd::start(old_agentd)?;
        let mut s = Session::start(&fake);
        let r = s.request(1, "tools/list", json!({})).await?;
        let tools = r["result"]["tools"].as_array().ok_or("no tools")?;
        assert_eq!(tools.len(), BUILTINS.len() + crate::atspi::tools().len());
        Ok(())
    }

    #[tokio::test]
    async fn builtin_calls_map_to_agent_methods_and_are_logged() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        let r = s.call(1, "system_state", json!({})).await?;
        assert_eq!(r["structuredContent"], system_status());
        assert_eq!(r["content"][0]["type"], "text");
        assert!(r.get("isError").is_none(), "{r}");
        assert!(fake.methods().contains(&"agent.system_state".to_owned()));
        let log = fake.wait_for("agent.mcp_log").await.ok_or("not logged")?;
        assert_eq!(log["tool"], "system_state");
        assert_eq!(log["is_error"], false);

        let r = s
            .call(
                2,
                "system_events",
                json!({"since": "30m", "limit": 5, "all": true}),
            )
            .await?;
        assert_eq!(r["structuredContent"], json!([]));
        let p = fake.params_of("agent.system_events").ok_or("not called")?;
        assert!(
            p["since"].as_i64().is_some_and(|t| t > 1_700_000_000),
            "{p}"
        );
        assert_eq!(
            (p["limit"].clone(), p["all"].clone()),
            (json!(5), json!(true))
        );
        Ok(())
    }

    #[tokio::test]
    async fn agentd_errors_are_tool_errors() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        let r = s.call(1, "snapshot_rollback", json!({})).await?;
        assert_eq!(r["isError"], true);
        assert_eq!(r["content"][0]["text"], "no snapshots of a");
        // Bad arguments are the agent's to fix: also a tool error, and
        // agentd is not asked.
        let r = s.call(2, "wt_create", json!({"prompt": "x"})).await?;
        assert_eq!(r["isError"], true);
        assert!(!fake.methods().contains(&"agent.wt_create".to_owned()));
        let r = s
            .call(
                3,
                "request_approval",
                json!({"kind": "mcp_call", "summary": "s", "reason": "r"}),
            )
            .await?;
        assert_eq!(r["isError"], true);
        assert!(!fake
            .methods()
            .contains(&"agent.request_approval".to_owned()));
        let log = fake.wait_for("agent.mcp_log").await.ok_or("not logged")?;
        assert_eq!(log["is_error"], true);

        // agentd unreachable: still a tool error, not a crash.
        let gone = FakeAgentd {
            _dir: tempfile::tempdir()?,
            socket: PathBuf::from("/nonexistent/agent.sock"),
            calls: Arc::default(),
        };
        let mut s = Session::start(&gone);
        let r = s.call(1, "processes", json!({})).await?;
        assert_eq!(r["isError"], true);
        assert!(r["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("not reachable")));
        Ok(())
    }

    #[tokio::test]
    async fn gateway_calls_are_forwarded() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        let r = s
            .call(1, "github__create_pr", json!({"title": "t"}))
            .await?;
        assert_eq!(r["content"][0]["text"], "called \"create_pr\"");
        let p = fake.params_of("agent.mcp_call").ok_or("not forwarded")?;
        assert_eq!(p["server"], "github");
        assert_eq!(p["tool"], "create_pr");
        assert_eq!(p["arguments"]["title"], "t");
        // The gateway logs its own calls.
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!fake.methods().contains(&"agent.mcp_log".to_owned()));
        Ok(())
    }

    #[test]
    fn tool_names_agents_accept() {
        assert!(valid_tool_name("github__create_pr"));
        assert!(!valid_tool_name("a.b__c"));
        assert!(!valid_tool_name(&"a".repeat(65)));
        assert!(!valid_tool_name(""));
    }

    #[tokio::test]
    async fn gui_tools_are_listed_with_schemas() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        let r = s.request(1, "tools/list", json!({})).await?;
        let tools = r["result"]["tools"].as_array().ok_or("no tools")?;
        let get = |name: &str| tools.iter().find(|t| t["name"] == name).cloned();
        for name in gui::TOOLS {
            assert!(get(name).is_some(), "{name} not listed");
        }
        let act = get("browser_act").ok_or("no browser_act")?;
        assert_eq!(
            act["inputSchema"]["properties"]["action"]["enum"],
            json!(["click", "type", "press", "select", "focus"])
        );
        assert_eq!(act["inputSchema"]["required"], json!(["action"]));
        let open = get("browser_open").ok_or("no browser_open")?;
        assert_eq!(open["inputSchema"]["required"], json!(["url"]));
        Ok(())
    }

    #[tokio::test]
    async fn gui_tools_name_the_missing_dependency() -> TestResult {
        let fake = FakeAgentd::start(agentd)?;
        let mut s = Session::start(&fake);
        for (id, tool, args) in [
            (1, "browser_open", json!({"url": "http://localhost:3000"})),
            (2, "screen_capture", json!({})),
            (3, "browser_snapshot", json!({})),
        ] {
            let r = s.call(id, tool, args).await?;
            assert_eq!(r["isError"], true, "{r}");
            let text = r["content"][0]["text"].as_str().unwrap_or_default();
            assert!(text.contains("xvfb = \"*\""), "{tool}: {text}");
        }
        // Bad arguments are reported before anything starts.
        let r = s.call(4, "browser_act", json!({"action": "smash"})).await?;
        assert_eq!(r["isError"], true);
        assert!(r["content"][0]["text"]
            .as_str()
            .is_some_and(|t| t.contains("invalid arguments")));
        let r = s.call(5, "browser_open", json!({})).await?;
        assert_eq!(r["isError"], true);
        // Every call is logged; no display was reported.
        let log = fake.wait_for("agent.mcp_log").await.ok_or("not logged")?;
        assert_eq!(log["is_error"], true);
        assert!(!fake.methods().contains(&"agent.display_started".to_owned()));
        Ok(())
    }

    #[test]
    fn images_are_described_in_the_log() {
        let r = gui::image_result(2, 1, b"\x89PNG....");
        let v = serde_json::to_value(&r).unwrap_or_default();
        assert_eq!(v["content"][0]["type"], "image");
        assert_eq!(v["content"][0]["mimeType"], "image/png");
        assert_eq!(v["structuredContent"], json!({"width": 2, "height": 1}));
        let text = result_text(&r);
        assert!(
            text.starts_with("[image image/png, 12 bytes base64]"),
            "{text}"
        );
    }
}
