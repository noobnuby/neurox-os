//! `neurox approve list|show|yes|no|policy`.
//!
//! OWNER: M3 subagent "approvals" (human-readable output).

use neurox_core::api::{
    Approval, ApprovalDecideParams, ApprovalKind, ApprovalRef, ApproveList, ApproveListParams,
    ApproveNo, ApprovePolicyGet, ApprovePolicySet, ApproveShow, ApproveYes, Decision, PolicyEntry,
};

use crate::format::{duration, timestamp};
use crate::Client;

/// Longest summary shown in the list table.
const SUMMARY_WIDTH: usize = 60;

pub async fn list(json: bool, c: &mut Client, all: bool) -> anyhow::Result<()> {
    let items = c.call::<ApproveList>(ApproveListParams { all }).await?;
    if json {
        return crate::print_json(&items);
    }
    print!("{}", list_table(&items, all, crate::now()));
    Ok(())
}

pub async fn show(json: bool, c: &mut Client, id: i64) -> anyhow::Result<()> {
    let item = c.call::<ApproveShow>(ApprovalRef { id }).await?;
    if json {
        return crate::print_json(&item);
    }
    print!("{}", show_text(&item));
    Ok(())
}

pub async fn decide(
    json: bool,
    c: &mut Client,
    id: i64,
    approve: bool,
    note: Option<String>,
) -> anyhow::Result<()> {
    let params = ApprovalDecideParams { id, note };
    let item = if approve {
        c.call::<ApproveYes>(params).await?
    } else {
        c.call::<ApproveNo>(params).await?
    };
    if json {
        return crate::print_json(&item);
    }
    println!("#{} {}", item.id, item.status);
    Ok(())
}

pub async fn policy_get(json: bool, c: &mut Client) -> anyhow::Result<()> {
    let entries = c.call::<ApprovePolicyGet>(()).await?;
    if json {
        return crate::print_json(&entries);
    }
    print!("{}", policy_table(&entries));
    Ok(())
}

pub async fn policy_set(
    json: bool,
    c: &mut Client,
    kind: ApprovalKind,
    decision: Decision,
) -> anyhow::Result<()> {
    let entry = c
        .call::<ApprovePolicySet>(PolicyEntry { kind, decision })
        .await?;
    if json {
        return crate::print_json(&entry);
    }
    println!("{} {}", entry.kind, entry.decision);
    Ok(())
}

/// Left-aligned columns separated by two spaces; the last column is not
/// padded.
fn table(header: &[&str], rows: &[Vec<String>]) -> String {
    let mut widths: Vec<usize> = header.iter().map(|h| h.chars().count()).collect();
    for row in rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: Vec<&str>| {
        let mut out = String::new();
        for (cell, w) in cells.iter().zip(&widths) {
            out.push_str(&format!("{cell:<w$}  ", w = *w));
        }
        let mut out = out.trim_end().to_owned();
        out.push('\n');
        out
    };
    let mut out = line(header.to_vec());
    for row in rows {
        out.push_str(&line(row.iter().map(String::as_str).collect()));
    }
    out
}

/// One line, at most `max` characters, `…` when cut.
fn shorten(text: &str, max: usize) -> String {
    let first = text.lines().next().unwrap_or_default();
    let cut = first.chars().count() > max || text.lines().nth(1).is_some();
    if !cut {
        return first.to_owned();
    }
    let mut out: String = first.chars().take(max.saturating_sub(1)).collect();
    out.push('…');
    out
}

fn worktree(a: &Approval) -> String {
    a.worktree
        .as_ref()
        .map_or_else(|| "-".to_owned(), ToString::to_string)
}

/// `approve list`: `ID  KIND  WORKTREE  AGE  SUMMARY` (with `--all` also
/// STATUS).
fn list_table(items: &[Approval], all: bool, now: i64) -> String {
    if items.is_empty() {
        return if all {
            "no approval requests\n".to_owned()
        } else {
            "no pending requests\n".to_owned()
        };
    }
    let rows: Vec<Vec<String>> = items
        .iter()
        .map(|a| {
            let mut row = vec![
                format!("#{}", a.id),
                a.kind.to_string(),
                worktree(a),
                duration(now - a.created_at),
            ];
            if all {
                row.push(a.status.to_string());
            }
            row.push(shorten(&a.summary, SUMMARY_WIDTH));
            row
        })
        .collect();
    if all {
        table(
            &["ID", "KIND", "WORKTREE", "AGE", "STATUS", "SUMMARY"],
            &rows,
        )
    } else {
        table(&["ID", "KIND", "WORKTREE", "AGE", "SUMMARY"], &rows)
    }
}

