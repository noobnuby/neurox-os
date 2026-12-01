//! `neurox project init` and `neurox project deps add|rm|list|lock`.
//!
//! OWNER: M4 subagent "init" (human-readable output).

use std::path::PathBuf;

use crate::Client;

/// `project init`: shows the draft; saves it after confirmation or `--yes`.
pub async fn init(json: bool, c: &mut Client, repo: PathBuf, yes: bool) -> anyhow::Result<()> {
    use neurox_core::api::{ProjectInit, ProjectInitParams};
    let draft = c
        .call::<ProjectInit>(ProjectInitParams {
            repo: repo.clone(),
            write: false,
        })
        .await?;
    let save = yes
        || (!json
            && crate::confirm(&format!(
                "{}\nSave as {}? [y/N] ",
                draft.content,
                draft.path.display()
            ))
            .is_ok());
    let result = if save {
        c.call::<ProjectInit>(ProjectInitParams { repo, write: true })
            .await?
    } else {
        draft
    };
    crate::print_json(&result)
}

pub async fn deps_add(
    json: bool,
    c: &mut Client,
    repo: PathBuf,
    name: &str,
    version: Option<String>,
) -> anyhow::Result<()> {
    use neurox_core::api::{DepsAddParams, ProjectDepsAdd};
    let deps = c
        .call::<ProjectDepsAdd>(DepsAddParams {
            repo,
            name: name.to_owned(),
            version,
        })
        .await?;
    let _ = json;
    crate::print_json(&deps)
}

pub async fn deps_rm(json: bool, c: &mut Client, repo: PathBuf, name: &str) -> anyhow::Result<()> {
    use neurox_core::api::{DepsRmParams, ProjectDepsRm};
    let deps = c
        .call::<ProjectDepsRm>(DepsRmParams {
            repo,
            name: name.to_owned(),
        })
        .await?;
    let _ = json;
    crate::print_json(&deps)
}

pub async fn deps_list(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    use neurox_core::api::{DepsRepoParams, ProjectDepsList};
    let deps = c.call::<ProjectDepsList>(DepsRepoParams { repo }).await?;
    let _ = json;
    crate::print_json(&deps)
}

pub async fn deps_lock(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    use neurox_core::api::{DepsRepoParams, ProjectDepsLock};
    let lock = c.call::<ProjectDepsLock>(DepsRepoParams { repo }).await?;
    let _ = json;
    crate::print_json(&lock)
}
