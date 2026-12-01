# 0006. M2 autonomous problem-solving foundation

- Status: accepted (M2). Items marked **스펙과 다름** need human review.
- Date: 2026-11-30

## Agent socket (in-sandbox API)

Agents never reach the control API (ADR 0002). For M2 the sandbox gets a
second, **restricted** socket: `/run/neurox-agent/<id>/agent.sock`, mounted
read-only (as a directory) at `/run/neurox/agent` inside the sandbox, like
the proxy socket. agentd knows the worktree from the socket it was reached
on, never from the request.

Methods (JSON-RPC, same framing as the main API, defined in
`neurox_core::agent_api`):

| method | purpose |
| --- | --- |
| `agent.context` | short state summary (spec §10 JSON) after a fresh scan |
| `agent.command_finished` | shell hook report: command, exit code, cwd |
| `agent.checkpoint` | snapshot before a change (rate-limited, deduplicated) |
| `agent.verify_spec` | the worktree's `[verify]` commands |
| `agent.verify_report` | results of a verify run made inside the sandbox |

M5's MCP server will be built on the same socket.

`agentd hook <kind>` is the in-sandbox client (the agentd binary is in
`/nix`, so it is available inside):

- `agentd hook shell` — called from bash `PROMPT_COMMAND`; reports the last
  command and, when it failed, prints the context to the terminal (that is
  what the agent reads).
- `agentd hook claude-pre-tool` / `claude-post-tool` — Claude Code hooks
  (`~/.claude/settings.json`). Pre: checkpoint before `Edit|Write|MultiEdit|
  NotebookEdit|Bash`. Post: for a failed `Bash` call, return the context as
  `additionalContext`.
- `agentd hook verify` — runs `[verify]` inside the sandbox and reports.

## Events (state collection)

`events` table extended with system events (`sys_events`): ts, worktree
(nullable), kind, severity, message. Sources:

- cgroup `memory.events` of each worktree scope (`oom_kill` counter, polled
  every second and checked on every `agent.context` call),
- `/dev/kmsg`: OOM-kill lines (mapped to a worktree via `oom_memcg=`),
  hardware/driver errors (`error`, `I/O error`, `Hardware Error`, `MCE`),
- PSI `/proc/pressure/{cpu,memory,io}` (avg10 above thresholds),
- disk usage of `/` and the state dir (≥ 90 %),
- `journalctl -k -f -o json` is **not** used: `/dev/kmsg` already carries
  kernel messages, and service failures are visible through systemd unit
  state; documented here to keep one source per fact.
- GPU: `nvidia-smi --query-gpu=... --format=csv` when present (NVML via
  `nvml-wrapper` deferred to when a GPU host exists for testing).

## Checkpoints

- A checkpoint = read-only btrfs snapshot of the worktree subvolume
  (`/var/lib/neurox/snapshots/<id>/<snap>`) + a row in the `snapshots`
  table (HEAD commit, the ref HEAD pointed to, branch, reason, auto flag,
  time, change fingerprint) + `<snap>.index`, a copy of the worktree.s git
  index (it lives in the main repository, outside the subvolume). SQLite
  instead of a `meta.json` file: listing and deduplication are queries, and
  writes are atomic. `wt rm` drops the rows; the files stay until `sys gc`.
- **Rollback keeps the subvolume** (the running sandbox has it bind-mounted):
  `rsync -aHAX --delete` from the snapshot into the live subvolume, then
  restore HEAD (`git update-ref`) and the index file. Result: files and build
  outputs equal the snapshot.
- Automatic: on `agent.checkpoint` (hooks before edits), before `wt resume`,
  before `review comment` delivery. Skipped when nothing changed since the
  last checkpoint (`git status --porcelain` + HEAD + untracked mtime hash) or
  when the last one is younger than 30 s.

## Verify and retry limit

- `[verify]` comes from `project.toml` in the worktree (minimal reader now;
  the full parser is M4). Commands run inside the sandbox via `agentd hook
  verify`, so they see exactly what the agent sees.
- An agent exiting with code 0 becomes `done` only if verify passes (or no
  `[verify]` exists); otherwise `failed` with the verify output. agentd runs
  that final verify in a fresh sandbox (same plan, no TTY).
- Failure signature = verify step name + exit code + last 20 normalized
  lines (numbers, hex, paths of temp files removed), or command + exit code
  for shell-hook reports. The same signature `retry_limit` times (default 5,
  setting `wt.retry_limit`) stops the agent: status `failed`, event
  `retry_limit`.

## Cost and budget

- **스펙과 다름**: the spec computes cost from model API responses passing
  the proxy, but v0.1 does not decrypt TLS (spec §11), so the proxy cannot see
  usage. Instead the adapter reads the agent's own usage records: Claude Code
  writes every API response's `usage` and `model` into
  `~/.claude/projects/**/*.jsonl` (inside the worktree home, readable by
  agentd). Agents without such records show cost "unknown", as the spec
  allows.
- Prices per million tokens (input, output, cache write, cache read) are a
  table in `agentd.toml` (`[pricing."<model>"]`), defaulting to Anthropic list
  prices as of 2026-11-03. Cache writes default to 1.25 × input.
- Budget `"5usd"` per worktree; a child's cost counts towards its parent's
  budget. Checked every 30 s: ≥ 80 % → event + notification, ≥ 100 % → stop
  the agent, status `budget_exceeded`. `wt resume --budget <new>` raises it
  (approval for raises arrives with M3).

## Review

- `review diff <name>`: unified diff of the worktree (committed and
  uncommitted, plus untracked files) against its base commit.
- `review comment <name> <file:line> <text>`: checkpoint, then sends the
  agent a message quoting the line, recorded as an event.
