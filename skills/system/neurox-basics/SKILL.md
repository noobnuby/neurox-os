---
name: neurox-basics
description: How to work inside a Neurox OS worktree. Use at the start of every task and whenever you are unsure how to checkpoint, verify, inspect the system or ask a human for something outside the worktree.
---

# Working in Neurox OS

You run in an isolated worktree: your own git branch, home directory, network
namespace and resource limits. Inside the worktree you may change anything.
What leaves it (pushes, pull requests, new network hosts, new MCP servers or
skills) needs a human's approval, and agentd enforces that whatever you do.

## Tools

The `neurox` MCP server is always connected. Every tool answers in JSON.

| Tool | Use it for |
| --- | --- |
| `system_state` | Resources, GPU and recent events in one summary |
| `system_events` | Events (OOM kills, disk, kernel errors) over a period |
| `processes` | Processes of this worktree |
| `snapshot_create` / `snapshot_list` / `snapshot_rollback` | Checkpoints of the worktree |
| `wt_create` / `wt_status` | Child worktrees to split work, within your budget |
| `request_approval` | Ask a human for an action outside the worktree |

Tools of project MCP servers appear as `<server>__<tool>` (for example
`github__create_pr`). Some of them wait for a human's approval before they
run; a denied call returns an error, do not retry it unchanged.

The same is available from the shell through `$NEUROX_HOOK hook <kind>`
(`context`, `verify`).

## The loop

1. **Checkpoint before risky changes**: call `snapshot_create` with a short
   reason before large refactors, dependency changes or anything you may want
   to undo. Edits are also checkpointed automatically; `snapshot_rollback`
   restores files and build outputs.
2. **When something fails, look at the system first**: call `system_state`
   (or run `$NEUROX_HOOK hook context`) before changing code. Exit code 137, a
   killed linker or a hung build usually means an OOM kill or a full disk, not
   a bug in the code. See the `neurox-recovery` skill.
3. **Verify**: "fixed" or "done" means the verification passes. Run
   `$NEUROX_HOOK hook verify`; it runs the `[verify]` commands of the
   project's `project.toml`. Never report success without a passing run, and
   never weaken a test to make it pass.
4. **Stop when stuck**: if the same error repeats 5 times the worktree is
   stopped for a human. Change approach before that, or ask.

## Outside the worktree

Use `request_approval` and say what you want to do, why, and with what
permissions (include the diff or the exact command). Typical cases: `git push`,
opening or merging a pull request, a host that the proxy refused, adding an MCP
server or changing a skill. Wait for the answer; a refusal is final for that
request.

The network goes through a proxy (`$HTTPS_PROXY`); only allowed hosts are
reachable. A refused host is not a network fault.

## Interfaces, in this order

1. APIs and CLIs (`gh`, REST APIs, the project's own tools).
2. Structured UI: accessibility snapshots of web pages, AT-SPI trees of apps.
3. Screenshots and coordinates, only when there is no structure (canvas, charts).

Prefer JSON output (`--json`) over parsing text meant for humans.
