//! `neurox project network allow|ask|deny|list`.
//!
//! OWNER: M3 subagent "network" (human-readable output).

use std::path::PathBuf;

use neurox_core::api::{
    Decision, NetworkListParams, NetworkRule, NetworkRuleParams, ProjectNetworkList,
    ProjectNetworkSet,
};

use crate::Client;

pub async fn network_set(
    json: bool,
    c: &mut Client,
    repo: PathBuf,
    pattern: &str,
    decision: Decision,
) -> anyhow::Result<()> {
    let rule = c
        .call::<ProjectNetworkSet>(NetworkRuleParams {
            repo,
            pattern: pattern.to_owned(),
            decision,
        })
        .await?;
    if json {
        return crate::print_json(&rule);
    }
    println!("{}", set_message(&rule));
    Ok(())
}

pub async fn network_list(json: bool, c: &mut Client, repo: PathBuf) -> anyhow::Result<()> {
    let rules = c
        .call::<ProjectNetworkList>(NetworkListParams { repo })
        .await?;
    if json {
        return crate::print_json(&rules);
    }
    print!("{}", rules_table(&rules));
    Ok(())
}

/// `allow *.example.com for /home/u/proj`.
fn set_message(rule: &NetworkRule) -> String {
    format!(
        "{} {} for {}",
        rule.decision.as_str(),
        rule.pattern,
        rule.project.display()
    )
}

/// A PATTERN / DECISION table, or a note when there are no rules.
fn rules_table(rules: &[NetworkRule]) -> String {
    if rules.is_empty() {
        return "no rules; the allow list and default policy apply\n".to_owned();
    }
    let width = rules
        .iter()
        .map(|r| r.pattern.chars().count())
        .chain(std::iter::once("PATTERN".len()))
        .max()
        .unwrap_or(0);
    let mut out = format!("{:<width$}  DECISION\n", "PATTERN");
    for r in rules {
        out.push_str(&format!("{:<width$}  {}\n", r.pattern, r.decision.as_str()));
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn rule(pattern: &str, decision: Decision) -> NetworkRule {
        NetworkRule {
            project: PathBuf::from("/home/u/proj"),
            pattern: pattern.to_owned(),
            decision,
        }
    }

    #[test]
    fn set_message_names_decision_pattern_and_project() {
        assert_eq!(
            set_message(&rule("*.example.com", Decision::Allow)),
            "allow *.example.com for /home/u/proj"
        );
        assert_eq!(
            set_message(&rule("x.io", Decision::Deny)),
            "deny x.io for /home/u/proj"
        );
    }

    #[test]
    fn table_aligns_columns() {
        let table = rules_table(&[
            rule("*.example.com", Decision::Allow),
            rule("x.io", Decision::Ask),
        ]);
        assert_eq!(
            table,
            "PATTERN        DECISION\n*.example.com  allow\nx.io           ask\n"
        );
        assert_eq!(
            rules_table(&[rule("a.b", Decision::Deny)]),
            "PATTERN  DECISION\na.b      deny\n"
        );
    }

    #[test]
    fn empty_table_explains_the_fallback() {
        assert_eq!(
            rules_table(&[]),
            "no rules; the allow list and default policy apply\n"
        );
    }
}
