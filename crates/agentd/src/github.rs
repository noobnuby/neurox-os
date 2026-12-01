//! Push, pull requests and merges (docs/spec.md §12 `review pr/merge`,
//! ADR 0007). Callers have already passed the approval gate.
//!
//! OWNER: M3 subagent "github". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.
//!
//! Secrets: the GitHub token reaches git only through its environment
//! (`GIT_CONFIG_COUNT/KEY/VALUE`) and curl only through its stdin (`-K -`).
//! It never appears in argv, logs or error messages ([`scrub`]).

use std::path::Path;
use std::process::{Output, Stdio};

use neurox_core::api::{MergeResult, PrInfo, Secret};
use neurox_core::rpc::RpcError;
use tokio::io::AsyncWriteExt;

use crate::config::GitHubConfig;
use crate::db::WtRecord;
use crate::util::{failed, Git};

/// `owner/repo` of a GitHub remote URL on `host`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Remote {
    pub owner: String,
    pub repo: String,
}

/// Parses `https://<host>/o/r(.git)`, `git@<host>:o/r(.git)`,
/// `ssh://git@<host>/o/r(.git)`.
///
/// The host compares case-insensitively; user info and ports are ignored.
/// Returns `None` for other hosts and for paths that are not exactly
/// `owner/repo`.
pub fn parse_remote(url: &str, host: &str) -> Option<Remote> {
    let url = url.trim();
    let (authority, path) = match url.split_once("://") {
        Some((scheme, rest)) => {
            let scheme = scheme.to_ascii_lowercase();
            if !matches!(
                scheme.as_str(),
                "https" | "http" | "ssh" | "git" | "git+ssh" | "ssh+git"
            ) {
                return None;
            }
            rest.split_once('/')?
        }
        None => {
            // scp-like: `[user@]host:path`.
            let (authority, path) = url.split_once(':')?;
            if authority.is_empty() || authority.contains('/') || path.starts_with('/') {
                return None;
            }
            (authority, path)
        }
    };
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    let name = hostport.split_once(':').map_or(hostport, |(h, _)| h);
    if name.is_empty() || !name.eq_ignore_ascii_case(host) {
        return None;
    }
    let path = path.trim_matches('/');
    let path = path.strip_suffix(".git").unwrap_or(path);
    let (owner, repo) = path.split_once('/')?;
    if !valid_segment(owner) || !valid_segment(repo) {
        return None;
    }
    Some(Remote {
        owner: owner.to_owned(),
        repo: repo.to_owned(),
    })
}

/// GitHub owner and repository names: safe to put into an API URL as is.
fn valid_segment(s: &str) -> bool {
    !s.is_empty()
        && s != "."
        && s != ".."
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'))
}

/// Standard base64 (RFC 4648, with padding).
pub fn base64(input: &[u8]) -> String {
    const TABLE: &[u8; 64] = b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
    let sym = |n: u32, shift: u32| char::from(TABLE[((n >> shift) & 63) as usize]);
    let mut out = String::with_capacity(input.len().div_ceil(3) * 4);
    for chunk in input.chunks(3) {
        let b0 = chunk.first().copied().unwrap_or(0);
        let b1 = chunk.get(1).copied().unwrap_or(0);
        let b2 = chunk.get(2).copied().unwrap_or(0);
        let n = (u32::from(b0) << 16) | (u32::from(b1) << 8) | u32::from(b2);
        out.push(sym(n, 18));
        out.push(sym(n, 12));
        out.push(if chunk.len() > 1 { sym(n, 6) } else { '=' });
        out.push(if chunk.len() > 2 { sym(n, 0) } else { '=' });
    }
    out
}

/// The `http.extraHeader` value git sends to GitHub for `token`.
fn basic_auth_header(token: &Secret) -> String {
    let credentials = format!("x-access-token:{}", token.expose());
    format!("Authorization: Basic {}", base64(credentials.as_bytes()))
}

/// Removes every form of `token` that agentd hands to a child process
/// from `text` (stderr before it becomes an error message).
pub fn scrub(text: &str, token: &Secret) -> String {
    let raw = token.expose();
    if raw.is_empty() {
        return text.to_owned();
    }
    let basic = base64(format!("x-access-token:{raw}").as_bytes());
    text.replace(&basic, "***").replace(raw, "***")
}

