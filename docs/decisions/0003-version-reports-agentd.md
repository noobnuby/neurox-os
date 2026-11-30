# 0003. `neurox --version` also reports the running agentd

- Status: accepted (M0)
- Date: 2026-11-30

## Context

M0 acceptance requires that agentd is running and `neurox --version` works.
The spec lists no command that checks the CLI-to-agentd connection.

## Decision

`neurox --version` prints the CLI version and asks agentd for
`agentd.version` (2 s timeout). With `--json`:

```json
{"neurox":{"version":"0.1.0","api_version":1},"agentd":{"version":"0.1.0","api_version":1}}
```

If agentd is unreachable, `agentd` is `null`, `agentd_error` explains why, and
the exit code is still 0: `--version` describes the binary, and a missing
daemon is reported rather than treated as a failure. Commands that need
agentd exit with code 5 instead.

## Consequences

- One command shows client/daemon version skew, which matters once the API
  version starts changing.
