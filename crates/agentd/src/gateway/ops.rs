//! MCP gateway operations on [`Daemon`] (spec §9, §11, ADR 0009):
//! `project mcp add|rm|list` for humans, `agent.mcp_tools` and
//! `agent.mcp_call` for agents.
//!
//! Order of checks for a call: the tool's policy from the trusted
//! project.toml (`deny` stops here) → the server's `mcp_add` approval (asked
//! once per project, server, package, store path and secret names) → for
//! `ask` tools an `mcp_call` approval → only then is the server started (if
//! it is not running) and the tool called. Every call gets a row in the
//! call log, written before any wait.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Instant;

use neurox_core::agent_api::{GatewayCallParams, GatewayTool};
use neurox_core::api::{
    error_code, ApprovalKind, ApprovalStatus, Decision, LockedPackage, McpAddParams, McpServerInfo,
    Secret,
};
use neurox_core::mcp::CallToolResult;
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use serde_json::Value;

use super::approved::{self, ServerKey};
use super::client::ClientError;
use super::edit;
use super::policy::ToolPolicy;
use super::redact::Redactor;
use super::{LaunchSpec, ServerConfig, ServerSlot, WorktreeServers};
use crate::approval::NewApproval;
use crate::daemon::{api_err, Daemon};
use crate::db::WtRecord;
use crate::deps::mcp as mcp_pkg;
use crate::mcplog::{self, NewCall};
use crate::ops3::AGENT_WAIT;
use crate::project;
use crate::project::lock::{self, Lock, LockedMcp};
use crate::project::manifest::{self, Manifest, McpServer};
use crate::util;

/// Longest arguments and result summaries in the call log.
const ARGS_MAX: usize = 2000;
const RESULT_MAX: usize = 2000;
/// Largest result passed to an agent (the agent socket's frame limit is
/// 1 MiB).
const MAX_RESULT_BYTES: usize = 900 * 1024;
/// Tool names agents can see (MCP: `[A-Za-z0-9_.-]{1,128}`).
const MAX_TOOL_NAME: usize = 128;

fn invalid(message: impl Into<String>) -> RpcError {
    api_err(RpcError::INVALID_PARAMS, message)
}

pub fn valid_tool_name(name: &str) -> bool {
    !name.is_empty()
        && name.len() <= MAX_TOOL_NAME
        && name
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'_' | b'-' | b'.'))
}

/// Servers of a manifest as gateway configs; invalid names are skipped.
pub fn server_configs(m: &Manifest, lock: Option<&Lock>) -> Vec<ServerConfig> {
    m.mcp
        .iter()
        .filter_map(|(name, s)| {
            if let Err(e) = edit::validate_server_name(name) {
                tracing::warn!(server = %name, "skipping MCP server: {e}");
                return None;
            }
            Some(ServerConfig {
                name: name.clone(),
                package: s.package.clone(),
                secrets: s.secrets.clone(),
                policy: ToolPolicy {
                    allow: s.allow.clone(),
                    ask: s.ask.clone(),
                    deny: s.deny.clone(),
                },
                locked: lock
                    .and_then(|l| lock::mcp_entry(l, name, &s.package))
                    .cloned(),
            })
        })
        .collect()
}

fn locked_package(m: &LockedMcp) -> LockedPackage {
    let (name, request) = mcp_pkg::split_package(&m.package).unwrap_or((m.package.as_str(), "*"));
    LockedPackage {
        name: name.to_owned(),
        request: request.to_owned(),
        version: m.version.clone(),
        attr: m.attr.clone(),
        store_path: m.store_path.clone(),
    }
}

fn mcp_infos(m: &Manifest, lock: Option<&Lock>) -> Vec<McpServerInfo> {
    m.mcp
        .iter()
        .map(|(name, s)| McpServerInfo {
            name: name.clone(),
            package: s.package.clone(),
            secrets: s.secrets.clone(),
            allow: s.allow.clone(),
            ask: s.ask.clone(),
            deny: s.deny.clone(),
            locked: lock
                .and_then(|l| lock::mcp_entry(l, name, &s.package))
                .map(locked_package),
        })
        .collect()
}

