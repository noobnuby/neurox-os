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

## Decisions in implementation (part B: gateway)

- **Packages (스펙 공백)**: `package = "<name>@<version>"` or `"<name>"`
  (any version). A small table (`deps::mcp::KNOWN`) maps known names to a
  nixpkgs attribute, executable, stdio arguments and environment aliases
  (`github-mcp` → `github-mcp-server`, `bin/github-mcp-server stdio`,
  `GITHUB_PERSONAL_ACCESS_TOKEN` from `GITHUB_TOKEN`). Any other name is
  the nixpkgs attribute itself, as `[deps]` does; no separate
  `nixpkgs#attr` syntax. The executable is the table's, else
  `bin/<attr>`, else the only file in `bin/`. The version request is
  checked like `[deps]`.
- **Lock**: `[[mcp]]` entries (`name`, `package`, `version`, `attr`,
  `store_path`, `bin`) after `[[package]]`; a lock without servers renders
  exactly as before and old locks parse. `bin` must be a plain path inside
  `store_path`. Servers are **not** part of the profile hash (they are not
  in the agent's profile); the hash definition is unchanged.
  `project deps lock` and `project mcp add` lock deps and servers together
  (store paths realised with GC roots `mcp-<store hash>-0`); `mcp add`
  resolves before writing, so an unresolvable package changes nothing.
  When agentd re-locks `[deps]` for a worktree it keeps the `[[mcp]]`
  entries.
- **Trusted copy**: servers, their policy and their lock entries come from
  `project.toml` / `project.lock` at the worktree's base commit. A server
  the trusted lock does not pin is resolved at first use from the system's
  nixpkgs (nothing is written). The checkout's files are never read.
- **`mcp_add` approval (stricter than above)**: remembered per project,
  server, package, **locked store path and secret names**, so a changed
  program or a new secret is asked again. `project mcp add` and
  `project deps lock` record the human's approval. `agent.mcp_tools` does
  not wait: it opens the request (once) and leaves the server out until
  approved; `agent.mcp_call` waits for it. A refusal keeps the server off
  until the worktree runs again. The global `approve policy` for `mcp_add`
  and `mcp_call` applies (allow/deny skip the question).
- **Sandbox**: own transient scope `neurox-mcp-<wt id>-<server>.scope`
  (MemoryMax 1G, TasksMax 256, CPUQuota 100%; not counted in the
  worktree's limits), human uid without groups, bwrap with new
  user/pid/net/uts/ipc namespaces, Landlock (write: `/tmp`, `/dev`) and
  seccomp as for agents. Read-only: system, checkout, git directory.
  Empty tmpfs `/tmp` is `HOME`. Network only through the worktree's proxy
  (its rules and log apply). No agent socket.
- **Secrets**: decrypted per start and passed only as environment of the
  server process (never argv, files or logs). Values of the server's
  secrets (4 characters or more) are replaced by `[redacted:NAME]` in the
  call log, approval details, the server's stderr (debug log) **and in
  results returned to the agent** (spec §11 outranks "result unchanged";
  this is the only change made to results). Results over 900 KiB are
  refused (agent socket frame limit).
- **Runtime**: started lazily on first use, kept running, started again
  after it exits (at most 5 starts per 60 s), stopped on `wt stop`, `rm`
  and agent exit. Timeouts: initialize 60 s, tools/list 30 s, tools/call
  300 s (a timed-out call is cancelled with `notifications/cancelled`).
  Server requests other than `ping` get "method not found" (no sampling,
  roots or elicitation). Tool names outside `[A-Za-z0-9_.-]{1,128}` are not
  listed.
- **Server names**: `[a-z0-9][a-z0-9_-]*`, at most 32, no `__`, not ending
  in `_` (they appear in tool and unit names); others are skipped.
- **Call log**: one row per call, written before any wait; `ask` rows carry
  the `mcp_call` approval id; outcomes `ok`, `error`, `denied` (`pending`
  while waiting). A caller that hangs up while waiting closes its approval
  and row as denied.
- **Client timeout**: `agent.mcp_call` can wait up to 30 min for approvals;
  the in-sandbox client (`agentd hook` / `neurox mcp serve`) must use the
  approval timeout for it, like `agent.request_approval`.
