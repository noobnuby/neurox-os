# 0004. M1 worktree runtime: shim, sandbox and process model

- Status: accepted (M1). Items marked **스펙과 다름** need human review.
- Date: 2026-11-30

## Process model

```
agentd (systemd service, root)
 └─ systemd-run --scope --unit neurox-wt-<id>.scope     (cgroup: MemoryMax, TasksMax, CPUQuota)
     └─ agentd shim            root; owns the PTY master, transcript, attach socket
         └─ setsid -c bwrap …  human uid, no supplementary groups; PTY slave is the ctty
             └─ agentd sandbox-init   proxy forwarder 127.0.0.1:3128 → unix socket
                 └─ agentd sandbox-exec   applies Landlock + seccomp, then exec
                     └─ agent (claude, bash, …)
```

- The **shim** owns the PTY, like a tmux server. agentd talks to it over
  `/run/agentd/wt/<id>.sock`, so restarting agentd closes no PTY and kills no
  agent. On restart agentd reconnects to every live shim.
- Each worktree runs in a **transient scope** (`systemd-run --scope`), as the
  spec says, outside agentd's cgroup.
- When the agent exits, the shim writes `exit.json` to the worktree's state
  directory, so agentd learns the result even if it was down at the time.
- `wt stop` stops the scope and `wt resume` starts a new one with the
  adapter's resume command (Claude Code: `--continue`). Reboot recovery uses
  the same path: worktrees that were running on an old boot id become `paused`.

## Isolation

- Namespaces, bind mounts and `PR_SET_NO_NEW_PRIVS` come from **bubblewrap**
  (`bwrap`), which is widely audited. Our code adds Landlock and seccomp
  (`sandbox-exec`) and the proxy forwarder (`sandbox-init`). **스펙과 다름
  (경미)**: the spec lists the kernel features, not a tool; bwrap is an
  existing user-space wrapper over the same features.
- user namespace: inside the sandbox the agent is uid 0; outside it is the
  **human user's uid, without the `neurox` group**. **스펙과 다름 (ADR 0002
  수정)**: a separate agent uid cannot write the shared git directory of a
  `git worktree`. The agent still cannot reach agentd (socket not mounted,
  group dropped) or any file outside the sandbox (mount namespace +
  Landlock).
- Mounted read-write: the worktree subvolume, the repository's common `.git`
  directory, `/tmp` (tmpfs), `/dev`. Read-only: `/nix`, `/etc`,
  `/run/current-system`, `/bin`, `/usr`. `.git/config`, `.git/hooks` and
  `.git/modules` are re-mounted read-only, because writing them would run
  code outside the sandbox on the human's next git command.
- Landlock (ABI v3, enforced or the agent does not start) allows writes only
  under the read-write paths above. seccomp returns `EPERM` for `mount`,
  `umount2`, `pivot_root`, `kexec_*`, module loading, `bpf`,
  `perf_event_open`, `ptrace`, keyring calls, `swapon/off`, `reboot`.
- Known limitation: the agent can rewrite other branches' refs in the shared
  `.git`. Snapshots (M2) and review (M2/M3) cover this.

## Network

- **스펙과 다름**: no veth. The net namespace has only loopback, so there is
  no route out at all. `sandbox-init` listens on `127.0.0.1:3128` inside the
  namespace and forwards each connection to a per-worktree Unix socket of
  agentd's proxy (`/run/neurox-proxy/<id>/proxy.sock`, bind-mounted as a
  directory so it survives agentd restarts). `HTTP(S)_PROXY` points to it.
- Reason: with no interface there is nothing to misconfigure (routes,
  nftables), DNS cannot leave the namespace (the proxy resolves names), and
  the proxy knows which worktree a connection belongs to without IP mapping.
- The proxy accepts `CONNECT host:port` and absolute-form HTTP requests,
  checks the host name against the allow list (exact names and `*.suffix`),
  refuses addresses that resolve to loopback, link-local (cloud metadata),
  unspecified or multicast, and records every request in `net_log`.
- M1 uses a fixed allow list from `/etc/neurox/agentd.toml`
  (`services.agentd.network.allow`). The `ask` flow is M3.

## Git and naming

- Worktree id = name with `/` replaced by `_` (`_` is not allowed in names),
  used for paths, unit names and branches.
- **스펙과 다름**: the branch is `neurox/<id>`, not `neurox/<name>`, because
  git cannot have both `neurox/login-fix` and `neurox/login-fix/tests`.
  Top-level worktrees are unaffected.
- git runs as the human user, so files in the worktree belong to them.
- `wt rm` takes a read-only btrfs snapshot under
  `/var/lib/neurox/snapshots/<id>/` first and keeps the branch; snapshot
  expiry is `sys gc` (M7).

## Agent credentials

- `agent login claude` stores an API key (`ANTHROPIC_API_KEY`) or a
  long-lived OAuth token from `claude setup-token` (`CLAUDE_CODE_OAUTH_TOKEN`)
  in `/var/lib/neurox/secrets/agents/`, root-only `0600`. Encryption at rest
  is part of the secret store in M3.
- Documented adapter exception (spec §11): the TLS connection is not
  terminated in v0.1, so the proxy cannot add the auth header. The credential
  is passed to the agent process as an environment variable, and only to it.

## Adapters

- `claude` (Claude Code) is the M1 adapter. `shell` runs an interactive bash;
  it is used by the VM tests and for manual work in a worktree.
