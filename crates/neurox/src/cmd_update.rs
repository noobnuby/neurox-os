//! `neurox sys update` and `neurox sys rollback` (docs/spec.md §14,
//! ADR 0012).

use std::io::{IsTerminal, Write};
use std::path::PathBuf;

use neurox_core::api::{
    error_code, RollbackInfo, RunningWorktrees, SysRollback, SysRollbackParams, SysUpdate,
    SysUpdateParams, SysUpdateStatus, UpdateInfo, UpdateState,
};
use neurox_core::rpc::RpcError;

use crate::format;
use crate::Client;

/// What `sys update` was asked to do with running worktrees.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RunningChoice {
    /// No flag: ask on a terminal, otherwise wait.
    Ask,
    Given(RunningWorktrees),
}

pub struct UpdateArgs {
    pub flake: Option<String>,
    pub system: Option<PathBuf>,
    pub running: RunningChoice,
    pub timeout_secs: Option<u64>,
    pub reboot: bool,
}

fn state_text(state: UpdateState) -> &'static str {
    match state {
        UpdateState::Idle => "idle",
        UpdateState::Waiting => "waiting for worktrees",
        UpdateState::Building => "building",
        UpdateState::ReadyToReboot => "ready to reboot",
        UpdateState::Trying => "trying the new system",
        UpdateState::Succeeded => "succeeded",
        UpdateState::RolledBack => "rolled back",
        UpdateState::Failed => "failed",
    }
}

pub fn info_text(info: &UpdateInfo) -> String {
    let mut out = format!("update     {}\n", state_text(info.state));
    out.push_str(&format!(
        "running    generation {}\n",
        info.current_generation
    ));
    if let Some(target) = info.target_generation {
        out.push_str(&format!("target     generation {target}\n"));
    }
    if let Some(system) = &info.target_system {
        out.push_str(&format!("system     {system}\n"));
    }
    if let Some(ts) = info.started_at {
        out.push_str(&format!("started    {} UTC\n", format::timestamp(ts)));
    }
    if let Some(ts) = info.finished_at {
        out.push_str(&format!("finished   {} UTC\n", format::timestamp(ts)));
    }
    if let Some(message) = &info.message {
        out.push_str(&format!("\n{message}\n"));
    }
    out
}

pub async fn status(json: bool, c: &mut Client) -> anyhow::Result<()> {
    let info = c.call::<SysUpdateStatus>(()).await?;
    if json {
        return crate::print_json(&info);
    }
    print!("{}", info_text(&info));
    Ok(())
}

/// Worktrees named by a `--refuse` error.
pub fn running_from_error(e: &anyhow::Error) -> Option<Vec<String>> {
    let rpc = e.downcast_ref::<RpcError>()?;
    if rpc.code != error_code::INVALID_STATE {
        return None;
    }
    let names = rpc.data.as_ref()?.get("running")?.as_array()?;
    Some(
        names
            .iter()
            .filter_map(|n| n.as_str().map(str::to_owned))
            .collect(),
    )
}

/// Asks what to do with running worktrees; `None` cancels.
fn ask_running(names: &[String]) -> anyhow::Result<Option<RunningWorktrees>> {
    eprintln!("These worktrees are running: {}", names.join(", "));
    eprint!("[s]top them (they resume after the reboot if wt.auto_resume is on), [w]ait for them, or [c]ancel? ");
    std::io::stderr().flush()?;
    let mut answer = String::new();
    std::io::stdin().read_line(&mut answer)?;
    Ok(parse_running_answer(&answer))
}

pub fn parse_running_answer(answer: &str) -> Option<RunningWorktrees> {
    match answer.trim().to_ascii_lowercase().as_str() {
        "s" | "stop" => Some(RunningWorktrees::Stop),
        "w" | "wait" => Some(RunningWorktrees::Wait),
        _ => None,
    }
}

