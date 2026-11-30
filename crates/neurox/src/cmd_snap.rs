//! `neurox snap list|create|rollback`.
//!
//! OWNER: M2 subagent "snapshots" (human-readable output).

use neurox_core::api::{
    SnapCreate, SnapCreateParams, SnapList, SnapRollback, SnapRollbackParams, WtRef,
};
use neurox_core::names::WtName;

use crate::Client;

pub async fn list(json: bool, c: &mut Client, name: &WtName) -> anyhow::Result<()> {
    let snaps = c.call::<SnapList>(WtRef { name: name.clone() }).await?;
    let _ = json;
    println!("{}", serde_json::to_string_pretty(&snaps)?);
    Ok(())
}

pub async fn create(
    json: bool,
    c: &mut Client,
    name: &WtName,
    reason: Option<String>,
) -> anyhow::Result<()> {
    let snap = c
        .call::<SnapCreate>(SnapCreateParams {
            name: name.clone(),
            reason,
        })
        .await?;
    let _ = json;
    println!("{}", serde_json::to_string_pretty(&snap)?);
    Ok(())
}

pub async fn rollback(
    json: bool,
    c: &mut Client,
    name: &WtName,
    snapshot: Option<String>,
) -> anyhow::Result<()> {
    let snap = c
        .call::<SnapRollback>(SnapRollbackParams {
            name: name.clone(),
            snapshot,
        })
        .await?;
    let _ = json;
    println!("{}", serde_json::to_string_pretty(&snap)?);
    Ok(())
}