/// `approve show`: every field, the permissions, then the details.
fn show_text(a: &Approval) -> String {
    let mut out = String::new();
    out.push_str(&format!("request      #{}\n", a.id));
    out.push_str(&format!("status       {}\n", a.status));
    out.push_str(&format!("kind         {}\n", a.kind));
    out.push_str(&format!("worktree     {}\n", worktree(a)));
    out.push_str(&format!("requested by {}\n", a.requested_by));
    out.push_str(&format!("created      {} UTC\n", timestamp(a.created_at)));
    if let Some(at) = a.decided_at {
        out.push_str(&format!("decided      {} UTC\n", timestamp(at)));
    }
    if let Some(note) = &a.note {
        out.push_str(&format!("note         {note}\n"));
    }
    out.push_str(&format!("what         {}\n", a.summary));
    out.push_str(&format!("why          {}\n", a.reason));
    if a.permissions.is_empty() {
        out.push_str("permissions  none\n");
    } else {
        out.push_str(&format!("permissions  {}\n", a.permissions.join(", ")));
    }
    if let Some(details) = a.details.as_deref().filter(|d| !d.trim().is_empty()) {
        out.push('\n');
        out.push_str(details);
        if !details.ends_with('\n') {
            out.push('\n');
        }
    }
    out
}

/// `approve policy get`: `KIND  DECISION`.
fn policy_table(entries: &[PolicyEntry]) -> String {
    let rows: Vec<Vec<String>> = entries
        .iter()
        .map(|e| vec![e.kind.to_string(), e.decision.to_string()])
        .collect();
    table(&["KIND", "DECISION"], &rows)
}

#[cfg(test)]
mod tests {
    use neurox_core::api::ApprovalStatus;
    use neurox_core::names::WtName;

    use super::*;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    fn approval(
        id: i64,
        wt: Option<&str>,
        summary: &str,
    ) -> Result<Approval, Box<dyn std::error::Error>> {
        Ok(Approval {
            id,
            worktree: wt.map(WtName::parse).transpose()?,
            kind: ApprovalKind::GitPush,
            summary: summary.to_owned(),
            reason: "tests pass".to_owned(),
            permissions: vec!["GITHUB_TOKEN".to_owned()],
            details: Some("diff --git a/x b/x\n+y".to_owned()),
            status: ApprovalStatus::Pending,
            requested_by: "agent".to_owned(),
            created_at: 1000,
            decided_at: None,
            note: None,
        })
    }

    #[test]
    fn empty_list() {
        assert_eq!(list_table(&[], false, 0), "no pending requests\n");
        assert_eq!(list_table(&[], true, 0), "no approval requests\n");
    }

    #[test]
    fn list_has_columns() -> TestResult {
        let items = [
            approval(3, Some("login-fix"), "push neurox/login-fix to origin")?,
            approval(12, None, "line one\nline two")?,
        ];
        let text = list_table(&items, false, 1000 + 125);
        let lines: Vec<&str> = text.lines().collect();
        assert_eq!(lines[0], "ID   KIND      WORKTREE   AGE  SUMMARY");
        assert_eq!(
            lines[1],
            "#3   git_push  login-fix  2m   push neurox/login-fix to origin"
        );
        assert_eq!(lines[2], "#12  git_push  -          2m   line one…");
        let all = list_table(&items, true, 1000);
        assert!(
            all.starts_with("ID   KIND      WORKTREE   AGE  STATUS   SUMMARY\n"),
            "{all}"
        );
        Ok(())
    }

    #[test]
    fn shortens_long_summaries() {
        let long = "x".repeat(100);
        let short = shorten(&long, 10);
        assert_eq!(short.chars().count(), 10);
        assert!(short.ends_with('…'));
        assert_eq!(shorten("short", 10), "short");
    }

    #[test]
    fn show_has_all_fields_then_details() -> TestResult {
        let mut a = approval(7, Some("w"), "push")?;
        a.status = ApprovalStatus::Denied;
        a.decided_at = Some(2000);
        a.note = Some("not yet".to_owned());
        let text = show_text(&a);
        for needle in [
            "#7",
            "denied",
            "git_push",
            "requested by agent",
            "1970-01-01 00:16:40 UTC",
            "1970-01-01 00:33:20 UTC",
            "not yet",
            "what         push",
            "why          tests pass",
            "permissions  GITHUB_TOKEN",
        ] {
            assert!(text.contains(needle), "missing {needle:?} in:\n{text}");
        }
        assert!(text.ends_with("\ndiff --git a/x b/x\n+y\n"), "{text}");
        let perms = text.find("permissions").ok_or("no permissions line")?;
        let diff = text.find("diff --git").ok_or("no diff")?;
        assert!(perms < diff);
        Ok(())
    }

    #[test]
    fn policy_table_lists_kinds() {
        let entries = [
            PolicyEntry {
                kind: ApprovalKind::GitPush,
                decision: Decision::Ask,
            },
            PolicyEntry {
                kind: ApprovalKind::SystemChange,
                decision: Decision::Deny,
            },
        ];
        assert_eq!(
            policy_table(&entries),
            "KIND           DECISION\ngit_push       ask\nsystem_change  deny\n"
        );
    }
}
