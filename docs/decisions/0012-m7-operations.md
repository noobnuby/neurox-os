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

## Decisions in implementation (part C)

**Disk (`sys gc`, `agentd/src/gc.rs`)**

- `snap.retention_days` (default 14, 0–3650). `0` means every snapshot is
  past retention, so only the newest of each existing worktree stays (the
  newest by name and the newest with a database row are both kept).
- **스펙 공백**: snapshots of *removed* worktrees (`removed-<ts>` and the
  ones left without rows) have no "newest" protection: they are the safety
  net for `retention_days` after `wt rm`, then they and their directory go.
- Leftovers of removed worktrees: entries named after a worktree id with no
  database record in `worktrees/`, `state/`, the proxy and agent socket
  directories and `profiles/worktrees/`. Only names that parse as a worktree
  id (or snapshot id, profile hash) are considered; anything else is never
  touched. Symlinks are unlinked, never followed. Subvolumes (inode 256) are
  removed with `btrfs subvolume delete`.
- Profiles: kept when a project generation (`gen-*`) or an existing
  worktree's link points at them; old generations are **not** pruned
  (rollback keeps working; **스펙 공백**: a generation limit may follow).
  GC roots `<hash>-<n>` of removed profiles go; `mcp-*` roots stay.
  Unfinished `.tmp-*` builds go after an hour.
- `nix-collect-garbage` without `-d` (old system generations stay for
  `sys rollback`); freed bytes parsed from its summary line. `--dry-run`
  does not run Nix (`store_bytes_freed` is 0). The file part runs under the
  lifecycle lock (no worktree is created/started/removed meanwhile); the
  store collection after it.
- Automatic: `/` above 85 % (checked a minute after start, then every 10
  minutes) runs gc and records a `disk` warning event with the bytes freed
  (no notification, ADR 0011).

**Backups (`sys backup`, `agentd/src/backup.rs`)**

- Layout: `config/neurox.toml` (first of `/etc/neurox/neurox.toml`,
  `/etc/nixos/neurox.toml`), `config/agentd.toml` (the file agentd read),
  `agentd.db` (SQLite online backup API), `projects/<project-id>/project.{toml,lock}`,
  `snapshots/<wt>/<snap>.btrfs` (+ `.index`), `secrets/{agents,named}/*.enc`,
  `MANIFEST.json` (path, size, SHA-256 of every other file; projects;
  warnings). `BackupReport` gained `warnings` (additive).
- Known projects = repositories of existing worktrees and of project network
  rules; repositories of worktrees already removed are not known.
- Ownership (decided): built by root in a fresh 0700 root-owned directory
  (nothing can be planted meanwhile), then handed to the human user
  (directories 0700, files 0600, `lchown`) because the human asked for it
  and must be able to move it. `--to` must be absolute; created (0700,
  human) if missing; an existing `neurox-backup-<ts>` is never reused.
  Project files are opened with `O_NOFOLLOW` (a symlinked `project.toml`
  becomes a warning). A failed backup removes its directory.
- `--snapshots`: only read-only subvolumes (`btrfs property get ro`); off
  btrfs a warning instead. `--include-secrets`: only `*.enc` files, never
  `master.key`, so the copied secrets are usable only with this machine's
  key (a warning says so).
- `wt.auto_push` (default false): when a worktree ends `done`, agentd asks
  for a `git_push` through the same gate as an agent's push
  (`requested_by = "agentd"`), waiting up to 24 h; the outcome is a
  worktree event.

**GPU queue (`agentd/src/gpu.rs`)**

- Tables `gpu_assignments` and `gpu_queue` in `agentd.db` (survive
  restarts). Inventory: `nvidia-smi --query-gpu=index,name`, read once;
  `gpu.fake_devices` (agentd.toml; NixOS `services.agentd.gpu.fakeDevices`)
  for tests. A GPU worktree on a machine without any GPU fails instead of
  waiting forever.
- Admission at create and resume: the lowest free GPU unless others are
  already queued (first come, first served), otherwise `queued`. Added
  transitions `paused | failed | budget_exceeded -> queued` (a resumed GPU
  worktree waits like a new one). `wt stop` of a queued worktree makes it
  `paused` and leaves the queue; `wt resume` of a queued one is refused.
- A background task (woken on every release, otherwise every 30 s) releases
  GPUs of worktrees that are not creating/running/waiting_approval, drops
  queue entries no longer `queued`, and starts queued worktrees in order.
- `sys status`: `GpuStatus.index` and `GpuStatus.worktree` (additive; this
  is the "GpuInfo" above).
