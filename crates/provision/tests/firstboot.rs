//! First boot refuses a neurox.toml holding a secret before changing
//! anything, and never prints the value.

use std::process::Command;

const BIN: &str = env!("CARGO_BIN_EXE_neurox-firstboot");
const SECRET: &str = "sk-ant-api03-DONOTPRINTME";

#[test]
fn check_accepts_a_valid_file_and_refuses_secrets() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let good = dir.path().join("good.toml");
    std::fs::write(
        &good,
        "[user]\nname = \"me\"\n[agent]\ndefault = \"codex\"\n",
    )?;
    let out = Command::new(BIN).arg("--check").arg(&good).output()?;
    assert!(out.status.success(), "{out:?}");

    let bad = dir.path().join("bad.toml");
    std::fs::write(
        &bad,
        format!("[agent]\ndefault = \"claude\"\napi = \"{SECRET}\"\n"),
    )?;
    let out = Command::new(BIN).arg("--check").arg(&bad).output()?;
    assert_eq!(out.status.code(), Some(2));
    let stderr = String::from_utf8_lossy(&out.stderr);
    assert!(stderr.contains("line 3"), "{stderr}");
    assert!(stderr.contains("agent.api"), "{stderr}");
    assert!(stderr.contains("looks like a secret"), "{stderr}");
    assert!(!stderr.contains("DONOTPRINTME"), "{stderr}");
    Ok(())
}

#[test]
fn first_boot_with_a_secret_changes_nothing() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let config = dir.path().join("neurox.toml");
    std::fs::write(
        &config,
        format!("[user]\nname = \"me\"\ntoken = \"{SECRET}\"\n"),
    )?;
    let done = dir.path().join("firstboot.done");
    let local = dir.path().join("agentd.local.toml");
    let out = Command::new(BIN)
        .arg("--config")
        .arg(&config)
        .arg("--done-file")
        .arg(&done)
        .arg("--agentd-local")
        .arg(&local)
        .arg("--no-metadata")
        .output()?;
    assert!(!out.status.success(), "{out:?}");
    let all = format!(
        "{}{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(all.contains("user.token"), "{all}");
    assert!(all.contains("nothing applied"), "{all}");
    assert!(!all.contains("DONOTPRINTME"), "{all}");
    assert!(!done.exists());
    assert!(!local.exists());
    Ok(())
}

#[test]
fn first_boot_stops_once_done() -> Result<(), Box<dyn std::error::Error>> {
    let dir = tempfile::tempdir()?;
    let done = dir.path().join("firstboot.done");
    std::fs::write(&done, "")?;
    // An invalid config is not even read once the marker exists.
    let config = dir.path().join("neurox.toml");
    std::fs::write(&config, "[notify]\n")?;
    let out = Command::new(BIN)
        .arg("--config")
        .arg(&config)
        .arg("--done-file")
        .arg(&done)
        .output()?;
    assert!(out.status.success(), "{out:?}");
    Ok(())
}
