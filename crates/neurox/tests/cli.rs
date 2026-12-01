//! Tests of the `neurox` binary itself.

use std::process::Command;

fn neurox() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_neurox"));
    // Point at a socket that cannot exist so tests never touch a real agentd.
    cmd.env("NEUROX_SOCKET", "/nonexistent/neurox-test/agentd.sock");
    cmd
}

type TestResult = Result<(), Box<dyn std::error::Error>>;

#[test]
fn version_works_without_agentd() -> TestResult {
    let out = neurox().arg("--version").output()?;
    assert_eq!(out.status.code(), Some(0));
    let stdout = String::from_utf8(out.stdout)?;
    assert!(stdout.starts_with(&format!("neurox {} (api ", env!("CARGO_PKG_VERSION"))));
    assert!(stdout.contains("agentd unreachable"));
    Ok(())
}

#[test]
fn version_json_is_structured() -> TestResult {
    let out = neurox().args(["--version", "--json"]).output()?;
    assert_eq!(out.status.code(), Some(0));
    let json: serde_json::Value = serde_json::from_slice(&out.stdout)?;
    assert_eq!(json["neurox"]["version"], env!("CARGO_PKG_VERSION"));
    assert!(json["agentd"].is_null());
    assert!(json["agentd_error"].is_string());
    Ok(())
}

#[test]
fn no_command_is_a_usage_error() -> TestResult {
    let out = neurox().output()?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}

#[test]
fn unknown_flag_is_a_usage_error() -> TestResult {
    let out = neurox().arg("--bogus").output()?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}

#[test]
fn commands_exit_5_when_agentd_is_unreachable() -> TestResult {
    let out = neurox().args(["wt", "list"]).output()?;
    assert_eq!(out.status.code(), Some(5));
    assert!(String::from_utf8(out.stderr)?.contains("cannot connect to agentd"));
    Ok(())
}

#[test]
fn invalid_worktree_names_are_usage_errors() -> TestResult {
    let out = neurox().args(["wt", "stop", "Bad_Name"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}

#[test]
fn screen_commands_parse_and_need_agentd() -> TestResult {
    for args in [
        &["screen", "capture", "a", "-o", "x.png"][..],
        &["screen", "view", "a", "--control"],
    ] {
        let out = neurox().args(args).output()?;
        assert_eq!(out.status.code(), Some(5), "{args:?}");
    }
    let out = neurox().args(["screen", "view", "Bad_Name"]).output()?;
    assert_eq!(out.status.code(), Some(2));
    Ok(())
}
