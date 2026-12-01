//! Token usage, cost and budgets (docs/spec.md §14, ADR 0006).
//!
//! OWNER: M2 subagent "usage". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.
//!
//! Cost is computed from the agent's own usage records (ADR 0006: the proxy
//! does not decrypt TLS). Only Claude Code writes such records today; every
//! other agent's cost is "unknown" (`None`).
//!
//! Aggregation rule used throughout: a cost that cannot be computed is
//! *excluded* from sums, never counted as zero. A sum is `None` only when
//! none of its parts is known. Rows keep `known: false` / `cost_usd: None`
//! so the reader can see which worktrees are missing from a total.

mod claude;
mod rfc3339;

use std::collections::BTreeMap;
use std::path::Path;

use neurox_core::api::{Usage, UsageReport, UsageRow};
use neurox_core::names::WtName;

use crate::config::Price;

pub use rfc3339::parse as parse_rfc3339;

/// Parses a budget such as `5usd`, `5 USD`, `$5`, `5$`, `0.5usd` or a plain
/// `5` (USD) into USD.
pub fn parse_budget(text: &str) -> Result<f64, String> {
    let trimmed = text.trim();
    if trimmed.is_empty() {
        return Err("budget is empty (expected e.g. 5usd)".to_owned());
    }
    let lower = trimmed.to_ascii_lowercase();
    let number = if let Some(rest) = lower.strip_prefix('$') {
        rest
    } else if let Some(rest) = lower.strip_suffix('$') {
        rest
    } else if let Some(rest) = lower.strip_suffix("usd") {
        rest
    } else {
        &lower
    }
    .trim();
    if number.starts_with('-') {
        return Err(format!("budget {trimmed:?} is negative"));
    }
    let numeric_len = number
        .find(|c: char| !(c.is_ascii_digit() || c == '.'))
        .unwrap_or(number.len());
    if numeric_len < number.len() {
        let unit = number[numeric_len..].trim();
        if numeric_len > 0 && unit != "usd" && unit.chars().all(|c| c.is_ascii_alphabetic()) {
            return Err(format!(
                "budget {trimmed:?} uses unsupported currency {unit:?}; budgets are in USD (e.g. 5usd)"
            ));
        }
        return Err(format!(
            "budget {trimmed:?} is not an amount in USD (expected e.g. 5usd, $5, 0.5usd)"
        ));
    }
    if number.is_empty() || !number.chars().any(|c| c.is_ascii_digit()) {
        return Err(format!(
            "budget {trimmed:?} has no amount (expected e.g. 5usd)"
        ));
    }
    let value: f64 = number
        .parse()
        .map_err(|_| format!("budget {trimmed:?} is not a number (expected e.g. 5usd)"))?;
    if !value.is_finite() {
        return Err(format!("budget {trimmed:?} is not a finite amount"));
    }
    Ok(value)
}

/// Price of `model`: the entry whose key is the longest prefix of it.
pub fn price_for<'a>(pricing: &'a BTreeMap<String, Price>, model: &str) -> Option<&'a Price> {
    pricing
        .iter()
        .filter(|(key, _)| !key.is_empty() && model.starts_with(key.as_str()))
        .max_by_key(|(key, _)| key.len())
        .map(|(_, price)| price)
}

/// Usage recorded by an agent in its home directory between `since` and
/// `until` (Unix seconds, inclusive). `None` when the agent does not report
/// usage (cost "unknown").
///
/// For Claude Code the tokens are always counted; `cost_usd` is `None` when
/// a response used a model missing from `pricing`. A home without logs yet
/// is zero usage at zero cost.
pub fn worktree_usage(
    agent: &str,
    home: &Path,
    pricing: &BTreeMap<String, Price>,
    since: Option<i64>,
    until: Option<i64>,
) -> Option<Usage> {
    match agent {
        "claude" => Some(claude_usage(home, pricing, since, until)),
        _ => None,
    }
}

