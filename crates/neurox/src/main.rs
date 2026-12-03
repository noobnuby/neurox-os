//! `neurox`: command line client for agentd (docs/spec.md §12).

mod atspi;
mod browser;
mod cdp;
mod client;
mod cmd_approve;
mod cmd_deps;
mod cmd_mcp;
mod cmd_project;
mod cmd_project_ext;
mod cmd_review;
mod cmd_screen;
mod cmd_secret;
mod cmd_snap;
mod cmd_sys;
mod cmd_update;
mod cmd_usage;
mod display;
mod format;
mod mcp_serve;
mod terminal;

use std::io::{IsTerminal, Read, Write};
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::time::Duration;

use anyhow::{bail, Context};
use clap::{CommandFactory, Parser, Subcommand};
use neurox_core::api::*;
use neurox_core::exit;
use neurox_core::names::WtName;
use neurox_core::paths::{resolve_socket_path, SOCKET_ENV};
use neurox_core::rpc::RpcError;
use neurox_core::stream::{self, Frame};
use serde::Serialize;
use tokio::net::UnixStream;

/// How long to wait for agentd before reporting it unreachable.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(2);

type Client = client::Client<UnixStream>;

/// Neurox OS command line.
#[derive(Debug, Parser)]
#[command(name = "neurox", about, disable_version_flag = true)]
struct Cli {
    /// Print the version of neurox and of the running agentd.
    #[arg(short = 'V', long)]
    version: bool,

    /// Print machine-readable JSON instead of tables.
    #[arg(long, global = true)]
    json: bool,

    /// Path of the agentd API socket.
    #[arg(long, global = true, env = SOCKET_ENV)]
    socket: Option<PathBuf>,

    #[command(subcommand)]
    command: Option<Command>,
}

#[derive(Debug, Subcommand)]
enum Command {
    /// Worktrees: isolated environments, one agent each.
    #[command(subcommand, name = "wt", visible_alias = "worktree")]
    Wt(WtCmd),
    /// Agent credentials.
    #[command(subcommand)]
    Agent(AgentCmd),
    /// User settings.
    #[command(subcommand)]
    Config(ConfigCmd),
    /// System state, events and usage.
    #[command(subcommand, name = "sys", visible_alias = "system")]
    Sys(SysCmd),
    /// Checkpoints.
    #[command(subcommand, name = "snap", visible_alias = "snapshot")]
    Snap(SnapCmd),
    /// Review a worktree's changes.
    #[command(subcommand)]
    Review(ReviewCmd),
    /// Approval requests and policy.
    #[command(subcommand)]
    Approve(ApproveCmd),
    /// Project settings.
    #[command(subcommand)]
    Project(ProjectCmd),
    /// Secrets held only by agentd (tokens, API keys).
    #[command(subcommand)]
    Secret(SecretCmd),
    /// The built-in MCP server and the MCP call log.
    #[command(subcommand)]
    Mcp(McpCmd),
    /// Look at a worktree's virtual display.
    #[command(subcommand)]
    Screen(ScreenCmd),
}

#[derive(Debug, Subcommand)]
enum ScreenCmd {
    /// Save a screenshot as PNG.
    Capture {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// Output file (default: <name>-<unix time>.png here).
        #[arg(short, long)]
        output: Option<PathBuf>,
    },
    /// VNC on 127.0.0.1 (reach it over `ssh -L`) until Ctrl-C.
    View {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// Allow keyboard and mouse input (default: view only).
        #[arg(long)]
        control: bool,
    },
}

#[derive(Debug, Subcommand)]
enum McpCmd {
    /// Built-in MCP server on stdio (run by agents inside their sandbox).
    Serve,
    /// Recorded MCP tool calls, newest first.
    Log {
        /// Only this worktree (and its children).
        #[arg(long, value_parser = parse_name)]
        wt: Option<WtName>,
        #[arg(long)]
        limit: Option<u32>,
    },
}

#[derive(Debug, Subcommand)]
enum SysCmd {
    /// Resources, GPU and recent anomalies.
    Status,
    /// System events (OOM kills, disk, pressure, kernel errors...).
    Events {
        /// Start time: Unix seconds or a duration ago such as 30m, 2h, 1d.
        #[arg(long)]
        since: Option<String>,
        /// Only events of this worktree.
        #[arg(long, value_parser = parse_name)]
        worktree: Option<WtName>,
        #[arg(long)]
        limit: Option<u32>,
    },
    /// Tokens and cost per worktree and agent.
    Usage {
        /// Unix seconds or a duration ago such as 30m, 2h, 7d.
        #[arg(long)]
        since: Option<String>,
        #[arg(long)]
        until: Option<String>,
    },
    /// Free disk space: old snapshots, removed worktrees, unused
    /// dependency profiles, unreferenced Nix store paths.
    Gc {
        /// Only list what would be removed.
        #[arg(long)]
        dry_run: bool,
    },
    /// Copy settings, the database and project files (optionally
    /// snapshots and the encrypted secrets) into a directory.
    Backup {
        /// Directory to write `neurox-backup-<time>/` into.
        #[arg(long)]
        to: PathBuf,
        /// Also export snapshots (`btrfs send` streams).
        #[arg(long)]
        snapshots: bool,
        /// Also copy the encrypted secret store (never its master key).
        #[arg(long)]
        include_secrets: bool,
    },
    /// Install a new system that boots once; it becomes the default only
    /// after its boot check passes (A/B update).
    Update {
        /// Show the last or current update instead.
        #[arg(long, conflicts_with_all = ["flake", "system", "stop", "wait", "refuse", "timeout", "reboot"])]
        status: bool,
        /// Flake to build `nixosConfigurations.<host>` from (default:
        /// update_flake in neurox.toml).
        #[arg(long, conflicts_with = "system")]
        flake: Option<String>,
        /// An already built system (store path or `./result`), for offline
        /// updates.
        #[arg(long)]
        system: Option<PathBuf>,
        /// Stop running worktrees first.
        #[arg(long, conflicts_with_all = ["wait", "refuse"])]
        stop: bool,
        /// Wait until no worktree is running (default without a terminal).
        #[arg(long, conflicts_with = "refuse")]
        wait: bool,
        /// Fail if a worktree is running.
        #[arg(long)]
        refuse: bool,
        /// Give up waiting for worktrees after this many seconds.
        #[arg(long, value_name = "SECS")]
        timeout: Option<u64>,
        /// Reboot into the new system right away.
        #[arg(long)]
        reboot: bool,
    },
    /// Make the previous NixOS generation the default boot entry.
    Rollback {
        #[arg(short, long)]
        yes: bool,
        /// Reboot right away.
        #[arg(long)]
        reboot: bool,
    },
}