/// Tokens go into an HTTP header and a curl config line: printable ASCII
/// without spaces, quotes or backslashes (GitHub tokens are `[A-Za-z0-9_]`).
fn check_token(token: &Secret) -> Result<(), RpcError> {
    let t = token.expose();
    if t.is_empty()
        || !t
            .bytes()
            .all(|b| b.is_ascii_graphic() && b != b'"' && b != b'\\')
    {
        return Err(failed(
            "GITHUB_TOKEN is malformed (empty, or contains spaces, quotes or control characters)",
        ));
    }
    Ok(())
}

/// Drops `user:password@` from a URL so it can go into a message.
pub fn redact_userinfo(url: &str) -> String {
    match url.split_once("://") {
        Some((scheme, rest)) => {
            let end = rest.find('/').unwrap_or(rest.len());
            match rest[..end].rsplit_once('@') {
                Some((_, host)) => format!("{scheme}://{host}{}", &rest[end..]),
                None => url.to_owned(),
            }
        }
        None => url.to_owned(),
    }
}

/// `scheme://host[:port]/` of an http(s) URL (without user info), for a
/// URL-scoped git config key; `None` for other URLs (ssh, local paths).
pub fn http_prefix(url: &str) -> Option<String> {
    let (scheme, rest) = url.trim().split_once("://")?;
    let scheme = scheme.to_ascii_lowercase();
    if scheme != "https" && scheme != "http" {
        return None;
    }
    let authority = rest.split('/').next().unwrap_or(rest);
    let hostport = authority.rsplit_once('@').map_or(authority, |(_, h)| h);
    if hostport.is_empty() {
        return None;
    }
    Some(format!("{scheme}://{hostport}/"))
}

/// Runs `git -C dir args…` and returns the raw output whatever the status.
async fn git_output(git: &Git, dir: &Path, args: &[&str]) -> Result<Output, RpcError> {
    let mut cmd = git.cmd(dir);
    cmd.args(args).stdin(Stdio::null()).kill_on_drop(true);
    cmd.output()
        .await
        .map_err(|e| failed(format!("git {}: {e}", args.join(" "))))
}

/// The branch checked out in `repo`, or `None` on a detached HEAD.
async fn current_branch(git: &Git, repo: &Path) -> Result<Option<String>, RpcError> {
    let out = git_output(git, repo, &["symbolic-ref", "--short", "-q", "HEAD"]).await?;
    if out.status.success() {
        let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
        return Ok((!name.is_empty()).then_some(name));
    }
    if out.status.code() == Some(1) {
        return Ok(None);
    }
    Err(failed(format!(
        "git symbolic-ref HEAD in {} failed: {}",
        repo.display(),
        String::from_utf8_lossy(&out.stderr).trim()
    )))
}

/// The branch the worktree merges into: the parent's branch for a child
/// worktree, else the main repository's current branch.
pub async fn base_branch(
    git: &Git,
    rec: &WtRecord,
    parent_branch: Option<&str>,
) -> Result<String, RpcError> {
    if let Some(parent) = parent_branch {
        return Ok(parent.to_owned());
    }
    current_branch(git, &rec.info.repo).await?.ok_or_else(|| {
        failed(format!(
            "the main repository {} is on a detached HEAD; check out the branch {} should go into first",
            rec.info.repo.display(),
            rec.info.branch
        ))
    })
}

