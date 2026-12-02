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

## Decisions in implementation (part C)

- **File work as the human user.** The user layer, the project directory and
  the agent home are controlled by the user or the agent, so agentd (root)
  does not read or write them itself: it runs `agentd skills` (hidden
  subcommand, JSON on stdin/stdout) with the human's uid/gid for listing,
  installing, adding and removing skills. Symbolic links inside skills are
  skipped, never followed; a symlink planted where the skills go is replaced.
- **Install on every start.** Skills are copied in `start_agent`, so create
  and resume both refresh them. The skills directory of the agent's layout is
  rebuilt (new directory, then rename), so skills an agent put there itself
  disappear on the next start: changing skills goes through approval
  (`skill_change`). An install failure is recorded as a `skills` event and
  logged; the agent still starts (**스펙 공백**).
- **Project layer.** For worktrees it is read with `git ls-tree`/`git
  cat-file` at the base commit (trusted copy, like ADR 0008); the agent's
  checkout is never used. `[skills] local` (default `.agents/skills`) must be
  a relative path inside the repository. The human's commands
  (`neurox project skill add|rm|list`) work on the working tree of the
  human's repository, so a new project skill reaches worktrees once it is
  committed (the list output says so).
- **`[skills] include`** selects `system` and `user` (default both);
  `project` is accepted, and the project layer is always used when the local
  directory exists (spec §8 lists `include = ["system", "user"]` next to
  `local`). Unknown layer names are an error.
- **Validation.** `name`: 1–64 of `[a-z0-9-]`, no leading/trailing or double
  hyphen, equal to the folder name; `description`: non-empty, ≤ 1024
  characters; `SKILL.md` ≤ 1 MiB. Invalid skills in a layer are skipped with a
  warning; `skill add` refuses them (exit code 2). The front matter parser
  covers the YAML subset front matters use (plain/quoted scalars, `|`/`>`
  blocks, continuation lines; other keys ignored) instead of a YAML crate.
- **System skills**: `neurox-basics` (tools, checkpoint → inspect → verify
  loop, approvals, interface priority) and `neurox-recovery` (OOM, disk,
  refused hosts, retry limit). Installed at `$out/share/neurox/skills/system`;
  agentd uses `skills_dir` from agentd.toml (set by the NixOS module), else
  `<exe>/../../share/neurox/skills/system`.
- **Adapters.** `Adapter` gained `skills_dir()`, `instructions_file()` and
  `mcp_config_file()`; `Workspace` gained `mcp_command` (the `neurox` binary
  next to agentd, run as `neurox mcp serve`). The shell adapter uses
  `~/.neurox/skills` and `~/.neurox/NOTES.md`; its `.bashrc` is unchanged.
- **Codex CLI assumptions** (to check against the packaged Codex version in
  the M5 VM test): flags `--dangerously-bypass-approvals-and-sandbox` and
  `codex resume --last`; `CODEX_HOME` left at its default `~/.codex` (= the
  worktree home). `config.toml` sets `check_for_update_on_startup = false`,
  `approval_policy = "never"`, `sandbox_mode = "danger-full-access"`,
  `[notice] hide_full_access_warning = true`, trusts the checkout under
  `[projects."<src>"]`, registers `[mcp_servers.neurox]`, and selects a custom
  model provider `neurox-openai` (`base_url = https://api.openai.com/v1`,
  `env_key = "OPENAI_API_KEY"`, `wire_api = "responses"`). The provider makes
  Codex take the key from the environment without a login screen and without
  `~/.codex/auth.json` (which would put the key into the worktree and its
  snapshots). ChatGPT sign-in is not supported.
- **보안 경계 변경**: `api.openai.com` was added to the default network allow
  list (agentd defaults and the NixOS module) as the Codex adapter's model
  API (spec §11 "설정된 모델 API").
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

## Owner decisions (2026-12-02)

- External MCP servers keep their own resource limits (their own scope),
  not counted inside the worktree's limits.
- Child worktrees created by agents are limited: `wt.max_depth` (default 3
  levels below a top-level worktree) and `wt.max_children` (default 10
  direct children), both changeable with `neurox config set`.
- `api.openai.com` stays on the default network allow list for Codex.