#[derive(Debug, Subcommand)]
enum SnapCmd {
    /// Snapshots of a worktree, newest first.
    List {
        #[arg(value_parser = parse_name)]
        name: WtName,
    },
    /// Take a snapshot now.
    Create {
        #[arg(value_parser = parse_name)]
        name: WtName,
        #[arg(long)]
        reason: Option<String>,
    },
    /// Restore files, build outputs and git state to a snapshot.
    Rollback {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// Snapshot id (default: latest).
        snapshot: Option<String>,
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum ReviewCmd {
    /// Changes against the base branch.
    Diff {
        #[arg(value_parser = parse_name)]
        name: WtName,
    },
    /// Send line-level feedback to the agent.
    Comment {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// path:line
        location: String,
        #[arg(required = true, num_args = 1..)]
        text: Vec<String>,
    },
    /// Push the branch and open a pull request (GitHub; needs GITHUB_TOKEN).
    Pr {
        #[arg(value_parser = parse_name)]
        name: WtName,
        #[arg(long)]
        title: Option<String>,
        #[arg(long)]
        body: Option<String>,
        #[arg(long)]
        draft: bool,
    },
    /// Merge the worktree branch into its base branch.
    Merge {
        /// On conflicts, ask the agent to resolve them.
        #[arg(long)]
        resolve: bool,
        #[arg(value_parser = parse_name)]
        name: WtName,
    },
}

#[derive(Debug, Subcommand)]
enum ApproveCmd {
    /// Pending requests (with --all, decided ones too).
    List {
        #[arg(long)]
        all: bool,
    },
    /// One request with its details (diff).
    Show { id: i64 },
    /// Approve a request.
    Yes {
        id: i64,
        #[arg(long)]
        note: Option<String>,
    },
    /// Deny a request.
    No {
        id: i64,
        #[arg(long)]
        note: Option<String>,
    },
    /// Show or change the approval policy.
    #[command(subcommand)]
    Policy(PolicyCmd),
}

#[derive(Debug, Subcommand)]
enum PolicyCmd {
    Get,
    /// e.g. `set git_push ask`
    Set {
        kind: String,
        decision: String,
    },
}

#[derive(Debug, Subcommand)]
enum ProjectCmd {
    /// Network policy of the project in the current directory.
    #[command(subcommand)]
    Network(NetworkCmd),
    /// Draft a project.toml from the repository (asks before saving).
    Init {
        /// Repository (default: current directory).
        repo: Option<PathBuf>,
        /// Save without asking.
        #[arg(short, long)]
        yes: bool,
    },
    /// Dependencies in [deps] and project.lock.
    #[command(subcommand)]
    Deps(DepsCmd),
    /// External MCP servers in [mcp.<name>].
    #[command(subcommand)]
    Mcp(ProjectMcpCmd),
    /// Skills agents get (system, user and project layers).
    #[command(subcommand)]
    Skill(SkillCmd),
}

#[derive(Debug, Subcommand)]
enum ProjectMcpCmd {
    /// Add or replace an MCP server, e.g. `github github-mcp@1.4`.
    Add {
        name: String,
        /// Package and version, e.g. `github-mcp@1.4`.
        package: String,
        /// Secret (from `neurox secret set`) given to this server only.
        #[arg(long = "secret", value_name = "NAME")]
        secrets: Vec<String>,
        /// Tools that run without asking (glob, e.g. `read_*`).
        #[arg(long = "allow", value_name = "PAT")]
        allow: Vec<String>,
        /// Tools that need a human's approval.
        #[arg(long = "ask", value_name = "PAT")]
        ask: Vec<String>,
        /// Tools that never run.
        #[arg(long = "deny", value_name = "PAT")]
        deny: Vec<String>,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Remove an MCP server.
    Rm {
        name: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// The project's MCP servers and their tool policies.
    List {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum SkillCmd {
    /// Copy a skill folder (with SKILL.md) into the project's skills.
    Add {
        dir: PathBuf,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Remove a project skill.
    Rm {
        name: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Every skill an agent of this project gets, by layer.
    List {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum DepsCmd {
    /// Add or change a dependency, e.g. `python 3.11`.
    Add {
        name: String,
        version: Option<String>,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Remove a dependency.
    Rm {
        name: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Show [deps] and what project.lock pins.
    List {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Resolve exact versions and hashes into project.lock.
    Lock {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum NetworkCmd {
    /// Allow a host (`example.com` or `*.example.com`).
    Allow {
        pattern: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Ask a human before connecting.
    Ask {
        pattern: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// Never connect.
    Deny {
        pattern: String,
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// The project's rules.
    List {
        #[arg(long)]
        repo: Option<PathBuf>,
    },
}

#[derive(Debug, Subcommand)]
enum SecretCmd {
    /// Store a secret (value from a hidden prompt or stdin).
    Set {
        name: String,
    },
    Rm {
        name: String,
    },
    /// Names only; values never leave agentd.
    List,
}

fn parse_name(s: &str) -> Result<WtName, String> {
    WtName::parse(s).map_err(|e| e.to_string())
}

#[derive(Debug, Subcommand)]
enum WtCmd {
    /// Create a worktree and start its agent.
    Create {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// Initial task for the agent.
        prompt: Option<String>,
        /// Agent adapter (default: config `agent.default`).
        #[arg(long)]
        agent: Option<String>,
        /// Git revision to start from (default: parent branch or HEAD).
        #[arg(long)]
        from: Option<String>,
        /// Cost limit, e.g. 5usd (enforced from M2).
        #[arg(long)]
        budget: Option<String>,
        /// Repository (default: current directory).
        #[arg(long)]
        repo: Option<PathBuf>,
    },
    /// List worktrees.
    List,
    /// Attach to the agent's terminal (detach: Ctrl-b d).
    Attach {
        #[arg(value_parser = parse_name)]
        name: WtName,
    },
    /// Send an instruction without attaching.
    Send {
        #[arg(value_parser = parse_name)]
        name: WtName,
        #[arg(required = true, num_args = 1..)]
        message: Vec<String>,
    },
    /// Show recorded events (and the terminal transcript).
    Logs {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// Keep printing new output.
        #[arg(short, long)]
        follow: bool,
        /// Include the raw terminal transcript.
        #[arg(short, long)]
        transcript: bool,
    },
    /// Stop the agent (status `paused`).
    Stop {
        #[arg(value_parser = parse_name)]
        name: WtName,
    },
    /// Restart a paused, failed or over-budget agent.
    Resume {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// New budget, e.g. 10usd (required after budget_exceeded).
        #[arg(long)]
        budget: Option<String>,
    },
    /// Delete a worktree (a snapshot and the branch are kept).
    Rm {
        #[arg(value_parser = parse_name)]
        name: WtName,
        /// Do not ask for confirmation.
        #[arg(short, long)]
        yes: bool,
    },
}

#[derive(Debug, Subcommand)]
enum AgentCmd {
    /// Store a credential for an agent (read from stdin if not a terminal).
    Login { agent: String },
    /// Remove an agent's credential.
    Logout { agent: String },
    /// List agents and their login state.
    List,
}

#[derive(Debug, Subcommand)]
enum ConfigCmd {
    /// Show one setting or all of them.
    Get { key: Option<String> },
    /// Change a setting.
    Set { key: String, value: String },
}

/// Output of `neurox --version`.
#[derive(Debug, Serialize)]
struct VersionReport {
    neurox: VersionInfo,
    /// `None` when agentd is unreachable; see `agentd_error`.
    agentd: Option<VersionInfo>,
    #[serde(skip_serializing_if = "Option::is_none")]
    agentd_error: Option<String>,
}

/// Failure to reach agentd (exit code 5).
#[derive(Debug)]
struct Unavailable(String);

impl std::fmt::Display for Unavailable {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Unavailable {}

/// Wrong usage detected after parsing (exit code 2).
#[derive(Debug)]
struct Usage(String);

impl std::fmt::Display for Usage {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Usage {}

#[tokio::main(flavor = "current_thread")]
async fn main() -> ExitCode {
    let cli = Cli::parse();
    if cli.version {
        return print_version(&cli).await;
    }
    let Some(command) = &cli.command else {
        let _ = Cli::command().print_help();
        return exit::ExitCode::Usage.into();
    };
    match run(&cli, command).await {
        Ok(code) => code.into(),
        Err(e) => {
            eprintln!("neurox: {e:#}");
            exit_code_for(&e).into()
        }
    }
}

fn exit_code_for(e: &anyhow::Error) -> exit::ExitCode {
    if e.downcast_ref::<Unavailable>().is_some() {
        return exit::ExitCode::AgentdUnavailable;
    }
    if e.downcast_ref::<Usage>().is_some() {
        return exit::ExitCode::Usage;
    }
    match e.downcast_ref::<RpcError>().map(|r| r.code) {
        Some(RpcError::INVALID_PARAMS) => exit::ExitCode::Usage,
        Some(error_code::APPROVAL_DENIED) => exit::ExitCode::ApprovalDenied,
        Some(error_code::BUDGET_EXCEEDED) => exit::ExitCode::BudgetExceeded,
        _ => exit::ExitCode::Failure,
    }
}

fn socket(cli: &Cli) -> PathBuf {
    resolve_socket_path(cli.socket.as_deref(), None)
}

async fn connect(cli: &Cli) -> anyhow::Result<Client> {
    let path = socket(cli);
    match tokio::time::timeout(CONNECT_TIMEOUT, client::connect(&path)).await {
        Ok(Ok(client)) => Ok(client),
        Ok(Err(e)) => Err(Unavailable(format!(
            "cannot connect to agentd at {}: {e}",
            path.display()
        ))
        .into()),
        Err(_) => Err(Unavailable(format!(
            "timed out connecting to agentd at {}",
            path.display()
        ))
        .into()),
    }
}

/// `--repo` made absolute, or the current directory.
fn repo_or_cwd(repo: &Option<PathBuf>) -> anyhow::Result<PathBuf> {
    Ok(match repo {
        Some(repo) => std::path::absolute(repo)?,
        None => std::env::current_dir()?,
    })
}

fn print_json<T: Serialize>(value: &T) -> anyhow::Result<()> {
    println!("{}", serde_json::to_string(value)?);
    Ok(())
}

async fn run(cli: &Cli, command: &Command) -> anyhow::Result<exit::ExitCode> {
    // Inside the sandbox: the agent socket only, never the control API.
    if let Command::Mcp(McpCmd::Serve) = command {
        mcp_serve::run().await?;
        return Ok(exit::ExitCode::Success);
    }
    let mut c = connect(cli).await?;
    match command {
        Command::Wt(cmd) => wt(cli, &mut c, cmd).await?,
        Command::Agent(cmd) => agent(cli, &mut c, cmd).await?,
        Command::Config(cmd) => config(cli, &mut c, cmd).await?,
        Command::Sys(cmd) => match cmd {
            SysCmd::Status => cmd_sys::status(cli.json, &mut c).await?,
            SysCmd::Events {
                since,
                worktree,
                limit,
            } => {
                cmd_sys::events(cli.json, &mut c, since.as_deref(), worktree.clone(), *limit)
                    .await?
            }
            SysCmd::Usage { since, until } => {
                cmd_usage::usage(cli.json, &mut c, since.as_deref(), until.as_deref()).await?
            }
            SysCmd::Gc { dry_run } => cmd_sys::gc(cli.json, &mut c, *dry_run).await?,
            SysCmd::Backup {
                to,
                snapshots,
                include_secrets,
            } => cmd_sys::backup(cli.json, &mut c, to, *snapshots, *include_secrets).await?,
            SysCmd::Update { status: true, .. } => cmd_update::status(cli.json, &mut c).await?,
            SysCmd::Update {
                flake,
                system,
                stop,
                wait,
                refuse,
                timeout,
                reboot,
                ..
            } => {
                let running = match (stop, wait, refuse) {
                    (true, _, _) => cmd_update::RunningChoice::Given(RunningWorktrees::Stop),
                    (_, true, _) => cmd_update::RunningChoice::Given(RunningWorktrees::Wait),
                    (_, _, true) => cmd_update::RunningChoice::Given(RunningWorktrees::Refuse),
                    _ => cmd_update::RunningChoice::Ask,
                };
                let args = cmd_update::UpdateArgs {
                    flake: flake.clone(),
                    system: system.clone(),
                    running,
                    timeout_secs: *timeout,
                    reboot: *reboot,
                };
                cmd_update::update(cli.json, &mut c, args).await?
            }
            SysCmd::Rollback { yes, reboot } => {
                if !yes {
                    confirm(&format!(
                        "Make the previous system generation the default boot entry{}? [y/N] ",
                        if *reboot { " and reboot now" } else { "" }
                    ))?;
                }
                cmd_update::rollback(cli.json, &mut c, *reboot).await?
            }
        },
        Command::Snap(cmd) => match cmd {
            SnapCmd::List { name } => cmd_snap::list(cli.json, &mut c, name).await?,
            SnapCmd::Create { name, reason } => {
                cmd_snap::create(cli.json, &mut c, name, reason.clone()).await?
            }
            SnapCmd::Rollback {
                name,
                snapshot,
                yes,
            } => {
                if !yes {
                    confirm(&format!(
                        "Roll back {name} to {}? Changes since then are lost (a snapshot of them is kept only if you take one). [y/N] ",
                        snapshot.as_deref().unwrap_or("the latest snapshot")
                    ))?;
                }
                cmd_snap::rollback(cli.json, &mut c, name, snapshot.clone()).await?
            }
        },
        Command::Review(cmd) => match cmd {
            ReviewCmd::Diff { name } => cmd_review::diff(cli.json, &mut c, name).await?,
            ReviewCmd::Comment {
                name,
                location,
                text,
            } => cmd_review::comment(cli.json, &mut c, name, location, &text.join(" ")).await?,
            ReviewCmd::Pr {
                name,
                title,
                body,
                draft,
            } => {
                cmd_review::pr(cli.json, &mut c, name, title.clone(), body.clone(), *draft).await?
            }
            ReviewCmd::Merge { resolve, name } => {
                return cmd_review::merge(cli.json, &mut c, name, *resolve).await;
            }
        },
        Command::Approve(cmd) => match cmd {
            ApproveCmd::List { all } => cmd_approve::list(cli.json, &mut c, *all).await?,
            ApproveCmd::Show { id } => cmd_approve::show(cli.json, &mut c, *id).await?,
            ApproveCmd::Yes { id, note } => {
                cmd_approve::decide(cli.json, &mut c, *id, true, note.clone()).await?
            }
            ApproveCmd::No { id, note } => {
                cmd_approve::decide(cli.json, &mut c, *id, false, note.clone()).await?
            }
            ApproveCmd::Policy(PolicyCmd::Get) => cmd_approve::policy_get(cli.json, &mut c).await?,
            ApproveCmd::Policy(PolicyCmd::Set { kind, decision }) => {
                let kind = ApprovalKind::parse(kind)
                    .ok_or_else(|| Usage(format!("unknown kind {kind:?}")))?;
                let decision = Decision::parse(decision).ok_or_else(|| {
                    Usage(format!("expected allow, ask or deny, not {decision:?}"))
                })?;
                cmd_approve::policy_set(cli.json, &mut c, kind, decision).await?
            }
        },
        Command::Project(ProjectCmd::Init { repo, yes }) => {
            let repo = match repo {
                Some(repo) => std::path::absolute(repo)?,
                None => std::env::current_dir()?,
            };
            cmd_deps::init(cli.json, &mut c, repo, *yes).await?
        }
        Command::Project(ProjectCmd::Deps(cmd)) => {
            let here = |repo: &Option<PathBuf>| -> anyhow::Result<PathBuf> {
                Ok(match repo {
                    Some(repo) => std::path::absolute(repo)?,
                    None => std::env::current_dir()?,
                })
            };
            match cmd {
                DepsCmd::Add {
                    name,
                    version,
                    repo,
                } => {
                    cmd_deps::deps_add(cli.json, &mut c, here(repo)?, name, version.clone()).await?
                }
                DepsCmd::Rm { name, repo } => {
                    cmd_deps::deps_rm(cli.json, &mut c, here(repo)?, name).await?
                }
                DepsCmd::List { repo } => {
                    cmd_deps::deps_list(cli.json, &mut c, here(repo)?).await?
                }
                DepsCmd::Lock { repo } => {
                    cmd_deps::deps_lock(cli.json, &mut c, here(repo)?).await?
                }
            }
        }
        Command::Project(ProjectCmd::Mcp(cmd)) => match cmd {
            ProjectMcpCmd::Add {
                name,
                package,
                secrets,
                allow,
                ask,
                deny,
                repo,
            } => {
                let params = McpAddParams {
                    repo: repo_or_cwd(repo)?,
                    name: name.clone(),
                    package: package.clone(),
                    secrets: secrets.clone(),
                    allow: allow.clone(),
                    ask: ask.clone(),
                    deny: deny.clone(),
                };
                cmd_project_ext::mcp_add(cli.json, &mut c, params).await?
            }
            ProjectMcpCmd::Rm { name, repo } => {
                cmd_project_ext::mcp_rm(cli.json, &mut c, repo_or_cwd(repo)?, name).await?
            }
            ProjectMcpCmd::List { repo } => {
                cmd_project_ext::mcp_list(cli.json, &mut c, repo_or_cwd(repo)?).await?
            }
        },
        Command::Project(ProjectCmd::Skill(cmd)) => match cmd {
            SkillCmd::Add { dir, repo } => {
                let dir = std::path::absolute(dir)?;
                cmd_project_ext::skill_add(cli.json, &mut c, repo_or_cwd(repo)?, dir).await?
            }
            SkillCmd::Rm { name, repo } => {
                cmd_project_ext::skill_rm(cli.json, &mut c, repo_or_cwd(repo)?, name).await?
            }
            SkillCmd::List { repo } => {
                cmd_project_ext::skill_list(cli.json, &mut c, repo_or_cwd(repo)?).await?
            }
        },
        Command::Project(ProjectCmd::Network(cmd)) => {
            let (decision, pattern, repo) = match cmd {
                NetworkCmd::Allow { pattern, repo } => (Some(Decision::Allow), Some(pattern), repo),
                NetworkCmd::Ask { pattern, repo } => (Some(Decision::Ask), Some(pattern), repo),
                NetworkCmd::Deny { pattern, repo } => (Some(Decision::Deny), Some(pattern), repo),
                NetworkCmd::List { repo } => (None, None, repo),
            };
            let repo = match repo {
                Some(repo) => std::path::absolute(repo)?,
                None => std::env::current_dir()?,
            };
            match (decision, pattern) {
                (Some(decision), Some(pattern)) => {
                    cmd_project::network_set(cli.json, &mut c, repo, pattern, decision).await?
                }
                _ => cmd_project::network_list(cli.json, &mut c, repo).await?,
            }
        }
        Command::Secret(cmd) => match cmd {
            SecretCmd::Set { name } => {
                let value = read_credential(name, None)?;
                if value.is_empty() {
                    return Err(Usage("no value given".into()).into());
                }
                cmd_secret::set(cli.json, &mut c, name, value).await?
            }
            SecretCmd::Rm { name } => cmd_secret::rm(cli.json, &mut c, name).await?,
            SecretCmd::List => cmd_secret::list(cli.json, &mut c).await?,
        },
        Command::Mcp(McpCmd::Log { wt, limit }) => {
            cmd_mcp::log(cli.json, &mut c, wt.clone(), *limit).await?
        }
        Command::Mcp(McpCmd::Serve) => {}
        Command::Screen(ScreenCmd::Capture { name, output }) => {
            cmd_screen::capture(cli.json, &mut c, name, output.as_deref()).await?
        }
        Command::Screen(ScreenCmd::View { name, control }) => {
            cmd_screen::view(cli.json, c, name, *control).await?
        }
    }
    Ok(exit::ExitCode::Success)
}

fn print_info(cli: &Cli, info: &WtInfo, verb: &str) -> anyhow::Result<()> {
    if cli.json {
        return print_json(info);
    }
    println!("{verb} {} ({}) — {}", info.name, info.agent, info.status);
    println!("  branch  {}", info.branch);
    println!("  path    {}", info.path.display());
    if info.status.is_live() {
        println!(
            "  attach  neurox wt attach {}   (detach: Ctrl-b d)",
            info.name
        );
    }
    Ok(())
}

async fn wt(cli: &Cli, c: &mut Client, cmd: &WtCmd) -> anyhow::Result<()> {
    match cmd {
        WtCmd::Create {
            name,
            prompt,
            agent,
            from,
            budget,
            repo,
        } => {
            let repo = match repo {
                Some(repo) => std::path::absolute(repo)?,
                None => std::env::current_dir()?,
            };
            let info = c
                .call::<WtCreate>(WtCreateParams {
                    name: name.clone(),
                    prompt: prompt.clone(),
                    agent: agent.clone(),
                    from: from.clone(),
                    budget: budget.clone(),
                    repo,
                })
                .await?;
            print_info(cli, &info, "created")?;
        }
        WtCmd::List => {
            let rows = c.call::<WtList>(()).await?;
            if cli.json {
                print_json(&rows)?;
            } else if rows.is_empty() {
                println!("no worktrees; create one with `neurox wt create <name> [prompt]`");
            } else {
                print!("{}", format::wt_table(&rows, now()));
            }
        }
        WtCmd::Attach { name } => {
            // Takes over the terminal and exits the process itself.
            let c = connect(cli).await?;
            attach(c, name).await?;
        }
        WtCmd::Send { name, message } => {
            c.call::<WtSend>(WtSendParams {
                name: name.clone(),
                message: message.join(" "),
            })
            .await?;
            if cli.json {
                print_json(&serde_json::json!({"sent": true}))?;
            }
        }
        WtCmd::Logs {
            name,
            follow,
            transcript,
        } => logs(cli, c, name, *follow, *transcript).await?,
        WtCmd::Stop { name } => {
            let info = c.call::<WtStop>(WtRef { name: name.clone() }).await?;
            print_info(cli, &info, "stopped")?;
        }
        WtCmd::Resume { name, budget } => {
            let info = c
                .call::<WtResume>(WtResumeParams {
                    name: name.clone(),
                    budget: budget.clone(),
                })
                .await?;
            print_info(cli, &info, "resumed")?;
        }
        WtCmd::Rm { name, yes } => {
            if !yes {
                confirm(&format!(
                    "Remove worktree {name}? A snapshot and its branch are kept. [y/N] "
                ))?;
            }
            c.call::<WtRm>(WtRef { name: name.clone() }).await?;
            if cli.json {
                print_json(&serde_json::json!({"removed": name}))?;
            } else {
                println!("removed {name}");
            }
        }
    }
    Ok(())
}

/// Irreversible commands ask first (docs/spec.md §12); `--yes` skips it.
fn confirm(question: &str) -> anyhow::Result<()> {
    if !std::io::stdin().is_terminal() {
        return Err(Usage("refusing to continue without confirmation; pass --yes".into()).into());
    }
    eprint!("{question}");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    if matches!(answer.trim(), "y" | "Y" | "yes") {
        Ok(())
    } else {
        bail!("cancelled")
    }
}

fn now() -> i64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(0))
        .unwrap_or(0)
}

async fn logs(
    cli: &Cli,
    c: &mut Client,
    name: &WtName,
    follow: bool,
    transcript: bool,
) -> anyhow::Result<()> {
    let mut after_event = 0;
    let mut offset = 0;
    loop {
        let chunk = c
            .call::<WtLogs>(WtLogsParams {
                name: name.clone(),
                after_event,
                transcript_offset: transcript.then_some(offset),
            })
            .await?;
        if cli.json {
            print_json(&chunk)?;
        } else {
            for event in &chunk.events {
                println!(
                    "{}  {:<9} {}",
                    format::timestamp(event.ts),
                    event.kind,
                    event.message
                );
            }
            if let Some(text) = &chunk.transcript {
                print!("{text}");
                std::io::stdout().flush()?;
            }
        }
        if let Some(last) = chunk.events.last() {
            after_event = last.id;
        }
        let got_more = chunk.next_offset > offset;
        offset = chunk.next_offset;
        if !follow {
            if got_more && transcript {
                continue; // drain the whole transcript
            }
            return Ok(());
        }
        if !got_more {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }
}

async fn attach(mut c: Client, name: &WtName) -> anyhow::Result<()> {
    if !terminal::stdin_is_tty() {
        return Err(
            Usage("attach needs a terminal; use `wt send` and `wt logs` instead".into()).into(),
        );
    }
    let (rows, cols) = terminal::size();
    c.call::<WtAttach>(WtAttachParams {
        name: name.clone(),
        rows,
        cols,
    })
    .await?;
    let (mut reader, mut writer) = c.into_parts();
    eprint!("[neurox] attached to {name} — detach with Ctrl-b d\r\n");
    let guard = terminal::RawGuard::enable().context("switching the terminal to raw mode")?;

    // stdin is read on its own thread; it may stay blocked after detach,
    // so the process exits explicitly below.
    let (keys_tx, mut keys) = tokio::sync::mpsc::channel::<Vec<u8>>(16);
    std::thread::spawn(move || {
        let mut stdin = std::io::stdin();
        let mut buf = [0u8; 4096];
        while let Ok(n) = stdin.read(&mut buf) {
            if n == 0 || keys_tx.blocking_send(buf[..n].to_vec()).is_err() {
                break;
            }
        }
    });
    let mut winch = tokio::signal::unix::signal(tokio::signal::unix::SignalKind::window_change())?;
    let mut detector = terminal::DetachDetector::default();
    let mut stdout = std::io::stdout();
    let message = loop {
        tokio::select! {
            frame = stream::read_frame(&mut reader) => match frame {
                Ok(Some(Frame::Data(data))) => {
                    stdout.write_all(&data)?;
                    stdout.flush()?;
                }
                Ok(Some(Frame::Exit(code))) => break format!("agent exited with code {code}"),
                Ok(Some(Frame::Resize { .. })) => {}
                Ok(None) | Err(_) => break "connection closed".to_owned(),
            },
            keys = keys.recv() => {
                let Some(keys) = keys else { break "input closed".to_owned() };
                let (forward, detach) = detector.feed(&keys);
                if !forward.is_empty() {
                    stream::write_frame(&mut writer, &Frame::Data(forward)).await?;
                }
                if detach {
                    break "detached".to_owned();
                }
            },
            _ = winch.recv() => {
                let (rows, cols) = terminal::size();
                stream::write_frame(&mut writer, &Frame::Resize { rows, cols }).await?;
            }
        }
    };
    drop(guard);
    eprintln!("\r\n[neurox] {message} ({name})");
    std::process::exit(0);
}

fn read_credential(agent: &str, notice: Option<&str>) -> anyhow::Result<String> {
    if terminal::stdin_is_tty() {
        if let Some(notice) = notice {
            eprintln!("{notice}");
        }
        Ok(terminal::read_hidden(&format!("{agent} credential: "))?)
    } else {
        let mut value = String::new();
        std::io::stdin().read_to_string(&mut value)?;
        Ok(value.trim().to_owned())
    }
}

async fn agent(cli: &Cli, c: &mut Client, cmd: &AgentCmd) -> anyhow::Result<()> {
    match cmd {
        AgentCmd::Login { agent } => {
            let agents = c.call::<AgentList>(()).await?;
            if !agents.iter().any(|a| &a.name == agent) {
                return Err(Usage(format!("unknown agent {agent:?}")).into());
            }
            let notice = (agent == "claude").then_some(
                "Paste an Anthropic API key, or an OAuth token created with `claude setup-token`.\n\
                 If you use a Claude subscription, check that its terms allow this use.",
            );
            let credential = read_credential(agent, notice)?;
            if credential.is_empty() {
                return Err(Usage("no credential given".into()).into());
            }
            let info = c
                .call::<AgentLogin>(AgentLoginParams {
                    agent: agent.clone(),
                    credential: Secret::new(credential),
                })
                .await?;
            if cli.json {
                print_json(&info)?;
            } else {
                println!("logged in: {}", info.name);
            }
        }
        AgentCmd::Logout { agent } => {
            let info = c
                .call::<AgentLogout>(AgentRef {
                    agent: agent.clone(),
                })
                .await?;
            if cli.json {
                print_json(&info)?;
            } else {
                println!("logged out: {}", info.name);
            }
        }
        AgentCmd::List => {
            let agents = c.call::<AgentList>(()).await?;
            if cli.json {
                print_json(&agents)?;
            } else {
                println!(
                    "{:<8} {:<10} {:<8} DESCRIPTION",
                    "AGENT", "LOGIN", "DEFAULT"
                );
                for a in agents {
                    let login = match (a.needs_login, a.logged_in) {
                        (false, _) => "-",
                        (true, true) => "yes",
                        (true, false) => "no",
                    };
                    let default = if a.is_default { "*" } else { "" };
                    println!(
                        "{:<8} {:<10} {:<8} {}",
                        a.name, login, default, a.description
                    );
                }
            }
        }
    }
    Ok(())
}

async fn config(cli: &Cli, c: &mut Client, cmd: &ConfigCmd) -> anyhow::Result<()> {
    let entries = match cmd {
        ConfigCmd::Get { key } => {
            c.call::<ConfigGet>(ConfigGetParams { key: key.clone() })
                .await?
        }
        ConfigCmd::Set { key, value } => vec![
            c.call::<ConfigSet>(ConfigSetParams {
                key: key.clone(),
                value: value.clone(),
            })
            .await?,
        ],
    };
    if cli.json {
        print_json(&entries)?;
    } else {
        for e in entries {
            println!("{} = {}    # {}", e.key, e.value, e.description);
        }
    }
    Ok(())
}

async fn print_version(cli: &Cli) -> ExitCode {
    let socket = socket(cli);
    let (agentd, agentd_error) = match query_agentd_version(&socket).await {
        Ok(info) => (Some(info), None),
        Err(e) => (None, Some(format!("{e:#}"))),
    };
    let report = VersionReport {
        neurox: VersionInfo::current(),
        agentd,
        agentd_error,
    };
    if cli.json {
        if let Err(e) = print_json(&report) {
            eprintln!("neurox: {e}");
            return exit::ExitCode::Failure.into();
        }
    } else {
        println!(
            "neurox {} (api {})",
            report.neurox.version, report.neurox.api_version
        );
        match (&report.agentd, &report.agentd_error) {
            (Some(info), _) => println!("agentd {} (api {})", info.version, info.api_version),
            (None, Some(error)) => println!("agentd unreachable: {error}"),
            (None, None) => println!("agentd unreachable"),
        }
    }
    // `--version` describes this binary; an unreachable daemon is reported,
    // not treated as a failure (ADR 0003).
    exit::ExitCode::Success.into()
}

async fn query_agentd_version(socket: &Path) -> anyhow::Result<VersionInfo> {
    let work = async {
        let mut client = client::connect(socket)
            .await
            .map_err(|e| anyhow::anyhow!("cannot connect to {}: {e}", socket.display()))?;
        client.call::<Version>(()).await
    };
    tokio::time::timeout(CONNECT_TIMEOUT, work)
        .await
        .map_err(|_| anyhow::anyhow!("timed out after {CONNECT_TIMEOUT:?}"))?
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cli_definition_is_valid() {
        Cli::command().debug_assert();
    }

    #[test]
    fn project_mcp_and_skill_arguments() -> anyhow::Result<()> {
        let cli = Cli::try_parse_from([
            "neurox",
            "--json",
            "project",
            "mcp",
            "add",
            "github",
            "github-mcp@1.4",
            "--secret",
            "GITHUB_TOKEN",
            "--allow",
            "read_*",
            "--ask",
            "create_pr",
            "--ask",
            "push",
        ])?;
        assert!(cli.json);
        match &cli.command {
            Some(Command::Project(ProjectCmd::Mcp(ProjectMcpCmd::Add {
                name,
                package,
                secrets,
                allow,
                ask,
                deny,
                repo,
            }))) => {
                assert_eq!(
                    (name.as_str(), package.as_str()),
                    ("github", "github-mcp@1.4")
                );
                assert_eq!(secrets, &["GITHUB_TOKEN"]);
                assert_eq!(allow, &["read_*"]);
                assert_eq!(ask, &["create_pr", "push"]);
                assert!(deny.is_empty() && repo.is_none());
            }
            other => panic!("parsed as {other:?}"),
        }
        let cli = Cli::try_parse_from(["neurox", "project", "skill", "add", "./my-skill"])?;
        assert!(matches!(
            &cli.command,
            Some(Command::Project(ProjectCmd::Skill(SkillCmd::Add { dir, repo: None })))
                if dir == Path::new("./my-skill")
        ));
        for args in [
            &["neurox", "project", "skill", "list", "--repo", "/r"][..],
            &["neurox", "project", "skill", "rm", "lint"],
            &["neurox", "project", "mcp", "rm", "github"],
            &["neurox", "project", "mcp", "list"],
        ] {
            Cli::try_parse_from(args)?;
        }
        assert!(Cli::try_parse_from(["neurox", "project", "mcp", "add", "github"]).is_err());
        Ok(())
    }

    #[test]
    fn exit_codes_for_errors() {
        assert_eq!(
            exit_code_for(&Unavailable("x".into()).into()),
            exit::ExitCode::AgentdUnavailable
        );
        assert_eq!(
            exit_code_for(&Usage("x".into()).into()),
            exit::ExitCode::Usage
        );
        let rpc = RpcError::new(RpcError::INVALID_PARAMS, "bad");
        assert_eq!(exit_code_for(&rpc.into()), exit::ExitCode::Usage);
        let rpc = RpcError::new(error_code::NOT_FOUND, "missing");
        assert_eq!(exit_code_for(&rpc.into()), exit::ExitCode::Failure);
    }

    #[tokio::test]
    async fn client_talks_to_agentd_server() -> anyhow::Result<()> {
        let dir = tempfile::tempdir()?;
        let cfg = agentd::config::Config {
            state_dir: dir.path().join("state"),
            ..Default::default()
        };
        let human = agentd::util::HumanUser {
            name: "test".into(),
            uid: 0,
            gid: 0,
            home: dir.path().to_path_buf(),
        };
        let daemon = std::sync::Arc::new(agentd::daemon::Daemon::new(
            cfg,
            agentd::db::Db::open_in_memory()?,
            human,
            "/bin/false".into(),
        ));
        let (client_end, server_end) = tokio::io::duplex(4096);
        let server = tokio::spawn(agentd::server::serve_connection(server_end, daemon));
        let mut client = client::Client::new(client_end);
        assert_eq!(client.call::<Version>(()).await?, VersionInfo::current());
        let err = client
            .call::<WtStop>(WtRef {
                name: WtName::parse("missing")?,
            })
            .await
            .err()
            .ok_or_else(|| anyhow::anyhow!("expected error"))?;
        assert_eq!(
            err.downcast_ref::<RpcError>().map(|e| e.code),
            Some(error_code::NOT_FOUND)
        );
        drop(client);
        server.await??;
        Ok(())
    }
}
