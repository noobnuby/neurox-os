//! Worktree lifecycle (docs/spec.md §6, §7; ADR 0004).

use std::collections::HashMap;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use neurox_core::api::{
    error_code, AgentInfo, ConfigEntry, WtCreateParams, WtInfo, WtLogChunk, WtLogsParams, WtStatus,
    WtSummary,
};
use neurox_core::names::WtName;
use neurox_core::rpc::RpcError;
use neurox_core::stream::{self, Frame};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::process::Command;
use tokio::task::JoinHandle;

use crate::config::Config;
use crate::db::{Db, DbError, StatusChange, WtRecord};
use crate::proxy::{self, Policy};
use crate::sandbox::{self, SandboxPlan, PROXY_SOCKET_NAME};
use crate::secrets::SecretStore;
use crate::shim::{ExitRecord, Hello, ShimSpec};
use crate::util::{self, HumanUser};

/// How long to wait for a new shim to open its socket.
const SHIM_START_TIMEOUT: Duration = Duration::from_secs(15);
/// Largest transcript chunk returned by one `wt.logs` call.
const LOG_CHUNK: u64 = 256 * 1024;

pub fn api_err(code: i32, message: impl Into<String>) -> RpcError {
    RpcError::new(code, message)
}

fn failed(message: impl Into<String>) -> RpcError {
    api_err(error_code::FAILED, message)
}

impl From<DbError> for RpcError {
    fn from(e: DbError) -> Self {
        let code = match &e {
            DbError::NotFound(_) => error_code::NOT_FOUND,
            DbError::AlreadyExists(_) => error_code::ALREADY_EXISTS,
            DbError::InvalidTransition { .. } => error_code::INVALID_STATE,
            DbError::UnknownSetting(_) | DbError::InvalidSetting { .. } => RpcError::INVALID_PARAMS,
            DbError::Sqlite(_) | DbError::Corrupt(_) => RpcError::INTERNAL_ERROR,
        };
        RpcError::new(code, e.to_string())
    }
}

pub struct Daemon {
    pub(crate) cfg: Config,
    db: Mutex<Db>,
    pub(crate) human: HumanUser,
    pub(crate) exe: PathBuf,
    pub(crate) policy: Arc<Policy>,
    net_log: proxy::NetLogger,
    pub(crate) boot_id: String,
    pub(crate) secrets: SecretStore,
    proxies: Mutex<HashMap<String, JoinHandle<()>>>,
    monitors: Mutex<HashMap<String, JoinHandle<()>>>,
    /// Agent-socket servers (ADR 0006), one per live worktree.
    pub(crate) agent_servers: Mutex<HashMap<String, JoinHandle<()>>>,
    /// Serializes lifecycle changes (create/stop/resume/rm/recover).
    pub(crate) lifecycle: tokio::sync::Mutex<()>,
    pub(crate) git: util::Git,
    pub(crate) collector: Arc<crate::collector::Collector>,
    pub(crate) snapshots: crate::snapshot::Snapshots,
    pub(crate) retry: crate::verify::RetryTracker,
    pub(crate) approvals: crate::approval::Approvals,
    pub(crate) netrules: crate::netrules::NetRules,
    pub(crate) deps: crate::deps::NixBackend,
    /// External MCP servers of live worktrees (ADR 0009).
    pub gateway: crate::gateway::Gateway,
    /// Virtual displays of live worktrees (ADR 0010).
    pub(crate) displays: crate::screen::Displays,
    /// GPU assignments and queue (ADR 0012).
    pub(crate) gpus: crate::gpu::Gpus,
}

/// Result of running an external command.
async fn run(cmd: Command, what: &str) -> Result<String, RpcError> {
    util::run(cmd, what).await
}

use crate::util::io_failed;

impl Daemon {
    pub fn new(cfg: Config, db: Db, human: HumanUser, exe: PathBuf) -> Self {
        let policy = Arc::new(Policy::new(&cfg.network.allow));
        let secrets = SecretStore::new(&cfg.secrets_dir());
        let net_log = Self::net_sink(cfg.db_path());
        let path_env =
            std::env::var("PATH").unwrap_or_else(|_| "/run/current-system/sw/bin".to_owned());
        let git = util::Git {
            human: human.clone(),
            path_env,
        };
        Self {
            net_log,
            collector: Arc::new(crate::collector::Collector::new(&cfg)),
            snapshots: crate::snapshot::Snapshots::new(&cfg),
            retry: crate::verify::RetryTracker::new(&cfg.db_path()),
            approvals: crate::approval::Approvals::new(&cfg),
            netrules: crate::netrules::NetRules::new(&cfg),
            deps: crate::deps::NixBackend::new(&cfg),
            gateway: crate::gateway::Gateway::new(Arc::new(
                crate::gateway::sandbox::SandboxLauncher::new(&cfg, &exe, human.uid, human.gid),
            )),
            displays: crate::screen::Displays::new(&cfg),
            gpus: crate::gpu::Gpus::new(&cfg),
            cfg,
            db: Mutex::new(db),
            human,
            exe,
            policy,
            boot_id: util::boot_id(),
            secrets,
            proxies: Mutex::new(HashMap::new()),
            monitors: Mutex::new(HashMap::new()),
            agent_servers: Mutex::new(HashMap::new()),
            lifecycle: tokio::sync::Mutex::new(()),
            git,
        }
    }

    pub fn config(&self) -> &Config {
        &self.cfg
    }

