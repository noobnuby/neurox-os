# 0012. M7 operations and deployment

- Status: proposed (M7). Items marked **스펙과 다름** or **스펙 공백** need human review.
- Date: 2026-12-02
- Not in M7: notification integrations (ADR 0011).

## `neurox.toml`

- Sections `[user]` (`name`, `ssh_keys`, `github` — import keys from
  `https://github.com/<id>.keys` at install time), `[agent]` (`default`),
  `[network]` (`allow`, `default`), `[resources]` (`memory`, `cpus`),
  `[system]` (`hostname`, `timezone`, `update_flake`). `[notify]` is
  rejected with a pointer to ADR 0011.
- Parsed and validated in `neurox-core` (shared by the installer, the image
  builder and first boot). **Anything that looks like a secret** (keys named
  `*key*`, `*token*`, `*secret*`, `*password*`, values starting with `sk-`,
  `ghp_`, `github_pat_`, `xox`, PEM blocks) stops the tool with a warning
  (spec §13).
- API keys come from: the installer prompt, or the first SSH login
  (`neurox agent login`, unchanged). The installer leaves them in a
  root-only import file that agentd encrypts into its secret store on first
  start and deletes.

## Installation (spec §13)

- **ISO** (`nix build .#iso`): NixOS minimal ISO plus `neurox-install`, a
  text installer (plain prompts, no TUI library): disk → GPT with `BOOT`
  (ESP, 512 MiB, vfat) and `neurox` (btrfs: `@root`, `@nix`, `@home`,
  `@var-lib-neurox`), network (DHCP default), SSH keys (paste or GitHub id),
  default agent, API key, then `nixos-install` from the ISO's store (offline)
  with a generated `/etc/nixos/neurox.toml` that the system configuration
  reads. Unattended mode: `neurox-install --config neurox.toml --disk /dev/X`.
- **Cloud / VM** (`nix build .#qcow2`): a generic image whose first boot reads
  `neurox.toml` from cloud-init user data (NoCloud: a volume labelled
  `cidata` with `user-data`; the EC2-style metadata endpoint
  `169.254.169.254/latest/user-data` when no volume is found). **스펙 공백**:
  Neurox reads user data itself (`neurox-firstboot`, Rust) instead of running
  the Python cloud-init, because only `neurox.toml` is needed; user data must
  be the TOML itself or a `#neurox-config` header followed by it.
- **`neurox-image create --config neurox.toml --out neurox.qcow2`**: builds a
  qcow2 with the configuration baked in (no first-boot step), using nixpkgs'
  `make-disk-image`. Needs Nix on the build machine.
- First boot applies: user name and SSH keys (`users.mutableUsers`
  accounts are created at runtime), hostname, timezone, agent default and
  network rules (agentd settings), then marks itself done
  (`/var/lib/neurox/firstboot.done`). Missing items are asked at the first
  SSH login only (spec §13).

## Updates and rollback (spec §14)

- A/B with NixOS generations and systemd-boot, without patching the boot
  loader: `neurox sys update` builds the new system (from `update_flake`, or
  `--system <store path>` for offline use), installs it as a boot entry
  **without making it the default**, takes a read-only snapshot of `@root`,
  and sets it as a **one-shot** boot (`bootctl set-oneshot`). After the
  reboot, a health check (`neurox-boot-check.service`: agentd up and
  answering, SSH listening, within 5 minutes) makes it the default
  (`bootctl set-default`). If the new system panics (`panic=10`), hangs
  (systemd `JobTimeoutAction=reboot-force` on the default target, a
  hardware watchdog where present) or fails the check (it reboots), the
  next boot is the old default again: automatic fallback. agentd records
  the outcome; `sys update` shows it.
- Running worktrees: `sys update` waits for them by default, or stops them
  (`--stop`, they resume after the reboot when `wt.auto_resume` is on), or
  asks interactively. **스펙 공백**: waiting has no timeout unless
  `--timeout`.
- `neurox sys rollback`: makes the previous generation the default and
  reboots (confirmation, `--yes`). The `@root` snapshots are kept (last 3)
  for manual recovery; restoring one is not automated.

## Disk and backups

- `neurox sys gc`: snapshots older than `snap.retention_days` (default 14,
  never the newest per worktree), files of removed worktrees, dependency
  profiles no project references, then `nix-collect-garbage` for store paths
  without roots. `--dry-run` lists. Runs automatically when the root file
  system is over 85 % (checked every 10 minutes), recorded as an event
  (no notification, ADR 0011).
- `neurox sys backup --to <dir>`: `neurox.toml`, a consistent copy of the
  SQLite database, every known `project.toml`/`project.lock`, and with
  `--snapshots` a `btrfs send` stream per snapshot. Secrets are **not**
  exported unless `--include-secrets` (then the encrypted store; the master
  key is never written). **스펙 공백**: remote targets (S3, rsync) are out of
  v0.1; a mounted disk or network share works through `--to`.
- Automatic branch push after a worktree finishes is an option
  (`wt.auto_push`, default off) that goes through the normal approval policy.

## GPU queue (spec §14)

- `[resources] gpu = true` worktrees get one GPU each, in creation order.
  agentd keeps the inventory (`nvidia-smi`), passes the assigned device
  nodes (`/dev/nvidia<N>`, plus `nvidiactl`, `nvidia-uvm`) into the sandbox
  and sets `CUDA_VISIBLE_DEVICES`. Without a free GPU the worktree waits in
  a new status **`queued`** and starts when one is released. The shared
  model server (vLLM / llama.cpp) is left to the NixOS configuration
  (**스펙 공백**: no agentd integration in v0.1).
- For tests, `gpu.fake_devices = N` makes agentd believe N GPUs exist.

## Kernel lockdown, part B (ADR 0005)

- Custom kernel config: `SECURITY_LOCKDOWN_LSM = y`, default `none`, and a
  service that writes `integrity` to `/sys/kernel/security/lockdown` after
  boot, next to the module lock (part A). Behind `neurox.kernel.lockdown`
  (default on). Builds the kernel once per kernel version (no binary
  cache).

## API (v8)

- `sys.update`, `sys.update_status`, `sys.rollback`, `sys.gc`,
  `sys.backup`; `WtStatus::Queued`; `GpuInfo` in `sys.status`.
