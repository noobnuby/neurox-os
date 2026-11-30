//! Runs the real `agentd sandbox-exec` (Landlock + seccomp are irreversible,
//! so they are tested in a child process).

use std::process::Command;

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn sandbox_exec_confines_writes_to_rw_paths() -> TestResult {
    let dir = tempfile::tempdir()?;
    let allowed = dir.path().join("allowed");
    std::fs::create_dir(&allowed)?;
    let denied = dir.path().join("denied");
    let script = format!(
        "touch {a}/ok || exit 10; touch {d} 2>/dev/null && exit 11; cat /etc/hostname >/dev/null 2>&1; exit 0",
        a = allowed.display(),
        d = denied.display()
    );
    let output = Command::new(env!("CARGO_BIN_EXE_agentd"))
        .args(["sandbox-exec", "--rw"])
        .arg(&allowed)
        .args(["--ro", "/"])
        .args(["--", "sh", "-c", &script])
        .output()?;
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("does not enforce Landlock") {
        eprintln!("skipping: kernel without Landlock ({stderr})");
        return Ok(());
    }
    assert_eq!(output.status.code(), Some(0), "stderr: {stderr}");
    assert!(allowed.join("ok").exists());
    assert!(!denied.exists());
    Ok(())
}

#[test]
fn sandbox_exec_blocks_denied_syscalls() -> TestResult {
    // `unshare -m` would need mount(2) to make mounts private; with the
    // filter it must fail even where user namespaces are allowed.
    let output = Command::new(env!("CARGO_BIN_EXE_agentd"))
        .args(["sandbox-exec", "--rw", "/", "--"])
        .args([
            "sh",
            "-c",
            "unshare -r -m mount -t tmpfs none /mnt 2>&1; echo rc=$?",
        ])
        .output()?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    let stderr = String::from_utf8_lossy(&output.stderr);
    if stderr.contains("does not enforce Landlock") {
        eprintln!("skipping: kernel without Landlock ({stderr})");
        return Ok(());
    }
    assert!(
        !stdout.contains("rc=0"),
        "mount succeeded: {stdout} {stderr}"
    );
    Ok(())
}
