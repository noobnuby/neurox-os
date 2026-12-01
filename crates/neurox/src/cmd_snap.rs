//! `neurox snap list|create|rollback`.
//!
//! OWNER: M2 subagent "snapshots" (human-readable output).

use neurox_core::api::{
    SnapCreate, SnapCreateParams, SnapList, SnapRollback, SnapRollbackParams, SnapshotInfo, WtRef,
};
use neurox_core::names::WtName;

use crate::format;
use crate::Client;

fn short(head: &str) -> &str {
    head.get(..12).unwrap_or(head)
}

fn kind(snap: &SnapshotInfo) -> &'static str {
    if snap.auto {
        "auto"
    } else {
        "manual"
    }
}

/// The `snap list` table, newest first as returned by agentd.
fn table(name: &WtName, snaps: &[SnapshotInfo]) -> String {
    if snaps.is_empty() {
        return format!("{name} has no snapshots\n");
    }
    let header = ["ID", "CREATED (UTC)", "KIND", "HEAD", "REASON"];
    let rows: Vec<[String; 5]> = snaps
        .iter()
        .map(|s| {
            [
                s.id.clone(),
                format::timestamp(s.created_at),
                kind(s).to_owned(),
                short(&s.head).to_owned(),
                s.reason.clone(),
            ]
        })
        .collect();
    let mut widths = header.map(|h| h.chars().count());
    for row in &rows {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: &[&str]| {
        let mut out = String::new();
        for (i, cell) in cells.iter().enumerate() {
            if i + 1 == cells.len() {
                out.push_str(cell);
            } else {
                let pad = widths[i] - cell.chars().count();
                out.push_str(cell);
                out.push_str(&" ".repeat(pad + 2));
            }
        }
        out.push('\n');
        out
    };
    let mut out = line(&header);
    for row in &rows {
        let cells: Vec<&str> = row.iter().map(String::as_str).collect();
        out.push_str(&line(&cells));
    }
    out
}

fn created_message(snap: &SnapshotInfo) -> String {
    format!(
        "snapshot {} of {} taken (HEAD {}, {})",
        snap.id,
        snap.worktree,
        short(&snap.head),
        snap.reason
    )
}

fn rollback_message(snap: &SnapshotInfo) -> String {
    format!(
        "rolled back {} to snapshot {} from {} UTC (HEAD {}, {})",
        snap.worktree,
        snap.id,
        format::timestamp(snap.created_at),
        short(&snap.head),
        snap.reason
    )
}

pub async fn list(json: bool, c: &mut Client, name: &WtName) -> anyhow::Result<()> {
    let snaps = c.call::<SnapList>(WtRef { name: name.clone() }).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&snaps)?);
    } else {
        print!("{}", table(name, &snaps));
    }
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
    if json {
        println!("{}", serde_json::to_string_pretty(&snap)?);
    } else {
        println!("{}", created_message(&snap));
    }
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
    if json {
        println!("{}", serde_json::to_string_pretty(&snap)?);
    } else {
        println!("{}", rollback_message(&snap));
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn snap(
        id: &str,
        ts: i64,
        auto: bool,
        reason: &str,
    ) -> Result<SnapshotInfo, Box<dyn std::error::Error>> {
        Ok(SnapshotInfo {
            id: id.to_owned(),
            worktree: WtName::parse("login-fix")?,
            created_at: ts,
            reason: reason.to_owned(),
            head: "0123456789abcdef0123456789abcdef01234567".to_owned(),
            auto,
        })
    }

    #[test]
    fn empty_table() -> Result<(), Box<dyn std::error::Error>> {
        let name = WtName::parse("login-fix")?;
        assert_eq!(table(&name, &[]), "login-fix has no snapshots\n");
        Ok(())
    }

    #[test]
    fn table_rows() -> Result<(), Box<dyn std::error::Error>> {
        let name = WtName::parse("login-fix")?;
        let rows = [
            snap("1700000100-1", 1_700_000_100, true, "before edit")?,
            snap("1700000000-12", 1_700_000_000, false, "manual")?,
        ];
        let expected = "\
ID             CREATED (UTC)        KIND    HEAD          REASON
1700000100-1   2023-11-14 22:15:00  auto    0123456789ab  before edit
1700000000-12  2023-11-14 22:13:20  manual  0123456789ab  manual
";
        assert_eq!(table(&name, &rows), expected);
        Ok(())
    }

    #[test]
    fn messages() -> Result<(), Box<dyn std::error::Error>> {
        let s = snap("1700000000-1", 1_700_000_000, false, "manual")?;
        assert_eq!(
            created_message(&s),
            "snapshot 1700000000-1 of login-fix taken (HEAD 0123456789ab, manual)"
        );
        assert_eq!(
            rollback_message(&s),
            "rolled back login-fix to snapshot 1700000000-1 from 2023-11-14 22:13:20 UTC (HEAD 0123456789ab, manual)"
        );
        let mut short_head = s.clone();
        short_head.head = "abc".to_owned();
        assert!(created_message(&short_head).contains("HEAD abc,"));
        Ok(())
    }
}
