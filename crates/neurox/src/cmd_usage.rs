//! `neurox sys usage`.
//!
//! OWNER: M2 subagent "usage" (human-readable output).

use std::time::{SystemTime, UNIX_EPOCH};

use anyhow::{bail, Context};
use neurox_core::api::{SysUsage, SysUsageParams, Usage, UsageReport, UsageRow};

use crate::Client;

/// Shown when a cost cannot be computed (docs/spec.md §14).
const UNKNOWN: &str = "알 수 없음";

/// Parses Unix seconds or a duration ago (`30m`, `2h`, `7d`) into Unix seconds.
pub fn parse_time(text: &str) -> anyhow::Result<i64> {
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .context("system clock is before 1970")?
        .as_secs();
    parse_time_at(
        text,
        i64::try_from(now).context("system clock out of range")?,
    )
}

fn parse_time_at(text: &str, now: i64) -> anyhow::Result<i64> {
    let t = text.trim();
    let hint = "expected Unix seconds (1764500000) or a duration ago (45s, 30m, 2h, 7d)";
    if t.is_empty() {
        bail!("empty time; {hint}");
    }
    if t.bytes().all(|b| b.is_ascii_digit()) {
        return t
            .parse()
            .with_context(|| format!("time {t:?} is out of range"));
    }
    let (number, unit) = t.split_at(t.len() - t.chars().last().map_or(0, char::len_utf8));
    let unit_secs: i64 = match unit {
        "s" => 1,
        "m" => 60,
        "h" => 3600,
        "d" => 86_400,
        _ => bail!("invalid time {t:?}; {hint}"),
    };
    if number.is_empty() || !number.bytes().all(|b| b.is_ascii_digit()) {
        bail!("invalid time {t:?}; {hint}");
    }
    let n: i64 = number
        .parse()
        .with_context(|| format!("time {t:?} is out of range"))?;
    n.checked_mul(unit_secs)
        .and_then(|ago| now.checked_sub(ago))
        .with_context(|| format!("time {t:?} is out of range"))
}

pub async fn usage(
    json: bool,
    c: &mut Client,
    since: Option<&str>,
    until: Option<&str>,
) -> anyhow::Result<()> {
    let since = since.map(parse_time).transpose()?;
    let until = until.map(parse_time).transpose()?;
    let report = c.call::<SysUsage>(SysUsageParams { since, until }).await?;
    if json {
        println!("{}", serde_json::to_string_pretty(&report)?);
    } else {
        print!("{}", usage_table(&report));
    }
    Ok(())
}

/// `950`, `12.3k`, `4.56M`, `1.20G`.
fn tokens(n: u64) -> String {
    let f = n as f64;
    match n {
        0..=999 => n.to_string(),
        1_000..=99_999 => format!("{:.1}k", f / 1e3),
        100_000..=999_999 => format!("{:.0}k", f / 1e3),
        1_000_000..=999_999_999 => format!("{:.2}M", f / 1e6),
        _ => format!("{:.2}G", f / 1e9),
    }
}

fn money(cost: Option<f64>) -> String {
    cost.map_or_else(|| UNKNOWN.to_owned(), |c| format!("${c:.2}"))
}

fn budget(row: &UsageRow) -> String {
    match (
        row.budget_usd,
        row.known.then_some(row.usage.cost_usd).flatten(),
    ) {
        (None, _) => "-".to_owned(),
        (Some(b), Some(c)) if b > 0.0 => format!("${b:.2} ({:.0}%)", c / b * 100.0),
        (Some(b), _) => format!("${b:.2}"),
    }
}

fn token_cells(u: &Usage) -> [String; 4] {
    [
        tokens(u.input_tokens),
        tokens(u.output_tokens),
        tokens(u.cache_write_tokens),
        tokens(u.cache_read_tokens),
    ]
}

