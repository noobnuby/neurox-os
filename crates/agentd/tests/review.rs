//! `review diff` / `review comment` against real temporary git repositories.

use std::path::{Path, PathBuf};

use agentd::db::WtRecord;
use agentd::review;
use agentd::util::{Git, HumanUser};
use neurox_core::api::{WtInfo, WtStatus};
use neurox_core::names::WtName;

type TestResult = Result<(), Box<dyn std::error::Error>>;

struct Repo {
    _tmp: tempfile::TempDir,
    git: Git,
    rec: WtRecord,
}

impl Repo {
    fn path(&self) -> &Path {
        &self.rec.info.path
    }

    async fn git(&self, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
        Ok(self.git.out(self.path(), args).await?)
    }
}

/// A repository with one base commit containing `a.txt` and `.gitignore`.
async fn repo() -> Result<Repo, Box<dyn std::error::Error>> {
    let tmp = tempfile::tempdir()?;
    let home = tmp.path().join("home");
    let src = tmp.path().join("src");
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
    std::fs::write(src.join("a.txt"), "one\ntwo\nthree\n")?;
    std::fs::write(src.join(".gitignore"), "target/\n")?;
    git.out(&src, &["init", "-q"]).await?;
    git.out(&src, &["add", "."]).await?;
    git.out(&src, &["commit", "-q", "-m", "base"]).await?;
    let base = git.out(&src, &["rev-parse", "HEAD"]).await?;
    let rec = WtRecord {
        info: WtInfo {
            name: WtName::parse("t")?,
            agent: "claude-code".into(),
            status: WtStatus::Running,
            repo: src.clone(),
            branch: "main".into(),
            base,
            path: src.clone(),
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
    Ok(Repo {
        _tmp: tmp,
        git,
        rec,
    })
}

#[tokio::test]
async fn empty_diff_without_changes() -> TestResult {
    let r = repo().await?;
    let d = review::diff(&r.git, &r.rec).await?;
    assert_eq!(d.diff, "");
    assert_eq!(d.base, r.rec.info.base);
    assert_eq!(d.changes, Default::default());
    Ok(())
}

#[tokio::test]
async fn diff_covers_commits_uncommitted_and_untracked() -> TestResult {
    let r = repo().await?;
    let p = r.path();
    // Committed change.
    std::fs::write(p.join("b.txt"), "bee\n")?;
    r.git(&["add", "b.txt"]).await?;
    r.git(&["commit", "-q", "-m", "add b"]).await?;
    // Uncommitted change to a tracked file.
    std::fs::write(p.join("a.txt"), "one\nTWO\nthree\n")?;
    // Untracked (and an ignored file that must not show up).
    std::fs::create_dir_all(p.join("src"))?;
    std::fs::write(p.join("src/new file.rs"), "fn main() {}\n// end\n")?;
    std::fs::create_dir_all(p.join("target"))?;
    std::fs::write(p.join("target/out.bin"), "ignored\n")?;

    let d = review::diff(&r.git, &r.rec).await?;
    assert!(d.diff.contains("+bee\n"), "{}", d.diff);
    assert!(d.diff.contains("-two\n+TWO\n"), "{}", d.diff);
    assert!(d.diff.contains("new file mode"), "{}", d.diff);
    assert!(d.diff.contains("+fn main() {}\n+// end\n"), "{}", d.diff);
    assert!(!d.diff.contains("ignored"), "{}", d.diff);
    assert_eq!(d.changes.files, ["a.txt", "b.txt", "src/new file.rs"]);
    // Same numbers as `wt list` (changes::parse): tracked line counts.
    assert_eq!(d.changes.added, 2);
    assert_eq!(d.changes.removed, 1);
    Ok(())
}

#[tokio::test]
async fn deleted_files_show_up() -> TestResult {
    let r = repo().await?;
    std::fs::remove_file(r.path().join("a.txt"))?;
    let d = review::diff(&r.git, &r.rec).await?;
    assert!(d.diff.contains("deleted file mode"), "{}", d.diff);
    assert_eq!(d.changes.removed, 3);
    assert_eq!(d.changes.files, ["a.txt"]);
    Ok(())
}

#[tokio::test]
async fn huge_diffs_are_truncated() -> TestResult {
    let r = repo().await?;
    let line = "x".repeat(99) + "\n";
    std::fs::write(r.path().join("big.txt"), line.repeat(30_000))?;
    let d = review::diff(&r.git, &r.rec).await?;
    assert!(d.diff.len() <= review::MAX_DIFF_BYTES + 100);
    let last = d.diff.lines().last().unwrap_or_default();
    assert!(
        last.starts_with("... diff truncated (") && last.ends_with(" bytes omitted)"),
        "{last}"
    );
    assert_eq!(d.changes.files, ["big.txt"]);
    Ok(())
}

#[tokio::test]
async fn comment_quotes_the_line() -> TestResult {
    let r = repo().await?;
    std::fs::write(r.path().join("a.txt"), "one\n    let  x =\t2;   \nthree\n")?;
    let msg = review::comment_message(&r.git, &r.rec, "a.txt:2", "use a const\nplease").await?;
    assert_eq!(
        msg,
        "Review comment on a.txt:2 (line: \"let x = 2;\"): use a const / please"
    );
    assert!(!msg.contains('\n'));
    Ok(())
}

#[tokio::test]
async fn comment_on_missing_line_or_file() -> TestResult {
    let r = repo().await?;
    let msg = review::comment_message(&r.git, &r.rec, "a.txt:4", "x").await?;
    assert_eq!(msg, "Review comment on a.txt:4 (line not found): x");
    let msg = review::comment_message(&r.git, &r.rec, "gone.rs:1", "x").await?;
    assert_eq!(msg, "Review comment on gone.rs:1 (line not found): x");
    std::fs::create_dir_all(r.path().join("dir"))?;
    let msg = review::comment_message(&r.git, &r.rec, "dir:1", "x").await?;
    assert_eq!(msg, "Review comment on dir:1 (line not found): x");
    Ok(())
}

#[tokio::test]
async fn comment_truncates_long_lines() -> TestResult {
    let r = repo().await?;
    std::fs::write(r.path().join("long.txt"), "y".repeat(500))?;
    let msg = review::comment_message(&r.git, &r.rec, "long.txt:1", "x").await?;
    assert!(
        msg.contains(&format!("\"{}...\"", "y".repeat(200))),
        "{msg}"
    );
    assert!(!msg.contains(&"y".repeat(201)));
    Ok(())
}

#[tokio::test]
async fn comment_refuses_symlinks_out_of_the_worktree() -> TestResult {
    let r = repo().await?;
    let outside: PathBuf = r.path().parent().ok_or("no parent")?.join("secret.txt");
    std::fs::write(&outside, "secret\n")?;
    std::os::unix::fs::symlink(&outside, r.path().join("link.txt"))?;
    let err = review::comment_message(&r.git, &r.rec, "link.txt:1", "x").await;
    assert!(err.is_err(), "{err:?}");
    // A symlink that stays inside the checkout is fine.
    std::os::unix::fs::symlink("a.txt", r.path().join("inside.txt"))?;
    let msg = review::comment_message(&r.git, &r.rec, "inside.txt:1", "x").await?;
    assert!(msg.contains("(line: \"one\")"), "{msg}");
    // Bad locations are rejected here too.
    assert!(
        review::comment_message(&r.git, &r.rec, "../secret.txt:1", "x")
            .await
            .is_err()
    );
    Ok(())
}
