//! `neurox project network allow|ask|deny|list`.
//!
//! OWNER: M3 subagent "network" (human-readable output).

use std::path::PathBuf;

use neurox_core::api::{Decision, NetworkListParams, NetworkRuleParams, ProjectNetworkList, ProjectNetworkSet};

use crate::Client;

pub async fn network_set(
    json: bool,
    c: &mut Client,
    repo: PathBuf,
    pattern: &str,
    decision: Decision,
) -> anyhow::Result<()> {
    let rule = c
        .call::<ProjectNetworkSet>(NetworkRuleParams {
            repo,
            pattern: pattern.to_owned(),
            decision,
        })
        .await?;
    let _ = json;
    crate::print_json(&rule)
}

pub async fn network_list(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    let rules = c.call::<ProjectNetworkList>(NetworkListParams { repo }).await?;
    let _ = json;
    crate::print_json(&rules)
}