fn claude_usage(
    home: &Path,
    pricing: &BTreeMap<String, Price>,
    since: Option<i64>,
    until: Option<i64>,
) -> Usage {
    let mut usage = Usage {
        cost_usd: Some(0.0),
        ..Usage::default()
    };
    let Some(entries) = claude::responses(home) else {
        return usage;
    };
    let in_range = |ts: Option<i64>| match ts {
        Some(ts) => since.is_none_or(|s| ts >= s) && until.is_none_or(|u| ts <= u),
        // Undated responses only count when no period was asked for.
        None => since.is_none() && until.is_none(),
    };
    let mut unpriced: Vec<&str> = Vec::new();
    for entry in entries.iter().filter(|e| in_range(e.timestamp)) {
        let t = entry.tokens;
        usage.input_tokens = usage.input_tokens.saturating_add(t.input);
        usage.output_tokens = usage.output_tokens.saturating_add(t.output);
        usage.cache_write_tokens = usage.cache_write_tokens.saturating_add(t.cache_write);
        usage.cache_read_tokens = usage.cache_read_tokens.saturating_add(t.cache_read);
        // Claude Code writes zero-usage "<synthetic>" entries (local errors);
        // they cost nothing whatever the model is called.
        if t.is_zero() {
            continue;
        }
        match price_for(pricing, &entry.model) {
            Some(p) => {
                let cost = (t.input as f64 * p.input
                    + t.output as f64 * p.output
                    + t.cache_write as f64 * p.cache_write()
                    + t.cache_read as f64 * p.cache_read)
                    / 1_000_000.0;
                usage.cost_usd = usage.cost_usd.map(|c| c + cost);
            }
            None => {
                if !unpriced.contains(&entry.model.as_str()) {
                    unpriced.push(&entry.model);
                }
                usage.cost_usd = None;
            }
        }
    }
    if !unpriced.is_empty() {
        tracing::debug!(home = %home.display(), models = ?unpriced, "no price for model; cost unknown");
    }
    usage
}

/// Adds `b` to `a`; costs follow the module's aggregation rule.
fn accumulate(a: &mut Usage, b: &Usage) {
    a.input_tokens = a.input_tokens.saturating_add(b.input_tokens);
    a.output_tokens = a.output_tokens.saturating_add(b.output_tokens);
    a.cache_write_tokens = a.cache_write_tokens.saturating_add(b.cache_write_tokens);
    a.cache_read_tokens = a.cache_read_tokens.saturating_add(b.cache_read_tokens);
    a.cost_usd = add_costs(a.cost_usd, b.cost_usd);
}

fn add_costs(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(a), Some(b)) => Some(a + b),
        (a, b) => a.or(b),
    }
}

fn row_cost(row: &UsageRow) -> Option<f64> {
    if row.known {
        row.usage.cost_usd
    } else {
        None
    }
}

/// Builds `sys usage`: per-agent subtotals (sorted by agent name) and the
/// grand total. Costs that are unknown (rows with `known: false` or
/// `cost_usd: None`) are excluded from the sums; a sum is `None` when none
/// of its rows has a known cost. An empty report totals to zero.
pub fn report(rows: Vec<UsageRow>) -> UsageReport {
    let mut by_agent: BTreeMap<String, Usage> = BTreeMap::new();
    let mut total = Usage {
        cost_usd: rows.is_empty().then_some(0.0),
        ..Usage::default()
    };
    for row in &rows {
        let usage = Usage {
            cost_usd: row_cost(row),
            ..row.usage.clone()
        };
        accumulate(
            by_agent.entry(row.agent.clone()).or_insert_with(|| Usage {
                cost_usd: None,
                ..Usage::default()
            }),
            &usage,
        );
        accumulate(&mut total, &usage);
    }
    UsageReport {
        rows,
        by_agent: by_agent.into_iter().collect(),
        total,
    }
}

