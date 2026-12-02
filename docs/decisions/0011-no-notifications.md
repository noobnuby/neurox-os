# 0011. No notification integrations

- Status: accepted (decided by the project owner)
- Date: 2026-12-02

## Decision

Notification integrations (spec §6 item 9, §13 `[notify]`, §14 "알림",
M7 "알림 연동") are **not implemented**. **스펙과 다름.**

Completion, failure, pending approvals, budget warnings and disk warnings
are checked over SSH (`neurox wt list`, `neurox approve list`,
`neurox sys events`), which spec §14 already names as the default.

## Consequences

- M7 has no notification work and no `[notify]` channels in `neurox.toml`.
- The events that would have been sent stay recorded where they are today
  (worktree events, `sys events`, the approval queue).
