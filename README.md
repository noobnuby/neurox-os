# Neurox OS

**English** | [한국어](README.ko.md)

A server OS for AI coding agents. You SSH in and hand out tasks; each agent
works in its own isolated **worktree** and uses the computer through
structured interfaces (APIs, CLIs, accessibility trees) instead of
screenshots.

> **Status: v0.1, in development.** Milestones M0–M7 are implemented and
> pass their NixOS VM acceptance tests. The installer ISO builds; installing
> it on real hardware has not been tried yet. Expect breaking changes.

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
| Worktrees | A git worktree on its own btrfs subvolume, in mount/pid/user/net namespaces, a cgroup with memory/CPU/task limits, Landlock and seccomp. Agents keep running across SSH disconnects and `agentd` restarts. Agents can split work into child worktrees (limited in depth and number). |
| Network | All traffic goes through a per-worktree proxy with `allow` / `ask` / `deny` rules per host. |
| Self-repair | System state (OOM kills, disk, PSI pressure, kernel errors, GPU) is injected when a command fails; automatic checkpoints, `verify` commands, retry limit, rollback. |
| Approvals and secrets | Approval queue and policies; secrets are encrypted, held by `agentd` and never reach the agent's environment or files. GitHub push/PR/merge after approval. |
| Dependencies | `project.toml` / `project.lock`, resolved through Nix, mounted read-only per worktree (e.g. Python 3.11 and 3.13 side by side). |
| MCP and skills | A built-in MCP server (`neurox mcp serve`) exposes system state, snapshots and child worktrees. An MCP gateway runs external MCP servers in their own sandbox with per-tool `allow`/`ask`/`deny`, injects their secrets and logs every call. Skills in system/user/project layers (Agent Skills format). |
| Structured UI | Per-worktree headless display; browser tools driven by accessibility snapshots over CDP; desktop apps over AT-SPI; `screen capture` and `screen view` (VNC over SSH) for humans. |
| Agents | Adapters for Claude Code and Codex CLI; plain `bash` for manual work. |
| Cost | Token usage and cost per worktree, budgets that stop an agent at 100%. |
| Install and updates | Installer ISO, cloud image configured by `neurox.toml` at first boot, A/B updates that fall back to the previous system by themselves when the new one fails to boot, `sys rollback`. |
| Operations | `sys gc` (also automatic above 85 % disk use), `sys backup`, a GPU queue for `gpu = true` worktrees. |
| Kernel hardening | Kernel module loading is locked after boot, and kernel lockdown runs in `integrity` mode. |

## Install

### From the ISO (USB or VM)

```sh
nix build .#iso          # result/iso/neurox-installer-*.iso, about 1.8 GB
```

The ISO boots with UEFI and with legacy BIOS, from a DVD drive, a VM or a
USB stick. Secure Boot must be off (signed boot comes after v0.1). Give the
machine at least 4 GB of memory and a 32 GB disk (the installer only warns
below 2 GB and 20 GB). Internet is optional: everything to install is on
the ISO.

#### What the installer asks

The boot menu starts **Install Neurox OS** after 5 seconds and the
installer opens on the screen. Every screen has a default, so Enter alone
goes through; the arrow keys change a choice.

1. Language: English or 한국어.
2. System check: boot mode, memory, disk and network. Shortfalls are only
   warnings.
3. Network: DHCP, with the address shown (static addresses come later; the
   installed system uses DHCP).
4. Remote install (optional): from another computer, log in with
   `ssh nixos@<address>` and the one-time password shown on the screen,
   then run `sudo neurox-installer` there. Use it to paste SSH keys and
   tokens where the console has no clipboard (the Proxmox console, a remote
   KVM). It exists only until the reboot.
5. Disk: model, size, existing partitions and systems. The whole disk is
   used: GPT with a boot partition and a btrfs partition holding `@root`,
   `@nix`, `@home` and `@var-lib-neurox`.
6. User name (default `neurox`). There is no password; you log in with an
   SSH key.
7. SSH keys, at least one: import them from a GitHub user (the
   fingerprints are shown to confirm) or paste a public key.
8. Default agent (Claude Code, Codex or a shell) and its credential, now or
   later. For a Claude subscription, run `claude setup-token` on a computer
   with a browser and paste the token.
