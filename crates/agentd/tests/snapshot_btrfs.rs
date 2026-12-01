//! End-to-end checkpoint test on a real btrfs file system (ADR 0006,
//! docs/spec.md §15 M2: "롤백 후 파일과 빌드 산출물이 스냅샷 시점과 일치").
//!
//! Runs only when `NEUROX_BTRFS_TEST_DIR` points to a writable btrfs mount and
//! the test runs as root with `btrfs`, `rsync` and `git` in PATH, e.g. in a
//! privileged container with a loop-mounted btrfs image.

use std::path::{Path, PathBuf};

use agentd::config::Config;
use agentd::db::WtRecord;
use agentd::snapshot::{CreateOptions, Snapshots};
use agentd::util::{Git, HumanUser};
use neurox_core::api::{error_code, WtInfo, WtStatus};
use neurox_core::names::WtName;

type TestResult = Result<(), Box<dyn std::error::Error>>;

const MANUAL: CreateOptions = CreateOptions {
    auto: false,
    dedup: false,
};
const AUTO: CreateOptions = CreateOptions {
    auto: true,
    dedup: true,
};

fn btrfs(args: &[&str]) -> TestResult {
    let out = std::process::Command::new("btrfs").args(args).output()?;
    if !out.status.success() {
        return Err(format!("btrfs {args:?}: {}", String::from_utf8_lossy(&out.stderr)).into());
    }
    Ok(())
}

async fn git(g: &Git, dir: &Path, args: &[&str]) -> Result<String, Box<dyn std::error::Error>> {
    g.out(dir, args)
        .await
        .map_err(|e| format!("git {args:?}: {}", e.message).into())
}

fn read(path: &Path) -> Result<String, Box<dyn std::error::Error>> {
    Ok(std::fs::read_to_string(path).map_err(|e| format!("{}: {e}", path.display()))?)
}

/// Observable git state of a checkout.
#[derive(Debug, PartialEq, Eq)]
struct GitState {
    head: String,
    head_ref: String,
    branch: String,
    status: String,
    staged: String,
}

async fn git_state(g: &Git, src: &Path) -> Result<GitState, Box<dyn std::error::Error>> {
    Ok(GitState {
        head: git(g, src, &["rev-parse", "HEAD"]).await?,
        head_ref: git(g, src, &["rev-parse", "--symbolic-full-name", "HEAD"]).await?,
        branch: git(g, src, &["rev-parse", "refs/heads/neurox/t1"]).await?,
        status: git(
            g,
            src,
            &["status", "--porcelain=v1", "--untracked-files=all"],
        )
        .await?,
        staged: git(g, src, &["diff", "--cached", "--name-status"]).await?,
    })
}

#[tokio::test]
async fn create_list_rollback_on_btrfs() -> TestResult {
    let Ok(root) = std::env::var("NEUROX_BTRFS_TEST_DIR") else {
        eprintln!("skipping: NEUROX_BTRFS_TEST_DIR is not set");
        return Ok(());
    };
    let base = PathBuf::from(root).join(format!("snapshot-test-{}", std::process::id()));
    let result = scenario(&base).await;
    // Best-effort cleanup of the subvolumes.
    for dir in [
        base.join("state/snapshots/t1"),
        base.join("state/worktrees"),
    ] {
        if let Ok(entries) = std::fs::read_dir(&dir) {
            for entry in entries.flatten() {
                if entry.path().is_dir() {
                    let _ = btrfs(&["subvolume", "delete", &entry.path().to_string_lossy()]);
                }
            }
        }
    }
    let _ = std::fs::remove_dir_all(&base);
    result
}

