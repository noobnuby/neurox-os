//! Gateway tests with a fake MCP server (`sh` speaking JSON lines), run
//! without Nix, systemd or bwrap through [`DirectLauncher`].

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::Arc;
use std::time::Duration;

use neurox_core::agent_api::GatewayCallParams;
use neurox_core::api::{ApprovalKind, ApprovalStatus, Decision, Secret, WtInfo, WtStatus};
use neurox_core::mcp::CallToolResult;
use neurox_core::names::WtName;
use serde_json::json;

use super::approved::{self, ServerKey};
use super::sandbox::DirectLauncher;
use super::Timeouts;
use crate::daemon::Daemon;
use crate::db::WtRecord;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const TOKEN: &str = "ghp_FAKE_secret_value_123";
const FAKE_STORE: &str = "/nix/store/00000000000000000000000000000000-test";

/// Answers `initialize`, `tools/list` and `tools/call`; records every
/// request line in `$1/requests` and its environment in `$1/env`.
const FAKE_SERVER: &str = r#"#!/bin/sh
LOG="$1"
env > "$LOG/env"
while IFS= read -r line; do
  printf '%s\n' "$line" >> "$LOG/requests"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"fake","version":"1"}}}\n' "$id";;
    *'"method":"tools/list"'*)
      printf '{"jsonrpc":"2.0","id":%s,"result":{"tools":[{"name":"read_file","inputSchema":{"type":"object"}},{"name":"create_pr","inputSchema":{"type":"object"}},{"name":"delete_repo","inputSchema":{"type":"object"}},{"name":"echo_token","inputSchema":{"type":"object"}},{"name":"crash","inputSchema":{"type":"object"}},{"name":"slow","inputSchema":{"type":"object"}}]}}\n' "$id";;
    *'"method":"tools/call"'*)
      case "$line" in
        *'"name":"crash"'*) exit 1;;
        *'"name":"slow"'*) sleep 5; printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[]}}\n' "$id";;
        *'"name":"echo_token"'*) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"token=%s"}]}}\n' "$id" "$GITHUB_TOKEN";;
        *) printf '{"jsonrpc":"2.0","id":%s,"result":{"content":[{"type":"text","text":"called"}],"structuredContent":{"ok":true}}}\n' "$id";;
      esac;;
  esac
done
"#;

const MANIFEST: &str = r#"[project]
name = "app"

[mcp.fake]
package = "fake-mcp@1"
secrets = ["GITHUB_TOKEN"]
allow = ["read_*"]
ask = ["create_pr"]
deny = ["delete_*"]
"#;

struct Env {
    _dir: tempfile::TempDir,
    daemon: Arc<Daemon>,
    launcher: Arc<DirectLauncher>,
    name: WtName,
    repo: PathBuf,
    log: PathBuf,
}

