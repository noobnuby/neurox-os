//! `neurox project init` and `neurox project deps add|rm|list|lock`.
//!
//! OWNER: M4 subagent "init" (human-readable output).

use std::path::PathBuf;

use neurox_core::api::{DepInfo, LockInfo, ProjectInitResult};

use crate::Client;

/// `project init`: shows the draft; saves it after confirmation or `--yes`.
/// With `--json` and no `--yes` it only prints the draft (nothing is saved).
pub async fn init(json: bool, c: &mut Client, repo: PathBuf, yes: bool) -> anyhow::Result<()> {
    use neurox_core::api::{ProjectInit, ProjectInitParams};
    let draft = c
        .call::<ProjectInit>(ProjectInitParams {
            repo: repo.clone(),
            write: false,
        })
        .await?;
    if json && !yes {
        return crate::print_json(&draft);
    }
    if !yes {
        print!("{}", init_text(&draft));
        if let Err(e) = crate::confirm(&format!("Save as {}? [y/N] ", draft.path.display())) {
            eprintln!("not saved: {e}");
            return Ok(());
        }
    }
    let saved = c
        .call::<ProjectInit>(ProjectInitParams { repo, write: true })
        .await?;
    if json {
        crate::print_json(&saved)
    } else {
        println!("saved {}", saved.path.display());
        Ok(())
    }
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
    print_deps(json, &deps)
}

pub async fn deps_rm(json: bool, c: &mut Client, repo: PathBuf, name: &str) -> anyhow::Result<()> {
    use neurox_core::api::{DepsRmParams, ProjectDepsRm};
    let deps = c
        .call::<ProjectDepsRm>(DepsRmParams {
            repo,
            name: name.to_owned(),
        })
        .await?;
    print_deps(json, &deps)
}

pub async fn deps_list(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    use neurox_core::api::{DepsRepoParams, ProjectDepsList};
    let deps = c.call::<ProjectDepsList>(DepsRepoParams { repo }).await?;
    print_deps(json, &deps)
}

pub async fn deps_lock(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    use neurox_core::api::{DepsRepoParams, ProjectDepsLock};
    let lock = c.call::<ProjectDepsLock>(DepsRepoParams { repo }).await?;
    if json {
        crate::print_json(&lock)
    } else {
        print!("{}", lock_text(&lock));
        Ok(())
    }
}

fn print_deps(json: bool, deps: &[DepInfo]) -> anyhow::Result<()> {
    if json {
        crate::print_json(&deps)
    } else {
        print!("{}", deps_text(deps));
        Ok(())
    }
}

// ---------------------------------------------------------------- formatting

/// Left-aligned columns separated by three spaces, trailing spaces trimmed.
pub(crate) fn table<const N: usize>(header: [&str; N], rows: &[[String; N]]) -> String {
    let mut widths = header.map(|h| h.chars().count());
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: [&str; N]| {
        let mut out = String::new();
        for (cell, w) in cells.iter().zip(widths) {
            out.push_str(&format!("{cell:<w$}   "));
        }
        let mut out = out.trim_end().to_owned();
        out.push('\n');
        out
    };
    let mut out = line(header);
    for row in rows {
        out.push_str(&line(row.each_ref().map(String::as_str)));
    }
    out
}

/// The draft, then what was found.
fn init_text(draft: &ProjectInitResult) -> String {
    let mut out = draft.content.clone();
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out.push('\n');
    if draft.detected.is_empty() {
        out.push_str("detected: nothing; fill in [deps] and [verify] by hand\n");
    } else {
        out.push_str("detected:\n");
        for d in &draft.detected {
            out.push_str(&format!("  {d}\n"));
        }
    }
    out
}

/// `NAME  REQUEST  LOCKED`, with a hint when something is not locked.
fn deps_text(deps: &[DepInfo]) -> String {
    if deps.is_empty() {
        return "no dependencies in [deps]; add one with `neurox project deps add <name> [version]`\n"
            .to_owned();
    }
    let rows: Vec<[String; 3]> = deps
        .iter()
        .map(|d| {
            [
                d.name.clone(),
                d.request.clone(),
                d.locked
                    .as_ref()
                    .map_or_else(|| "not locked".to_owned(), |p| p.version.clone()),
            ]
        })
        .collect();
    let mut out = table(["NAME", "REQUEST", "LOCKED"], &rows);
    if deps.iter().any(|d| d.locked.is_none()) {
        out.push_str("\nrun `neurox project deps lock` to lock the new entries\n");
    }
    out
}

