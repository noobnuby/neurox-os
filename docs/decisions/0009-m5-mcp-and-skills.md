# 0009. M5 MCP and skills

- Status: proposed (M5). Items marked **스펙과 다름** or **스펙 공백** need human review.
- Date: 2026-12-02

## Built-in MCP server (`neurox mcp serve`)

- Runs inside the sandbox, started by the agent from its MCP config, and
  speaks MCP (JSON-RPC 2.0 over stdio: `initialize`, `tools/list`,
  `tools/call`, `ping`). Protocol versions offered: the client's if known
  (`2025-11-25`, `2025-06-18`, `2025-03-26`, `2024-11-05`), else the newest.
- It is a thin client of the **agent socket** (ADR 0006), never of the control
  API: the worktree identity comes from the socket, as for hooks.
- M5 tools (spec §9): `system_state`, `system_events`, `processes`,
  `snapshot_create`, `snapshot_rollback`, `wt_create`, `wt_status`,
  `request_approval`. `browser_*`, `app_tree`, `screen_capture` arrive with M6.
  Every result is structured JSON (`structuredContent` plus the same JSON as
  text for older clients).
- `wt_create` creates a **child** worktree (`<self>/<name>`) only: within the
  parent's budget and network policy (spec §7).

- Built-in tool details (M5 implementation):
  - `system_state` / `system_events` show this worktree's and system-wide
    events (`system_events {all: true}` shows every worktree's).
  - `processes` reads `cgroup.procs` of `neurox-wt-<id>.scope` (and
    sub-cgroups) and reports pids **as seen inside the sandbox** (`NSpid`
    of the sandbox's pid namespace); the supervisor outside it is hidden.
  - `snapshot_rollback` works while the agent runs, but **restores the
    checkout only** (`src/`, HEAD, index), not the agent's home: the home
    holds the agent's session and the usage records budgets are computed
    from, which an agent must not be able to roll back. The current state
    is checkpointed first. `neurox snap rollback` (human) still restores the
    whole subvolume. **스펙과 다름** (ADR 0006 rollback restores
    everything) — needs human review.
  - `wt_create`: budget default = what is left of the parent's budget
    (parent budget − cost of parent and children, rounded down to cents);
    a larger request is refused. **스펙 공백**: no limit on the number or
    depth of children beyond the name length (64); without a parent budget
    nothing bounds them.
  - `request_approval` does not offer kind `mcp_call` (created by the
    gateway for one call only).
  - Every built-in call is reported by `neurox mcp serve` with
    `agent.mcp_log` after it answers (best effort) into `mcp_calls`
    (`agentd/src/mcplog.rs`), listed by `mcp.calls` / `neurox mcp log`.
  - The command agents run is `<dir of agentd>/neurox mcp serve`
    (`agentd::ops5::mcp_server_command`).

## MCP gateway (external servers)

- Agents never connect to external MCP servers. The built-in server lists
  their tools as `<server>__<tool>` and forwards calls over the agent socket
  (`agent.mcp_call`); agentd runs the external server and is its only client.
- External servers come from `[mcp.<name>]` of the **trusted** project.toml
  (base commit, ADR 0008). Each runs in its own sandbox like an agent (no
  access to the worktree's files beyond a read-only view of the checkout,
  network through the worktree's proxy), with its `secrets` injected as
  environment variables into **that process only**.
- Policy per tool: `deny` > `ask` > `allow` patterns (globs: `*`, `?`); a tool
  matching nothing is `ask`. `ask` → approval kind `mcp_call` with the tool
  and arguments; the call runs only after approval.
- Every call is recorded (`mcp_calls`: worktree, server, tool, arguments
  summary, decision, approval id, duration, result summary, error).
- A server not approved before for the project needs an `mcp_add` approval
  (spec §9 "새 외부 MCP 서버 추가는 항상 승인 대상"); the approval is
  remembered per project, server name and package.
- **스펙 공백**: packages like `github-mcp@1.4` — resolved like `[deps]`
  through the Nix backend (`package` name → nixpkgs attribute table, version
  checked), locked in `project.lock` under `[[mcp]]`. npm/pip-only servers are
  out of scope for v0.1.

## Skills

- Format: Agent Skills (`<name>/SKILL.md` with `name` and `description`
  front matter). Layers, later wins on name clashes:
  1. system — `skills/system/` in this repository, installed with the package
     at `share/neurox/skills/system/`;
  2. user — `~/.neurox/skills/` of the human user (read by agentd);
  3. project — `.agents/skills/` of the **trusted** checkout (base commit).
- `[skills] include` selects layers (default `["system", "user"]` plus the
  project's `local` directory).
- Skills are copied into the agent's home in each agent's own layout when the
  worktree is created or resumed.

## Per-agent configuration (adapters)

| | Claude Code | Codex CLI |
| --- | --- | --- |
| MCP config | `~/.claude.json` `mcpServers.neurox` (stdio) | `~/.codex/config.toml` `[mcp_servers.neurox]` |
| Skills | `~/.claude/skills/<name>/` | `~/.codex/skills/<name>/` |
| Instructions | `~/.claude/CLAUDE.md` | `~/.codex/AGENTS.md` |
| Credential | `ANTHROPIC_API_KEY` / `CLAUDE_CODE_OAUTH_TOKEN` | `OPENAI_API_KEY` |
| Permissions | `--dangerously-skip-permissions` | `--dangerously-bypass-approvals-and-sandbox` |

The sandbox is the permission boundary in both cases (spec §11), which is why
the agents' own prompts are turned off.

## Changes by agents

- Adding or changing skills and MCP servers changes agent behaviour, so it is
  approval-gated (spec §9, §11): agents propose through `request_approval`
  (`skill_change`, `mcp_add`); `neurox project skill|mcp add|rm|list` run by
  the human edit project.toml directly (the human's command is the approval).
