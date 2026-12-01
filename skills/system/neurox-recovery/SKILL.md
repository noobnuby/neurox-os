---
name: neurox-recovery
description: What to do in a Neurox OS worktree when a command is killed or keeps failing - OOM kills (exit code 137), a full disk, a refused network host, or the retry limit. Use after any unexplained failure.
---

# Recovering from failures

Start with `system_state` (or `$NEUROX_HOOK hook context`). It lists only what
is unusual: OOM kills, disk usage, recent kernel errors. Use `system_events`
for a longer period and `processes` for what is still running.

## Killed by the OOM killer (exit code 137, "Killed")

The worktree has a memory limit (`[resources] memory` in project.toml).

- Lower parallelism: `cargo build -j 2`, `make -j2`, `npm ... --max-workers=2`,
  `pytest -n 2`.
- Build or test one part at a time instead of everything.
- Check `processes` for leftovers (servers, watchers) that hold memory and stop
  them.
- If the task really needs more memory, ask with `request_approval`; do not
  loop on the same command.

## Disk full ("No space left on device")

- Remove build outputs you can regenerate (`target/`, `node_modules/.cache`,
  `dist/`) inside the worktree.
- Do not delete files outside the worktree; you cannot, and it is not yours.

## Network refused

The proxy refused a host that is not allowed for this project. Retrying will
not help. Use a mirror that is allowed, or ask with `request_approval` (name
the host and why it is needed).

## The same error again and again

After 5 identical failures the worktree is stopped for a human. Before that:

1. Read the error, then `system_state`.
2. Roll back to the last good checkpoint (`snapshot_list`, `snapshot_rollback`)
   if your changes made things worse.
3. Try a different approach, or split the work into a child worktree
   (`wt_create`).
4. If you are blocked, ask a human with `request_approval` and explain what you
   tried.
