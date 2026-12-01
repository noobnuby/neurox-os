//! `review pr` / `review merge` helpers (agentd::github) against real
//! temporary git repositories, plus the pure request/response helpers.

use std::path::{Path, PathBuf};

use agentd::db::WtRecord;
use agentd::github::{self, Remote};
use agentd::util::{Git, HumanUser};
use neurox_core::api::{Secret, WtInfo, WtStatus};
use neurox_core::names::WtName;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Setup {
    _tmp: tempfile::TempDir,
    git: Git,
    rec: WtRecord,
    origin: PathBuf,
}

impl Setup {
    fn main(&self) -> &Path {
        &self.rec.info.repo
    }

    fn wt(&self) -> &Path {
        &self.rec.info.path
    }

    async fn git(&self, dir: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        Ok(self.git.out(dir, args).await?)
    }

    async fn commit(
        &self,
        dir: &Path,
        file: &str,
        content: &str,
        msg: &str,
    ) -> Result<String, Box<dyn std::error::Error>> {
        std::fs::write(dir.join(file), content)?;
        self.git(dir, &["add", file]).await?;
        self.git(dir, &["commit", "-q", "-m", msg]).await?;
        self.git(dir, &["rev-parse", "HEAD"]).await
    }
}

/// A bare `origin`, a main repository on `main` with one commit pushed to
/// it, and a worktree on branch `neurox/t`.
async fn setup() -> Result<Setup, Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().join("home");
    let src = tmp.path().join("src");
    let origin = tmp.path().join("origin.git");
    let wt = tmp.path().join("wt");
    std::fs::create_dir_all(&home)?;
    std::fs::create_dir_all(&src)?;
    std::fs::write(
        home.join(".gitconfig"),
        "[user]\n\tname = Test\n\temail = test@example.com\n[init]\n\tdefaultBranch = main\n",
    )?;
    let git = Git {
        human: HumanUser {
            name: "test".into(),
            uid: rustix::process::getuid().as_raw(),
            gid: rustix::process::getgid().as_raw(),
            home,
        },
        path_env: std::env::var("PATH")?,
    };
    let origin_s = origin.to_str().ok_or("non-UTF-8 temp path")?;
    let wt_s = wt.to_str().ok_or("non-UTF-8 temp path")?;
    git.out(tmp.path(), &["init", "-q", "--bare", origin_s])
        .await?;
    std::fs::write(src.join("a.txt"), "one\ntwo\nthree\n")?;
    git.out(&src, &["init", "-q"]).await?;
    git.out(&src, &["add", "."]).await?;
    git.out(&src, &["commit", "-q", "-m", "base"]).await?;
    git.out(&src, &["remote", "add", "origin", origin_s])
        .await?;
    git.out(&src, &["push", "-q", "origin", "main"]).await?;
    git.out(&src, &["worktree", "add", "-q", "-b", "neurox/t", wt_s])
        .await?;
    let base = git.out(&src, &["rev-parse", "HEAD"]).await?;
    let rec = WtRecord {
        info: WtInfo {
            name: WtName::parse("t")?,
            agent: "claude-code".into(),
            status: WtStatus::Running,
            repo: src.clone(),
            branch: "neurox/t".into(),
            base,
            path: wt,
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
    };
    Ok(Setup {
        _tmp: tmp,
        git,
        rec,
        origin,
    })
}

// ------------------------------------------------------------------ push

#[tokio::test]
async fn push_without_token_reaches_local_remote() -> TestResult {
    let s = setup().await?;
    let head = s.commit(s.wt(), "b.txt", "bee\n", "add b").await?;
    github::push(&s.git, &s.rec, None).await?;
    let remote = s
        .git(&s.origin, &["rev-parse", "refs/heads/neurox/t"])
        .await?;
    assert_eq!(remote, head);
    Ok(())
}

#[tokio::test]
async fn push_with_token_to_non_http_remote_ignores_token() -> TestResult {
    let s = setup().await?;
    let head = s.commit(s.wt(), "b.txt", "bee\n", "add b").await?;
    let token = Secret::new("ghp_testtoken123");
    github::push(&s.git, &s.rec, Some(&token)).await?;
    let remote = s
        .git(&s.origin, &["rev-parse", "refs/heads/neurox/t"])
        .await?;
    assert_eq!(remote, head);
    Ok(())
}