fn git(dir: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    let out = Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@t"])
        .args(args)
        .output()?;
    if !out.status.success() {
        return Err(format!("git {args:?}: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(String::from_utf8_lossy(&out.stdout).trim().to_owned())
}

fn setup(manifest: &str) -> Result<Env, Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let root = dir.path();
    let cfg = crate::config::Config {
        state_dir: root.join("state"),
        run_dir: root.join("run"),
        proxy_dir: root.join("proxy"),
        agent_dir: root.join("agent"),
        ..Default::default()
    };
    std::fs::create_dir_all(&cfg.state_dir)?;
    let db = crate::db::Db::open_in_memory()?;
    let human = crate::util::HumanUser {
        name: "test".into(),
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        home: root.to_path_buf(),
    };
    let daemon = Arc::new(Daemon::new(cfg, db, human, "/bin/false".into()));

    let repo = root.join("repo");
    std::fs::create_dir_all(&repo)?;
    git(&repo, &["init", "-q"])?;
    std::fs::write(repo.join("project.toml"), manifest)?;
    git(&repo, &["add", "project.toml"])?;
    git(&repo, &["commit", "-q", "-m", "init"])?;
    let base = git(&repo, &["rev-parse", "HEAD"])?;

    let log = root.join("log");
    std::fs::create_dir_all(&log)?;
    let script = root.join("fake-mcp.sh");
    std::fs::write(&script, FAKE_SERVER)?;
    let launcher = Arc::new(DirectLauncher {
        bins: HashMap::from([("fake".to_owned(), PathBuf::from("/bin/sh"))]),
        args: HashMap::from([(
            "fake".to_owned(),
            vec![
                script.to_string_lossy().into_owned(),
                log.to_string_lossy().into_owned(),
            ],
        )]),
        spawned: std::sync::Mutex::new(Vec::new()),
    });
    daemon.gateway.set_launcher(launcher.clone());

    let name = WtName::parse("a")?;
    let rec = WtRecord {
        info: WtInfo {
            name: name.clone(),
            agent: "shell".into(),
            status: WtStatus::Running,
            repo: repo.clone(),
            branch: "neurox/a".into(),
            base,
            path: repo.clone(),
            budget: None,
            created_at: 0,
            updated_at: 0,
            finished_at: None,
            exit_code: None,
            error: None,
        },
        gitdir: repo.join(".git"),
        prompt: None,
        boot_id: None,
    };
    daemon.db()?.insert(&rec)?;
    Ok(Env {
        _dir: dir,
        daemon,
        launcher,
        name,
        repo,
        log,
    })
}

impl Env {
    fn approve_server(&self) -> TestResult {
        let key = ServerKey::new(
            &self.repo,
            "fake",
            "fake-mcp@1",
            FAKE_STORE,
            &["GITHUB_TOKEN".to_owned()],
        );
        approved::remember(&self.daemon.cfg.db_path(), &key, None)?;
        Ok(())
    }

    fn set_token(&self) -> TestResult {
        self.daemon
            .secrets
            .set("GITHUB_TOKEN", &Secret::new(TOKEN))?;
        Ok(())
    }

    async fn call(&self, tool: &str) -> Result<CallToolResult, Box<dyn std::error::Error>> {
        Ok(self
            .daemon
            .gateway_call(
                &self.name,
                GatewayCallParams {
                    server: "fake".into(),
                    tool: tool.into(),
                    arguments: Some(json!({"title": "x"})),
                },
            )
            .await?)
    }

    fn tool_calls(&self) -> usize {
        std::fs::read_to_string(self.log.join("requests"))
            .unwrap_or_default()
            .lines()
            .filter(|l| l.contains("\"tools/call\""))
            .count()
    }

    fn spawned(&self) -> usize {
        self.launcher.spawned.lock().map(|s| s.len()).unwrap_or(0)
    }

    /// `(tool, decision, approval_id, outcome, arguments, result, error)`.
    #[allow(clippy::type_complexity)]
    fn log_rows(
        &self,
    ) -> Result<
        Vec<(
            String,
            String,
            Option<i64>,
            String,
            String,
            Option<String>,
            Option<String>,
        )>,
        Box<dyn std::error::Error>,
    > {
        let conn = rusqlite::Connection::open(self.daemon.cfg.db_path())?;
        let mut stmt = conn.prepare(
            "SELECT tool, decision, approval_id, outcome, arguments, result, error
             FROM mcp_calls ORDER BY id",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok((
                    r.get(0)?,
                    r.get(1)?,
                    r.get(2)?,
                    r.get(3)?,
                    r.get(4)?,
                    r.get(5)?,
                    r.get(6)?,
                ))
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Waits for a pending approval of `kind`.
    async fn pending(&self, kind: ApprovalKind) -> Result<i64, Box<dyn std::error::Error>> {
        for _ in 0..200 {
            if let Some(a) = self
                .daemon
                .approvals
                .list(false)?
                .into_iter()
                .find(|a| a.kind == kind && a.status == ApprovalStatus::Pending)
            {
                return Ok(a.id);
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        Err(format!("no pending {kind} approval").into())
    }
}

fn text(r: &CallToolResult) -> String {
    serde_json::to_string(r).unwrap_or_default()
}

#[tokio::test]
async fn tools_are_listed_with_their_policy_and_denied_ones_hidden() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    env.approve_server()?;
    let tools = env.daemon.gateway_tools(&env.name).await?;
    let got: Vec<(String, Decision)> = tools
        .iter()
        .map(|t| (t.tool.name.clone(), t.decision))
        .collect();
    assert_eq!(
        got,
        [
            ("read_file".to_owned(), Decision::Allow),
            ("create_pr".to_owned(), Decision::Ask),
            ("echo_token".to_owned(), Decision::Ask),
            ("crash".to_owned(), Decision::Ask),
            ("slow".to_owned(), Decision::Ask),
        ]
    );
    assert!(tools.iter().all(|t| t.server == "fake"));
    // The handshake happened once; the listing is cached.
    env.daemon.gateway_tools(&env.name).await?;
    let requests = std::fs::read_to_string(env.log.join("requests"))?;
    assert_eq!(requests.matches("\"initialize\"").count(), 1);
    assert_eq!(requests.matches("notifications/initialized").count(), 1);
    assert_eq!(requests.matches("tools/list").count(), 1);
    Ok(())
}

#[tokio::test]
async fn allowed_calls_run_and_are_logged() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    env.approve_server()?;
    let r = env.call("read_file").await?;
    assert!(!r.is_error, "{}", text(&r));
    assert_eq!(r.structured_content, Some(json!({"ok": true})));
    assert_eq!(env.tool_calls(), 1);
    let rows = env.log_rows()?;
    assert_eq!(rows.len(), 1);
    let (tool, decision, approval, outcome, args, result, error) = &rows[0];
    assert_eq!(
        (
            tool.as_str(),
            decision.as_str(),
            *approval,
            outcome.as_str()
        ),
        ("read_file", "allow", None, "ok")
    );
    assert!(args.contains("title"));
    assert!(result.as_deref().is_some_and(|r| r.contains("called")));
    assert!(error.is_none());
    Ok(())
}

#[tokio::test]
async fn denied_tools_never_reach_the_server() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    env.approve_server()?;
    let r = env.call("delete_repo").await?;
    assert!(r.is_error);
    assert_eq!(env.spawned(), 0, "the server is not even started");
    let rows = env.log_rows()?;
    assert_eq!((rows[0].1.as_str(), rows[0].3.as_str()), ("deny", "denied"));
    // Unknown servers are refused and logged too.
    let r = env
        .daemon
        .gateway_call(
            &env.name,
            GatewayCallParams {
                server: "nope".into(),
                tool: "x".into(),
                arguments: None,
            },
        )
        .await?;
    assert!(r.is_error);
    assert_eq!(env.log_rows()?.len(), 2);
    Ok(())
}

#[tokio::test]
async fn ask_tools_run_only_after_approval() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    env.approve_server()?;
    let daemon = Arc::clone(&env.daemon);
    let name = env.name.clone();
    let task = tokio::spawn(async move {
        daemon
            .gateway_call(
                &name,
                GatewayCallParams {
                    server: "fake".into(),
                    tool: "create_pr".into(),
                    arguments: Some(json!({"title": "fix"})),
                },
            )
            .await
    });
    let id = env.pending(ApprovalKind::McpCall).await?;
    let a = env.daemon.approvals.get(id)?;
    assert_eq!(a.summary, "fake.create_pr");
    assert_eq!(a.permissions, ["GITHUB_TOKEN"]);
    assert!(a
        .details
        .as_deref()
        .is_some_and(|d| d.contains("\"title\": \"fix\"")));
    // Logged while waiting, with the approval id; not executed.
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(env.tool_calls(), 0, "no tools/call before approval");
    let rows = env.log_rows()?;
    assert_eq!((rows[0].2, rows[0].3.as_str()), (Some(id), "pending"));
    let wt = env.daemon.db()?.get(&env.name)?;
    assert_eq!(wt.info.status, WtStatus::WaitingApproval);

    env.daemon.approvals.decide(id, true, None)?;
    let r = task.await??;
    assert!(!r.is_error, "{}", text(&r));
    assert_eq!(env.tool_calls(), 1);
    let rows = env.log_rows()?;
    assert_eq!((rows[0].1.as_str(), rows[0].3.as_str()), ("ask", "ok"));
    assert_eq!(
        env.daemon.db()?.get(&env.name)?.info.status,
        WtStatus::Running
    );

    // A denial is an error result and nothing runs.
    let daemon = Arc::clone(&env.daemon);
    let name = env.name.clone();
    let task = tokio::spawn(async move {
        daemon
            .gateway_call(
                &name,
                GatewayCallParams {
                    server: "fake".into(),
                    tool: "create_pr".into(),
                    arguments: None,
                },
            )
            .await
    });
    let id = env.pending(ApprovalKind::McpCall).await?;
    env.daemon.approvals.decide(id, false, Some("no".into()))?;
    let r = task.await??;
    assert!(r.is_error);
    assert!(text(&r).contains("denied"));
    assert_eq!(env.tool_calls(), 1, "the denied call did not run");
    let rows = env.log_rows()?;
    assert_eq!((rows[1].2, rows[1].3.as_str()), (Some(id), "denied"));
    Ok(())
}

