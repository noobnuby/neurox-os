//! Token usage, cost and budgets (docs/spec.md §14, ADR 0006).
//!
//! OWNER: M2 subagent "usage". The public signatures below are used by the
//! rest of agentd and must not change without updating the callers.

use std::collections::BTreeMap;
use std::path::Path;

use neurox_core::api::{Usage, UsageReport, UsageRow};
use neurox_core::names::WtName;

use crate::config::Price;

/// Parses a budget such as `5usd`, `5 USD`, `$5`, `0.5usd` into USD.
pub fn parse_budget(_text: &str) -> Result<f64, String> {
    Err("not implemented yet (M2)".to_owned())
}

/// Usage recorded by an agent in its home directory between `since` and
/// `until` (Unix seconds, inclusive). `None` when the agent does not report
/// usage (cost "unknown").
pub fn worktree_usage(
    _agent: &str,
    _home: &Path,
    _pricing: &BTreeMap<String, Price>,
    _since: Option<i64>,
    _until: Option<i64>,
) -> Option<Usage> {
    None
}

/// Builds `sys usage`: per-agent subtotals and the grand total.
pub fn report(rows: Vec<UsageRow>) -> UsageReport {
    UsageReport {
        rows,
        by_agent: Vec::new(),
        total: Usage::default(),
    }
}

/// Cost of `name` plus all its descendant worktrees (spec §14: child costs
/// count towards the parent). `None` if any of them is unknown and none is
/// known.
pub fn cost_with_children(_name: &WtName, _rows: &[UsageRow]) -> Option<f64> {
    None
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BudgetState {
    Ok,
    /// At or above 80 %.
    Warn,
    /// At or above 100 %.
    Exceeded,
}

pub fn budget_state(_cost_usd: f64, _budget_usd: f64) -> BudgetState {
    BudgetState::Ok
}