/// Pushes the worktree branch to `origin`. The token, when given, reaches
/// git only through its environment (never argv).
///
/// The header is scoped to origin's own `scheme://host/` so that git sends
/// it nowhere else; with an ssh or local origin the token is not used.
pub async fn push(git: &Git, rec: &WtRecord, token: Option<&Secret>) -> Result<(), RpcError> {
    let branch = &rec.info.branch;
    let dir = &rec.info.path;
    let refspec = format!("refs/heads/{branch}:refs/heads/{branch}");
    let mut cmd = git.cmd(dir);
    cmd.args(["push", "origin", &refspec]);
    if let Some(token) = token {
        check_token(token)?;
        let url = git
            .out(dir, &["remote", "get-url", "--push", "origin"])
            .await?;
        match http_prefix(&url) {
            Some(prefix) => {
                cmd.env("GIT_CONFIG_COUNT", "1")
                    .env("GIT_CONFIG_KEY_0", format!("http.{prefix}.extraHeader"))
                    .env("GIT_CONFIG_VALUE_0", basic_auth_header(token));
            }
            None => {
                tracing::debug!(branch = %branch, "origin is not http(s); pushing without the token")
            }
        }
    }
    cmd.env("GIT_TERMINAL_PROMPT", "0")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    let out = cmd
        .output()
        .await
        .map_err(|e| failed(format!("git push: {e}")))?;
    if !out.status.success() {
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stderr = match token {
            Some(t) => scrub(&stderr, t),
            None => stderr.into_owned(),
        };
        return Err(failed(format!(
            "git push origin {branch} failed: {}",
            stderr.trim()
        )));
    }
    tracing::info!(branch = %branch, worktree = %rec.info.name, "pushed to origin");
    Ok(())
}

/// JSON body of `POST /repos/{owner}/{repo}/pulls`.
pub fn pr_request_body(title: &str, head: &str, base: &str, body: &str, draft: bool) -> String {
    serde_json::json!({
        "title": title,
        "head": head,
        "base": base,
        "body": body,
        "draft": draft,
    })
    .to_string()
}

/// curl config read from stdin (`-K -`): the headers, token included.
pub fn curl_config(token: &Secret) -> String {
    let quote = |s: &str| s.replace('\\', "\\\\").replace('"', "\\\"");
    format!(
        "header = \"Authorization: Bearer {}\"\nheader = \"Accept: application/vnd.github+json\"\nheader = \"X-GitHub-Api-Version: 2022-11-28\"\n",
        quote(token.expose())
    )
}

/// Splits curl's output (`-w '\n%{http_code}'`) into status and body.
pub fn split_status(stdout: &str) -> Option<(u16, &str)> {
    let (body, code) = stdout.rsplit_once('\n')?;
    Some((code.trim().parse().ok()?, body))
}

/// Interprets the GitHub response to a pull request creation.
pub fn parse_pr_response(
    status: u16,
    body: &str,
    branch: &str,
    base: &str,
) -> Result<PrInfo, RpcError> {
    let json: Option<serde_json::Value> = serde_json::from_str(body).ok();
    if (200..300).contains(&status) {
        let json = json.ok_or_else(|| failed("GitHub returned a response that is not JSON"))?;
        let url = json.get("html_url").and_then(|v| v.as_str());
        let number = json.get("number").and_then(serde_json::Value::as_u64);
        return match (url, number) {
            (Some(url), Some(number)) => Ok(PrInfo {
                url: url.to_owned(),
                number,
                branch: branch.to_owned(),
                base: base.to_owned(),
            }),
            _ => Err(failed("GitHub response has no html_url/number")),
        };
    }
    let detail = match &json {
        Some(json) => {
            let mut msg = json
                .get("message")
                .and_then(|v| v.as_str())
                .unwrap_or("no message")
                .to_owned();
            let errors: Vec<String> = json
                .get("errors")
                .and_then(|v| v.as_array())
                .map(|errs| {
                    errs.iter()
                        .filter_map(|e| {
                            e.get("message")
                                .and_then(|m| m.as_str())
                                .map(str::to_owned)
                                .or_else(|| {
                                    e.get("code").and_then(|c| c.as_str()).map(|c| {
                                        let field =
                                            e.get("field").and_then(|f| f.as_str()).unwrap_or("?");
                                        format!("{field}: {c}")
                                    })
                                })
                        })
                        .collect()
                })
                .unwrap_or_default();
            if !errors.is_empty() {
                msg.push_str(" (");
                msg.push_str(&errors.join("; "));
                msg.push(')');
            }
            msg
        }
        None => body.chars().take(200).collect::<String>().trim().to_owned(),
    };
    Err(failed(format!(
        "GitHub refused the pull request (HTTP {status}): {detail}"
    )))
}

/// Environment variables curl may need from agentd's own environment
/// (CA bundles, proxies). Nothing else is passed.
const CURL_ENV: &[&str] = &[
    "SSL_CERT_FILE",
    "SSL_CERT_DIR",
    "NIX_SSL_CERT_FILE",
    "CURL_CA_BUNDLE",
    "HTTPS_PROXY",
    "https_proxy",
    "HTTP_PROXY",
    "http_proxy",
    "ALL_PROXY",
    "all_proxy",
    "NO_PROXY",
    "no_proxy",
];