#[tokio::test]
async fn push_failure_does_not_reveal_token() -> TestResult {
    let s = setup().await?;
    // An http origin nothing listens on: the push fails.
    s.git(
        s.main(),
        &["remote", "set-url", "origin", "http://127.0.0.1:9/o/r.git"],
    )
    .await?;
    let token = Secret::new("ghp_secretvalue987");
    let err = match github::push(&s.git, &s.rec, Some(&token)).await {
        Ok(()) => return Err("push to a closed port succeeded".into()),
        Err(e) => e,
    };
    assert!(
        !err.message.contains("ghp_secretvalue987"),
        "{}",
        err.message
    );
    let basic = github::base64(b"x-access-token:ghp_secretvalue987");
    assert!(!err.message.contains(&basic), "{}", err.message);
    Ok(())
}

#[tokio::test]
async fn malformed_token_is_refused_before_running_git() -> TestResult {
    let s = setup().await?;
    let token = Secret::new("bad\ntoken");
    assert!(github::push(&s.git, &s.rec, Some(&token)).await.is_err());
    let remote = s
        .git
        .out(
            &s.origin,
            &["rev-parse", "-q", "--verify", "refs/heads/neurox/t"],
        )
        .await;
    assert!(remote.is_err(), "branch was pushed: {remote:?}");
    Ok(())
}

// ----------------------------------------------------------- base_branch

#[tokio::test]
async fn base_branch_prefers_parent_then_main_checkout() -> TestResult {
    let s = setup().await?;
    assert_eq!(
        github::base_branch(&s.git, &s.rec, Some("neurox/parent")).await?,
        "neurox/parent"
    );
    assert_eq!(github::base_branch(&s.git, &s.rec, None).await?, "main");
    s.git(s.main(), &["checkout", "-q", "--detach"]).await?;
    assert!(github::base_branch(&s.git, &s.rec, None).await.is_err());
    Ok(())
}

// ----------------------------------------------------------------- merge

#[tokio::test]
async fn merge_success_creates_merge_commit() -> TestResult {
    let s = setup().await?;
    let before = s.git(s.main(), &["rev-parse", "HEAD"]).await?;
    let tip = s.commit(s.wt(), "b.txt", "bee\n", "add b").await?;
    let result = github::merge(&s.git, &s.rec, "main").await?;
    assert!(result.merged, "{result:?}");
    assert!(result.conflicts.is_empty());
    let head = s.git(s.main(), &["rev-parse", "HEAD"]).await?;
    assert_eq!(result.commit.as_deref(), Some(head.as_str()));
    assert_eq!(s.git(s.main(), &["rev-parse", "HEAD^1"]).await?, before);
    assert_eq!(s.git(s.main(), &["rev-parse", "HEAD^2"]).await?, tip);
    assert_eq!(
        s.git(s.main(), &["log", "-1", "--format=%s"]).await?,
        "Merge neurox/t (neurox)"
    );
    assert_eq!(std::fs::read_to_string(s.main().join("b.txt"))?, "bee\n");
    assert_eq!(result.message, "merged neurox/t into main");
    Ok(())
}

#[tokio::test]
async fn merge_conflict_leaves_repo_unchanged() -> TestResult {
    let s = setup().await?;
    s.commit(s.wt(), "a.txt", "one\nTWO (agent)\nthree\n", "agent edit")
        .await?;
    s.commit(s.wt(), "c.txt", "sea\n", "add c").await?;
    let main_head = s
        .commit(s.main(), "a.txt", "one\nTWO (human)\nthree\n", "human edit")
        .await?;
    let result = github::merge(&s.git, &s.rec, "main").await?;
    assert!(!result.merged);
    assert_eq!(result.commit, None);
    assert_eq!(result.conflicts, ["a.txt"]);
    assert!(result.message.contains("conflicts"), "{}", result.message);
    assert_eq!(s.git(s.main(), &["rev-parse", "HEAD"]).await?, main_head);
    assert_eq!(
        s.git(s.main(), &["status", "--porcelain"]).await?,
        "",
        "working tree changed"
    );
    assert!(!s.main().join("c.txt").exists());
    assert_eq!(
        std::fs::read_to_string(s.main().join("a.txt"))?,
        "one\nTWO (human)\nthree\n"
    );
    let merge_head = s
        .git
        .out(s.main(), &["rev-parse", "-q", "--verify", "MERGE_HEAD"])
        .await;
    assert!(merge_head.is_err(), "merge left in progress");
    Ok(())
}

#[tokio::test]
async fn merge_refuses_dirty_main_repo() -> TestResult {
    let s = setup().await?;
    s.commit(s.wt(), "b.txt", "bee\n", "add b").await?;
    std::fs::write(s.main().join("a.txt"), "human's uncommitted work\n")?;
    let before = s.git(s.main(), &["rev-parse", "HEAD"]).await?;
    let err = match github::merge(&s.git, &s.rec, "main").await {
        Ok(r) => return Err(format!("merged a dirty repo: {r:?}").into()),
        Err(e) => e,
    };
    assert!(err.message.contains("uncommitted"), "{}", err.message);
    assert_eq!(s.git(s.main(), &["rev-parse", "HEAD"]).await?, before);
    assert_eq!(
        std::fs::read_to_string(s.main().join("a.txt"))?,
        "human's uncommitted work\n"
    );
    Ok(())
}