fn add_details(
    cfg_package: &str,
    secrets: &[String],
    policy: &ToolPolicy,
    l: &LockedMcp,
) -> String {
    format!(
        "package: {cfg_package}\nversion: {}\nnixpkgs attribute: {}\nstore path: {}\n\
         executable: {}\nsecrets (environment of the server only): {}\n\
         tools allowed: {:?}\ntools asked: {:?}\ntools denied: {:?}\n\
         runs in its own sandbox: read-only checkout, network through the worktree's proxy",
        l.version,
        l.attr,
        l.store_path,
        l.bin,
        if secrets.is_empty() {
            "none".to_owned()
        } else {
            secrets.join(", ")
        },
        policy.allow,
        policy.ask,
        policy.deny,
    )
}

/// What became of a server's `mcp_add` approval.
enum AddState {
    Approved,
    Denied(String),
    Pending,
}

/// Closes a log row and the approval when a waiting caller goes away.
struct CallGuard {
    daemon: Arc<Daemon>,
    log_id: Option<i64>,
    approval_id: Option<i64>,
    worktree: WtName,
    started: Instant,
    armed: bool,
    /// A row to write if the call was not logged yet.
    insert: Option<NewCall>,
}

impl Drop for CallGuard {
    fn drop(&mut self) {
        if !self.armed {
            return;
        }
        if let Some(call) = self.insert.take() {
            if self.log_id.is_none() {
                self.log_id = mcplog::insert_at(&self.daemon.cfg.db_path(), &call).ok();
            }
        }
        if let Some(id) = self.approval_id {
            let _ = self.daemon.approvals.decide(
                id,
                false,
                Some("the requester stopped waiting".to_owned()),
            );
            self.daemon.set_waiting(&self.worktree, false);
        }
        if let Some(id) = self.log_id {
            let _ = mcplog::finish_at(
                &self.daemon.cfg.db_path(),
                id,
                "denied",
                elapsed_ms(self.started),
                None,
                Some("the agent stopped waiting"),
            );
        }
    }
}

fn elapsed_ms(started: Instant) -> i64 {
    i64::try_from(started.elapsed().as_millis()).unwrap_or(i64::MAX)
}

impl Daemon {
    // ------------------------------------------------------------ humans

    /// Resolves `[deps]` and `[mcp.*]` into one lock.
    pub(crate) async fn lock_project(&self, _root: &Path, m: &Manifest) -> Result<Lock, RpcError> {
        for name in m.mcp.keys() {
            edit::validate_server_name(name).map_err(invalid)?;
        }
        let mut l = self.deps.resolve(&m.deps).await?;
        l.mcp = self.deps.resolve_mcp(&m.mcp).await?;
        Ok(l)
    }

    /// A human locked these servers (`project mcp add`, `project deps
    /// lock`): their command is the `mcp_add` approval (ADR 0007, 0009).
    pub(crate) fn approve_locked_servers(
        &self,
        root: &Path,
        m: &Manifest,
        l: &Lock,
    ) -> Result<(), RpcError> {
        for entry in &l.mcp {
            let Some(s) = m.mcp.get(&entry.name) else {
                continue;
            };
            let key = ServerKey::new(root, &entry.name, &s.package, &entry.store_path, &s.secrets);
            if approved::is_approved(&self.cfg.db_path(), &key)? {
                continue;
            }
            let policy = ToolPolicy {
                allow: s.allow.clone(),
                ask: s.ask.clone(),
                deny: s.deny.clone(),
            };
            let a = self.user_approved(NewApproval {
                worktree: None,
                kind: ApprovalKind::McpAdd,
                summary: format!(
                    "add MCP server {} ({}) to {}",
                    entry.name,
                    s.package,
                    root.display()
                ),
                reason: "neurox project mcp add / deps lock".to_owned(),
                permissions: s.secrets.clone(),
                details: Some(add_details(&s.package, &s.secrets, &policy, entry)),
                requested_by: "user".to_owned(),
            })?;
            approved::remember(&self.cfg.db_path(), &key, Some(a.id))?;
        }
        Ok(())
    }