/// Terminal column width: Hangul and other wide characters take two.
fn width(s: &str) -> usize {
    s.chars()
        .map(|c| match c as u32 {
            0x1100..=0x115F
            | 0x2E80..=0xA4CF
            | 0xAC00..=0xD7A3
            | 0xF900..=0xFAFF
            | 0xFE30..=0xFE4F
            | 0xFF00..=0xFF60
            | 0xFFE0..=0xFFE6 => 2,
            _ => 1,
        })
        .sum()
}

fn pad(s: &str, w: usize, right: bool) -> String {
    let fill = " ".repeat(w.saturating_sub(width(s)));
    if right {
        format!("{fill}{s}")
    } else {
        format!("{s}{fill}")
    }
}

const COLUMNS: usize = 8;

/// The `sys usage` table: one line per worktree, then per-agent subtotals
/// and the total. Unknown costs are shown as "알 수 없음" and left out of
/// the sums.
fn usage_table(report: &UsageReport) -> String {
    let header = [
        "WORKTREE", "AGENT", "INPUT", "OUTPUT", "CACHE-W", "CACHE-R", "COST", "BUDGET",
    ]
    .map(str::to_owned);
    let mut body: Vec<[String; COLUMNS]> = Vec::new();
    for row in &report.rows {
        let [i, o, cw, cr] = if row.known {
            token_cells(&row.usage)
        } else {
            ["-", "-", "-", "-"].map(str::to_owned)
        };
        let cost = row.known.then_some(row.usage.cost_usd).flatten();
        body.push([
            row.worktree.to_string(),
            row.agent.clone(),
            i,
            o,
            cw,
            cr,
            money(cost),
            budget(row),
        ]);
    }
    let mut footer: Vec<[String; COLUMNS]> = Vec::new();
    for (agent, u) in &report.by_agent {
        let [i, o, cw, cr] = token_cells(u);
        footer.push([
            "subtotal".to_owned(),
            agent.clone(),
            i,
            o,
            cw,
            cr,
            money(u.cost_usd),
            String::new(),
        ]);
    }
    let [i, o, cw, cr] = token_cells(&report.total);
    footer.push([
        "total".to_owned(),
        String::new(),
        i,
        o,
        cw,
        cr,
        money(report.total.cost_usd),
        String::new(),
    ]);

    let mut widths = [0usize; COLUMNS];
    for line in std::iter::once(&header).chain(&body).chain(&footer) {
        for (w, cell) in widths.iter_mut().zip(line) {
            *w = (*w).max(width(cell));
        }
    }
    let render = |cells: &[String; COLUMNS]| {
        let mut out = String::new();
        for (col, (cell, w)) in cells.iter().zip(widths).enumerate() {
            // Numbers and costs are right-aligned.
            out.push_str(&pad(cell, w, (2..=6).contains(&col)));
            out.push_str("   ");
        }
        out.trim_end().to_owned() + "\n"
    };
    let mut out = render(&header);
    for line in &body {
        out.push_str(&render(line));
    }
    let rule_width = widths.iter().sum::<usize>() + 3 * (COLUMNS - 1);
    out.push_str(&"-".repeat(rule_width));
    out.push('\n');
    for line in &footer {
        out.push_str(&render(line));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::names::WtName;

    #[test]
    fn times() -> anyhow::Result<()> {
        let now = 1_796_029_339;
        assert_eq!(parse_time_at("1764500000", now)?, 1_764_500_000);
        assert_eq!(parse_time_at(" 0 ", now)?, 0);
        assert_eq!(parse_time_at("45s", now)?, now - 45);
        assert_eq!(parse_time_at("30m", now)?, now - 1800);
        assert_eq!(parse_time_at("2h", now)?, now - 7200);
        assert_eq!(parse_time_at("7d", now)?, now - 7 * 86_400);
        assert_eq!(parse_time_at("0d", now)?, now);
        Ok(())
    }

    #[test]
    fn bad_times() {
        for bad in [
            "",
            "h",
            "-5m",
            "5w",
            "1.5h",
            "2 h",
            "yesterday",
            "5분",
            "99999999999999999999",
            "9999999999999999999d",
        ] {
            assert!(parse_time_at(bad, 1_000).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn token_formats() {
        assert_eq!(tokens(0), "0");
        assert_eq!(tokens(999), "999");
        assert_eq!(tokens(1_000), "1.0k");
        assert_eq!(tokens(12_345), "12.3k");
        assert_eq!(tokens(345_678), "346k");
        assert_eq!(tokens(4_560_000), "4.56M");
        assert_eq!(tokens(1_200_000_000), "1.20G");
    }

    #[test]
    fn widths() {
        assert_eq!(width("abc"), 3);
        assert_eq!(width(UNKNOWN), 10);
        assert_eq!(pad(UNKNOWN, 12, true), format!("  {UNKNOWN}"));
    }

    fn row(name: &str, agent: &str, known: bool, cost: Option<f64>) -> UsageRow {
        UsageRow {
            worktree: WtName::parse(name).expect("valid"),
            agent: agent.into(),
            known,
            usage: Usage {
                input_tokens: 12_345,
                output_tokens: 2_000_000,
                cache_write_tokens: 10,
                cache_read_tokens: 0,
                cost_usd: cost,
            },
            budget_usd: None,
        }
    }

    #[test]
    fn table_layout() {
        let mut a = row("login-fix", "claude", true, Some(1.234));
        a.budget_usd = Some(5.0);
        let b = row("scratch", "shell", false, None);
        let mut c = row("local", "claude", true, None);
        c.budget_usd = Some(2.0);
        let report = UsageReport {
            rows: vec![a, b, c],
            by_agent: vec![
                (
                    "claude".into(),
                    Usage {
                        input_tokens: 24_690,
                        cost_usd: Some(1.234),
                        ..Usage::default()
                    },
                ),
                ("shell".into(), Usage::default()),
            ],
            total: Usage {
                input_tokens: 24_690,
                cost_usd: Some(1.234),
                ..Usage::default()
            },
        };
        let table = usage_table(&report);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 8, "{table}");
        let cols: Vec<&str> = lines[0].split_whitespace().collect();
        assert_eq!(
            cols,
            ["WORKTREE", "AGENT", "INPUT", "OUTPUT", "CACHE-W", "CACHE-R", "COST", "BUDGET"]
        );
        let first: Vec<&str> = lines[1].split_whitespace().collect();
        assert_eq!(
            first,
            [
                "login-fix",
                "claude",
                "12.3k",
                "2.00M",
                "10",
                "0",
                "$1.23",
                "$5.00",
                "(25%)"
            ]
        );
        assert!(lines[2].starts_with("scratch"));
        assert!(lines[2].contains(UNKNOWN));
        assert!(lines[2].contains(" -   "));
        assert!(lines[3].contains(UNKNOWN));
        assert!(lines[3].ends_with("$2.00"));
        assert!(lines[4].chars().all(|c| c == '-'));
        assert!(lines[5].starts_with("subtotal") && lines[5].contains("claude"));
        assert!(lines[5].contains("24.7k") && lines[5].contains("$1.23"));
        assert!(lines[6].contains("shell") && lines[6].contains(UNKNOWN));
        assert!(lines[7].starts_with("total") && lines[7].ends_with("$1.23"));
        // Right-aligned COST column: the cost cells end at the same column.
        let end = |l: &str, cell: &str| l.find(cell).map(|i| width(&l[..i]) + width(cell));
        assert_eq!(end(lines[1], "$1.23"), end(lines[2], UNKNOWN));
        assert_eq!(end(lines[1], "$1.23"), end(lines[7], "$1.23"));
    }

    #[test]
    fn empty_report() {
        let report = UsageReport {
            rows: vec![],
            by_agent: vec![],
            total: Usage {
                cost_usd: Some(0.0),
                ..Usage::default()
            },
        };
        let table = usage_table(&report);
        let lines: Vec<&str> = table.lines().collect();
        assert_eq!(lines.len(), 3);
        assert!(lines[2].starts_with("total") && lines[2].ends_with("$0.00"));
    }
}