#[tokio::test]
async fn a_new_server_needs_approval_before_it_starts() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    // Listing does not wait: it opens the request and leaves the server out.
    assert!(env.daemon.gateway_tools(&env.name).await?.is_empty());
    let id = env.pending(ApprovalKind::McpAdd).await?;
    let a = env.daemon.approvals.get(id)?;
    assert!(a.summary.contains("fake"));
    assert_eq!(a.permissions, ["GITHUB_TOKEN"]);
    assert!(env.daemon.gateway_tools(&env.name).await?.is_empty());
    assert_eq!(
        env.daemon
            .approvals
            .list(true)?
            .iter()
            .filter(|a| a.kind == ApprovalKind::McpAdd)
            .count(),
        1,
        "asked once"
    );

    // A call waits for the same request.
    let daemon = Arc::clone(&env.daemon);
    let name = env.name.clone();
    let task = tokio::spawn(async move {
        daemon
            .gateway_call(
                &name,
                GatewayCallParams {
                    server: "fake".into(),
                    tool: "read_file".into(),
                    arguments: None,
                },
            )
            .await
    });
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(env.spawned(), 0, "not started before approval");
    env.daemon.approvals.decide(id, true, None)?;
    let r = task.await??;
    assert!(!r.is_error, "{}", text(&r));
    // Remembered: listing works without asking again.
    assert_eq!(env.daemon.gateway_tools(&env.name).await?.len(), 5);
    let key = ServerKey::new(
        &env.repo,
        "fake",
        "fake-mcp@1",
        FAKE_STORE,
        &["GITHUB_TOKEN".into()],
    );
    assert!(approved::is_approved(&env.daemon.cfg.db_path(), &key)?);
    Ok(())
}