    pub async fn mcp_list(&self, repo: &Path) -> Result<Vec<McpServerInfo>, RpcError> {
        let root = self.repo_root(repo).await?;
        let m = manifest::parse(&Self::read_manifest_text(&root)?)
            .map_err(|e| invalid(e.to_string()))?;
        let lock = Self::read_lock(&root)?;
        Ok(mcp_infos(&m, lock.as_ref()))
    }

    pub async fn mcp_add(&self, p: McpAddParams) -> Result<Vec<McpServerInfo>, RpcError> {
        edit::validate_server_name(&p.name).map_err(invalid)?;
        mcp_pkg::split_package(&p.package).map_err(invalid)?;
        for s in &p.secrets {
            crate::secrets::SecretStore::validate_name(s).map_err(invalid)?;
        }
        for pattern in p.allow.iter().chain(&p.ask).chain(&p.deny) {
            if pattern.is_empty() || pattern.chars().any(char::is_control) {
                return Err(invalid(format!("invalid tool pattern {pattern:?}")));
            }
        }
        let root = self.repo_root(&p.repo).await?;
        let text = Self::read_manifest_text(&root)?;
        let server = McpServer {
            package: p.package.clone(),
            secrets: p.secrets,
            allow: p.allow,
            ask: p.ask,
            deny: p.deny,
        };
        let edited = edit::add_mcp(&text, &p.name, &server).map_err(invalid)?;
        let m = manifest::parse(&edited).map_err(|e| invalid(e.to_string()))?;
        // Resolve before writing anything: a package nixpkgs does not have
        // leaves project.toml as it was.
        let l = self.lock_project(&root, &m).await?;
        self.write_as_user(&root.join(project::MANIFEST), &edited)
            .await?;
        self.write_as_user(&root.join(project::LOCKFILE), &lock::render(&l))
            .await?;
        self.approve_locked_servers(&root, &m, &l)?;
        tracing::info!(project = %root.display(), server = %p.name, package = %p.package, "MCP server added");
        Ok(mcp_infos(&m, Some(&l)))
    }

    pub async fn mcp_rm(&self, repo: &Path, name: &str) -> Result<Vec<McpServerInfo>, RpcError> {
        let root = self.repo_root(repo).await?;
        let text = Self::read_manifest_text(&root)?;
        let edited =
            edit::remove_mcp(&text, name).map_err(|e| api_err(error_code::NOT_FOUND, e))?;
        let m = manifest::parse(&edited).map_err(|e| invalid(e.to_string()))?;
        self.write_as_user(&root.join(project::MANIFEST), &edited)
            .await?;
        let mut l = Self::read_lock(&root)?;
        if let Some(l) = l.as_mut() {
            let before = l.mcp.len();
            l.mcp.retain(|e| e.name != name);
            if l.mcp.len() != before {
                self.write_as_user(&root.join(project::LOCKFILE), &lock::render(l))
                    .await?;
            }
        }
        tracing::info!(project = %root.display(), server = %name, "MCP server removed");
        Ok(mcp_infos(&m, l.as_ref()))
    }

    // ------------------------------------------------------------ agents

    /// project.lock at the worktree's base commit, if there is a valid one.
    async fn trusted_lock(&self, repo: &Path, commit: &str) -> Option<Lock> {
        let spec = format!("{commit}:{}", project::LOCKFILE);
        self.git.out(repo, &["cat-file", "-e", &spec]).await.ok()?;
        let text = self.git.raw(repo, &["show", &spec]).await.ok()?;
        match lock::parse(&text) {
            Ok(l) => Some(l),
            Err(e) => {
                tracing::warn!(repo = %repo.display(), "trusted project.lock is invalid: {e}");
                None
            }
        }
    }