    pub(crate) fn db(&self) -> Result<std::sync::MutexGuard<'_, Db>, RpcError> {
        self.db
            .lock()
            .map_err(|_| RpcError::new(RpcError::INTERNAL_ERROR, "database lock poisoned"))
    }

    /// Creates the directories agentd owns.
    pub fn prepare_dirs(&self) -> std::io::Result<()> {
        let dirs: [(PathBuf, u32); 8] = [
            (self.cfg.state_dir.clone(), 0o755),
            (self.cfg.worktrees_dir(), 0o755),
            (self.cfg.snapshots_dir(), 0o755),
            (self.cfg.state_dir.join("state"), 0o700),
            (self.cfg.run_dir.join("wt"), 0o700),
            (self.cfg.proxy_dir.clone(), 0o755),
            (self.cfg.agent_dir.clone(), 0o755),
            (self.cfg.screen_dir.clone(), 0o755),
        ];
        for (dir, mode) in dirs {
            std::fs::create_dir_all(&dir)?;
            std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(mode))?;
        }
        Ok(())
    }

    // ------------------------------------------------------------ commands

    async fn git_out(&self, dir: &Path, args: &[&str]) -> Result<String, RpcError> {
        self.git.out(dir, args).await
    }

    async fn btrfs(&self, args: &[&str]) -> Result<(), RpcError> {
        let mut cmd = Command::new("btrfs");
        cmd.args(args);
        run(cmd, &format!("btrfs {}", args.join(" ")))
            .await
            .map(drop)
    }

    pub(crate) async fn systemctl(&self, args: &[&str]) -> Result<String, RpcError> {
        let mut cmd = Command::new("systemctl");
        cmd.args(args);
        run(cmd, &format!("systemctl {}", args.join(" "))).await
    }

    pub(crate) fn chown_human(&self, path: &Path) -> Result<(), RpcError> {
        std::os::unix::fs::chown(path, Some(self.human.uid), Some(self.human.gid))
            .map_err(io_failed("chown"))
    }

    // ------------------------------------------------------------- paths

    pub(crate) fn wt_dir(&self, name: &WtName) -> PathBuf {
        self.cfg.worktrees_dir().join(name.id())
    }

    pub(crate) fn state_dir(&self, name: &WtName) -> PathBuf {
        self.cfg.wt_state_dir(&name.id())
    }

    pub(crate) fn exit_file(&self, name: &WtName) -> PathBuf {
        self.state_dir(name).join("exit.json")
    }

    pub(crate) fn transcript(&self, name: &WtName) -> PathBuf {
        self.state_dir(name).join("transcript.log")
    }

    // ------------------------------------------------------------ create

    pub async fn create(self: &Arc<Self>, p: WtCreateParams) -> Result<WtInfo, RpcError> {
        let _guard = self.lifecycle.lock().await;
        let name = p.name.clone();
        let parent = match name.parent() {
            Some(parent) => Some(self.db()?.get(&parent).map_err(|_| {
                api_err(
                    error_code::NOT_FOUND,
                    format!("parent worktree {parent} does not exist"),
                )
            })?),
            None => None,
        };
        // Budgets are checked here, not silently ignored later; a child may
        // not exceed its parent's budget (docs/spec.md §7).
        if let Some(budget) = &p.budget {
            let usd = crate::usage::parse_budget(budget)
                .map_err(|e| api_err(RpcError::INVALID_PARAMS, e))?;
            let parent_budget = parent
                .as_ref()
                .and_then(|pr| pr.info.budget.as_deref())
                .and_then(|b| crate::usage::parse_budget(b).ok());
            if let Some(limit) = parent_budget {
                if usd > limit {
                    return Err(api_err(
                        RpcError::INVALID_PARAMS,
                        format!("budget ${usd:.2} exceeds the parent's budget ${limit:.2}"),
                    ));
                }
            }
        }
        let agent = match p.agent {
            Some(agent) => agent,
            None => self.db()?.setting("agent.default")?.value,
        };
        let adapter = neurox_adapters::get(&agent)
            .ok_or_else(|| api_err(RpcError::INVALID_PARAMS, format!("unknown agent {agent:?}")))?;
        if adapter.needs_login() && !self.secrets.exists(&agent) {
            return Err(api_err(
                error_code::NOT_LOGGED_IN,
                format!("agent {agent} is not logged in; run `neurox agent login {agent}`"),
            ));
        }

        // A child worktree starts from its parent's branch in the same repo.
        let repo_hint = parent
            .as_ref()
            .map_or(p.repo.clone(), |pr| pr.info.repo.clone());
        let repo = PathBuf::from(
            self.git_out(&repo_hint, &["rev-parse", "--show-toplevel"])
                .await?,
        );
        let gitdir = PathBuf::from(
            self.git_out(
                &repo,
                &["rev-parse", "--path-format=absolute", "--git-common-dir"],
            )
            .await?,
        );
        let from = p
            .from
            .or_else(|| parent.as_ref().map(|pr| pr.info.branch.clone()))
            .unwrap_or_else(|| "HEAD".to_owned());
        let base = self
            .git_out(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--end-of-options",
                    &format!("{from}^{{commit}}"),
                ],
            )
            .await?;
        let branch = name.branch();
        if self
            .git_out(
                &repo,
                &[
                    "rev-parse",
                    "--verify",
                    "--quiet",
                    &format!("refs/heads/{branch}"),
                ],
            )
            .await
            .is_ok()
        {
            return Err(api_err(
                error_code::ALREADY_EXISTS,
                format!(
                    "branch {branch} already exists in {}; delete it or pick another name",
                    repo.display()
                ),
            ));
        }

        // No --budget: the project's `[budget] default` at the base commit.
        let budget = match p.budget {
            Some(budget) => Some(budget),
            None => self
                .manifest_at(&repo, &base)
                .await
                .ok()
                .flatten()
                .and_then(|m| m.budget.default),
        };
        let wt_dir = self.wt_dir(&name);
        let src = wt_dir.join("src");
        let now = util::now();
        let record = WtRecord {
            info: WtInfo {
                name: name.clone(),
                agent: agent.clone(),
                status: WtStatus::Creating,
                repo: repo.clone(),
                branch: branch.clone(),
                base: base.clone(),
                path: src.clone(),
                budget,
                created_at: now,
                updated_at: now,
                finished_at: None,
                exit_code: None,
                error: None,
            },
            gitdir,
            prompt: p.prompt,
            boot_id: None,
        };
        self.db()?.insert(&record)?;

        match self.provision(&record).await {
            Ok(()) => {}
            Err(e) => {
                let change = StatusChange {
                    error: Some(e.message.clone()),
                    ..Default::default()
                };
                let _ = self
                    .db()?
                    .transition(&name, WtStatus::Failed, util::now(), change);
                return Err(e);
            }
        }
        // `[resources] gpu = true`: a free GPU, or the queue (ADR 0012).
        match self.gpu_admit(&record, false).await {
            Ok(crate::gpu::Admission::Queued) => return self.mark_queued(&name),
            Ok(_) => {}
            Err(e) => {
                let change = StatusChange {
                    error: Some(e.message.clone()),
                    ..Default::default()
                };
                let _ = self
                    .db()?
                    .transition(&name, WtStatus::Failed, util::now(), change);
                return Err(e);
            }
        }
        match self.start_agent(&record, false).await {
            Ok(()) => {
                let change = StatusChange {
                    boot_id: Some(self.boot_id.clone()),
                    ..Default::default()
                };
                Ok(self
                    .db()?
                    .transition(&name, WtStatus::Running, util::now(), change)?
                    .info)
            }
            Err(e) => {
                let change = StatusChange {
                    error: Some(e.message.clone()),
                    ..Default::default()
                };
                let _ = self
                    .db()?
                    .transition(&name, WtStatus::Failed, util::now(), change);
                self.gpus.release(&name);
                Err(e)
            }
        }
    }

    /// Subvolume, git worktree and agent home.
    async fn provision(&self, rec: &WtRecord) -> Result<(), RpcError> {
        let name = &rec.info.name;
        let wt_dir = self.wt_dir(name);
        let wt = wt_dir.to_string_lossy().into_owned();
        self.btrfs(&["subvolume", "create", &wt]).await?;
        self.chown_human(&wt_dir)?;
        std::fs::set_permissions(&wt_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(io_failed("chmod"))?;
        let home = wt_dir.join("home");
        std::fs::create_dir(&home).map_err(io_failed("creating home"))?;
        self.chown_human(&home)?;

        let src = rec.info.path.to_string_lossy().into_owned();
        self.git_out(
            &rec.info.repo,
            &[
                "worktree",
                "add",
                "--quiet",
                "-b",
                &rec.info.branch,
                &src,
                &rec.info.base,
            ],
        )
        .await?;

        let adapter = neurox_adapters::get(&rec.info.agent)
            .ok_or_else(|| failed(format!("unknown agent {}", rec.info.agent)))?;
        let credential = self
            .secrets
            .load(&rec.info.agent)
            .map_err(io_failed("reading credential"))?;
        let mcp_command = self.mcp_command();
        let ws = neurox_adapters::Workspace {
            src: &rec.info.path,
            home: &home,
            hook: &self.exe,
            mcp_command: &mcp_command,
        };
        for file in adapter.home_files(ws, credential.as_ref().map(|c| c.expose())) {
            let path = home.join(&file.path);
            // Create missing parents inside home, owned by the user.
            let mut missing = Vec::new();
            let mut dir = path.parent();
            while let Some(d) = dir {
                if d == home || d.exists() {
                    break;
                }
                missing.push(d.to_path_buf());
                dir = d.parent();
            }
            for d in missing.iter().rev() {
                std::fs::create_dir(d).map_err(io_failed("creating agent home"))?;
                self.chown_human(d)?;
            }
            std::fs::write(&path, file.contents).map_err(io_failed("writing agent home"))?;
            self.chown_human(&path)?;
        }
        Ok(())
    }

    // ------------------------------------------------------------- start

    async fn start_proxy(self: &Arc<Self>, name: &WtName) -> Result<(), RpcError> {
        use std::os::unix::fs::PermissionsExt as _;
        let id = name.id();
        if let Some(handle) = self.lock_map(&self.proxies)?.remove(&id) {
            handle.abort();
        }
        let dir = self.cfg.wt_proxy_dir(&id);
        std::fs::create_dir_all(&dir).map_err(io_failed("creating proxy dir"))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o755))
            .map_err(io_failed("chmod"))?;
        let socket = dir.join(PROXY_SOCKET_NAME);
        let _ = std::fs::remove_file(&socket);
        let listener = UnixListener::bind(&socket).map_err(io_failed("binding proxy socket"))?;
        std::fs::set_permissions(&socket, std::fs::Permissions::from_mode(0o666))
            .map_err(io_failed("chmod"))?;
        let handle = tokio::spawn(proxy::serve(
            listener,
            name.to_string(),
            self.network_gate(name),
            self.net_log.clone(),
        ));
        self.lock_map(&self.proxies)?.insert(id, handle);
        Ok(())
    }

    /// Records proxy requests on a separate connection, off the API path.
    /// Must be called inside the tokio runtime.
    fn net_sink(db_path: PathBuf) -> proxy::NetLogger {
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel::<crate::db::NetRecord>();
        tokio::spawn(async move {
            let Ok(mut db) = Db::open(&db_path) else {
                return;
            };
            while let Some(record) = rx.recv().await {
                if record.allowed {
                    tracing::info!(worktree = %record.worktree, host = %record.host, port = record.port, "proxy allow");
                } else {
                    tracing::info!(worktree = %record.worktree, host = %record.host, reason = %record.reason, "proxy deny");
                }
                if let Err(e) = db.log_net(&record) {
                    tracing::warn!(error = %e, "recording network request");
                }
            }
        });
        Arc::new(move |record| {
            let _ = tx.send(record);
        })
    }

    fn lock_map<'a>(
        &self,
        map: &'a Mutex<HashMap<String, JoinHandle<()>>>,
    ) -> Result<std::sync::MutexGuard<'a, HashMap<String, JoinHandle<()>>>, RpcError> {
        map.lock()
            .map_err(|_| RpcError::new(RpcError::INTERNAL_ERROR, "task map lock poisoned"))
    }

    pub(crate) fn stop_tasks(&self, name: &WtName) {
        self.gateway.stop_worktree(name);
        self.displays.clear(name);
        let id = name.id();
        for map in [&self.proxies, &self.monitors, &self.agent_servers] {
            if let Ok(mut map) = map.lock() {
                if let Some(handle) = map.remove(&id) {
                    handle.abort();
                }
            }
        }
    }

    /// The sandbox for this worktree running `command`.
    pub(crate) fn sandbox_plan(&self, rec: &WtRecord, command: Vec<String>) -> SandboxPlan {
        let id = rec.info.name.id();
        SandboxPlan {
            worktree_dir: self.wt_dir(&rec.info.name),
            src_dir: rec.info.path.clone(),
            gitdir: rec.gitdir.clone(),
            proxy_dir: self.cfg.wt_proxy_dir(&id),
            agent_dir: self.cfg.wt_agent_dir(&id),
            profile: self.profile_for(rec),
            gpu: self.gpus.assigned(&rec.info.name),
            exe: self.exe.clone(),
            command,
            id,
        }
    }

    /// Environment inside the sandbox: base, adapter, and the credential
    /// (the documented adapter exception, ADR 0004).
    pub(crate) fn sandbox_env(
        &self,
        rec: &WtRecord,
        adapter: &dyn neurox_adapters::Adapter,
    ) -> Result<Vec<(String, String)>, RpcError> {
        let home = self.wt_dir(&rec.info.name).join("home");
        let mut env = sandbox::base_env(rec.info.name.as_str(), &home, &self.exe);
        env.extend(adapter.env());
        if let Some(gpu) = self.gpus.assigned(&rec.info.name) {
            // Only the assigned device node exists inside, so CUDA sees one
            // GPU; this keeps tools that index devices consistent.
            env.push(("CUDA_VISIBLE_DEVICES".into(), gpu.to_string()));
            // nvidia-smi numbers GPUs by PCI bus; make CUDA do the same.
            env.push(("CUDA_DEVICE_ORDER".into(), "PCI_BUS_ID".into()));
        }
        if let Some(credential) = self
            .secrets
            .load(&rec.info.agent)
            .map_err(io_failed("reading credential"))?
        {
            env.extend(adapter.credential_env(credential.expose()));
        }
        Ok(env)
    }

    /// Starts proxy, shim (in a transient scope) and monitor.
    pub(crate) async fn start_agent(
        self: &Arc<Self>,
        rec: &WtRecord,
        resume: bool,
    ) -> Result<(), RpcError> {
        let name = &rec.info.name;
        let id = name.id();
        let adapter = neurox_adapters::get(&rec.info.agent)
            .ok_or_else(|| failed(format!("unknown agent {}", rec.info.agent)))?;
        let state_dir = self.state_dir(name);
        std::fs::create_dir_all(&state_dir).map_err(io_failed("creating state dir"))?;
        std::fs::set_permissions(&state_dir, std::fs::Permissions::from_mode(0o700))
            .map_err(io_failed("chmod"))?;
        let _ = std::fs::remove_file(self.exit_file(name));

        self.start_proxy(name).await?;
        crate::agent_server::start(self, name)?;

        let command = if resume {
            adapter.resume_command()
        } else {
            adapter.start_command(rec.prompt.as_deref())
        };
        // Dependencies first: the plan mounts the profile (ADR 0008).
        self.prepare_profile(rec).await?;
        // Skills from the trusted layers, on every start (ADR 0009).
        self.install_skills(rec, adapter).await;
        let plan = self.sandbox_plan(rec, command);
        let env = self.sandbox_env(rec, adapter)?;
        let socket = self.cfg.shim_socket(&id);
        let _ = std::fs::remove_file(&socket);
        let spec = ShimSpec {
            name: name.to_string(),
            socket: socket.clone(),
            transcript: self.transcript(name),
            exit_file: self.exit_file(name),
            argv: plan.argv(),
            env,
            uid: self.human.uid,
            gid: self.human.gid,
            initial_input: if resume {
                None
            } else {
                adapter.initial_input(rec.prompt.as_deref())
            },
        };
        let spec_path = state_dir.join("shim.json");
        write_private(
            &spec_path,
            &serde_json::to_vec(&spec).map_err(|e| failed(e.to_string()))?,
        )
        .map_err(io_failed("writing shim spec"))?;

        let unit = name.unit();
        let _ = self.systemctl(&["reset-failed", &unit]).await;
        let log_path = state_dir.join("shim.log");
        let log = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(&log_path)
            .map_err(io_failed("opening shim log"))?;
        let r = &self.cfg.resources;
        let (memory, cpu_quota) = self.resource_limits(rec).await;
        let mut cmd = Command::new("systemd-run");
        cmd.args(["--scope", "--quiet", "--collect", "--unit", &unit])
            .arg(format!("--description=neurox worktree {name}"))
            .arg(format!("--property=MemoryMax={memory}"))
            .arg(format!("--property=TasksMax={}", r.tasks))
            // One OOM-killed command must not stop the whole worktree; the
            // agent gets the event as context instead (docs/spec.md §6).
            .arg("--property=OOMPolicy=continue");
        if !cpu_quota.is_empty() {
            cmd.arg(format!("--property=CPUQuota={cpu_quota}"));
        }
        cmd.arg("--")
            .arg(&self.exe)
            .arg("shim")
            .arg("--spec")
            .arg(&spec_path)
            .env("RUST_LOG", "info")
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::from(log))
            .kill_on_drop(false);
        let mut child = cmd.spawn().map_err(io_failed("starting systemd-run"))?;

        // Wait for the shim socket; fail fast if the scope could not start.
        let deadline = tokio::time::Instant::now() + SHIM_START_TIMEOUT;
        loop {
            if UnixStream::connect(&socket).await.is_ok() {
                break;
            }
            if let Ok(Some(status)) = child.try_wait() {
                if ExitRecord::read(&self.exit_file(name)).is_none() {
                    return Err(failed(format!(
                        "agent supervisor exited ({status}): {}",
                        util::tail(&log_path, 2000)
                    )));
                }
                break;
            }
            if tokio::time::Instant::now() > deadline {
                let _ = self.systemctl(&["stop", &unit]).await;
                return Err(failed(format!(
                    "agent supervisor did not start: {}",
                    util::tail(&log_path, 2000)
                )));
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        // Reap systemd-run/shim when it exits; after an agentd restart init does.
        tokio::spawn(async move {
            let _ = child.wait().await;
        });
        self.start_monitor(name.clone())?;
        if let Some(input) = &spec.initial_input {
            tracing::debug!(%name, bytes = input.len(), "initial input queued");
        }
        Ok(())
    }

    fn start_monitor(self: &Arc<Self>, name: WtName) -> Result<(), RpcError> {
        let id = name.id();
        let daemon = Arc::clone(self);
        let handle = tokio::spawn(async move {
            let code = daemon.watch_shim(&name).await;
            daemon.agent_exited(&name, code).await;
        });
        if let Some(old) = self.lock_map(&self.monitors)?.insert(id, handle) {
            old.abort();
        }
        Ok(())
    }

    /// Waits for the agent to exit; `None` if the shim vanished without
    /// telling (then `exit.json` is consulted).
    async fn watch_shim(&self, name: &WtName) -> Option<i32> {
        let socket = self.cfg.shim_socket(&name.id());
        let stream = UnixStream::connect(&socket).await.ok()?;
        let (reader, mut writer) = tokio::io::split(stream);
        let hello = serde_json::to_vec(&Hello::Monitor).ok()?;
        writer.write_all(&hello).await.ok()?;
        writer.write_all(b"\n").await.ok()?;
        let mut reader = BufReader::new(reader);
        loop {
            match stream::read_frame(&mut reader).await {
                Ok(Some(Frame::Exit(code))) => return Some(code),
                Ok(Some(_)) => continue,
                Ok(None) | Err(_) => return None,
            }
        }
    }

    async fn agent_exited(self: &Arc<Self>, name: &WtName, code: Option<i32>) {
        // Give the shim a moment to write exit.json if the socket broke first.
        let code = match code {
            Some(code) => Some(code),
            None => {
                tokio::time::sleep(Duration::from_millis(500)).await;
                ExitRecord::read(&self.exit_file(name)).map(|r| r.code)
            }
        };
        let Ok(rec) = self
            .db()
            .and_then(|db| db.get(name).map_err(RpcError::from))
        else {
            return;
        };
        if !rec.info.status.is_live() {
            return; // stopped on purpose
        }
        // "Done" means the verification passes (docs/spec.md §6).
        let verify = match code {
            Some(0) => self.final_verify(&rec).await,
            _ => None,
        };
        let (status, change) = match code {
            Some(0) => match verify {
                Some(Err(error)) => (
                    WtStatus::Failed,
                    StatusChange {
                        exit_code: Some(0),
                        error: Some(error),
                        ..Default::default()
                    },
                ),
                Some(Ok(())) | None => (
                    WtStatus::Done,
                    StatusChange {
                        exit_code: Some(0),
                        ..Default::default()
                    },
                ),
            },
            Some(code) => (
                WtStatus::Failed,
                StatusChange {
                    exit_code: Some(code),
                    error: Some(format!("agent exited with code {code}")),
                    ..Default::default()
                },
            ),
            None => (
                WtStatus::Failed,
                StatusChange {
                    error: Some("agent supervisor exited unexpectedly".to_owned()),
                    ..Default::default()
                },
            ),
        };
        if let Ok(mut db) = self.db() {
            if let Err(e) = db.transition(name, status, util::now(), change) {
                tracing::warn!(%name, error = %e, "recording agent exit");
            }
        }
        for map in [&self.proxies, &self.agent_servers] {
            if let Ok(mut map) = map.lock() {
                if let Some(handle) = map.remove(&name.id()) {
                    handle.abort();
                }
            }
        }
        self.gateway.stop_worktree(name);
        self.displays.clear(name);
        self.gpus.release(name);
        tracing::info!(%name, ?code, %status, "agent finished");
        if status == WtStatus::Done {
            self.auto_push(name);
        }
    }

    /// Runs `[verify]` in a fresh sandbox after the agent exited with 0.
    /// `None` when the project has no verify commands.
    async fn final_verify(&self, rec: &WtRecord) -> Option<Result<(), String>> {
        let name = &rec.info.name;
        match self.verify_spec(rec).await {
            Ok(spec) if spec.steps.is_empty() => return None,
            Ok(_) => {}
            Err(e) => return Some(Err(e.message)),
        }
        let adapter = neurox_adapters::get(&rec.info.agent)?;
        let env = match self.sandbox_env(rec, adapter) {
            Ok(env) => env,
            Err(e) => return Some(Err(e.message)),
        };
        let exe = self.exe.to_string_lossy().into_owned();
        let plan = self.sandbox_plan(rec, vec![exe, "hook".into(), "verify".into()]);
        let mut argv = vec![
            "setpriv".to_owned(),
            format!("--reuid={}", self.human.uid),
            format!("--regid={}", self.human.gid),
            "--clear-groups".to_owned(),
            "--".to_owned(),
        ];
        argv.extend(plan.argv_no_tty());
        let log = match std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(self.transcript(name))
        {
            Ok(file) => file,
            Err(e) => return Some(Err(format!("opening transcript: {e}"))),
        };
        let log_err = match log.try_clone() {
            Ok(file) => file,
            Err(e) => return Some(Err(format!("opening transcript: {e}"))),
        };
        let r = &self.cfg.resources;
        let unit = format!("neurox-wt-{}-verify.scope", name.id());
        let _ = self.systemctl(&["reset-failed", &unit]).await;
        let mut cmd = Command::new("systemd-run");
        cmd.args(["--scope", "--quiet", "--collect", "--unit", &unit])
            .arg(format!("--property=MemoryMax={}", r.memory))
            .arg(format!("--property=TasksMax={}", r.tasks))
            // One OOM-killed command must not stop the whole worktree; the
            // agent gets the event as context instead (docs/spec.md §6).
            .arg("--property=OOMPolicy=continue")
            .arg("--")
            .args(&argv)
            .env_clear()
            .envs(env)
            .stdin(Stdio::null())
            .stdout(Stdio::from(log))
            .stderr(Stdio::from(log_err))
            .kill_on_drop(true);
        let _ = self
            .db()
            .map(|mut db| db.add_event(name, util::now(), "verify", "final verification started"));
        let status = match cmd.status().await {
            Ok(status) => status,
            Err(e) => return Some(Err(format!("starting verification: {e}"))),
        };
        Some(if status.success() {
            Ok(())
        } else {
            Err(format!(
                "verification failed (exit {}); see `neurox wt logs {name} --transcript`",
                crate::confine::exit_code(status)
            ))
        })
    }

    // -------------------------------------------------------- stop/resume

    pub async fn stop(self: &Arc<Self>, name: &WtName) -> Result<WtInfo, RpcError> {
        let _guard = self.lifecycle.lock().await;
        let rec = self.db()?.get(name)?;
        if rec.info.status == WtStatus::Queued {
            // Leaves the GPU queue; `wt resume` queues it again.
            self.gpus.dequeue(name)?;
            return Ok(self
                .db()?
                .transition(name, WtStatus::Paused, util::now(), StatusChange::default())?
                .info);
        }
        if !rec.info.status.is_live() {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!("{name} is {} (not running)", rec.info.status),
            ));
        }
        let info = self
            .db()?
            .transition(name, WtStatus::Paused, util::now(), StatusChange::default())?
            .info;
        self.stop_tasks(name);
        let _ = self.systemctl(&["stop", &name.unit()]).await;
        self.gpus.release(name);
        Ok(info)
    }

    pub async fn resume(self: &Arc<Self>, name: &WtName) -> Result<WtInfo, RpcError> {
        let _guard = self.lifecycle.lock().await;
        self.resume_locked(name).await
    }

    pub(crate) async fn resume_locked(self: &Arc<Self>, name: &WtName) -> Result<WtInfo, RpcError> {
        let rec = self.db()?.get(name)?;
        if rec.info.status == WtStatus::Queued {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!("{name} is queued for a GPU and starts when one is free"),
            ));
        }
        if !rec.info.status.can_become(WtStatus::Running) || rec.info.status == WtStatus::Creating {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!(
                    "{name} is {}; only paused, failed or budget_exceeded worktrees resume",
                    rec.info.status
                ),
            ));
        }
        if !rec.info.path.exists() {
            return Err(failed(format!(
                "{name} has no checkout at {}",
                rec.info.path.display()
            )));
        }
        if self.gpu_admit(&rec, true).await? == crate::gpu::Admission::Queued {
            return self.mark_queued(name);
        }
        if let Err(e) = self.start_agent(&rec, true).await {
            self.gpus.release(name);
            return Err(e);
        }
        let change = StatusChange {
            boot_id: Some(self.boot_id.clone()),
            ..Default::default()
        };
        Ok(self
            .db()?
            .transition(name, WtStatus::Running, util::now(), change)?
            .info)
    }

    // ----------------------------------------------------------------- rm

    pub async fn rm(self: &Arc<Self>, name: &WtName) -> Result<(), RpcError> {
        let _guard = self.lifecycle.lock().await;
        let rec = self.db()?.get(name)?;
        let prefix = format!("{name}/");
        let children: Vec<String> = self
            .db()?
            .list()?
            .into_iter()
            .map(|r| r.info.name.to_string())
            .filter(|n| n.starts_with(&prefix))
            .collect();
        if !children.is_empty() {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!("remove child worktrees first: {}", children.join(", ")),
            ));
        }
        self.stop_tasks(name);
        let _ = self.systemctl(&["stop", &name.unit()]).await;

        let wt_dir = self.wt_dir(name);
        if wt_dir.exists() {
            let snap_dir = self.cfg.snapshots_dir().join(name.id());
            std::fs::create_dir_all(&snap_dir).map_err(io_failed("creating snapshot dir"))?;
            let snap = snap_dir.join(format!("removed-{}", util::now()));
            self.btrfs(&[
                "subvolume",
                "snapshot",
                "-r",
                &wt_dir.to_string_lossy(),
                &snap.to_string_lossy(),
            ])
            .await?;
            if rec.info.path.exists() {
                let src = rec.info.path.to_string_lossy().into_owned();
                if let Err(e) = self
                    .git_out(&rec.info.repo, &["worktree", "remove", "--force", &src])
                    .await
                {
                    tracing::warn!(%name, error = %e.message, "git worktree remove");
                }
            }
            self.btrfs(&["subvolume", "delete", &wt_dir.to_string_lossy()])
                .await?;
        }
        let _ = self.git_out(&rec.info.repo, &["worktree", "prune"]).await;
        let _ = std::fs::remove_dir_all(self.state_dir(name));
        let _ = std::fs::remove_dir_all(self.cfg.wt_proxy_dir(&name.id()));
        // Snapshot files stay (retention, M7); their rows go with the worktree
        // so a new worktree of the same name starts with an empty list.
        if let Err(e) = self.snapshots.forget(name) {
            tracing::warn!(%name, error = %e.message, "forgetting snapshot rows");
        }
        self.db()?.delete(name, util::now())?;
        let _ = self.gpus.dequeue(name);
        self.gpus.release(name);
        Ok(())
    }

    // --------------------------------------------------------- send/attach

    pub(crate) fn require_live(&self, name: &WtName) -> Result<WtRecord, RpcError> {
        let rec = self.db()?.get(name)?;
        if !rec.info.status.is_live() {
            return Err(api_err(
                error_code::INVALID_STATE,
                format!("{name} is {}; resume it first", rec.info.status),
            ));
        }
        Ok(rec)
    }

    pub(crate) async fn shim_connect(
        &self,
        name: &WtName,
        hello: &Hello,
    ) -> Result<UnixStream, RpcError> {
        let mut stream = UnixStream::connect(self.cfg.shim_socket(&name.id()))
            .await
            .map_err(|e| failed(format!("cannot reach the agent of {name}: {e}")))?;
        let mut line = serde_json::to_vec(hello).map_err(|e| failed(e.to_string()))?;
        line.push(b'\n');
        stream
            .write_all(&line)
            .await
            .map_err(io_failed("writing to shim"))?;
        Ok(stream)
    }

    pub async fn send(&self, name: &WtName, message: String) -> Result<(), RpcError> {
        self.require_live(name)?;
        let mut stream = self
            .shim_connect(
                name,
                &Hello::Send {
                    data: message,
                    submit: true,
                },
            )
            .await?;
        // The shim closes after typing; wait so `send` returns when done.
        let mut sink = Vec::new();
        let _ = tokio::time::timeout(
            Duration::from_secs(5),
            tokio::io::AsyncReadExt::read_to_end(&mut stream, &mut sink),
        )
        .await;
        self.db()?
            .add_event(name, util::now(), "send", "message sent to agent")?;
        Ok(())
    }

    pub async fn attach(
        &self,
        name: &WtName,
        rows: u16,
        cols: u16,
    ) -> Result<UnixStream, RpcError> {
        self.require_live(name)?;
        self.shim_connect(name, &Hello::Attach { rows, cols }).await
    }

    // --------------------------------------------------------- list/logs

    pub async fn list(&self) -> Result<Vec<WtSummary>, RpcError> {
        let records = self.db()?.list()?;
        let mut changes = Vec::with_capacity(records.len());
        for rec in &records {
            changes.push(self.changes(rec).await);
        }
        let with_changes: Vec<_> = records
            .iter()
            .zip(&changes)
            .filter_map(|(r, c)| {
                c.as_ref()
                    .map(|c| (r.info.name.clone(), r.info.repo.clone(), c))
            })
            .collect();
        let mut conflicts = crate::changes::conflicts(&with_changes);
        let costs: HashMap<WtName, Option<f64>> = self.costs().into_iter().collect();
        Ok(records
            .into_iter()
            .zip(changes)
            .map(|(rec, changes)| WtSummary {
                conflicts: conflicts.remove(&rec.info.name).unwrap_or_default(),
                cost_usd: costs.get(&rec.info.name).copied().flatten(),
                info: rec.info,
                changes,
            })
            .collect())
    }

    async fn changes(&self, rec: &WtRecord) -> Option<neurox_core::api::Changes> {
        if !rec.info.path.exists() {
            return None;
        }
        let numstat = self
            .git_out(&rec.info.path, &["diff", "--numstat", &rec.info.base])
            .await
            .ok()?;
        let untracked = self
            .git_out(
                &rec.info.path,
                &["ls-files", "--others", "--exclude-standard"],
            )
            .await
            .unwrap_or_default();
        Some(crate::changes::parse(&numstat, &untracked))
    }

    pub async fn logs(&self, p: WtLogsParams) -> Result<WtLogChunk, RpcError> {
        let (status, events) = {
            let db = self.db()?;
            (
                db.get(&p.name)?.info.status,
                db.events(&p.name, p.after_event)?,
            )
        };
        let (transcript, next_offset) = match p.transcript_offset {
            None => (None, 0),
            Some(offset) => {
                let (text, next) = read_chunk(&self.transcript(&p.name), offset).await;
                (Some(text), next)
            }
        };
        Ok(WtLogChunk {
            status,
            events,
            transcript,
            next_offset,
        })
    }

    // -------------------------------------------------------------- agents

    fn agent_info(&self, adapter: &dyn neurox_adapters::Adapter) -> Result<AgentInfo, RpcError> {
        let default = self.db()?.setting("agent.default")?.value;
        Ok(AgentInfo {
            name: adapter.name().to_owned(),
            description: adapter.description().to_owned(),
            needs_login: adapter.needs_login(),
            logged_in: self.secrets.exists(adapter.name()),
            is_default: default == adapter.name(),
        })
    }

    fn adapter(agent: &str) -> Result<&'static dyn neurox_adapters::Adapter, RpcError> {
        neurox_adapters::get(agent)
            .ok_or_else(|| api_err(RpcError::INVALID_PARAMS, format!("unknown agent {agent:?}")))
    }

    pub fn agent_login(
        &self,
        agent: &str,
        credential: &neurox_core::api::Secret,
    ) -> Result<AgentInfo, RpcError> {
        let adapter = Self::adapter(agent)?;
        if !adapter.needs_login() {
            return Err(api_err(
                RpcError::INVALID_PARAMS,
                format!("agent {agent} needs no login"),
            ));
        }
        let value = credential.expose().trim();
        if value.is_empty() || value.chars().any(char::is_whitespace) {
            return Err(api_err(
                RpcError::INVALID_PARAMS,
                "credential is empty or contains whitespace",
            ));
        }
        self.secrets
            .store(agent, &neurox_core::api::Secret::new(value))
            .map_err(io_failed("storing credential"))?;
        tracing::info!(agent, "agent credential stored");
        self.agent_info(adapter)
    }

    pub fn agent_logout(&self, agent: &str) -> Result<AgentInfo, RpcError> {
        let adapter = Self::adapter(agent)?;
        self.secrets
            .remove(agent)
            .map_err(io_failed("removing credential"))?;
        self.agent_info(adapter)
    }

    pub fn agent_list(&self) -> Result<Vec<AgentInfo>, RpcError> {
        neurox_adapters::all()
            .into_iter()
            .map(|a| self.agent_info(a))
            .collect()
    }

    // -------------------------------------------------------------- config

    pub fn config_get(&self, key: Option<&str>) -> Result<Vec<ConfigEntry>, RpcError> {
        let db = self.db()?;
        Ok(match key {
            Some(key) => vec![db.setting(key)?],
            None => db.settings()?,
        })
    }

    pub fn config_set(&self, key: &str, value: &str) -> Result<ConfigEntry, RpcError> {
        Ok(self.db()?.set_setting(key, value)?)
    }

    // ------------------------------------------------------------ recovery

    /// Reconciles the database with reality after an agentd (re)start
    /// (docs/spec.md §6 "상태 저장과 복구").
    pub async fn recover(self: &Arc<Self>) -> Result<(), RpcError> {
        let _guard = self.lifecycle.lock().await;
        let auto_resume = self.db()?.setting("wt.auto_resume")?.value == "true";
        let records = self.db()?.list()?;
        for rec in records {
            let name = rec.info.name.clone();
            let status = rec.info.status;
            if !(status.is_live() || status == WtStatus::Creating) {
                continue;
            }
            let socket = self.cfg.shim_socket(&name.id());
            if status.is_live() && UnixStream::connect(&socket).await.is_ok() {
                self.start_proxy(&name).await?;
                crate::agent_server::start(self, &name)?;
                self.start_monitor(name.clone())?;
                self.db()?.add_event(
                    &name,
                    util::now(),
                    "recovered",
                    "agentd reattached to the running agent",
                )?;
                tracing::info!(%name, "reattached");
                continue;
            }
            let now = util::now();
            if status == WtStatus::Creating {
                let change = StatusChange {
                    error: Some("interrupted while creating".to_owned()),
                    ..Default::default()
                };
                self.db()?
                    .transition(&name, WtStatus::Failed, now, change)?;
                continue;
            }
            if rec.boot_id.as_deref() != Some(self.boot_id.as_str()) {
                self.db()?
                    .transition(&name, WtStatus::Paused, now, StatusChange::default())?;
                self.db()?
                    .add_event(&name, now, "reboot", "paused after reboot")?;
                if auto_resume {
                    if let Err(e) = self.resume_locked(&name).await {
                        tracing::warn!(%name, error = %e.message, "auto resume failed");
                    }
                }
                continue;
            }
            let code = ExitRecord::read(&self.exit_file(&name)).map(|r| r.code);
            self.agent_exited(&name, code).await;
        }
        Ok(())
    }
}