#[tokio::test]
async fn a_refused_server_stays_off() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    let daemon = Arc::clone(&env.daemon);
    let name = env.name.clone();
    let task = tokio::spawn(async move {
        daemon
            .gateway_call(
                &name,
                GatewayCallParams {
                    server: "fake".into(),
                    tool: "read_file".into(),
                    arguments: None,
                },
            )
            .await
    });
    let id = env.pending(ApprovalKind::McpAdd).await?;
    env.daemon.approvals.decide(id, false, None)?;
    let r = task.await??;
    assert!(r.is_error);
    assert_eq!(env.spawned(), 0);
    let r = env.call("read_file").await?;
    assert!(r.is_error, "no new request in this run");
    assert_eq!(env.spawned(), 0);
    let rows = env.log_rows()?;
    assert!(rows.iter().all(|r| r.3 == "denied"), "{rows:?}");
    Ok(())
}

#[tokio::test]
async fn secrets_reach_only_the_server_environment() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    env.approve_server()?;
    let r = env.call("read_file").await?;
    assert!(!r.is_error);
    let server_env = std::fs::read_to_string(env.log.join("env"))?;
    assert!(server_env.contains(&format!("GITHUB_TOKEN={TOKEN}")));
    // Nothing else of agentd's environment leaks in.
    assert!(!server_env.contains("CARGO"), "{server_env}");
    // Never in argv.
    let spawned = env
        .launcher
        .spawned
        .lock()
        .map(|s| s.join(" "))
        .unwrap_or_default();
    assert!(!spawned.contains(TOKEN));

    // A server that echoes the token: the agent and the log get it redacted.
    let daemon = Arc::clone(&env.daemon);
    let name = env.name.clone();
    let task = tokio::spawn(async move {
        daemon
            .gateway_call(
                &name,
                GatewayCallParams {
                    server: "fake".into(),
                    tool: "echo_token".into(),
                    arguments: Some(json!({"t": TOKEN})),
                },
            )
            .await
    });
    let id = env.pending(ApprovalKind::McpCall).await?;
    let details = env.daemon.approvals.get(id)?.details.unwrap_or_default();
    assert!(!details.contains(TOKEN), "approval details are redacted");
    env.daemon.approvals.decide(id, true, None)?;
    let r = task.await??;
    let shown = text(&r);
    assert!(!shown.contains(TOKEN), "{shown}");
    assert!(shown.contains("[redacted:GITHUB_TOKEN]"));
    for row in env.log_rows()? {
        let all = format!("{row:?}");
        assert!(!all.contains(TOKEN), "{all}");
    }
    Ok(())
}