    /// The servers of the **trusted** project.toml (base commit, never the
    /// agent's checkout), registered once per worktree run.
    pub(crate) async fn gateway_servers(
        &self,
        rec: &WtRecord,
    ) -> Result<Arc<WorktreeServers>, RpcError> {
        if let Some(s) = self.gateway.servers(&rec.info.name) {
            return Ok(s);
        }
        let configs = match self.manifest_at(&rec.info.repo, &rec.info.base).await? {
            Some(m) if !m.mcp.is_empty() => {
                let l = self.trusted_lock(&rec.info.repo, &rec.info.base).await;
                server_configs(&m, l.as_ref())
            }
            _ => Vec::new(),
        };
        Ok(self.gateway.set_servers(&rec.info.name, configs))
    }

    /// Decrypts a server's secrets. Missing ones are listed, not fatal:
    /// the redactor is needed for logging before any start.
    fn server_secrets(&self, cfg: &ServerConfig) -> (Vec<(String, Secret)>, Vec<String>) {
        let mut found = Vec::new();
        let mut missing = Vec::new();
        for name in &cfg.secrets {
            match self.secrets.get(name) {
                Ok(Some(v)) => found.push((name.clone(), v)),
                Ok(None) => missing.push(name.clone()),
                Err(e) => {
                    tracing::warn!(secret = %name, error = %e, "reading secret");
                    missing.push(name.clone());
                }
            }
        }
        (found, missing)
    }

