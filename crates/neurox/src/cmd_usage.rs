//! `neurox sys usage`.
//!
//! OWNER: M2 subagent "usage" (human-readable output).

use neurox_core::api::{SysUsage, SysUsageParams};

use crate::Client;

/// Parses Unix seconds or a duration ago (`30m`, `2h`, `7d`) into Unix seconds.
pub fn parse_time(text: &str) -> anyhow::Result<i64> {
    let _ = text;
    anyhow::bail!("not implemented yet (M2)")
}

pub async fn usage(
    json: bool,
    c: &mut Client,
    since: Option<&str>,
    until: Option<&str>,
) -> anyhow::Result<()> {
    let since = since.map(parse_time).transpose()?;
    let until = until.map(parse_time).transpose()?;
    let report = c.call::<SysUsage>(SysUsageParams { since, until }).await?;
    let _ = json;
    println!("{}", serde_json::to_string_pretty(&report)?);
    Ok(())
}