9. Host name and time zone (default Asia/Seoul).
10. Summary. **Install** asks once more ("All data on /dev/sda will be
    erased") with Yes / No.
11. Progress. If a step fails, the screen says which one and offers to
    retry, show the log or save it to a USB stick.
12. Done. **Reboot now** boots the installed disk next and ejects the
    medium; you do not have to remove it by hand.

The other consoles of the installer: `Ctrl+Alt+F2` is a shell (user
`nixos`, `sudo` without a password), `Ctrl+Alt+F3` shows the installation
log, `Ctrl+Alt+F1` goes back to the installer. Korean needs a graphical
console; without one the installer runs in English. If the first console
stays black, add `neurox.basic_console` to the boot entry (`Tab` in the
BIOS menu, `e` in the UEFI menu), or press `Ctrl+Alt+F2` and run
`sudo neurox-installer`.

After the reboot the console of the installed system shows its address,
the command to connect (for example `ssh neurox@192.168.0.23`) and the SSH
host key fingerprints to compare at the first connection. Connect and
start with `neurox wt create`.

#### Proxmox VE

1. Upload the ISO: *your node → local → ISO Images → Upload*.
2. *Create VM*:
   - **OS**: the ISO; guest OS type *Linux*.
   - **System**: machine **q35**. BIOS **SeaBIOS** (the default) or
     **OVMF (UEFI)**; with OVMF, add the EFI disk and turn **Pre-Enroll
     keys** off (it turns Secure Boot on). SCSI controller **VirtIO SCSI
     single**. Tick **Qemu Agent**: Neurox runs the guest agent, so the VM's
     *Summary* shows its address and *Shutdown* works.
   - **Disks**: 32 GB or more, with **Discard** on (btrfs then returns
     freed space to thin storage).
   - **CPU**: type **host**, 2 cores or more.
   - **Memory**: 4096 MB or more.
   - **Network**: VirtIO on your bridge (`vmbr0`).
3. Start the VM and open its *Console*. The console cannot paste, so
   import the SSH keys from GitHub or turn on the remote install (screen 4)
   to paste keys and tokens from your computer.

#### VirtualBox

1. *New*: type *Linux*, version *Other Linux (64-bit)*, 4096 MB memory,
   2 CPUs or more, a 32 GB disk.
2. *Settings → System*: **Enable EFI** on or off; both work.
3. *Settings → Storage*: put the ISO in the optical drive.
4. *Settings → Network*: a **Bridged Adapter** puts the machine on your
   network. With NAT, add a port forwarding rule from host port 2222 to
   guest port 22 and connect with `ssh -p 2222 neurox@localhost`.

#### USB stick (a physical machine)

Write the ISO as a disk image, not as files:

- Windows: **Rufus**, and choose **DD Image mode** when it asks.
- Windows, macOS or Linux: **balenaEtcher**.
- Linux or macOS: `sudo dd if=neurox-installer-*.iso of=/dev/sdX bs=4M status=progress conv=fsync`
  (`/dev/sdX` is the whole stick, not a partition).

Boot it from the firmware's boot menu (often `F12`, `F11` or `Esc`) with
Secure Boot off.

#### Installing without questions

Autoinstall: put `autoinstall.toml` on a second USB stick (or any disk)
whose file system is labelled `NEUROXCFG`, and the ISO installs without
asking anything, then reboots. The file is a `neurox.toml` plus an
`[install]` table:

```toml
[install]
disk = "/dev/sda"               # or "auto": the only usable disk
finish = "reboot"               # "reboot" (default), "poweroff", "none"
credential_file = "claude.key"  # optional, a file next to it on the medium

[user]
name = "me"
ssh_keys = ["ssh-ed25519 AAAA... me@laptop"]
```

A NoCloud `cidata` volume works too when its `user-data` starts with the
line `#neurox-autoinstall` (details in
[ADR 0013](docs/decisions/0013-installer-ux.md)). In a shell of the
installer, the plain command does the same:

```sh
sudo neurox-install --config neurox.toml --disk /dev/sda --api-key-file key.txt --yes
```

### Cloud or VM image

```sh
nix build .#qcow2        # generic image; configured at first boot
```

At first boot the image reads `neurox.toml` from cloud-init user data: a
volume labelled `cidata` with a `user-data` file (the TOML itself, or
`#neurox-config` followed by it), or the metadata service at
`169.254.169.254`. To bake the configuration into the image instead:

```sh
neurox-image create --config neurox.toml --out neurox.qcow2
```

### `neurox.toml`

```toml
[user]
name = "me"
ssh_keys = ["ssh-ed25519 AAAA..."]
github = "my-github-id"          # also import https://github.com/<id>.keys

[agent]
default = "claude"               # or "codex", "shell"

[network]
allow = ["crates.io", "github.com"]

[resources]                      # limits per worktree
memory = "8G"
cpus = 4

[system]
hostname = "neurox"
timezone = "Asia/Seoul"
update_flake = "github:noobnuby/neurox-os"
```

API keys never go into `neurox.toml`: a file that looks like it holds a
secret is refused. Give the key to the installer, or run
`neurox agent login <agent>` after the first SSH login (you are reminded
once).

### Try it as a VM from the source

Requires Linux with Nix (flakes enabled); KVM is strongly recommended.
Add your SSH key to `nixos/hosts/neurox.nix` (`neurox.sshKeys = [ "ssh-ed25519 ..." ];`), then:

```sh
nix build .#vm
./result/bin/run-neurox-vm
ssh -p 2222 neurox@localhost
```

### As a NixOS module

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

## Quick tour

```sh
neurox agent login claude          # paste an API key (stored encrypted by agentd)
cd ~/myrepo
neurox wt create login-fix "Fix the login bug" --agent claude
neurox wt list
neurox wt attach login-fix         # detach with Ctrl-b d
neurox review diff login-fix
neurox approve list
neurox sys status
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
| `sys update [--status]`, `sys rollback` | A/B system updates and rollback |
| `sys gc`, `sys backup --to DIR` | Free disk space; back up settings, database, projects |
| `mcp serve`, `mcp log` | Built-in MCP server, MCP call log |
| `screen capture/view` | Look at a worktree's virtual display |
| `config get/set` | User settings |

## Updates

`neurox sys update` builds the new system (or takes `--system <path>`),
installs it as a boot entry that is tried **once**, and keeps the current
system as the default. After the reboot a health check (agentd and SSH up)
makes the new system the default. If it panics, hangs or fails the check,
the next boot is the previous system again. `neurox sys rollback` goes back
one generation by hand. Running worktrees are waited for, stopped
(`--stop`) or reported (`--refuse`).

## Architecture

```
you ── ssh ──> neurox (CLI) ──JSON-RPC over a Unix socket──> agentd (root daemon)
                                                               │
            ┌──────────────────────────────────────────────────┤
            ▼                                                  ▼
   worktree sandbox (per task)                      state: SQLite, snapshots,
   ├─ agent (Claude Code / Codex / bash)            secrets, approvals, Nix profiles,
   ├─ neurox mcp serve ── agent socket ──> agentd   updates, GPU queue
   ├─ network ── proxy ──> allow / ask / deny
   └─ Xvfb + Chromium (on demand)
```

| Path | Contents |
| --- | --- |
| `crates/agentd` | The daemon: worktrees, sandbox, proxy, approvals, secrets, snapshots, dependencies, MCP gateway, screen, updates, gc, backup, GPU queue |
| `crates/neurox` | The CLI and the built-in MCP server |
| `crates/neurox-core` | Types and API shared by the CLI and `agentd`; the `neurox.toml` model |
| `crates/adapters` | Per-agent configuration (Claude Code, Codex, shell) |
| `crates/provision` | `neurox-install`, `neurox-firstboot`, `neurox-image` |
| `crates/screen` | X screenshots |
| `nixos/` | NixOS modules (base system, agentd, updates, first boot, images, installer) |
| `skills/system/` | System skills given to every agent |
| `tests/vm/` | NixOS VM tests: one per milestone, three for M7 |

## Documentation

- [`docs/spec.md`](docs/spec.md) – the specification (Korean).
- [`docs/decisions/`](docs/decisions) – architecture decision records.
- [`CLAUDE.md`](CLAUDE.md) – working rules for contributors, human or AI.

## Development

The crates are Linux-only (PTY, namespaces, Landlock). The kernel is built
with lockdown enabled, so the first Nix build compiles it (no binary cache;
it needs several GB of disk).

```sh
nix develop
cargo fmt --all --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace

nix flake check -L                                         # package + every VM test
nix build -L .#checks.x86_64-linux.vm-m7-update --no-link  # a single VM test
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
- [x] M7 Installer, cloud-init, `neurox-image`, A/B updates, `sys gc/backup/update/rollback`, GPU queue, kernel lockdown
- [ ] Install on real hardware and test with real Claude Code / Codex sessions
- [ ] After v0.1: own lightweight package store, eBPF tracing, Secure Boot

## License

Dual-licensed under [MIT](LICENSE-MIT) or [Apache-2.0](LICENSE-APACHE), at
your option.