/// POSTs `json` to `url` with the token from stdin; returns status and body.
async fn curl_post(
    path_env: &str,
    url: &str,
    token: &Secret,
    json: &str,
) -> Result<(u16, String), RpcError> {
    let mut cmd = tokio::process::Command::new("curl");
    // `-q` (first) skips ~/.curlrc; `-K -` reads the headers from stdin.
    cmd.args([
        "-q",
        "-sS",
        "--max-time",
        "60",
        "-X",
        "POST",
        "-K",
        "-",
        "-H",
        "Content-Type: application/json",
        "--data-raw",
        json,
        "-w",
        "\n%{http_code}",
        "--url",
        url,
    ])
    .env_clear()
    .env("PATH", path_env)
    .stdin(Stdio::piped())
    .stdout(Stdio::piped())
    .stderr(Stdio::piped())
    .kill_on_drop(true);
    for key in CURL_ENV {
        if let Some(value) = std::env::var_os(key) {
            cmd.env(key, value);
        }
    }
    let mut child = cmd
        .spawn()
        .map_err(|e| failed(format!("running curl: {e}")))?;
    let mut stdin = child.stdin.take().ok_or_else(|| failed("curl: no stdin"))?;
    let config = curl_config(token);
    let written = stdin.write_all(config.as_bytes()).await;
    drop(config);
    drop(stdin);
    let out = child
        .wait_with_output()
        .await
        .map_err(|e| failed(format!("curl: {e}")))?;
    let stderr = scrub(String::from_utf8_lossy(&out.stderr).trim(), token);
    if let Err(e) = written {
        return Err(failed(format!("curl: writing its config: {e} {stderr}")));
    }
    if !out.status.success() {
        return Err(failed(format!("curl {url} failed: {stderr}")));
    }
    let stdout = String::from_utf8_lossy(&out.stdout);
    let (status, body) = split_status(&stdout)
        .ok_or_else(|| failed(format!("curl {url}: no HTTP status in the output")))?;
    Ok((status, scrub(body, token)))
}

/// Pushes, then opens a pull request against `base` (GitHub REST API via
/// curl with the token on stdin).
#[allow(clippy::too_many_arguments)]
pub async fn create_pr(
    git: &Git,
    gh: &GitHubConfig,
    rec: &WtRecord,
    token: &Secret,
    base: &str,
    title: Option<&str>,
    body: Option<&str>,
    draft: bool,
) -> Result<PrInfo, RpcError> {
    check_token(token)?;
    let repo = &rec.info.repo;
    let branch = &rec.info.branch;
    let url = git.out(repo, &["remote", "get-url", "origin"]).await?;
    let remote = parse_remote(&url, &gh.host).ok_or_else(|| {
        failed(format!(
            "origin ({}) is not a repository on {}",
            redact_userinfo(&url),
            gh.host
        ))
    })?;
    let title = match title.map(str::trim).filter(|t| !t.is_empty()) {
        Some(t) => t.to_owned(),
        None => {
            git.out(
                repo,
                &["log", "-1", "--format=%s", &format!("refs/heads/{branch}")],
            )
            .await?
        }
    };
    if title.is_empty() {
        return Err(failed(
            "no pull request title and the last commit has no subject",
        ));
    }
    push(git, rec, Some(token)).await?;
    let endpoint = format!(
        "{}/repos/{}/{}/pulls",
        gh.api.trim_end_matches('/'),
        remote.owner,
        remote.repo
    );
    let request = pr_request_body(&title, branch, base, body.unwrap_or(""), draft);
    let (status, response) = curl_post(&git.path_env, &endpoint, token, &request).await?;
    let pr = parse_pr_response(status, &response, branch, base)?;
    tracing::info!(
        worktree = %rec.info.name,
        branch = %branch,
        base = %base,
        url = %pr.url,
        "opened pull request"
    );
    Ok(pr)
}