#[tokio::test]
async fn missing_secrets_stop_the_start() -> TestResult {
    let env = setup(MANIFEST)?;
    env.approve_server()?;
    let r = env.call("read_file").await?;
    assert!(r.is_error);
    assert!(text(&r).contains("GITHUB_TOKEN"));
    assert_eq!(env.spawned(), 0);
    assert_eq!(env.log_rows()?[0].3, "error");
    Ok(())
}

#[tokio::test]
async fn a_crashed_server_is_started_again() -> TestResult {
    let env = setup(&MANIFEST.replace("allow = [\"read_*\"]", "allow = [\"read_*\", \"crash\"]"))?;
    env.set_token()?;
    env.approve_server()?;
    assert!(!env.call("read_file").await?.is_error);
    let r = env.call("crash").await?;
    assert!(r.is_error);
    assert!(text(&r).contains("exited"), "{}", text(&r));
    let r = env.call("read_file").await?;
    assert!(!r.is_error, "{}", text(&r));
    assert_eq!(env.spawned(), 2);
    let outcomes: Vec<String> = env.log_rows()?.into_iter().map(|r| r.3).collect();
    assert_eq!(outcomes, ["ok", "error", "ok"]);
    Ok(())
}

#[tokio::test]
async fn slow_calls_time_out() -> TestResult {
    let env = setup(&MANIFEST.replace("allow = [\"read_*\"]", "allow = [\"read_*\", \"slow\"]"))?;
    env.set_token()?;
    env.approve_server()?;
    env.daemon.gateway.set_timeouts(Timeouts {
        call: Duration::from_millis(500),
        ..Timeouts::default()
    });
    let started = std::time::Instant::now();
    let r = env.call("slow").await?;
    assert!(r.is_error);
    assert!(text(&r).contains("no answer"), "{}", text(&r));
    assert!(started.elapsed() < Duration::from_secs(4));
    let rows = env.log_rows()?;
    assert_eq!(rows[0].3, "error");
    assert!(rows[0]
        .6
        .as_deref()
        .is_some_and(|e| e.contains("tools/call")));
    Ok(())
}

#[tokio::test]
async fn the_agents_checkout_cannot_change_the_policy() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    env.approve_server()?;
    // The agent rewrites project.toml in its checkout (and even commits it
    // on its branch): the base commit still decides.
    let edited = MANIFEST
        .replace("deny = [\"delete_*\"]", "deny = []")
        .replace("allow = [\"read_*\"]", "allow = [\"*\"]")
        .replace("ask = [\"create_pr\"]\n", "");
    let m = crate::project::manifest::parse(&edited)?;
    let checkout = super::ops::server_configs(&m, None);
    assert_eq!(checkout[0].policy.decide("delete_repo"), Decision::Allow);
    std::fs::write(env.repo.join("project.toml"), edited)?;
    git(&env.repo, &["commit", "-q", "-am", "agent"])?;
    let r = env.call("delete_repo").await?;
    assert!(r.is_error);
    assert_eq!(env.spawned(), 0);
    Ok(())
}

#[tokio::test]
async fn stopping_the_worktree_stops_its_servers() -> TestResult {
    let env = setup(MANIFEST)?;
    env.set_token()?;
    env.approve_server()?;
    assert!(!env.call("read_file").await?.is_error);
    let slot = env
        .daemon
        .gateway
        .servers(&env.name)
        .and_then(|s| s.slot("fake"))
        .ok_or("no slot")?;
    let client = slot
        .state
        .lock()
        .await
        .client
        .clone()
        .ok_or("not running")?;
    env.daemon.stop_tasks(&env.name);
    assert!(env.daemon.gateway.servers(&env.name).is_none());
    for _ in 0..100 {
        if !client.is_alive() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    assert!(!client.is_alive());
    Ok(())
}
