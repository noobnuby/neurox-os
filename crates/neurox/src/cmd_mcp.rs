//! `neurox mcp log`: the MCP call log (spec §9 "모든 호출을 기록한다").

use neurox_core::api::{McpCallRecord, McpCalls, McpCallsParams};
use neurox_core::mcp::{BUILTIN_SERVER, TOOL_SEPARATOR};
use neurox_core::names::WtName;

use crate::format::timestamp;
use crate::Client;

/// Arguments shown in the table (the full summary is in `--json`).
const ARGS_WIDTH: usize = 60;

pub async fn log(
    json: bool,
    c: &mut Client,
    worktree: Option<WtName>,
    limit: Option<u32>,
) -> anyhow::Result<()> {
    let calls = c
        .call::<McpCalls>(McpCallsParams { worktree, limit })
        .await?;
    if json {
        return crate::print_json(&calls);
    }
    print!("{}", table(&calls));
    Ok(())
}

fn tool_name(r: &McpCallRecord) -> String {
    if r.server == BUILTIN_SERVER {
        r.tool.clone()
    } else {
        format!("{}{TOOL_SEPARATOR}{}", r.server, r.tool)
    }
}

fn short(text: &str, width: usize) -> String {
    if text.chars().count() <= width {
        text.to_owned()
    } else {
        let mut s: String = text.chars().take(width.saturating_sub(1)).collect();
        s.push('…');
        s
    }
}

/// Newest first, as agentd returns them.
fn table(calls: &[McpCallRecord]) -> String {
    if calls.is_empty() {
        return "no MCP calls\n".to_owned();
    }
    let wt_w = calls
        .iter()
        .map(|r| r.worktree.as_str().len())
        .max()
        .unwrap_or(0)
        .max("WORKTREE".len());
    let tool_w = calls
        .iter()
        .map(|r| tool_name(r).len())
        .max()
        .unwrap_or(0)
        .max("TOOL".len());
    let mut out = format!(
        "{:<19}  {:<wt_w$}  {:<tool_w$}  {:<8}  {:<8}  {:>7}  ARGUMENTS\n",
        "TIME", "WORKTREE", "TOOL", "DECISION", "OUTCOME", "MS"
    );
    for r in calls {
        let outcome = match r.approval_id {
            Some(id) => format!("{} #{id}", r.outcome),
            None => r.outcome.clone(),
        };
        let ms = r
            .duration_ms
            .map_or_else(|| "-".to_owned(), |d| d.to_string());
        let line = format!(
            "{:<19}  {:<wt_w$}  {:<tool_w$}  {:<8}  {:<8}  {:>7}  {}",
            timestamp(r.ts),
            r.worktree.as_str(),
            tool_name(r),
            r.decision.as_str(),
            outcome,
            ms,
            short(&r.arguments, ARGS_WIDTH)
        );
        out.push_str(line.trim_end());
        out.push('\n');
        if let Some(error) = &r.error {
            out.push_str(&format!("    error: {}\n", short(error, 200)));
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;
    use neurox_core::api::Decision;

    fn record(server: &str, tool: &str) -> Result<McpCallRecord, Box<dyn std::error::Error>> {
        Ok(McpCallRecord {
            id: 1,
            ts: 1_795_963_614,
            worktree: WtName::parse("login-fix")?,
            server: server.into(),
            tool: tool.into(),
            arguments: "{}".into(),
            decision: Decision::Allow,
            approval_id: None,
            outcome: "ok".into(),
            duration_ms: Some(12),
            result: None,
            error: None,
        })
    }

    #[test]
    fn table_lines() -> Result<(), Box<dyn std::error::Error>> {
        assert_eq!(table(&[]), "no MCP calls\n");
        let builtin = record(BUILTIN_SERVER, "system_state")?;
        let mut external = record("github", "create_pr")?;
        external.decision = Decision::Ask;
        external.approval_id = Some(4);
        external.outcome = "denied".into();
        external.duration_ms = None;
        external.arguments = "x".repeat(100);
        external.error = Some("denied by a human".into());
        let text = table(&[builtin, external]);
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines[0].starts_with("TIME"), "{text}");
        assert!(lines[1].contains("login-fix  system_state "), "{text}");
        assert!(lines[1].ends_with("12  {}"), "{text}");
        assert!(lines[2].contains("github__create_pr"), "{text}");
        assert!(lines[2].contains("ask       denied #4"), "{text}");
        assert!(lines[2].ends_with('…'), "{text}");
        assert_eq!(lines[3], "    error: denied by a human");
        Ok(())
    }
}
