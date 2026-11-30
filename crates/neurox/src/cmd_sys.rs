//! `neurox sys status` and `neurox sys events`.
//!
//! OWNER: M2 subagent "events" (human-readable output).

use neurox_core::api::{SysEvents, SysEventsParams, SysStatus};
use neurox_core::names::WtName;

use crate::Client;

pub async fn status(json: bool, c: &mut Client) -> anyhow::Result<()> {
    let status = c.call::<SysStatus>(()).await?;
    let _ = json;
    println!("{}", serde_json::to_string_pretty(&status)?);
    Ok(())
}

pub async fn events(
    json: bool,
    c: &mut Client,
    since: Option<&str>,
    worktree: Option<WtName>,
    limit: Option<u32>,
) -> anyhow::Result<()> {
    let since = since.map(crate::cmd_usage::parse_time).transpose()?;
    let events = c
        .call::<SysEvents>(SysEventsParams {
            since,
            worktree,
            limit,
        })
        .await?;
    let _ = json;
    println!("{}", serde_json::to_string_pretty(&events)?);
    Ok(())
}
