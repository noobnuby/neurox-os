//! Human-readable output.

use neurox_core::api::WtSummary;

/// `45s`, `18m`, `2h05m`, `3d04h`.
pub fn duration(secs: i64) -> String {
    let s = secs.max(0);
    match s {
        0..=59 => format!("{s}s"),
        60..=3599 => format!("{}m", s / 60),
        3600..=86399 => format!("{}h{:02}m", s / 3600, (s % 3600) / 60),
        _ => format!("{}d{:02}h", s / 86400, (s % 86400) / 3600),
    }
}

/// UTC `YYYY-MM-DD HH:MM:SS` for a Unix timestamp.
pub fn timestamp(ts: i64) -> String {
    let days = ts.div_euclid(86400);
    let secs = ts.rem_euclid(86400);
    // Civil-from-days (Howard Hinnant).
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z.rem_euclid(146_097);
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02}",
        secs / 3600,
        (secs % 3600) / 60,
        secs % 60
    )
}

fn changes(row: &WtSummary) -> String {
    match &row.changes {
        Some(c) => format!("+{} -{}", c.added, c.removed),
        None => "-".to_owned(),
    }
}

fn cost(row: &WtSummary) -> String {
    match row.cost_usd {
        Some(c) => format!("${c:.2}"),
        None => "-".to_owned(),
    }
}

fn warning(row: &WtSummary) -> String {
    let Some(first) = row.conflicts.first() else {
        return String::new();
    };
    let others: Vec<String> = first.others.iter().map(ToString::to_string).collect();
    let mut text = format!("⚠ {} 도 {}가 수정", first.path, others.join(", "));
    if row.conflicts.len() > 1 {
        text.push_str(&format!(" 외 {}개", row.conflicts.len() - 1));
    }
    text
}

/// The `wt list` table (docs/spec.md §12).
pub fn wt_table(rows: &[WtSummary], now: i64) -> String {
    let header = ["NAME", "AGENT", "STATUS", "TIME", "CHANGES", "COST"];
    let cells: Vec<[String; 6]> = rows
        .iter()
        .map(|r| {
            let end = r.info.finished_at.unwrap_or(now);
            [
                r.info.name.to_string(),
                r.info.agent.clone(),
                r.info.status.to_string(),
                duration(end - r.info.created_at),
                changes(r),
                cost(r),
            ]
        })
        .collect();
    let mut widths = header.map(str::len);
    for row in &cells {
        for (w, cell) in widths.iter_mut().zip(row) {
            *w = (*w).max(cell.chars().count());
        }
    }
    let line = |cells: [&str; 6], extra: &str| {
        let mut out = String::new();
        for (i, (cell, w)) in cells.iter().zip(widths).enumerate() {
            // TIME is right-aligned like the spec example.
            if i == 3 {
                out.push_str(&format!("{cell:>w$}"));
            } else {
                out.push_str(&format!("{cell:<w$}"));
            }
            out.push_str("   ");
        }
        out.push_str(extra);
        out.trim_end().to_owned()
    };
    let mut out = line(header, "");
    out.push('\n');
    for (row, summary) in cells.iter().zip(rows) {
        let refs = [&row[0], &row[1], &row[2], &row[3], &row[4], &row[5]].map(String::as_str);
        out.push_str(&line(refs, &warning(summary)));
        out.push('\n');
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::{Changes, Conflict, WtInfo, WtStatus};
    use neurox_core::names::WtName;

    #[test]
    fn durations() {
        assert_eq!(duration(-5), "0s");
        assert_eq!(duration(45), "45s");
        assert_eq!(duration(18 * 60 + 5), "18m");
        assert_eq!(duration(2 * 3600 + 5 * 60), "2h05m");
        assert_eq!(duration(3 * 86400 + 4 * 3600), "3d04h");
    }

    #[test]
    fn timestamps() {
        assert_eq!(timestamp(0), "1970-01-01 00:00:00");
        assert_eq!(timestamp(1_795_963_614), "2026-11-29 14:46:54");
        assert_eq!(timestamp(951_782_400), "2000-02-29 00:00:00");
    }

    fn row(name: &str, status: WtStatus) -> Result<WtSummary, Box<dyn std::error::Error>> {
        let name = WtName::parse(name)?;
        Ok(WtSummary {
            info: WtInfo {
                branch: name.branch(),
                name,
                agent: "claude".into(),
                status,
                repo: "/r".into(),
                base: "b".into(),
                path: "/p".into(),
                budget: None,
                created_at: 0,
                updated_at: 0,
                finished_at: None,
                exit_code: None,
                error: None,
            },
            changes: Some(Changes {
                added: 120,
                removed: 3,
                files: vec![],
            }),
            conflicts: vec![],
            cost_usd: None,
        })
    }

    #[test]
    fn table_matches_spec_layout() -> Result<(), Box<dyn std::error::Error>> {
        let a = row("login-fix", WtStatus::Done)?;
        let mut b = row("add-oauth", WtStatus::WaitingApproval)?;
        b.conflicts = vec![Conflict {
            path: "src/auth.rs".into(),
            others: vec![WtName::parse("login-fix")?],
        }];
        let table = wt_table(&[a, b], 7 * 60);
        let lines: Vec<&str> = table.lines().collect();
        assert!(lines[0].starts_with("NAME"));
        assert!(lines[0].contains("STATUS"));
        assert!(lines[1].starts_with("login-fix"));
        assert!(lines[2].contains("waiting_approval"));
        assert!(lines[2].contains(" 7m"));
        assert!(lines[2].contains("+120 -3"));
        assert!(lines[2].ends_with("⚠ src/auth.rs 도 login-fix가 수정"));
        Ok(())
    }
}