    fn launch_spec(
        &self,
        rec: &WtRecord,
        cfg: &ServerConfig,
        locked: &LockedMcp,
        secrets: &[(String, Secret)],
        missing: &[String],
    ) -> Result<LaunchSpec, RpcError> {
        if !missing.is_empty() {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!(
                    "MCP server {} needs secrets that are not set: {} (`neurox secret set <NAME>`)",
                    cfg.name,
                    missing.join(", ")
                ),
            ));
        }
        let mut env: Vec<(String, Secret)> = secrets.to_vec();
        for (var, secret) in mcp_pkg::env_aliases(&cfg.package) {
            if let Some((_, v)) = secrets.iter().find(|(n, _)| *n == secret) {
                if !env.iter().any(|(k, _)| *k == var) {
                    env.push((var, v.clone()));
                }
            }
        }
        Ok(LaunchSpec {
            worktree: rec.info.name.clone(),
            server: cfg.name.clone(),
            unit: super::unit_name(&rec.info.name, &cfg.name),
            bin: PathBuf::from(&locked.bin),
            args: mcp_pkg::args_for(&cfg.package),
            env,
            src_dir: rec.info.path.clone(),
            gitdir: rec.gitdir.clone(),
            proxy_dir: self.cfg.wt_proxy_dir(&rec.info.name.id()),
        })
    }

    /// The server's `mcp_add` approval. With `wait`, blocks until a human
    /// decides; without, opens the request (once) and returns `Pending`.
    async fn server_approval(
        self: &Arc<Self>,
        rec: &WtRecord,
        servers: &WorktreeServers,
        cfg: &ServerConfig,
        locked: &LockedMcp,
        wait: bool,
    ) -> Result<AddState, RpcError> {
        let db = self.cfg.db_path();
        let key = ServerKey::new(
            &rec.info.repo,
            &cfg.name,
            &cfg.package,
            &locked.store_path,
            &cfg.secrets,
        );
        if approved::is_approved(&db, &key)? {
            return Ok(AddState::Approved);
        }
        if servers.is_refused(&cfg.name) {
            return Ok(AddState::Denied(format!(
                "adding MCP server {} was refused",
                cfg.name
            )));
        }
        let req = NewApproval {
            worktree: Some(rec.info.name.clone()),
            kind: ApprovalKind::McpAdd,
            summary: format!("start MCP server {} ({})", cfg.name, cfg.package),
            reason: format!(
                "[mcp.{}] in project.toml at {} has not been approved for this project",
                cfg.name,
                rec.info.base.chars().take(12).collect::<String>()
            ),
            permissions: cfg.secrets.clone(),
            details: Some(add_details(&cfg.package, &cfg.secrets, &cfg.policy, locked)),
            requested_by: "agent".to_owned(),
        };
        let id = match self.gateway.pending_add(&key) {
            Some(id) => id,
            None => match self.approvals.policy(ApprovalKind::McpAdd)? {
                Decision::Allow => {
                    let a = self.approvals.record(
                        req,
                        ApprovalStatus::Approved,
                        Some("allowed by policy"),
                    )?;
                    approved::remember(&db, &key, Some(a.id))?;
                    return Ok(AddState::Approved);
                }
                Decision::Deny => {
                    self.approvals
                        .record(req, ApprovalStatus::Denied, Some("denied by policy"))?;
                    servers.refuse(&cfg.name);
                    return Ok(AddState::Denied(format!(
                        "adding MCP server {} is denied by policy",
                        cfg.name
                    )));
                }
                Decision::Ask => {
                    let (id, created) = self
                        .gateway
                        .pending_add_or(&key, || self.approvals.request(req).map(|a| a.id))?;
                    if created {
                        tracing::info!(id, server = %cfg.name, "MCP server approval requested");
                        let _ = self.db().map(|mut d| {
                            d.add_event(
                                &rec.info.name,
                                util::now(),
                                "approval",
                                &format!(
                                    "waiting for approval #{id}: start MCP server {}",
                                    cfg.name
                                ),
                            )
                        });
                        // Remembers the decision even if nobody waits for it.
                        let daemon = Arc::clone(self);
                        let key = key.clone();
                        let name = rec.info.name.clone();
                        let server = cfg.name.clone();
                        tokio::spawn(async move {
                            let done = daemon.approvals.wait(id, AGENT_WAIT).await;
                            daemon.gateway.pending_add_done(&key);
                            match done {
                                Ok(a) if a.status == ApprovalStatus::Approved => {
                                    if let Err(e) =
                                        approved::remember(&daemon.cfg.db_path(), &key, Some(id))
                                    {
                                        tracing::warn!(error = %e.message, "remembering MCP approval");
                                    }
                                }
                                Ok(_) => {
                                    if let Some(s) = daemon.gateway.servers(&name) {
                                        s.refuse(&server);
                                    }
                                }
                                Err(e) => {
                                    tracing::warn!(error = %e.message, "waiting for MCP approval")
                                }
                            }
                        });
                    }
                    id
                }
            },
        };
        if !wait {
            return Ok(AddState::Pending);
        }
        self.set_waiting(&rec.info.name, true);
        let done = self.approvals.wait(id, AGENT_WAIT).await;
        self.set_waiting(&rec.info.name, false);
        let a = done?;
        if a.status == ApprovalStatus::Approved {
            approved::remember(&db, &key, Some(id))?;
            Ok(AddState::Approved)
        } else {
            servers.refuse(&cfg.name);
            Ok(AddState::Denied(format!(
                "adding MCP server {} was {} (#{id})",
                cfg.name, a.status
            )))
        }
    }

    /// `agent.mcp_tools`: tools of the approved servers with their policy;
    /// denied tools are left out. A server not approved yet gets an
    /// `mcp_add` request and is left out until a human approves it.
    pub(crate) async fn gateway_tools(
        self: &Arc<Self>,
        name: &WtName,
    ) -> Result<Vec<GatewayTool>, RpcError> {
        let rec = self.db()?.get(name)?;
        let servers = self.gateway_servers(&rec).await?;
        let launcher = self.gateway.launcher();
        let timeouts = self.gateway.timeouts();
        let mut out = Vec::new();
        for slot in servers.slots() {
            let cfg = &slot.config;
            let locked = match slot.installed(launcher.as_ref()).await {
                Ok(l) => l,
                Err(e) => {
                    tracing::warn!(worktree = %name, server = %cfg.name, error = %e.message, "MCP server not installed");
                    continue;
                }
            };
            match self
                .server_approval(&rec, &servers, cfg, &locked, false)
                .await?
            {
                AddState::Approved => {}
                AddState::Denied(_) | AddState::Pending => continue,
            }
            let (secrets, missing) = self.server_secrets(cfg);
            let redactor = Arc::new(Redactor::new(&secrets));
            let client = match slot
                .client(launcher.as_ref(), timeouts, Arc::clone(&redactor), || {
                    self.launch_spec(&rec, cfg, &locked, &secrets, &missing)
                })
                .await
            {
                Ok(c) => c,
                Err(e) => {
                    tracing::warn!(worktree = %name, server = %cfg.name, error = %redactor.text(&e.message), "MCP server not started");
                    continue;
                }
            };
            let tools = match slot.tools(&client, timeouts.list).await {
                Ok(t) => t,
                Err(e) => {
                    tracing::warn!(worktree = %name, server = %cfg.name, error = %redactor.text(&e.message), "listing MCP tools");
                    continue;
                }
            };
            for tool in tools {
                if !valid_tool_name(&tool.name) {
                    tracing::warn!(server = %cfg.name, "skipping a tool with an invalid name");
                    continue;
                }
                let decision = cfg.policy.decide(&tool.name);
                if decision == Decision::Deny {
                    continue;
                }
                let tool = match serde_json::to_value(&tool)
                    .map(|v| redactor.value(&v))
                    .and_then(serde_json::from_value)
                {
                    Ok(t) => t,
                    Err(_) => continue,
                };
                out.push(GatewayTool {
                    server: cfg.name.clone(),
                    tool,
                    decision,
                });
            }
        }
        Ok(out)
    }

    /// `agent.mcp_call`. Refusals and server failures are tool errors
    /// (`isError`) the agent can read; the server's own result is returned
    /// as it is, except that secret values are replaced.
    pub(crate) async fn gateway_call(
        self: &Arc<Self>,
        name: &WtName,
        p: GatewayCallParams,
    ) -> Result<CallToolResult, RpcError> {
        let started = Instant::now();
        let rec = self.db()?.get(name)?;
        let db = self.cfg.db_path();
        let arguments = p
            .arguments
            .unwrap_or_else(|| Value::Object(Default::default()));
        let servers = self.gateway_servers(&rec).await?;
        let log = |redactor: &Redactor, decision, approval_id, outcome: &str| {
            mcplog::insert_at(
                &db,
                &NewCall {
                    worktree: name.clone(),
                    server: p.server.clone(),
                    tool: p.tool.clone(),
                    arguments: mcplog::summarize(&redactor.value(&arguments), ARGS_MAX),
                    decision,
                    approval_id,
                    outcome: outcome.to_owned(),
                },
            )
        };
        let refuse = |log_id: i64,
                      outcome: &str,
                      message: String|
         -> Result<CallToolResult, RpcError> {
            mcplog::finish_at(
                &db,
                log_id,
                outcome,
                elapsed_ms(started),
                None,
                Some(&message),
            )?;
            tracing::info!(worktree = %name, server = %p.server, tool = %p.tool, outcome, "MCP call refused");
            Ok(CallToolResult::error(message))
        };

        let Some(slot) = servers.slot(&p.server) else {
            let id = log(&Redactor::default(), Decision::Deny, None, "error")?;
            return refuse(
                id,
                "error",
                format!(
                    "no MCP server {:?} in this project's trusted project.toml",
                    p.server
                ),
            );
        };
        let cfg = &slot.config;
        let (secrets, missing) = self.server_secrets(cfg);
        let redactor = Arc::new(Redactor::new(&secrets));
        if !valid_tool_name(&p.tool) || !arguments.is_object() {
            let id = log(&redactor, Decision::Deny, None, "error")?;
            return refuse(
                id,
                "error",
                "invalid tool name or arguments (must be an object)".into(),
            );
        }
        let decision = cfg.policy.decide(&p.tool);
        if decision == Decision::Deny {
            let id = log(&redactor, decision, None, "denied")?;
            return refuse(
                id,
                "denied",
                format!("{}.{} is denied by project.toml", cfg.name, p.tool),
            );
        }

        // The server itself must be approved before it runs at all.
        let launcher = self.gateway.launcher();
        let locked = match slot.installed(launcher.as_ref()).await {
            Ok(l) => l,
            Err(e) => {
                let id = log(&redactor, decision, None, "error")?;
                return refuse(
                    id,
                    "error",
                    format!("MCP server {}: {}", cfg.name, e.message),
                );
            }
        };
        // An `allow` call is logged now; an `ask` call when its `mcp_call`
        // approval exists (so the row carries the approval id), or as
        // refused if the agent gives up while the server waits for approval.
        let allow_log = if decision == Decision::Allow {
            Some(log(&redactor, decision, None, "pending")?)
        } else {
            None
        };
        let mut guard = CallGuard {
            daemon: Arc::clone(self),
            log_id: allow_log,
            approval_id: None,
            worktree: name.clone(),
            started,
            armed: true,
            insert: allow_log.is_none().then(|| NewCall {
                worktree: name.clone(),
                server: p.server.clone(),
                tool: p.tool.clone(),
                arguments: mcplog::summarize(&redactor.value(&arguments), ARGS_MAX),
                decision,
                approval_id: None,
                outcome: "denied".to_owned(),
            }),
        };
        let server_state = self
            .server_approval(&rec, &servers, cfg, &locked, true)
            .await;
        guard.armed = false;
        let refusal = match server_state {
            Ok(AddState::Approved) => None,
            Ok(AddState::Denied(message)) => Some(("denied", message)),
            Ok(AddState::Pending) => Some(("denied", "the server is not approved".to_owned())),
            Err(e) => Some(("error", e.message)),
        };
        if let Some((outcome, message)) = refusal {
            let id = match allow_log {
                Some(id) => id,
                None => log(&redactor, decision, None, outcome)?,
            };
            return refuse(id, outcome, message);
        }

        // `ask`: a human approves this call before it runs.
        let log_id = match allow_log {
            Some(id) => id,
            None => match self
                .ask_call(&rec, cfg, &p.tool, &arguments, &redactor, started)
                .await?
            {
                Ok(id) => id,
                Err((id, message)) => return refuse(id, "denied", message),
            },
        };
        self.execute_call(
            &rec,
            &slot,
            &locked,
            &p.tool,
            arguments,
            (secrets, missing),
            redactor,
            log_id,
            started,
        )
        .await
    }

    /// Opens the `mcp_call` approval, logs the call with its id and waits.
    /// `Ok(Ok(log id))` when approved, `Ok(Err((log id, message)))` when not.
    async fn ask_call(
        self: &Arc<Self>,
        rec: &WtRecord,
        cfg: &ServerConfig,
        tool: &str,
        arguments: &Value,
        redactor: &Redactor,
        started: Instant,
    ) -> Result<Result<i64, (i64, String)>, RpcError> {
        let db = self.cfg.db_path();
        let name = &rec.info.name;
        let details = serde_json::to_string_pretty(&redactor.value(arguments))
            .unwrap_or_else(|_| redactor.value(arguments).to_string());
        let req = NewApproval {
            worktree: Some(name.clone()),
            kind: ApprovalKind::McpCall,
            summary: format!("{}.{tool}", cfg.name),
            reason: format!("the agent calls tool {tool} of MCP server {}", cfg.name),
            permissions: cfg.secrets.clone(),
            details: Some(details),
            requested_by: "agent".to_owned(),
        };
        let new_call = |approval_id: i64, outcome: &str| NewCall {
            worktree: name.clone(),
            server: cfg.name.clone(),
            tool: tool.to_owned(),
            arguments: mcplog::summarize(&redactor.value(arguments), ARGS_MAX),
            decision: Decision::Ask,
            approval_id: Some(approval_id),
            outcome: outcome.to_owned(),
        };
        match self.approvals.policy(ApprovalKind::McpCall)? {
            Decision::Allow => {
                let a = self.approvals.record(
                    req,
                    ApprovalStatus::Approved,
                    Some("allowed by policy"),
                )?;
                Ok(Ok(mcplog::insert_at(&db, &new_call(a.id, "pending"))?))
            }
            Decision::Deny => {
                let a =
                    self.approvals
                        .record(req, ApprovalStatus::Denied, Some("denied by policy"))?;
                let id = mcplog::insert_at(&db, &new_call(a.id, "denied"))?;
                Ok(Err((
                    id,
                    format!("{}.{tool} is denied by the mcp_call policy", cfg.name),
                )))
            }
            Decision::Ask => {
                let a = self.approvals.request(req)?;
                let log_id = mcplog::insert_at(&db, &new_call(a.id, "pending"))?;
                let mut guard = CallGuard {
                    daemon: Arc::clone(self),
                    log_id: Some(log_id),
                    approval_id: Some(a.id),
                    worktree: name.clone(),
                    started,
                    armed: true,
                    insert: None,
                };
                self.set_waiting(name, true);
                let _ = self.db().map(|mut d| {
                    d.add_event(
                        name,
                        util::now(),
                        "approval",
                        &format!("waiting for approval #{}: {}", a.id, a.summary),
                    )
                });
                tracing::info!(id = a.id, summary = %a.summary, "MCP call approval requested");
                let done = self.approvals.wait(a.id, AGENT_WAIT).await;
                guard.armed = false;
                self.set_waiting(name, false);
                let done = done?;
                if done.status == ApprovalStatus::Approved {
                    Ok(Ok(log_id))
                } else {
                    let note = done.note.map(|n| format!(" ({n})")).unwrap_or_default();
                    Ok(Err((
                        log_id,
                        format!(
                            "request #{} was {}{note}: {}",
                            done.id, done.status, done.summary
                        ),
                    )))
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn execute_call(
        self: &Arc<Self>,
        rec: &WtRecord,
        slot: &ServerSlot,
        locked: &LockedMcp,
        tool: &str,
        arguments: Value,
        (secrets, missing): (Vec<(String, Secret)>, Vec<String>),
        redactor: Arc<Redactor>,
        log_id: i64,
        started: Instant,
    ) -> Result<CallToolResult, RpcError> {
        let db = self.cfg.db_path();
        let cfg = &slot.config;
        let launcher = self.gateway.launcher();
        let timeouts = self.gateway.timeouts();
        let fail = |message: String| -> Result<CallToolResult, RpcError> {
            let message = redactor.text(&message);
            mcplog::finish_at(
                &db,
                log_id,
                "error",
                elapsed_ms(started),
                None,
                Some(&message),
            )?;
            tracing::info!(worktree = %rec.info.name, server = %cfg.name, tool, "MCP call failed");
            Ok(CallToolResult::error(message))
        };
        let client = match slot
            .client(launcher.as_ref(), timeouts, Arc::clone(&redactor), || {
                self.launch_spec(rec, cfg, locked, &secrets, &missing)
            })
            .await
        {
            Ok(c) => c,
            Err(e) => return fail(e.message),
        };
        let result = match client.call_tool(tool, arguments, timeouts.call).await {
            Ok(r) => r,
            Err(ClientError::Rpc { message, .. }) => {
                return fail(format!("MCP server {} refused {tool}: {message}", cfg.name))
            }
            Err(e) => return fail(format!("MCP server {}: {e}", cfg.name)),
        };
        let mut value = serde_json::to_value(&result)
            .map_err(|e| util::failed(format!("encoding tool result: {e}")))?;
        let result = if redactor.value_leaks(&value) {
            tracing::warn!(worktree = %rec.info.name, server = %cfg.name, tool, "MCP result contained a secret value; replaced");
            value = redactor.value(&value);
            serde_json::from_value(value.clone())
                .map_err(|e| util::failed(format!("decoding tool result: {e}")))?
        } else {
            result
        };
        if value.to_string().len() > MAX_RESULT_BYTES {
            return fail(format!(
                "the result of {}.{tool} is larger than {MAX_RESULT_BYTES} bytes",
                cfg.name
            ));
        }
        let outcome = if result.is_error { "error" } else { "ok" };
        mcplog::finish_at(
            &db,
            log_id,
            outcome,
            elapsed_ms(started),
            Some(&mcplog::summarize(&value, RESULT_MAX)),
            None,
        )?;
        tracing::info!(worktree = %rec.info.name, server = %cfg.name, tool, outcome, "MCP call");
        Ok(result)
    }
}