- **보안 경계 변경**: a GPU worktree's sandbox gets `--dev-bind-try` of
  `/dev/nvidia<N>` (its GPU only) and the shared `/dev/nvidiactl`,
  `/dev/nvidia-uvm`, `/dev/nvidia-uvm-tools`, plus `--ro-bind-try
  /run/opengl-driver` (libcuda), also added to the Landlock read-only list.
  Env `CUDA_VISIBLE_DEVICES=<N>`, `CUDA_DEVICE_ORDER=PCI_BUS_ID`. Landlock
  and seccomp are otherwise unchanged: `/dev` was already writable inside
  (bwrap's private `/dev` holds only what is bound into it) and seccomp is a
  deny list that does not include `ioctl`/`mmap`. The control nodes are
  shared by all GPU worktrees, as CUDA requires; separation between GPUs
  relies on the per-GPU node.

**Kernel lockdown, part B (`nixos/modules/base.nix`)**

- `neurox.kernel.lockdown` (default true, on in tests): kernel patch
  `neurox-lockdown` with `SECURITY_LOCKDOWN_LSM = mkForce yes` (nixpkgs sets
  `no`), `SECURITY_LOCKDOWN_LSM_EARLY = no`, `LOCK_DOWN_KERNEL_FORCE_NONE =
  yes`; `lockdown` first in `security.lsm`; `neurox-kernel-lockdown.service`
  writes `integrity` after `disable-kernel-module-loading.service` and fails
  visibly on a kernel without the LSM. Checked by the M0 VM test. Every
  image builds its own kernel (evaluated only; not built here).
## Decisions in implementation (part A: updates and rollback)

- **Mechanism**: `nix build <flake>#nixosConfigurations."<host>".config.system.build.toplevel`
  (or `--system <store path>`; the CLI resolves `./result`) → read-only
  btrfs snapshot of `/` into `/.snapshots/system-<gen>-<ts>` (newest 3
  kept; skipped with a warning where `/` is not btrfs) →
  `nix-env -p /nix/var/nix/profiles/system --set` →
  `switch-to-configuration boot` → `bootctl set-default <running entry>`
  (the EFI variable overrides the `loader.conf` default that
  `switch-to-configuration` just changed) →
  `/var/lib/neurox/update/pending.json` → `bootctl set-oneshot <new entry>`.
  If activation fails, the profile and the default are put back.
- **Boot check** is `agentd boot-check` (Rust, unit-tested) run by
  `neurox-boot-check.service`, which starts only when `pending.json`
  exists (`ConditionPathExists`). It removes the file first, then acts
  only if the booted entry (`LoaderEntrySelected`) is the pending one, so
  a normal boot, a boot picked from the menu or a fallback boot never
  reboots and never changes the default. It reports to agentd through
  `update/last-check.json`; agentd reconciles its record at start (and
  keeps checking for 15 minutes) and on every `sys update --status`. No
  new API method was needed. **스펙 공백**: the unit has no
  `FailureAction=reboot` (a broken check binary could loop); if the check
  cannot run at all, the new system stays up without being the default,
  so the next reboot is the old one.
- **Fallback detection**: after a reboot, running generation = target →
  `trying`, then `succeeded` when the check passed; ≠ target →
  `rolled_back` with the check's message, or "did not finish booting" when
  there is none (panic, hang, power loss). The profile is then pointed
  back at the running generation (`nix-env --switch-generation`); the
  failed generation stays listed.
- **Fallbacks on every boot** (only with systemd-boot): `panic=10`, and
  `JobTimeoutSec=10min` + `JobTimeoutAction=reboot-force` on
  `multi-user.target` (`neurox.update.hangTimeout`). A machine whose
  normal boot takes longer would reboot in a loop; the value is an option.
  No hardware watchdog integration yet.
- **Side effect**: once `sys update` or `sys rollback` set
  `LoaderEntryDefault`, a manual `nixos-rebuild boot/switch` no longer
  changes the boot default (the EFI variable wins over `loader.conf`)
  until the next `sys update`; `bootctl set-default ""` clears it.
- **Running worktrees**: `--wait` (default without a terminal) polls every
  5 s; `--timeout` ends it as `failed`. `--stop` stops them and records
  them in the update; they resume after the reboot when `wt.auto_resume`
  is on, or at once if the update fails before the reboot. `--refuse`
  fails with `INVALID_STATE` and `data.running`; on a terminal the CLI
  sends `refuse`, then asks stop / wait / cancel.
- **Up to date**: a system equal to the running one ends as `idle`
  ("already up to date"), not as an error.
- **`sys rollback`** goes to the newest generation older than the running
  one: `set-default`, clear a pending one-shot, `nix-env
  --switch-generation`; a `ready_to_reboot` update becomes `failed`
  ("cancelled").
- **Configuration**: `neurox.update.{flake,host,keepSnapshots,bootCheck.timeout,bootCheck.units,hangTimeout,panicTimeout}`
  (NixOS) → `[update]` in agentd.toml. Part B maps `[system] update_flake`
  of `neurox.toml` onto `neurox.update.flake`.
- **VM test** (`vm-m7-update`) has an ext4 root: `useBootLoader` disks come
  from `make-disk-image`, which only makes ext4, so the snapshot step is
  covered by unit tests only.
## Decisions in implementation (part B)

- **One apply path.** Neither the installer nor `neurox-image` feeds
  `neurox.toml` into Nix evaluation (pure evaluation cannot read a runtime
  file). The installer writes it to `/etc/neurox/neurox.toml` on the target;
  `neurox-image create` bakes it into the image at the same path; first boot
  applies it in both cases, and for cloud-init sources it also saves the
  applied file there. **Differs from above**: the installed configuration does
  not "read" `/etc/nixos/neurox.toml`, and baked images do have a first-boot
  step.
- **Binaries.** `neurox-firstboot`, `neurox-install` and `neurox-image` live
  in a new crate `crates/provision` (shared code: user-data parsing, metadata
  client, authorized_keys merging, disk listing). First boot is not an
  `agentd` subcommand: it runs as its own unit, creates users and talks to
  agentd as a client, which keeps the root daemon's surface unchanged.
- **Sources** (first match): `/boot/neurox.toml`, `/etc/neurox/neurox.toml`,
  a file system labelled `cidata`/`CIDATA` (`user-data`), then
  `http://169.254.169.254/latest/user-data` (IMDSv2 token first, then v1;
  2 s timeouts, 3 tries; plain HTTP in std). `#cloud-config` and other
  cloud-init formats are logged and ignored. No source: nothing is applied
  and first boot tries again at the next boot.
- **agentd settings** go into `/var/lib/neurox/agentd.local.toml` (type
  `AgentdLocalConfig` in neurox-core), which agentd layers over
  `/etc/neurox/agentd.toml` (`--local-config`): `user` and `network.default`
  replace, `[network] allow` **adds** to the system allow list,
  `[resources] memory` is the per-worktree `MemoryMax`, `cpus = N` becomes
  `cpu_quota = "N00%"` per worktree (**스펙 공백**: `[resources]` is read as
  per-worktree limits, not the VM size). First boot restarts agentd only when
  the file changed, then sets `agent.default` through `config.set`.
- **User.** The `[user] name` account (default `neurox.user`) is created at
  runtime with `useradd` (groups: the agentd group and `wheel`; password `*`:
  no password login, but not "locked" for sshd). `users.mutableUsers` must
  stay true (asserted). Keys are merged into `~/.ssh/authorized_keys`
  (idempotent); GitHub keys are fetched with curl over HTTPS at install time
  and again at first boot. Key options (`from=…`) in `ssh_keys` are refused.
- **Host name.** With first boot on, `networking.hostName` is forced to `""`
  so `hostnamectl` can write `/etc/hostname`; the default is `neurox`.
- **Secret detection** checks key names everywhere except the schema key
  `user.ssh_keys`, and values anywhere (`sk-`, `ghp_`, `github_pat_`, `xox`
  prefixes; `-----BEGIN` anywhere). Security-key SSH public keys
  (`sk-ssh-ed25519@openssh.com …`) in `ssh_keys` are exempt. Errors name the
  key and line, never the value; syntax errors show only the parser message,
  not the source line.
- **Credential import.** agentd imports `/var/lib/neurox/import/<agent>.key`
  on start only if it is a regular file owned by agentd's user, with no group
  or other permissions, for an agent that needs a login; otherwise the file
  stays and a warning is logged. An already stored credential wins; the file
  is overwritten and removed either way.
- **Login hint.** The first interactive SSH shell of an agentd-group user
  prints `neurox agent login <agent>` once if the default agent has no
  credential (marker `~/.cache/neurox/login-hint`).
- **qcow2** is built with systemd-repart (`nixos/modules/image.nix`): nixpkgs
  `make-disk-image` only formats ext4 partitions; repart creates the btrfs
  subvolumes directly. Same layout as the installer. The store is registered
  and the system profile created at first boot; partition and file system
  grow at boot; the ESP has a Type #1 entry that the first
  `switch-to-configuration boot` replaces. EFI variables are not touched.
- **ISO**: UEFI only (systemd-boot). Partitioning uses `sgdisk`; interactive
  installs require typing the disk name.
