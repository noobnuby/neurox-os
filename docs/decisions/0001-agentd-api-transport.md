# 0001. agentd API: JSON-RPC 2.0, newline-delimited, over a Unix socket

- Status: accepted (M0). Open for review: spec §4 left "JSON-RPC (또는 gRPC)" undecided.
- Date: 2026-11-30

## Context

The CLI, the built-in MCP server (M5) and notification integrations all call
the same agentd API (spec §4, §6). The spec allows JSON-RPC or gRPC.

## Decision

- JSON-RPC 2.0 over the Unix socket `/run/agentd/agentd.sock`.
- One message per line (newline-delimited JSON). Compact `serde_json` output
  never contains a raw newline, so no extra framing is needed.
- A frame is at most 1 MiB. A larger frame gets an error and the connection
  is closed, because agentd is a security boundary.
- Requests must carry an `id`; notifications are not part of API v1.
- Methods are named `<namespace>.<verb>` and defined once in `neurox-core`
  as types implementing `api::Method`, which binds the name to its params and
  result types for both client and server.
- `neurox_core::API_VERSION` is bumped on incompatible changes, and
  `agentd.version` reports it.

## Reasons

- MCP is itself JSON-RPC 2.0, so the MCP server (M5) can map tools onto the
  API with little translation.
- Debuggable with `socat` and `jq`; no code generation or protobuf toolchain
  in the Nix build.
- gRPC's main benefits (streaming, cross-language codegen) are not needed for
  a local socket between Rust programs. Streaming (`wt logs --follow`) can be
  added as server-sent notifications on the same connection.

## Consequences

- Revisit if a non-Rust client needs a strict schema; a JSON Schema can be
  generated from the `neurox-core` types.
