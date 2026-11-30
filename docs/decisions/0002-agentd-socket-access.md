# 0002. Access to agentd: the `neurox` group

- Status: accepted (M0)
- Date: 2026-11-30

## Context

Spec §6 requires that agents cannot stop agentd or change its settings, while
the human using SSH controls everything through it.

## Decision

- agentd runs as root (later milestones manage cgroups, namespaces and btrfs)
  with primary group `neurox`, under `UMask=0007`.
- The socket is `root:neurox`, mode `0660`, inside `/run/agentd` (`0750`).
- The human user is in `neurox`. Agent processes (M1) run as other,
  unprivileged users and are never added to it, so they cannot reach the
  control API. Agents reach agentd only through the per-worktree MCP
  gateway (M5), which exposes a restricted set of tools.
- agentd refuses to start if another agentd is already listening on the
  socket, and removes a stale socket left by a crash.

## Consequences

- Authorisation within the API (e.g. per-worktree MCP access) is a separate
  mechanism, added in M5; the group only separates humans from agents.
- The M0 VM test checks that a user outside the group cannot reach agentd.
