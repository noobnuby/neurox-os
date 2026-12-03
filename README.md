# Neurox OS

**English** | [한국어](README.ko.md)

A server OS for AI coding agents. You SSH in and hand out tasks; each agent
works in its own isolated **worktree** and uses the computer through
structured interfaces (APIs, CLIs, accessibility trees) instead of
screenshots.

> **Status: v0.1, in development.** Milestones M0–M7 are implemented and
> pass their NixOS VM acceptance tests. The installer ISO (`nix build .#iso`)
> and cloud image (`nix build .#qcow2`) are defined in the flake but have
> not been built and tried yet. Expect breaking changes.

## Why

- **Operating systems are built for people.** Agents end up clicking pixels
  in screenshots, which is slow and error-prone. Neurox puts APIs, CLIs and
  accessibility trees first; pixels are the last resort.
- **Parallel agents collide.** On a normal machine they share ports,
  databases, package versions and memory. Neurox isolates code, network,
  dependencies, resources and the file system per worktree.
- **Running agents on your own machine is risky.** Inside a worktree an
  agent may do anything; anything that leaves it (push, PR, merge, new
  network hosts, new MCP servers) waits for a human's approval.

## Features

| Area | What you get |
| --- | --- |
| Worktrees | A git worktree on its own btrfs subvolume, in mount/pid/user/net namespaces, a cgroup with memory/CPU/task limits, Landlock and seccomp. Agents keep running across SSH disconnects and `agentd` restarts. |
| Network | All traffic goes through a per-worktree proxy with `allow` / `ask` / `deny` rules per host. |
| Self-repair | System state (OOM kills, disk, PSI pressure, kernel errors, GPU) is injected when a command fails; automatic checkpoints, `verify` commands, retry limit, rollback. |
| Approvals and secrets | Approval queue and policies; secrets are encrypted, held by `agentd` and never reach the agent's environment or files. GitHub push/PR/merge after approval. |
| Dependencies | `project.toml` / `project.lock`, resolved through Nix, mounted read-only per worktree (e.g. Python 3.11 and 3.13 side by side). |
| MCP and skills | A built-in MCP server (`neurox mcp serve`) exposes system state, snapshots and child worktrees. An MCP gateway runs external MCP servers in their own sandbox with per-tool `allow`/`ask`/`deny`, injects their secrets and logs every call. Skills come in system/user/project layers (Agent Skills format). |
| Structured UI | Per-worktree headless display; browser tools driven by accessibility snapshots over CDP; desktop apps over AT-SPI; `screen capture` and `screen view` (VNC over SSH) for humans. |
| Agents | Adapters for Claude Code and Codex CLI; plain `bash` for manual work. |
| Cost | Token usage and cost per worktree, budgets that stop an agent at 100%. |

## Quick start (VM)

Requires Linux with Nix (flakes enabled); KVM is strongly recommended.

1. Add your SSH public key to `nixos/hosts/neurox.nix`:

   ```nix
   neurox.sshKeys = [ "ssh-ed25519 AAAA... you@host" ];
   ```

2. Build and start the VM, then connect:

   ```sh
   nix build .#vm
   ./result/bin/run-neurox-vm
   ssh -p 2222 neurox@localhost
   ```

3. Inside the VM:

   ```sh
   neurox agent login claude          # paste an API key (stored encrypted by agentd)
   cd ~/myrepo
   neurox wt create login-fix "Fix the login bug" --agent claude
   neurox wt list
   neurox wt attach login-fix         # detach with Ctrl-b d
   neurox review diff login-fix
   neurox approve list
   ```

## Use as a NixOS module

```nix
{
  inputs.neurox.url = "github:noobnuby/neurox-os";

  outputs = { nixpkgs, neurox, ... }: {
    nixosConfigurations.myserver = nixpkgs.lib.nixosSystem {
      system = "x86_64-linux";
      modules = [
        neurox.nixosModules.default
        {
          neurox.user = "me";
          neurox.sshKeys = [ "ssh-ed25519 AAAA..." ];
          neurox.agents.codex.enable = false;
          # The root file system must be btrfs.
        }
      ];
    };
  };
}
```

## CLI overview

Every command supports `--json`. Exit codes: 0 success, 1 error, 2 bad
usage, 3 approval denied, 4 budget exceeded, 5 cannot reach `agentd`.

| Command | Purpose |
| --- | --- |
| `wt create/list/attach/send/logs/stop/resume/rm` | Worktrees and their agents |
| `review diff/comment/pr/merge` | Review changes, open and merge PRs (approval-gated) |
| `snap list/create/rollback` | Checkpoints |
| `approve list/show/yes/no/policy` | Approval queue and policies |
| `project init`, `project deps add/rm/lock` | `project.toml` and locked dependencies |
| `project network allow/ask/deny` | Network rules |
| `project mcp add/rm/list`, `project skill add/rm/list` | External MCP servers and skills |
| `agent login/logout/list`, `secret set/rm/list` | Agent credentials and secrets |
| `sys status/events/usage` | Resources, events, cost |
| `mcp serve`, `mcp log` | Built-in MCP server, MCP call log |
| `screen capture/view` | Look at a worktree's virtual display |
| `config get/set` | User settings |

## Architecture

```
you ── ssh ──> neurox (CLI) ──JSON-RPC over a Unix socket──> agentd (root daemon)
                                                               │
            ┌──────────────────────────────────────────────────┤
            ▼                                                  ▼
   worktree sandbox (per task)                      state: SQLite, snapshots,
   ├─ agent (Claude Code / Codex / bash)            secrets, approvals, Nix profiles
   ├─ neurox mcp serve ── agent socket ──> agentd
   ├─ network ── proxy ──> allow / ask / deny
   └─ Xvfb + Chromium (on demand)
```

- `crates/agentd` – the daemon: worktrees, sandbox, proxy, approvals,
  secrets, snapshots, dependencies, MCP gateway, screen.
- `crates/neurox` – the CLI and the built-in MCP server.
- `crates/neurox-core` – types and API shared by the CLI and `agentd`.
- `crates/adapters` – per-agent configuration (Claude Code, Codex, shell).
- `crates/screen` – X screenshots.
- `nixos/` – NixOS modules; `skills/system/` – system skills;
  `tests/vm/` – one NixOS VM test per milestone.

## Documentation

- [`docs/spec.md`](docs/spec.md) – the specification (Korean).
- [`docs/decisions/`](docs/decisions) – architecture decision records.
- [`CLAUDE.md`](CLAUDE.md) – working rules for contributors, human or AI.

## Development

The crates are Linux-only (PTY, namespaces, Landlock).

```sh
nix develop
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

nix flake check -L                                     # package + every VM test
nix build -L .#checks.x86_64-linux.vm-m6 --no-link     # a single VM test
```

Rules (see `CLAUDE.md`): tests with every feature, no `unwrap()` outside
tests, `unsafe` only isolated and justified, no secrets in logs, and changes
to the security boundary (proxy, approvals, secrets, Landlock/seccomp
policy) are called out for human review.

## Roadmap

- [x] M0 Repository and bootable image
- [x] M1 Worktrees and agent execution (isolation, proxy, Claude Code)
- [x] M2 Self-repair (state collection, checkpoints, verify, budgets)
- [x] M3 Approvals, GitHub, secrets
- [x] M4 Project dependencies (`project.toml`, Nix backend)
- [x] M5 MCP and skills, Codex adapter
- [x] M6 Structured UI (display, browser, AT-SPI, screen)
- [x] M7 Installer, cloud-init, `neurox-image`, A/B updates, `sys gc/backup/update/rollback`, GPU queue

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option.