/// Cost of `name` plus all its descendant worktrees (spec §14: child costs
/// count towards the parent). `None` if any of them is unknown and none is
/// known.
pub fn cost_with_children(name: &WtName, rows: &[UsageRow]) -> Option<f64> {
    let prefix = format!("{}/", name.as_str());
    rows.iter()
        .filter(|r| r.worktree == *name || r.worktree.as_str().starts_with(&prefix))
        .map(row_cost)
        .fold(None, add_costs)
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BudgetState {
    Ok,
    /// At or above 80 %.
    Warn,
    /// At or above 100 %.
    Exceeded,
}

/// Where `cost_usd` stands against `budget_usd`. A budget of zero (or
/// anything not positive) is exceeded immediately.
pub fn budget_state(cost_usd: f64, budget_usd: f64) -> BudgetState {
    if budget_usd.is_nan() || budget_usd <= 0.0 || cost_usd >= budget_usd {
        BudgetState::Exceeded
    } else if cost_usd >= budget_usd * 0.8 {
        BudgetState::Warn
    } else {
        BudgetState::Ok
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::default_pricing;
    use std::fs;
    use std::path::PathBuf;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    // ------------------------------------------------------------ budgets

    #[test]
    fn budgets_parse() {
        for (text, want) in [
            ("5usd", 5.0),
            ("5 USD", 5.0),
            ("5Usd", 5.0),
            ("$5", 5.0),
            ("$ 5", 5.0),
            ("5$", 5.0),
            ("0.5usd", 0.5),
            (".5usd", 0.5),
            ("5", 5.0),
            ("  12.25  ", 12.25),
            ("0", 0.0),
        ] {
            assert_eq!(parse_budget(text), Ok(want), "{text:?}");
        }
    }

    #[test]
    fn budgets_rejected_with_reason() {
        let err = |t: &str| parse_budget(t).expect_err(t);
        assert!(err("").contains("empty"));
        assert!(err("   ").contains("empty"));
        assert!(err("-5usd").contains("negative"));
        assert!(err("$-5").contains("negative"));
        assert!(err("5eur").contains("currency"));
        assert!(err("5 EUR").contains("currency"));
        assert!(err("€5").contains("USD"));
        assert!(err("NaN").contains("USD"));
        assert!(err("inf").contains("USD"));
        assert!(err("usd").contains("no amount"));
        assert!(err("$").contains("no amount"));
        assert!(err(".").contains("no amount"));
        assert!(err("1.2.3").contains("not a number"));
        assert!(err("5usd$").contains("USD"));
        assert!(err("1e3").contains("USD"));
    }

    #[test]
    fn budget_states() {
        assert_eq!(budget_state(0.0, 5.0), BudgetState::Ok);
        assert_eq!(budget_state(3.99, 5.0), BudgetState::Ok);
        assert_eq!(budget_state(4.0, 5.0), BudgetState::Warn);
        assert_eq!(budget_state(4.99, 5.0), BudgetState::Warn);
        assert_eq!(budget_state(5.0, 5.0), BudgetState::Exceeded);
        assert_eq!(budget_state(7.0, 5.0), BudgetState::Exceeded);
        assert_eq!(budget_state(0.0, 0.0), BudgetState::Exceeded);
        assert_eq!(budget_state(0.0, -1.0), BudgetState::Exceeded);
        assert_eq!(budget_state(0.0, f64::NAN), BudgetState::Exceeded);
    }

    // ------------------------------------------------------------ pricing

    #[test]
    fn longest_prefix_wins() {
        let p = default_pricing();
        let input = |m: &str| price_for(&p, m).map(|p| p.input);
        assert_eq!(input("claude-opus-5-5"), Some(4.0));
        assert_eq!(input("claude-opus-5-5-20261001"), Some(4.0));
        assert_eq!(input("claude-opus-5"), Some(5.0));
        assert_eq!(input("claude-opus-5-20260101"), Some(5.0));
        assert_eq!(input("claude-sonnet-5-5[1m]"), Some(2.0));
        assert_eq!(input("gpt-5"), None);
        assert_eq!(input("<synthetic>"), None);
        assert_eq!(input(""), None);
    }

    #[test]
    fn empty_pricing_key_matches_nothing() {
        let mut p = BTreeMap::new();
        p.insert(
            String::new(),
            Price {
                input: 1.0,
                output: 1.0,
                cache_write: None,
                cache_read: 1.0,
            },
        );
        assert!(price_for(&p, "anything").is_none());
    }

    // ------------------------------------------------ Claude Code fixtures

    struct Line<'a> {
        kind: &'a str,
        id: &'a str,
        request: Option<&'a str>,
        ts: &'a str,
        model: &'a str,
        tokens: [u64; 4],
    }

    impl Line<'_> {
        fn json(&self) -> String {
            let [i, o, cw, cr] = self.tokens;
            let request = self
                .request
                .map_or(String::new(), |r| format!(r#""requestId":"{r}","#));
            format!(
                concat!(
                    r#"{{"parentUuid":"0b1","isSidechain":false,"userType":"external","cwd":"/src","#,
                    r#""sessionId":"5f0e","version":"2.1.0","gitBranch":"neurox/x","#,
                    r#""type":"{kind}",{request}"uuid":"u-{id}","timestamp":"{ts}","#,
                    r#""message":{{"id":"{id}","type":"message","role":"assistant","model":"{model}","#,
                    r#""content":[{{"type":"tool_use","id":"toolu_1","name":"Bash","input":{{"command":"ls"}}}}],"#,
                    r#""stop_reason":null,"stop_sequence":null,"#,
                    r#""usage":{{"input_tokens":{i},"cache_creation_input_tokens":{cw},"#,
                    r#""cache_read_input_tokens":{cr},"cache_creation":{{"ephemeral_5m_input_tokens":{cw},"#,
                    r#""ephemeral_1h_input_tokens":0}},"output_tokens":{o},"service_tier":"standard"}}}}}}"#
                ),
                kind = self.kind,
                request = request,
                id = self.id,
                ts = self.ts,
                model = self.model,
                i = i,
                o = o,
                cw = cw,
                cr = cr,
            )
        }
    }

    fn asst<'a>(id: &'a str, ts: &'a str, model: &'a str, tokens: [u64; 4]) -> Line<'a> {
        Line {
            kind: "assistant",
            id,
            request: None,
            ts,
            model,
            tokens,
        }
    }

    const USER_LINE: &str = r#"{"parentUuid":null,"type":"user","message":{"role":"user","content":"fix the \"assistant\" bug, check \"usage\""},"uuid":"u0","timestamp":"2026-11-30T09:00:00.000Z"}"#;
    const SUMMARY_LINE: &str = r#"{"type":"summary","summary":"Login fix","leafUuid":"u9"}"#;

    fn write_log(home: &Path, rel: &str, lines: &[String]) -> Result<PathBuf, std::io::Error> {
        let path = home.join(".claude/projects").join(rel);
        if let Some(dir) = path.parent() {
            fs::create_dir_all(dir)?;
        }
        let mut text = lines.join("\n");
        text.push('\n');
        fs::write(&path, text)?;
        Ok(path)
    }

    fn assert_cost(usage: &Usage, want: f64) {
        let got = usage.cost_usd.expect("cost known");
        assert!((got - want).abs() < 1e-9, "cost {got} != {want}");
    }

    #[test]
    fn non_claude_agents_are_unknown() -> TestResult {
        let home = tempfile::tempdir()?;
        let p = default_pricing();
        assert_eq!(worktree_usage("shell", home.path(), &p, None, None), None);
        assert_eq!(worktree_usage("codex", home.path(), &p, None, None), None);
        Ok(())
    }

    #[test]
    fn claude_without_logs_costs_nothing() -> TestResult {
        let home = tempfile::tempdir()?;
        let p = default_pricing();
        let usage = worktree_usage("claude", home.path(), &p, None, None);
        assert_eq!(
            usage,
            Some(Usage {
                cost_usd: Some(0.0),
                ..Usage::default()
            })
        );
        // An empty projects directory is the same.
        fs::create_dir_all(home.path().join(".claude/projects/-src"))?;
        let usage = worktree_usage("claude", home.path(), &p, None, None);
        assert_eq!(usage.and_then(|u| u.cost_usd), Some(0.0));
        Ok(())
    }

    #[test]
    fn claude_session_with_duplicates_and_junk() -> TestResult {
        let home = tempfile::tempdir()?;
        let opus = "claude-opus-5-5-20261001";
        let mut streamed_1 = asst(
            "msg_01",
            "2026-11-30T09:01:00.100Z",
            opus,
            [100, 1, 2000, 0],
        );
        streamed_1.request = Some("req_01");
        let mut streamed_2 = asst(
            "msg_01",
            "2026-11-30T09:01:00.900Z",
            opus,
            [100, 50, 2000, 0],
        );
        streamed_2.request = Some("req_01");
        let lines = vec![
            SUMMARY_LINE.to_owned(),
            USER_LINE.to_owned(),
            streamed_1.json(),
            streamed_2.json(),
            "{\"type\":\"assistant\",\"message\":{\"id\":\"msg_cut".to_owned(),
            String::new(),
            "garbage".to_owned(),
            asst(
                "msg_02",
                "2026-11-30T09:02:19.123Z",
                opus,
                [10, 200, 0, 2000],
            )
            .json(),
            // Local error message written by Claude Code itself.
            asst("msg_03", "2026-11-30T09:03:00.000Z", "<synthetic>", [0; 4]).json(),
        ];
        write_log(home.path(), "-src-repo/5f0e.jsonl", &lines)?;
        // A resumed session repeats msg_02 in a new file.
        write_log(
            home.path(),
            "-src-repo/77aa.jsonl",
            &[asst(
                "msg_02",
                "2026-11-30T09:02:19.123Z",
                opus,
                [10, 200, 0, 2000],
            )
            .json()],
        )?;
        let usage = worktree_usage("claude", home.path(), &default_pricing(), None, None)
            .expect("claude reports usage");
        assert_eq!(usage.input_tokens, 110);
        assert_eq!(usage.output_tokens, 250);
        assert_eq!(usage.cache_write_tokens, 2000);
        assert_eq!(usage.cache_read_tokens, 2000);
        // opus-5-5: input 4, output 20, cache write 5 (1.25 × 4), cache read 0.2.
        let want = (110.0 * 4.0 + 250.0 * 20.0 + 2000.0 * 5.0 + 2000.0 * 0.2) / 1e6;
        assert_cost(&usage, want);
        Ok(())
    }

    #[test]
    fn duplicate_by_request_id_only() -> TestResult {
        let home = tempfile::tempdir()?;
        let mut a = asst(
            "msg_a",
            "2026-11-30T09:00:00Z",
            "claude-haiku-5-5",
            [1000, 10, 0, 0],
        );
        a.request = Some("req_x");
        // Same request recorded under a different message id.
        let mut b = asst(
            "msg_b",
            "2026-11-30T09:00:01Z",
            "claude-haiku-5-5",
            [1000, 30, 0, 0],
        );
        b.request = Some("req_x");
        write_log(home.path(), "p/s.jsonl", &[a.json(), b.json()])?;
        let usage =
            worktree_usage("claude", home.path(), &default_pricing(), None, None).expect("usage");
        assert_eq!(usage.input_tokens, 1000);
        assert_eq!(usage.output_tokens, 30);
        assert_cost(&usage, (1000.0 * 0.10 + 30.0 * 0.50) / 1e6);
        Ok(())
    }

    #[test]
    fn time_filter_is_inclusive() -> TestResult {
        let home = tempfile::tempdir()?;
        let m = "claude-sonnet-5-5";
        write_log(
            home.path(),
            "p/s.jsonl",
            &[
                asst("m1", "2026-11-30T08:59:59Z", m, [1, 0, 0, 0]).json(),
                asst("m2", "2026-11-30T09:00:00Z", m, [10, 0, 0, 0]).json(),
                asst("m3", "2026-11-30T18:30:00+09:00", m, [100, 0, 0, 0]).json(),
                asst("m4", "2026-11-30T10:00:00.5Z", m, [1000, 0, 0, 0]).json(),
                asst("m5", "not a time", m, [10000, 0, 0, 0]).json(),
            ],
        )?;
        let at = |s: &str| parse_rfc3339(s).expect("time");
        let p = default_pricing();
        let tokens = |since, until| {
            worktree_usage("claude", home.path(), &p, since, until).map(|u| u.input_tokens)
        };
        assert_eq!(tokens(None, None), Some(11111));
        let nine = at("2026-11-30T09:00:00Z");
        let ten = at("2026-11-30T10:00:00Z");
        assert_eq!(tokens(Some(nine), None), Some(1110));
        assert_eq!(tokens(None, Some(nine)), Some(11));
        assert_eq!(tokens(Some(nine), Some(ten)), Some(1110));
        assert_eq!(tokens(Some(nine + 1), Some(ten - 1)), Some(100));
        assert_eq!(tokens(Some(ten + 1), None), Some(0));
        Ok(())
    }

    #[test]
    fn unknown_model_makes_cost_unknown_but_counts_tokens() -> TestResult {
        let home = tempfile::tempdir()?;
        write_log(
            home.path(),
            "p/s.jsonl",
            &[
                asst(
                    "m1",
                    "2026-11-30T09:00:00Z",
                    "claude-opus-5-5",
                    [10, 10, 0, 0],
                )
                .json(),
                asst(
                    "m2",
                    "2026-11-30T09:00:01Z",
                    "some-local-model",
                    [5, 5, 0, 0],
                )
                .json(),
            ],
        )?;
        let p = default_pricing();
        let usage = worktree_usage("claude", home.path(), &p, None, None).expect("usage");
        assert_eq!(usage.cost_usd, None);
        assert_eq!(usage.input_tokens, 15);
        assert_eq!(usage.output_tokens, 15);
        // Outside the period of the unknown response, the cost is known.
        let until = parse_rfc3339("2026-11-30T09:00:00Z");
        let usage = worktree_usage("claude", home.path(), &p, None, until).expect("usage");
        assert_cost(&usage, (10.0 * 4.0 + 10.0 * 20.0) / 1e6);
        Ok(())
    }

    #[test]
    fn longest_prefix_pricing_applies_to_logs() -> TestResult {
        let home = tempfile::tempdir()?;
        write_log(
            home.path(),
            "p/s.jsonl",
            &[
                asst(
                    "m1",
                    "2026-11-30T09:00:00Z",
                    "claude-opus-5-5",
                    [1_000_000, 0, 0, 0],
                )
                .json(),
                asst(
                    "m2",
                    "2026-11-30T09:00:00Z",
                    "claude-opus-5",
                    [1_000_000, 0, 0, 0],
                )
                .json(),
            ],
        )?;
        let mut p = default_pricing();
        p.insert(
            "claude-opus-5-5".into(),
            Price {
                input: 1.0,
                output: 0.0,
                cache_write: Some(0.0),
                cache_read: 0.0,
            },
        );
        let usage = worktree_usage("claude", home.path(), &p, None, None).expect("usage");
        // 1 USD for opus-5-5 (override), 5 USD for opus-5.
        assert_cost(&usage, 6.0);
        Ok(())
    }

    // -------------------------------------------------------- aggregation

    fn row(name: &str, agent: &str, known: bool, cost: Option<f64>, tokens: u64) -> UsageRow {
        UsageRow {
            worktree: WtName::parse(name).expect("valid name"),
            agent: agent.into(),
            known,
            usage: Usage {
                input_tokens: tokens,
                output_tokens: tokens * 2,
                cache_write_tokens: 0,
                cache_read_tokens: tokens * 3,
                cost_usd: cost,
            },
            budget_usd: None,
        }
    }

    #[test]
    fn report_subtotals_and_total() {
        let rows = vec![
            row("b", "shell", false, None, 0),
            row("a", "claude", true, Some(1.5), 100),
            row("a/child", "claude", true, Some(0.25), 10),
            row("c", "claude", true, None, 5),
            row("d", "codex", false, None, 0),
        ];
        let r = report(rows.clone());
        assert_eq!(r.rows, rows);
        let agents: Vec<&str> = r.by_agent.iter().map(|(a, _)| a.as_str()).collect();
        assert_eq!(agents, vec!["claude", "codex", "shell"]);
        let claude = &r.by_agent[0].1;
        assert_eq!(claude.input_tokens, 115);
        assert_eq!(claude.output_tokens, 230);
        assert_eq!(claude.cache_read_tokens, 345);
        assert_eq!(claude.cost_usd, Some(1.75));
        assert_eq!(r.by_agent[1].1.cost_usd, None);
        assert_eq!(r.by_agent[2].1.cost_usd, None);
        assert_eq!(r.total.input_tokens, 115);
        assert_eq!(r.total.cost_usd, Some(1.75));
    }

    #[test]
    fn report_all_unknown_and_empty() {
        let r = report(vec![row("a", "shell", false, None, 0)]);
        assert_eq!(r.total.cost_usd, None);
        let r = report(Vec::new());
        assert!(r.by_agent.is_empty());
        assert_eq!(r.total.cost_usd, Some(0.0));
    }

    #[test]
    fn report_ignores_cost_of_unknown_rows() {
        // `known: false` wins even if a cost slipped in.
        let r = report(vec![row("a", "shell", false, Some(9.0), 0)]);
        assert_eq!(r.total.cost_usd, None);
    }

    #[test]
    fn children_count_towards_parent() -> TestResult {
        let rows = vec![
            row("login", "claude", true, Some(1.0), 1),
            row("login/tests", "claude", true, Some(0.5), 1),
            row("login/tests/deep", "claude", true, Some(0.25), 1),
            row("login/docs", "shell", false, None, 0),
            row("login-fix", "claude", true, Some(100.0), 1),
            row("other", "shell", false, None, 0),
            row("other/x", "shell", false, None, 0),
            row("mixed", "shell", false, None, 0),
            row("mixed/x", "claude", true, Some(2.0), 1),
        ];
        let cost = |n: &str| -> Result<Option<f64>, Box<dyn std::error::Error>> {
            Ok(cost_with_children(&WtName::parse(n)?, &rows))
        };
        assert_eq!(cost("login")?, Some(1.75));
        assert_eq!(cost("login/tests")?, Some(0.75));
        assert_eq!(cost("login/docs")?, None);
        assert_eq!(cost("login-fix")?, Some(100.0));
        assert_eq!(cost("other")?, None);
        assert_eq!(cost("mixed")?, Some(2.0));
        assert_eq!(cost("absent")?, None);
        Ok(())
    }
}