#[tokio::test]
async fn merge_untracked_files_do_not_block() -> TestResult {
    let s = setup().await?;
    s.commit(s.wt(), "b.txt", "bee\n", "add b").await?;
    std::fs::write(s.main().join("notes.txt"), "scratch\n")?;
    let result = github::merge(&s.git, &s.rec, "main").await?;
    assert!(result.merged, "{result:?}");
    assert_eq!(
        std::fs::read_to_string(s.main().join("notes.txt"))?,
        "scratch\n"
    );
    Ok(())
}

#[tokio::test]
async fn merge_refuses_other_checked_out_branch() -> TestResult {
    let s = setup().await?;
    s.commit(s.wt(), "b.txt", "bee\n", "add b").await?;
    s.git(s.main(), &["switch", "-q", "-c", "feature"]).await?;
    let err = match github::merge(&s.git, &s.rec, "main").await {
        Ok(r) => return Err(format!("merged into a branch not checked out: {r:?}").into()),
        Err(e) => e,
    };
    assert!(err.message.contains("feature"), "{}", err.message);
    assert!(err.message.contains("git switch main"), "{}", err.message);
    assert!(!s.main().join("b.txt").exists());
    Ok(())
}

// ---------------------------------------------------------- parse_remote

fn remote(owner: &str, repo: &str) -> Option<Remote> {
    Some(Remote {
        owner: owner.into(),
        repo: repo.into(),
    })
}

#[test]
fn parse_remote_forms() {
    let h = "github.com";
    for url in [
        "https://github.com/o/r",
        "https://github.com/o/r.git",
        "https://github.com/o/r/",
        "https://GitHub.COM/o/r.git",
        "https://user:pw@github.com/o/r.git",
        "https://github.com:443/o/r",
        "http://github.com/o/r",
        "ssh://git@github.com/o/r.git",
        "ssh://git@github.com:22/o/r",
        "ssh://github.com/o/r",
        "git@github.com:o/r.git",
        "git@github.com:o/r",
        "github.com:o/r",
        "  git@github.com:o/r.git\n",
    ] {
        assert_eq!(github::parse_remote(url, h), remote("o", "r"), "{url}");
    }
    assert_eq!(
        github::parse_remote("git@github.com:my-org/my.repo_1.git", "GITHUB.com"),
        remote("my-org", "my.repo_1")
    );
    assert_eq!(
        github::parse_remote("https://ghe.example.com/o/r", "ghe.example.com"),
        remote("o", "r")
    );
}

#[test]
fn parse_remote_rejects_others() {
    let h = "github.com";
    for url in [
        "",
        "https://gitlab.com/o/r.git",
        "git@gitlab.com:o/r.git",
        "https://github.com.evil.com/o/r",
        "https://evil.com/github.com/o/r",
        "https://github.com/o",
        "https://github.com/o/r/extra",
        "https://github.com//r",
        "https://github.com/../r",
        "https://github.com/o/r?x=1",
        "/srv/git/o/r.git",
        "file:///github.com/o/r",
        "ftp://github.com/o/r",
        "github.com:/o/r",
    ] {
        assert_eq!(github::parse_remote(url, h), None, "{url}");
    }
}

// --------------------------------------------------------- pure helpers

#[test]
fn base64_matches_rfc4648_vectors() {
    for (input, want) in [
        ("", ""),
        ("f", "Zg=="),
        ("fo", "Zm8="),
        ("foo", "Zm9v"),
        ("foob", "Zm9vYg=="),
        ("fooba", "Zm9vYmE="),
        ("foobar", "Zm9vYmFy"),
    ] {
        assert_eq!(github::base64(input.as_bytes()), want, "{input:?}");
    }
    assert_eq!(github::base64(&[0xff, 0xfe, 0xfd]), "//79");
    assert_eq!(
        github::base64(b"x-access-token:abc"),
        "eC1hY2Nlc3MtdG9rZW46YWJj"
    );
}

