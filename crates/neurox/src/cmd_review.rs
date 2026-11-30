//! `neurox review diff|comment`.
//!
//! OWNER: M2 subagent "review" (human-readable output).

use neurox_core::api::{ReviewComment, ReviewCommentParams, ReviewDiffGet, WtRef};
use neurox_core::names::WtName;

use crate::Client;

pub async fn diff(json: bool, c: &mut Client, name: &WtName) -> anyhow::Result<()> {
    let diff = c
        .call::<ReviewDiffGet>(WtRef { name: name.clone() })
        .await?;
    let _ = json;
    println!("{}", serde_json::to_string_pretty(&diff)?);
    Ok(())
}

pub async fn comment(
    json: bool,
    c: &mut Client,
    name: &WtName,
    location: &str,
    text: &str,
) -> anyhow::Result<()> {
    c.call::<ReviewComment>(ReviewCommentParams {
        name: name.clone(),
        location: location.to_owned(),
        text: text.to_owned(),
    })
    .await?;
    let _ = json;
    Ok(())
}
