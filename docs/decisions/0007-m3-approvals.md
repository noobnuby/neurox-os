# 0007. M3 approvals, network ask flow, secrets and external actions

- Status: accepted (M3). Items marked **스펙과 다름** or **스펙 공백** need human review.
- Date: 2026-11-30

## Approval queue

- Every outside-effect action goes through `Daemon::gate(request)`:
  policy `allow` → executed and recorded as auto-approved; `deny` → recorded
  as denied; `ask` → queued, the worktree becomes `waiting_approval`, the
  requester waits (default 30 min; then `expired`), the worktree returns to
  `running` when no request of it is pending.
- An approval records **what** (summary), **why** (agent's reason), **with
  which permissions**, and the **diff** when there is one (spec §11).
- Kinds and default policy (spec §11 table): `git_push`, `pr_create`,
  `merge`, `network`, `mcp_add`, `skill_change`, `system_change`,
  `budget_raise` → `ask`. Snapshots, child worktrees, files, builds → not
  gated (allow). `neurox approve policy set <kind> allow|ask|deny` changes it.
- Commands a **human** runs (`review pr`, `review merge`, `wt resume
  --budget`) are the human's decision; they are recorded as approved by the
  user and run immediately. Agents request the same actions through the agent
  socket (`agent.push`, `agent.pr_create`, `agent.request_approval`) and wait.
- A denial reaches agents as error code `APPROVAL_DENIED`; `agentd hook`
  commands exit with 3 (spec §12).

## Network ask flow

- Decision order for a host: the project's rules (`project network
  allow|ask|deny <pattern>`, most specific pattern wins: exact name, then the
  longest `*.suffix`) → the global allow list (`services.agentd.network.allow`)
  → the default `services.agentd.network.default` (`ask`, spec §8 `ask = "*"`).
- `ask`: the proxy holds the connection and opens a `network` approval for
  `host:port`. Approved → a project rule `allow host` is added and the
  connection proceeds; denied → a project rule `deny host` and 403. If the
  client gives up first, the request is logged as refused (pending).
- **스펙 공백**: `project.toml` arrives in M4; until then project rules live
  in agentd's database keyed by repository path. M4 moves them into
  `project.toml [network]`.

## Secrets

- Encrypted at rest with XChaCha20-Poly1305; the 32-byte key is
  `/var/lib/neurox/secrets/master.key` (root 0400), created on first start.
  The key on the same disk protects against copies of the secrets directory
  (backups, `sys backup`), not against root; TPM-bound keys can replace it
  later.
- **스펙 공백**: the spec names secrets (`[mcp.github] secrets =
  ["GITHUB_TOKEN"]`) but no command to set them. Added `neurox secret
  set|rm|list` (value from a hidden prompt or stdin). Agent credentials from
  `agent login` move into the same store.
- Secrets reach only the process that needs them, at call time: git (as the
  human user, through `GIT_CONFIG_COUNT/KEY/VALUE` environment, never argv)
  and curl (header from stdin, `-K -`). They never enter a sandbox, except the
  documented agent-login exception (ADR 0004).

## External actions

- `review pr <name>`: push `neurox/<id>` to the repository's `origin` and
  open a pull request through the GitHub REST API with `GITHUB_TOKEN` from the
  secret store. Only GitHub in v0.1.
- `review merge <name>`: merge the worktree branch into the branch it started
  from, in the main repository, as the human user (`--no-ff`). On conflicts
  nothing is changed; `--resolve` asks the worktree's agent to merge the base
  into its branch, resolve, and run verify, then try again.
- Known limitation (threat model, spec §11): TLS is not decrypted, so an
  agent could still send data to an allowed host (e.g. github.com) with
  credentials it was given in a prompt. agentd never gives it credentials;
  closing this needs TLS inspection or narrower allow lists.
