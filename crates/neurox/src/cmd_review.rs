//! `neurox review diff|comment`.
//!
//! OWNER: M2 subagent "review" (human-readable output).

use std::io::{IsTerminal, Write};

use neurox_core::api::{ReviewComment, ReviewCommentParams, ReviewDiff, ReviewDiffGet, WtRef};
use neurox_core::names::WtName;

use crate::Client;

const RESET: &str = "\x1b[0m";
const BOLD: &str = "\x1b[1m";
const RED: &str = "\x1b[31m";
const GREEN: &str = "\x1b[32m";
const CYAN: &str = "\x1b[36m";

pub async fn diff(json: bool, c: &mut Client, name: &WtName) -> anyhow::Result<()> {
    let diff = c
        .call::<ReviewDiffGet>(WtRef { name: name.clone() })
        .await?;
    if json {
        return crate::print_json(&diff);
    }
    let color = std::io::stdout().is_terminal();
    let mut out = std::io::stdout().lock();
    out.write_all(render_diff(&diff, color).as_bytes())?;
    out.flush()?;
    Ok(())
}

/// Stat header plus the diff, optionally colored.
fn render_diff(diff: &ReviewDiff, color: bool) -> String {
    let mut out = header(diff);
    out.push('\n');
    if diff.diff.is_empty() {
        return out;
    }
    out.push('\n');
    for line in diff.diff.split_inclusive('\n') {
        let style = if !color {
            None
        } else if line.starts_with("diff --git")
            || line.starts_with("index ")
            || line.starts_with("--- ")
            || line.starts_with("+++ ")
            || line.starts_with("new file mode")
            || line.starts_with("deleted file mode")
        {
            Some(BOLD)
        } else if line.starts_with("@@") {
            Some(CYAN)
        } else if line.starts_with('+') {
            Some(GREEN)
        } else if line.starts_with('-') {
            Some(RED)
        } else {
            None
        };
        match style {
            Some(style) => {
                let body = line.strip_suffix('\n').unwrap_or(line);
                out.push_str(style);
                out.push_str(body);
                out.push_str(RESET);
                if body.len() < line.len() {
                    out.push('\n');
                }
            }
            None => out.push_str(line),
        }
    }
    if !out.ends_with('\n') {
        out.push('\n');
    }
    out
}