pub async fn update(json: bool, c: &mut Client, args: UpdateArgs) -> anyhow::Result<()> {
    let system = match &args.system {
        // `./result` is a symlink into the store; agentd wants the store path.
        Some(path) => Some(
            std::fs::canonicalize(path)
                .map_err(|e| crate::Usage(format!("--system {}: {e}", path.display())))?,
        ),
        None => None,
    };
    let interactive = std::io::stdin().is_terminal() && !json;
    let running = match args.running {
        RunningChoice::Given(r) => r,
        RunningChoice::Ask if interactive => RunningWorktrees::Refuse,
        RunningChoice::Ask => RunningWorktrees::Wait,
    };
    let mut params = SysUpdateParams {
        flake: args.flake,
        system,
        running,
        timeout_secs: args.timeout_secs,
        reboot: args.reboot,
    };
    if !json {
        eprintln!("installing the new system (this can take a while)...");
    }
    let info = match c.call::<SysUpdate>(params.clone()).await {
        Ok(info) => info,
        Err(e) if args.running == RunningChoice::Ask && interactive => {
            let Some(names) = running_from_error(&e) else {
                return Err(e);
            };
            let Some(choice) = ask_running(&names)? else {
                anyhow::bail!("cancelled");
            };
            params.running = choice;
            if choice == RunningWorktrees::Wait {
                eprintln!("waiting for the worktrees to finish...");
            }
            c.call::<SysUpdate>(params).await?
        }
        Err(e) => return Err(e),
    };
    if json {
        return crate::print_json(&info);
    }
    print!("{}", info_text(&info));
    if info.state == UpdateState::ReadyToReboot {
        if args.reboot {
            println!("rebooting now");
        } else {
            println!("reboot to try it: sudo systemctl reboot");
        }
    }
    Ok(())
}

pub fn rollback_text(info: &RollbackInfo) -> String {
    let next = if info.reboot_required {
        "reboot to use it: sudo systemctl reboot"
    } else {
        "rebooting now"
    };
    format!(
        "generation {} is the default again (was {}); {next}\n",
        info.to_generation, info.from_generation
    )
}

pub async fn rollback(json: bool, c: &mut Client, reboot: bool) -> anyhow::Result<()> {
    let info = c.call::<SysRollback>(SysRollbackParams { reboot }).await?;
    if json {
        return crate::print_json(&info);
    }
    print!("{}", rollback_text(&info));
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn status_text_lists_what_is_known() {
        let info = UpdateInfo {
            state: UpdateState::RolledBack,
            current_generation: 2,
            target_generation: Some(3),
            target_system: Some("/nix/store/abc-nixos-system".into()),
            started_at: Some(0),
            finished_at: Some(60),
            message: Some("generation 3 was not kept".into()),
        };
        let text = info_text(&info);
        assert!(
            text.starts_with(
                "update     rolled back\nrunning    generation 2\ntarget     generation 3\n"
            ),
            "{text}"
        );
        assert!(text.contains("finished   1970-01-01 00:01:00 UTC"));
        assert!(text.ends_with("\ngeneration 3 was not kept\n"));
        let idle = UpdateInfo {
            state: UpdateState::Idle,
            current_generation: 1,
            target_generation: None,
            target_system: None,
            started_at: None,
            finished_at: None,
            message: None,
        };
        assert_eq!(
            info_text(&idle),
            "update     idle\nrunning    generation 1\n"
        );
    }

    #[test]
    fn refuse_errors_name_the_worktrees() {
        let rpc = RpcError {
            code: error_code::INVALID_STATE,
            message: "worktrees are running".into(),
            data: Some(serde_json::json!({"running": ["a", "b/c"]})),
        };
        assert_eq!(
            running_from_error(&rpc.into()),
            Some(vec!["a".to_owned(), "b/c".to_owned()])
        );
        let other = RpcError::new(error_code::INVALID_STATE, "busy");
        assert_eq!(running_from_error(&other.into()), None);
        assert_eq!(running_from_error(&anyhow::anyhow!("x")), None);
    }

    #[test]
    fn answers() {
        assert_eq!(parse_running_answer("s\n"), Some(RunningWorktrees::Stop));
        assert_eq!(parse_running_answer(" Wait "), Some(RunningWorktrees::Wait));
        assert_eq!(parse_running_answer(""), None);
        assert_eq!(parse_running_answer("c"), None);
    }

    #[test]
    fn rollback_lines() {
        let info = RollbackInfo {
            from_generation: 4,
            to_generation: 3,
            reboot_required: true,
        };
        assert_eq!(
            rollback_text(&info),
            "generation 3 is the default again (was 4); reboot to use it: sudo systemctl reboot\n"
        );
    }
}