async fn scenario(base: &Path) -> TestResult {
    let state = base.join("state");
    let cfg = Config {
        state_dir: state.clone(),
        ..Config::default()
    };
    std::fs::create_dir_all(cfg.worktrees_dir())?;
    std::fs::create_dir_all(cfg.snapshots_dir())?;
    let home = base.join("home");
    std::fs::create_dir_all(&home)?;
    std::fs::write(
        home.join(".gitconfig"),
        "[user]\n\tname = Test\n\temail = test@example.invalid\n[init]\n\tdefaultBranch = main\n",
    )?;
    let human = HumanUser {
        name: "root".to_owned(),
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        home,
    };
    let g = Git {
        human,
        path_env: std::env::var("PATH")?,
    };

    // Main repository.
    let repo = base.join("repo");
    std::fs::create_dir_all(&repo)?;
    git(&g, &repo, &["init", "-q"]).await?;
    std::fs::write(repo.join("a.txt"), "base\n")?;
    std::fs::write(repo.join(".gitignore"), "target/\n")?;
    git(&g, &repo, &["add", "-A"]).await?;
    git(&g, &repo, &["commit", "-qm", "init"]).await?;
    let base_commit = git(&g, &repo, &["rev-parse", "HEAD"]).await?;

    // Worktree subvolume with checkout and agent home (like `wt create`).
    let wt_dir = cfg.worktrees_dir().join("t1");
    btrfs(&["subvolume", "create", &wt_dir.to_string_lossy()])?;
    let src = wt_dir.join("src");
    git(
        &g,
        &repo,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "neurox/t1",
            &src.to_string_lossy(),
            &base_commit,
        ],
    )
    .await?;
    std::fs::create_dir(wt_dir.join("home"))?;
    std::fs::write(wt_dir.join("home/session.log"), "s1\n")?;

    let name = WtName::parse("t1")?;
    let rec = WtRecord {
        info: WtInfo {
            name: name.clone(),
            agent: "claude".to_owned(),
            status: WtStatus::Running,
            repo: repo.clone(),
            branch: "neurox/t1".to_owned(),
            base: base_commit.clone(),
            path: src.clone(),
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

    // State at the snapshot: a commit, a staged file, an unstaged edit, an
    // untracked file and ignored build outputs.
    std::fs::write(src.join("a.txt"), "v1\n")?;
    git(&g, &src, &["commit", "-qam", "v1"]).await?;
    std::fs::write(src.join("b.txt"), "staged\n")?;
    git(&g, &src, &["add", "b.txt"]).await?;
    std::fs::write(src.join("a.txt"), "v1 dirty\n")?;
    std::fs::write(src.join("untracked.txt"), "u\n")?;
    std::fs::create_dir_all(src.join("target/deep"))?;
    std::fs::write(src.join("target/out.bin"), [0u8, 1, 2, 3, 255])?;
    std::fs::write(src.join("target/deep/obj.o"), "object\n")?;
    let before = git_state(&g, &src).await?;
    assert_eq!(before.head_ref, "refs/heads/neurox/t1");
    assert!(before.staged.contains("b.txt"), "{before:?}");

    let snaps = Snapshots::new(&cfg);
    assert!(snaps.list(&name)?.is_empty());
    let s1 = snaps
        .create(&g, &rec, &wt_dir, "first", MANUAL)
        .await?
        .ok_or("manual snapshot skipped")?;
    assert_eq!(s1.head, before.head);
    assert_eq!(s1.reason, "first");
    assert!(!s1.auto);
    assert!(snaps
        .path(&name, &s1.id)
        .join("src/target/out.bin")
        .exists());
    assert!(snaps.index_path(&name, &s1.id).exists());
    // The snapshot is read-only.
    assert!(std::fs::write(snaps.path(&name, &s1.id).join("src/x"), "x").is_err());

    // Deduplication: the last snapshot is younger than 30 s.
    assert_eq!(snaps.create(&g, &rec, &wt_dir, "auto", AUTO).await?, None);

    // The fingerprint is stable and sees ignored build outputs.
    let fp1 = snaps.fingerprint(&g, &src, &s1.head).await.ok_or("no fp")?;
    assert_eq!(
        snaps.fingerprint(&g, &src, &s1.head).await,
        Some(fp1.clone())
    );
    std::fs::write(src.join("target/out.bin"), [9u8; 16])?;
    assert_ne!(
        snaps.fingerprint(&g, &src, &s1.head).await,
        Some(fp1.clone())
    );

    // Work after the snapshot: new commit, other index, edits, deletions,
    // new build outputs, agent home changes.
    git(&g, &src, &["add", "-A"]).await?;
    git(&g, &src, &["commit", "-qm", "later"]).await?;
    std::fs::write(src.join("a.txt"), "v2\n")?;
    std::fs::write(src.join("c.txt"), "c\n")?;
    git(&g, &src, &["add", "c.txt"]).await?;
    std::fs::remove_file(src.join("target/deep/obj.o"))?;
    std::fs::write(src.join("target/new.bin"), "new")?;
    std::fs::write(wt_dir.join("home/session.log"), "s2\n")?;
    assert_ne!(git_state(&g, &src).await?, before);

    // Roll back to the latest snapshot.
    let back = snaps.rollback(&g, &rec, &wt_dir, None).await?;
    assert_eq!(back, s1);
    assert_eq!(git_state(&g, &src).await?, before);
    assert_eq!(read(&src.join("a.txt"))?, "v1 dirty\n");
    assert_eq!(read(&src.join("b.txt"))?, "staged\n");
    assert_eq!(read(&src.join("untracked.txt"))?, "u\n");
    assert!(!src.join("c.txt").exists());
    assert_eq!(
        std::fs::read(src.join("target/out.bin"))?,
        [0u8, 1, 2, 3, 255]
    );
    assert_eq!(read(&src.join("target/deep/obj.o"))?, "object\n");
    assert!(!src.join("target/new.bin").exists());
    assert_eq!(read(&wt_dir.join("home/session.log"))?, "s1\n");

    // A second snapshot with a detached HEAD; ids are unique within a second
    // and the list is newest first.
    git(&g, &src, &["checkout", "-q", "--detach"]).await?;
    std::fs::write(src.join("detached.txt"), "d\n")?;
    let detached = git_state(&g, &src).await?;
    assert_eq!(detached.head_ref, "HEAD");
    let s2 = snaps
        .create(&g, &rec, &wt_dir, "detached", MANUAL)
        .await?
        .ok_or("manual snapshot skipped")?;
    assert_ne!(s2.id, s1.id);
    let ids: Vec<String> = snaps.list(&name)?.into_iter().map(|s| s.id).collect();
    assert_eq!(ids, [s2.id.clone(), s1.id.clone()]);

    // Back on the branch with more work, then roll back to the detached one.
    std::fs::remove_file(src.join("detached.txt"))?;
    git(&g, &src, &["checkout", "-q", "neurox/t1"]).await?;
    std::fs::write(src.join("a.txt"), "v3\n")?;
    git(&g, &src, &["commit", "-qam", "v3"]).await?;
    let after_s2 = git_state(&g, &src).await?;
    let back = snaps.rollback(&g, &rec, &wt_dir, Some(&s2.id)).await?;
    assert_eq!(back.id, s2.id);
    let now = git_state(&g, &src).await?;
    assert_eq!(now.head_ref, "HEAD");
    assert_eq!(now.head, detached.head);
    assert_eq!(now.status, detached.status);
    assert_eq!(now.staged, detached.staged);
    // A detached rollback leaves the branch alone.
    assert_eq!(now.branch, after_s2.branch);
    assert_eq!(read(&src.join("detached.txt"))?, "d\n");

    // And back to the first one: re-attached to the branch at its commit.
    snaps.rollback(&g, &rec, &wt_dir, Some(&s1.id)).await?;
    assert_eq!(git_state(&g, &src).await?, before);
    assert!(!src.join("detached.txt").exists());

    // The agent's own rollback restores the checkout but keeps its home
    // (session and usage records, ADR 0009).
    std::fs::write(src.join("a.txt"), "v4\n")?;
    std::fs::write(src.join("target/new.bin"), "new")?;
    std::fs::write(wt_dir.join("home/session.log"), "s3\n")?;
    let back = snaps
        .rollback_checkout(&g, &rec, &wt_dir, Some(&s1.id))
        .await?;
    assert_eq!(back.id, s1.id);
    assert_eq!(git_state(&g, &src).await?, before);
    assert_eq!(read(&src.join("a.txt"))?, "v1 dirty\n");
    assert!(!src.join("target/new.bin").exists());
    assert_eq!(read(&wt_dir.join("home/session.log"))?, "s3\n");

    // Unknown snapshot ids.
    let err = snaps
        .rollback(&g, &rec, &wt_dir, Some("1-1"))
        .await
        .err()
        .ok_or("expected an error")?;
    assert_eq!(err.code, error_code::NOT_FOUND);

    eprintln!("btrfs snapshot test passed in {}", base.display());
    Ok(())
}