/// `locked <n> packages → <path>`, the packages and the profile hash.
fn lock_text(lock: &LockInfo) -> String {
    let n = lock.packages.len();
    let mut out = format!(
        "locked {n} package{} → {}\n",
        if n == 1 { "" } else { "s" },
        lock.path.display()
    );
    if n > 0 {
        let rows: Vec<[String; 3]> = lock
            .packages
            .iter()
            .map(|p| [p.name.clone(), p.version.clone(), p.store_path.clone()])
            .collect();
        out.push('\n');
        out.push_str(&table(["NAME", "VERSION", "STORE PATH"], &rows));
        out.push('\n');
    }
    out.push_str(&format!("profile {}\n", lock.profile_hash));
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::LockedPackage;

    fn pkg(name: &str, request: &str, version: &str) -> LockedPackage {
        LockedPackage {
            name: name.to_owned(),
            request: request.to_owned(),
            version: version.to_owned(),
            attr: format!("{name}-attr"),
            store_path: format!("/nix/store/abc-{name}-{version}"),
        }
    }

    #[test]
    fn deps_table_shows_locked_versions_and_hint() {
        let deps = vec![
            DepInfo {
                name: "python".into(),
                request: "3.11".into(),
                locked: Some(pkg("python", "3.11", "3.11.14")),
            },
            DepInfo {
                name: "postgresql".into(),
                request: "16".into(),
                locked: None,
            },
        ];
        assert_eq!(
            deps_text(&deps),
            "NAME         REQUEST   LOCKED\n\
             python       3.11      3.11.14\n\
             postgresql   16        not locked\n\
             \n\
             run `neurox project deps lock` to lock the new entries\n"
        );
    }

    #[test]
    fn deps_table_all_locked_has_no_hint() {
        let deps = vec![DepInfo {
            name: "go".into(),
            request: "*".into(),
            locked: Some(pkg("go", "*", "1.23.4")),
        }];
        let text = deps_text(&deps);
        assert_eq!(text, "NAME   REQUEST   LOCKED\ngo     *         1.23.4\n");
        assert!(deps_text(&[]).starts_with("no dependencies"));
    }

    #[test]
    fn lock_summary() {
        let lock = LockInfo {
            path: PathBuf::from("/src/app/project.lock"),
            backend: "nix".into(),
            source: "nixpkgs/sha256-x".into(),
            packages: vec![pkg("rust", "1.83", "1.83.0"), pkg("go", "*", "1.23.4")],
            profile_hash: "deadbeef".into(),
        };
        assert_eq!(
            lock_text(&lock),
            "locked 2 packages → /src/app/project.lock\n\
             \n\
             NAME   VERSION   STORE PATH\n\
             rust   1.83.0    /nix/store/abc-rust-1.83.0\n\
             go     1.23.4    /nix/store/abc-go-1.23.4\n\
             \n\
             profile deadbeef\n"
        );
        let empty = LockInfo {
            packages: Vec::new(),
            ..lock
        };
        assert_eq!(
            lock_text(&empty),
            "locked 0 packages → /src/app/project.lock\nprofile deadbeef\n"
        );
    }

    #[test]
    fn init_shows_draft_and_findings() {
        let mut draft = ProjectInitResult {
            path: PathBuf::from("/src/app/project.toml"),
            content: "[project]\nname = \"app\"\n".into(),
            detected: vec!["Cargo.toml → rust, cargo".into()],
            written: false,
        };
        assert_eq!(
            init_text(&draft),
            "[project]\nname = \"app\"\n\ndetected:\n  Cargo.toml → rust, cargo\n"
        );
        draft.detected.clear();
        assert!(
            init_text(&draft).ends_with("detected: nothing; fill in [deps] and [verify] by hand\n")
        );
    }
}