#[test]
fn scrub_removes_raw_and_encoded_token() {
    let token = Secret::new("ghp_abc123");
    let basic = github::base64(b"x-access-token:ghp_abc123");
    let text = format!("fatal: ghp_abc123 rejected; header Basic {basic}; ok");
    let clean = github::scrub(&text, &token);
    assert!(!clean.contains("ghp_abc123"), "{clean}");
    assert!(!clean.contains(&basic), "{clean}");
    assert!(
        clean.contains("fatal:") && clean.ends_with("; ok"),
        "{clean}"
    );
    assert_eq!(github::scrub("nothing", &Secret::new("")), "nothing");
}

#[test]
fn curl_config_carries_headers_and_escapes() {
    let cfg = github::curl_config(&Secret::new("ghp_x"));
    assert_eq!(
        cfg,
        "header = \"Authorization: Bearer ghp_x\"\n\
         header = \"Accept: application/vnd.github+json\"\n\
         header = \"X-GitHub-Api-Version: 2022-11-28\"\n"
    );
    let cfg = github::curl_config(&Secret::new("a\"b\\c"));
    assert!(cfg.contains("Bearer a\\\"b\\\\c\""), "{cfg}");
}

#[test]
fn pr_request_body_is_github_json() -> TestResult {
    let body = github::pr_request_body("Fix \"it\"", "neurox/t", "main", "line1\nline2", true);
    let v: serde_json::Value = serde_json::from_str(&body)?;
    assert_eq!(
        v,
        serde_json::json!({
            "title": "Fix \"it\"",
            "head": "neurox/t",
            "base": "main",
            "body": "line1\nline2",
            "draft": true,
        })
    );
    Ok(())
}

#[test]
fn split_status_reads_curl_write_out() {
    assert_eq!(
        github::split_status("{\"a\":1}\n201"),
        Some((201, "{\"a\":1}"))
    );
    assert_eq!(
        github::split_status("line\nbody\n422"),
        Some((422, "line\nbody"))
    );
    assert_eq!(github::split_status("\n000"), Some((0, "")));
    assert_eq!(github::split_status("no status"), None);
}

#[test]
fn parse_pr_response_success() -> TestResult {
    let body = r#"{"html_url":"https://github.com/o/r/pull/7","number":7,"state":"open"}"#;
    let pr = github::parse_pr_response(201, body, "neurox/t", "main")?;
    assert_eq!(pr.url, "https://github.com/o/r/pull/7");
    assert_eq!(pr.number, 7);
    assert_eq!(pr.branch, "neurox/t");
    assert_eq!(pr.base, "main");
    assert!(github::parse_pr_response(201, "{}", "b", "main").is_err());
    assert!(github::parse_pr_response(201, "not json", "b", "main").is_err());
    Ok(())
}

#[test]
fn parse_pr_response_errors_carry_github_message() {
    let body = r#"{"message":"Validation Failed","errors":[{"resource":"PullRequest","code":"custom","message":"A pull request already exists for o:neurox/t."}]}"#;
    let err = match github::parse_pr_response(422, body, "neurox/t", "main") {
        Ok(pr) => panic!("accepted an error: {pr:?}"),
        Err(e) => e,
    };
    assert!(err.message.contains("422"), "{}", err.message);
    assert!(err.message.contains("Validation Failed"), "{}", err.message);
    assert!(err.message.contains("already exists"), "{}", err.message);

    let body = r#"{"message":"Validation Failed","errors":[{"field":"base","code":"invalid"}]}"#;
    let err = github::parse_pr_response(422, body, "b", "main").err();
    let msg = err.map(|e| e.message).unwrap_or_default();
    assert!(msg.contains("base: invalid"), "{msg}");

    let err = github::parse_pr_response(401, r#"{"message":"Bad credentials"}"#, "b", "main").err();
    let msg = err.map(|e| e.message).unwrap_or_default();
    assert!(msg.contains("Bad credentials"), "{msg}");

    let err = github::parse_pr_response(502, "<html>bad gateway</html>", "b", "main").err();
    let msg = err.map(|e| e.message).unwrap_or_default();
    assert!(msg.contains("502") && msg.contains("bad gateway"), "{msg}");
}

#[test]
fn http_prefix_and_redaction() {
    assert_eq!(
        github::http_prefix("https://x:y@github.com/o/r.git").as_deref(),
        Some("https://github.com/")
    );
    assert_eq!(
        github::http_prefix("http://127.0.0.1:9/o/r").as_deref(),
        Some("http://127.0.0.1:9/")
    );
    assert_eq!(github::http_prefix("git@github.com:o/r.git"), None);
    assert_eq!(github::http_prefix("/srv/o.git"), None);
    assert_eq!(
        github::redact_userinfo("https://u:tok@github.com/o/r"),
        "https://github.com/o/r"
    );
    assert_eq!(
        github::redact_userinfo("git@github.com:o/r"),
        "git@github.com:o/r"
    );
}