fn write_private(path: &Path, data: &[u8]) -> std::io::Result<()> {
    use std::io::Write;
    use std::os::unix::fs::OpenOptionsExt;
    let tmp = path.with_extension("tmp");
    let _ = std::fs::remove_file(&tmp);
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)?;
    file.write_all(data)?;
    std::fs::rename(tmp, path)
}

/// Reads up to [`LOG_CHUNK`] bytes from `offset`; returns text and next offset.
async fn read_chunk(path: &Path, offset: u64) -> (String, u64) {
    use tokio::io::{AsyncReadExt, AsyncSeekExt};
    let Ok(mut file) = tokio::fs::File::open(path).await else {
        return (String::new(), offset);
    };
    if file.seek(std::io::SeekFrom::Start(offset)).await.is_err() {
        return (String::new(), offset);
    }
    let mut buf = Vec::new();
    let n = (&mut file)
        .take(LOG_CHUNK)
        .read_to_end(&mut buf)
        .await
        .unwrap_or(0);
    (
        String::from_utf8_lossy(&buf).into_owned(),
        offset + n as u64,
    )
}

/// Copies bytes between an upgraded API connection and a shim attach stream
/// until either side closes.
pub async fn relay<C>(mut client: C, mut shim: UnixStream)
where
    C: tokio::io::AsyncRead + tokio::io::AsyncWrite + Unpin,
{
    let _ = tokio::io::copy_bidirectional(&mut client, &mut shim).await;
}