/// `+120 -3 in 4 files (base abc1234)`.
fn header(diff: &ReviewDiff) -> String {
    let base: String = diff.base.chars().take(7).collect();
    let files = diff.changes.files.len();
    if files == 0 && diff.diff.is_empty() {
        return format!("no changes (base {base})");
    }
    format!(
        "+{} -{} in {files} file{} (base {base})",
        diff.changes.added,
        diff.changes.removed,
        if files == 1 { "" } else { "s" }
    )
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
    if json {
        crate::print_json(&serde_json::json!({"sent": true, "name": name, "location": location}))
    } else {
        println!("comment on {location} sent to {name}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::Changes;

    fn sample(diff: &str, files: &[&str]) -> ReviewDiff {
        ReviewDiff {
            base: "abc1234def5678".into(),
            diff: diff.into(),
            changes: Changes {
                added: 120,
                removed: 3,
                files: files.iter().map(|f| (*f).to_owned()).collect(),
            },
        }
    }

    #[test]
    fn header_summarizes_changes() {
        assert_eq!(
            header(&sample("x", &["a", "b", "c", "d"])),
            "+120 -3 in 4 files (base abc1234)"
        );
        assert_eq!(
            header(&sample("x", &["a"])),
            "+120 -3 in 1 file (base abc1234)"
        );
        assert_eq!(header(&sample("", &[])), "no changes (base abc1234)");
    }

    #[test]
    fn plain_output_is_the_diff() {
        let d = "diff --git a/x b/x\n@@ -1 +1 @@\n-old\n+new\n";
        assert_eq!(
            render_diff(&sample(d, &["x"]), false),
            format!("+120 -3 in 1 file (base abc1234)\n\n{d}")
        );
    }

    #[test]
    fn colored_output_marks_lines() {
        let d = "--- a/x\n+++ b/x\n@@ -1 +1 @@\n-old\n+new\n ctx\n";
        let out = render_diff(&sample(d, &["x"]), true);
        assert!(out.contains("\x1b[1m--- a/x\x1b[0m\n"));
        assert!(out.contains("\x1b[36m@@ -1 +1 @@\x1b[0m\n"));
        assert!(out.contains("\x1b[31m-old\x1b[0m\n"));
        assert!(out.contains("\x1b[32m+new\x1b[0m\n"));
        assert!(out.ends_with("\n ctx\n"));
    }
}

// ---- M3 (OWNER: M3 subagent "github"; human-readable output).

/// `review pr`.
pub async fn pr(
    json: bool,
    c: &mut Client,
    name: &WtName,
    title: Option<String>,
    body: Option<String>,
    draft: bool,
) -> anyhow::Result<()> {
    let info = c
        .call::<neurox_core::api::ReviewPr>(neurox_core::api::ReviewPrParams {
            name: name.clone(),
            title,
            body,
            draft,
        })
        .await?;
    if json {
        return crate::print_json(&info);
    }
    println!("{}", render_pr(&info));
    Ok(())
}

/// `opened <url> (#<n>) <branch> → <base>`.
fn render_pr(info: &neurox_core::api::PrInfo) -> String {
    format!(
        "opened {} (#{}) {} → {}",
        info.url, info.number, info.branch, info.base
    )
}

/// `merged <branch> into <base> (<short commit>)` (agentd's message names
/// the branches), or the conflict list.
fn render_merge(result: &neurox_core::api::MergeResult, name: &WtName, resolve: bool) -> String {
    if result.merged {
        return match &result.commit {
            Some(commit) => {
                let short: String = commit.chars().take(7).collect();
                format!("{} ({short})\n", result.message)
            }
            None => format!("{}\n", result.message),
        };
    }
    let mut out = format!("{}\n", result.message);
    if !result.conflicts.is_empty() {
        out.push_str("conflicts:\n");
        for path in &result.conflicts {
            out.push_str("  ");
            out.push_str(path);
            out.push('\n');
        }
    }
    if !resolve {
        out.push_str(&format!(
            "hint: `neurox review merge --resolve {name}` asks the agent to resolve them\n"
        ));
    }
    out
}

/// `review merge`; exit code 1 when not merged (conflicts).
pub async fn merge(
    json: bool,
    c: &mut Client,
    name: &WtName,
    resolve: bool,
) -> anyhow::Result<neurox_core::exit::ExitCode> {
    let result = c
        .call::<neurox_core::api::ReviewMerge>(neurox_core::api::ReviewMergeParams {
            name: name.clone(),
            resolve,
        })
        .await?;
    if json {
        crate::print_json(&result)?;
    } else {
        print!("{}", render_merge(&result, name, resolve));
    }
    Ok(if result.merged {
        neurox_core::exit::ExitCode::Success
    } else {
        neurox_core::exit::ExitCode::Failure
    })
}

#[cfg(test)]
mod m3_tests {
    use super::*;
    use neurox_core::api::{MergeResult, PrInfo};

    #[test]
    fn pr_line() {
        let info = PrInfo {
            url: "https://github.com/o/r/pull/7".into(),
            number: 7,
            branch: "neurox/t".into(),
            base: "main".into(),
        };
        assert_eq!(
            render_pr(&info),
            "opened https://github.com/o/r/pull/7 (#7) neurox/t → main"
        );
    }

    #[test]
    fn merged_line() -> Result<(), Box<dyn std::error::Error>> {
        let name = WtName::parse("t")?;
        let result = MergeResult {
            merged: true,
            commit: Some("0123456789abcdef".into()),
            conflicts: vec![],
            message: "merged neurox/t into main".into(),
        };
        assert_eq!(
            render_merge(&result, &name, false),
            "merged neurox/t into main (0123456)\n"
        );
        Ok(())
    }

    #[test]
    fn conflict_list() -> Result<(), Box<dyn std::error::Error>> {
        let name = WtName::parse("t")?;
        let result = MergeResult {
            merged: false,
            commit: None,
            conflicts: vec!["a.txt".into(), "src/b.rs".into()],
            message: "merging neurox/t into main conflicts in 2 files; nothing was changed".into(),
        };
        assert_eq!(
            render_merge(&result, &name, false),
            "merging neurox/t into main conflicts in 2 files; nothing was changed\n\
             conflicts:\n  a.txt\n  src/b.rs\n\
             hint: `neurox review merge --resolve t` asks the agent to resolve them\n"
        );
        let out = render_merge(&result, &name, true);
        assert!(!out.contains("hint:"), "{out}");
        assert!(out.ends_with("  src/b.rs\n"), "{out}");
        Ok(())
    }
}
