//! `neurox secret set|rm|list`.
//!
//! OWNER: M3 subagent "secrets" (human-readable output).

use neurox_core::api::{Secret, SecretList, SecretRef, SecretRm, SecretSet, SecretSetParams};

use crate::Client;

pub async fn set(json: bool, c: &mut Client, name: &str, value: String) -> anyhow::Result<()> {
    let info = c
        .call::<SecretSet>(SecretSetParams {
            name: name.to_owned(),
            value: Secret::new(value),
        })
        .await?;
    let _ = json;
    crate::print_json(&info)
}

pub async fn rm(json: bool, c: &mut Client, name: &str) -> anyhow::Result<()> {
    c.call::<SecretRm>(SecretRef { name: name.to_owned() }).await?;
    let _ = json;
    Ok(())
}

pub async fn list(json: bool, c: &mut Client) -> anyhow::Result<()> {
    let items = c.call::<SecretList>(()).await?;
    let _ = json;
    crate::print_json(&items)
}
