//! `neurox approve list|show|yes|no|policy`.
//!
//! OWNER: M3 subagent "approvals" (human-readable output).

use neurox_core::api::{
    ApprovalDecideParams, ApprovalKind, ApprovalRef, ApproveList, ApproveListParams, ApproveNo,
    ApprovePolicyGet, ApprovePolicySet, ApproveShow, ApproveYes, Decision, PolicyEntry,
};

use crate::Client;

pub async fn list(json: bool, c: &mut Client, all: bool) -> anyhow::Result<()> {
    let items = c.call::<ApproveList>(ApproveListParams { all }).await?;
    let _ = json;
    crate::print_json(&items)
}

pub async fn show(json: bool, c: &mut Client, id: i64) -> anyhow::Result<()> {
    let item = c.call::<ApproveShow>(ApprovalRef { id }).await?;
    let _ = json;
    crate::print_json(&item)
}

pub async fn decide(json: bool, c: &mut Client, id: i64, approve: bool, note: Option<String>) -> anyhow::Result<()> {
    let params = ApprovalDecideParams { id, note };
    let item = if approve {
        c.call::<ApproveYes>(params).await?
    } else {
        c.call::<ApproveNo>(params).await?
    };
    let _ = json;
    crate::print_json(&item)
}

pub async fn policy_get(json: bool, c: &mut Client) -> anyhow::Result<()> {
    let entries = c.call::<ApprovePolicyGet>(()).await?;
    let _ = json;
    crate::print_json(&entries)
}

pub async fn policy_set(json: bool, c: &mut Client, kind: ApprovalKind, decision: Decision) -> anyhow::Result<()> {
    let entry = c.call::<ApprovePolicySet>(PolicyEntry { kind, decision }).await?;
    let _ = json;
    crate::print_json(&entry)
}