/// Merges the worktree branch into `base` in the main repository
/// (`--no-ff`). On conflicts the repository is left unchanged and the
/// conflicting paths are returned.
///
/// Only merges into the branch the human has checked out, with a clean
/// working tree, so the merge never rewrites files under a branch the human
/// is not looking at and never mixes with their uncommitted work.
pub async fn merge(git: &Git, rec: &WtRecord, base: &str) -> Result<MergeResult, RpcError> {
    let repo = &rec.info.repo;
    let branch = &rec.info.branch;
    match current_branch(git, repo).await? {
        Some(current) if current == base => {}
        Some(current) => {
            return Err(failed(format!(
                "the main repository {} has {current} checked out, not {base}; neurox merges only into the checked-out branch so it never changes files of a branch you are not on. Run `git switch {base}` there and try again",
                repo.display()
            )))
        }
        None => {
            return Err(failed(format!(
                "the main repository {} is on a detached HEAD (or in a rebase); check out {base} there and try again",
                repo.display()
            )))
        }
    }
    let in_merge = |out: &Output| out.status.success();
    if in_merge(&git_output(git, repo, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).await?) {
        return Err(failed(format!(
            "the main repository {} is in the middle of a merge; finish or abort it first",
            repo.display()
        )));
    }
    let dirty = git
        .out(repo, &["status", "--porcelain", "--untracked-files=no"])
        .await?;
    if !dirty.is_empty() {
        return Err(failed(format!(
            "the main repository {} has uncommitted changes; commit or stash them, then try again",
            repo.display()
        )));
    }
    let before = git.out(repo, &["rev-parse", "HEAD"]).await?;
    let message = format!("Merge {branch} (neurox)");
    let head_ref = format!("refs/heads/{branch}");
    // The merge commit needs an identity. Use the human's git identity when
    // one is configured; otherwise sign as neurox rather than fail.
    let has_identity = git_output(git, repo, &["config", "user.email"])
        .await
        .is_ok_and(|o| o.status.success() && !o.stdout.trim_ascii().is_empty());
    let mut cmd = git.cmd(repo);
    cmd.args(["merge", "--no-ff", "--no-edit", "-m", &message, &head_ref])
        .stdin(Stdio::null())
        .kill_on_drop(true);
    if !has_identity {
        for (var, value) in [
            ("GIT_COMMITTER_NAME", "neurox"),
            ("GIT_COMMITTER_EMAIL", "neurox@localhost"),
            ("GIT_AUTHOR_NAME", "neurox"),
            ("GIT_AUTHOR_EMAIL", "neurox@localhost"),
        ] {
            cmd.env(var, value);
        }
    }
    let out = cmd
        .output()
        .await
        .map_err(|e| failed(format!("git merge {branch}: {e}")))?;
    if out.status.success() {
        let after = git.out(repo, &["rev-parse", "HEAD"]).await?;
        let message = if after == before {
            format!("{branch} is already merged into {base}")
        } else {
            format!("merged {branch} into {base}")
        };
        tracing::info!(worktree = %rec.info.name, branch = %branch, base = %base, commit = %after, "merged");
        return Ok(MergeResult {
            merged: true,
            commit: Some(after),
            conflicts: vec![],
            message,
        });
    }
    let stderr = String::from_utf8_lossy(&out.stderr).trim().to_owned();
    let conflicts: Vec<String> = git
        .raw(repo, &["diff", "--name-only", "-z", "--diff-filter=U"])
        .await
        .map(|s| {
            s.split('\0')
                .filter(|p| !p.is_empty())
                .map(str::to_owned)
                .collect()
        })
        .unwrap_or_default();
    if in_merge(&git_output(git, repo, &["rev-parse", "-q", "--verify", "MERGE_HEAD"]).await?) {
        git.out(repo, &["merge", "--abort"]).await?;
    }
    if conflicts.is_empty() {
        let stdout = String::from_utf8_lossy(&out.stdout);
        return Err(failed(format!(
            "git merge {branch} into {base} failed: {} {}",
            stderr,
            stdout.trim()
        )));
    }
    tracing::info!(worktree = %rec.info.name, branch = %branch, base = %base, files = conflicts.len(), "merge conflicts; aborted");
    Ok(MergeResult {
        merged: false,
        commit: None,
        message: format!(
            "merging {branch} into {base} conflicts in {} file{}; nothing was changed",
            conflicts.len(),
            if conflicts.len() == 1 { "" } else { "s" }
        ),
        conflicts,
    })
}
