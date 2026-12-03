# 0013. Installer that you can follow on screen

- Status: accepted as a plan (2026-12-03). Steps A and C implemented; see
  "Decisions in implementation (engine)".
- Builds on ADR 0012 ("Installation"). Notifications stay out (ADR 0011).

## Why

The first real install (Proxmox VM, 2026-12-03) showed that the M7
installer works but is far from Ubuntu Server or Proxmox, where you follow
the screen and are done:

| Problem | Cause |
| --- | --- |
| `sudo neurox-install` had to be typed | no automatic start (fixed since: the console asks at once) |
| SSH keys could not be pasted | the Proxmox console (noVNC) has no usable paste; keys are required |
| "Type the disk name" failed | only `sda` was accepted, not `/dev/sda` or an empty line |
| Hundreds of SQUASHFS errors | the ISO was removed before the reboot; the live system runs from it |
| Shutdown did nothing | the broken live system no longer answered ACPI |
| The VM's IP was unknown | no guest agent, no console login, nothing on screen |
| The installed system did not boot | its initrd lacked VirtIO SCSI (no per-machine hardware configuration; fixed since: the all-hardware profile) |

Goal: boot the ISO, answer every screen with arrow keys and Enter (each
screen has a working default), and finish with an `ssh` command shown on
screen that works after the reboot. No typed commands, no removing the
medium by hand, no searching for the IP address.

## Decisions (project owner)

1. **SSH keys only.** No console or SSH password on the installed system.
   The installer does not finish without at least one key.
2. **Remote install during installation: yes.** The installer may offer an
   SSH session into the *installer* (not the installed system) with a
   one-time password shown on the console, so keys and tokens can be pasted
   from another computer. It exists only in the live environment and
   disappears at the reboot. A one-time password for the installed system
   ("register a key later") is **not** added, because of decision 1.
3. **Languages:** English and Korean.
4. **Secure Boot:** later (after v0.1); it needs signing-key management.

## Plan

### Boot

- The ISO boots with UEFI and with legacy BIOS (Proxmox' default SeaBIOS
  works out of the box).
- Boot menu branded Neurox; "Install Neurox OS" is the default entry.
- tty1 starts the installer (TUI) instead of a shell; `Alt+F2` is a rescue
  shell, `Alt+F3` the installation log.

### Screens

Rust with `ratatui`; every screen has a default, so Enter alone goes
through.

1. Language: English / 한국어.
2. System check: boot mode, memory (≥ 2 GB), disk (≥ 20 GB), network;
   shortfalls are warnings.
3. Network: DHCP by default with the address shown; static address as an
   option. Installing works without internet.
4. Remote install (optional): "Continue from another computer:
   `ssh install@192.168.x.x`, one-time password XXXX-XXXX" (decision 2).
5. Disk: model, size, existing partitions and detected operating systems;
   "use the whole disk" by default, with the resulting layout shown.
6. User: name (default `neurox`). No password (decision 1).
7. SSH keys, at least one:
   - import from a GitHub user, showing the fingerprints to confirm;
   - paste a public key (practical in the remote session).
8. Agent: default agent (Claude Code, Codex, shell) and its credential now
   or later. Input is hidden and its form checked (API key or subscription
   token); the screen explains `claude setup-token` for Claude
   subscriptions.
9. Host name and time zone (default Asia/Seoul).
10. Summary of every choice. "Install" opens a dialog "All data on
    /dev/sda will be erased" with Yes / No chosen by arrow keys; typing
    the disk name goes away.
11. Progress per step (partitions, file systems, copy, boot loader,
    settings). On failure: what failed, and retry / show log / save the log
    to a USB stick.
12. Done: "Reboot now" sets the next boot to the installed disk (UEFI
    `BootNext`, BIOS boot order), ejects the medium and reboots; the
    medium never has to be removed by hand.

### Installed system

- The console login screen shows the logo, the IP address, the
  `ssh neurox@<address>` command and the host key fingerprints.
- The QEMU guest agent runs when the machine is a VM (Proxmox then shows
  the address and its Shutdown button works).
- The initrd carries the storage drivers of common hardware and
  hypervisors (done).
- At the first SSH login a missing credential is pointed out (exists).

### Unattended install

- Keep `neurox-install --config neurox.toml --disk … --yes`.
- Add autoinstall: a `neurox.toml` on a second USB stick or a `cidata`
  volume makes the ISO install without questions, like Ubuntu's
  autoinstall.

### Structure

- An install engine (answers in, installed system out) separate from the
  front ends: the TUI, the remote session and autoinstall all use it.
- Screen text in English and Korean message files.

### Verification

- TUI screens: snapshot tests on ratatui's test backend.
- VM test `vm-install`: an empty disk and the ISO, autoinstall, reboot from
  the disk, SSH login with the key; UEFI and BIOS. This would have caught
  the missing VirtIO driver.
- VM test of the TUI path with key presses (Enter through the defaults).
- A manual install in Proxmox before release.

### Order

| Step | Content | Size |
| --- | --- | --- |
| A | Install engine, autoinstall, `vm-install` (UEFI and BIOS) | medium |
| B | TUI screens in two languages, summary, progress, errors | large |
| C | Remote install session, `BootNext`, eject | medium |
| D | Installed system: console screen with IP and fingerprints, guest agent, boot menu branding | small |
| E | README install guide (Proxmox, VirtualBox, USB) | small |

A, B and D can run in parallel.

## Security boundary changes (for review when implemented)

- The remote install session opens SSH with a password, but only in the
  live installer, only after the person at the console turns it on, with a
  random one-time password, until the reboot.
- The GitHub key import fetches over HTTPS and shows fingerprints before
  they are accepted.
- Credentials typed in the installer reach the installed system only as the
  root-only import file of ADR 0012.

## Decisions in implementation (engine)

Step A (engine, autoinstall, `vm-install`) and step C (remote session,
`BootNext`, eject), 2026-12-03. **보안 경계 변경**: the remote session
(sshd with a password on the live ISO) and the ISO's sshd defaults; see
"Remote session" below.

**Boot loader: two systems on the ISO, chosen by firmware.**
- UEFI machines get `nixosConfigurations.neurox` unchanged: systemd-boot,
  A/B updates with one-shot entries (ADR 0012), `vm-m7-update` untouched.
- Legacy BIOS machines get `nixosConfigurations.neurox-bios`
  (`nixos/hosts/neurox-bios.nix`): the same system with GRUB. The disk is
  known only at install time, so the configuration says
  `boot.loader.grub.devices = [ "nodev" ]` (NixOS writes `grub.cfg` on
  every switch and never runs `grub-install`) and the engine runs
  `grub-install --target=i386-pc --boot-directory=/mnt/boot <disk>` once,
  with the ISO's `grub2` (the same nixpkgs). `copyKernels` puts kernels on
  the vfat ESP, so GRUB never reads the zstd-compressed btrfs;
  `configurationLimit = 10` keeps the 512 MiB ESP from filling up.
- One closure for both (GRUB with `efiInstallAsRemovable`) was rejected:
  A/B updates are built on systemd-boot's `LoaderEntryOneShot`.
- **BIOS installs have no A/B updates.** `neurox sys update` refuses there
  (agentd finds no EFI variables; existing behaviour) and the boot check is
  off (`update.nix` is active only with systemd-boot). Earlier generations
  stay in GRUB's "All configurations" menu for a manual rollback. A GRUB
  `grub-reboot`/saved-default variant of the A/B flow is possible but
  touches agentd's update code and its tests; it is left for later.
- The ISO stores both closures. They differ only in the boot loader and
  the toplevel/etc derivations, so the ISO grows by a few MiB.
- `/etc/neurox/install-system` (UEFI) and `/etc/neurox/install-system-bios`
  on the ISO name them; the engine picks by `/sys/firmware/efi`. Each
  closure carries `/etc/neurox/boot-firmware` (`uefi` / `bios`), and
  `validate` refuses a closure built for the other firmware (a `--system`
  without that file is accepted as is).

**Layout.** GPT, in disk order: 1 `bios` (1 MiB, EF02: GRUB's core image),
2 `BOOT` (512 MiB ESP, vfat), 3 `neurox` (btrfs, subvolumes as before).
The BIOS boot partition exists in both modes so there is one layout; the
ESP moved from partition 1 to 2 (everything mounts by label). On BIOS the
protective MBR is also marked bootable (`parted disk_set pmbr_boot on`),
which some older BIOSes need. The qcow2 image (systemd-repart) keeps its
two-partition layout.

**Engine** (`crates/provision/src/install.rs`, `install/{layout,remote,cmd}.rs`):
- `validate`: SSH key present and well formed; `neurox.toml` round trip
  (`to_toml`, then `SystemConfig::parse`, so secret detection runs on what
  first boot will read); credential agent name and form (one line, no
  spaces); system closure (`init` present, firmware); disk: exists, a whole
  disk (for a partition: "give the whole disk"), writable, ≥ 20 GB (10⁹
  bytes, so a "20 GB" VM disk passes), nothing mounted or swap, no holders
  (RAID, LVM, dm-crypt), and no file system labelled `neurox` or `BOOT` on
  another disk (the installed system mounts by label). `validate_answers`
  is the part that needs no machine, for the TUI's own checks.
- `install` reports `Started`/`Fraction`/`Log`/`Finished` per step:
  Partition and FileSystems by command; Copy by the `copying path` lines of
  `nixos-install` against the closure size (`nix-store -qR`); BootLoader
  starts at `nixos-install`'s "installing the boot loader" line, plus
  `grub-install` on BIOS; Settings writes `/etc/neurox/neurox.toml` and the
  root-only credential import file after `nixos-install`. Every command
  line and output line becomes a `Log` line; no secret is ever an argument.
  A failure names the step and the last output lines; `/mnt` is always
  unmounted afterwards.
- `neurox-install` is a front end like the TUI: the same flags, the
  confirmation accepts `sda`, `/dev/sda` or `yes`, the interactive mode
  insists on a key and offers to reboot at the end.

**Autoinstall format.** A file system labelled `NEUROXCFG` with
`autoinstall.toml` at its root, or a NoCloud `cidata`/`CIDATA` volume whose
`user-data` starts with the line `#neurox-autoinstall` (other user data
there is left for the installed system's first boot). The file is a
`neurox.toml` plus an `[install]` table, parsed in `neurox-provision`
(`neurox-core` is unchanged):

```toml
#neurox-autoinstall
[install]
disk = "/dev/sda"               # or "auto": the only usable disk
finish = "reboot"               # "reboot" (default), "poweroff", "none"
credential_file = "claude.key"  # optional, relative, on the same medium
agent = "claude"                # whose credential (default: agent.default)

[user]
ssh_keys = ["ssh-ed25519 AAAA… me@laptop"]
```

- `[install]` refuses unknown keys and secret-looking values; the rest goes
  through `SystemConfig::parse` (secret detection; line numbers then count
  without the `[install]` table).
- `neurox-autoinstall.service` on the ISO runs `neurox-install
  --autoinstall` after udev settles and before `getty@tty1`, with its
  output on the console; without a medium it ends at once.
- **스펙 공백 (loop guard)**: after installing, the SHA-256 of the file is
  written to the new ESP (`neurox-autoinstall.sha256`). If the ISO boots
  again with the same file and the disk carries that marker, nothing is
  erased (a BIOS machine with the CD first in its boot order would
  otherwise install forever). Changing the file installs anew.

**Remote session (step C).**
- `enable_remote_session` makes a one-time password of 16 characters in
  four groups (`xxxx-xxxx-xxxx-xxxx`, Crockford base32 in lower case: no
  `i l o u`; 80 bits from `getrandom`), sets it for the live user `nixos`
  with `chpasswd` (on stdin, never logged), starts `sshd` and returns the
  global addresses from `ip -j addr` (IPv4 first). The login is
  `ssh nixos@<address>`, not `install@` as sketched above: `nixos` already
  has password-less sudo to run the installer. `live_host_key_fingerprints`
  gives the host keys to show next to it.
- ISO: `sshd` is enabled but no longer started at boot (the NixOS
  installer profile starts it); password login is allowed only there, with
  `PermitRootLogin no` and `AllowUsers nixos`. Until the session is turned
  on, `nixos` has an empty password, which sshd refuses.

**Reboot into the installed system.**
- UEFI: `nixos-install` already registered systemd-boot ("Linux Boot
  Manager") first in `BootOrder`; the engine also sets `BootNext` to the
  entry whose device path holds the installed ESP's PARTUUID
  (`efibootmgr -v`), so the disk boots next even if the firmware reorders
  its entries or the CD comes first. A missing entry is only a warning:
  bootctl also installs the removable path `\EFI\BOOT\BOOTX64.EFI`.
- BIOS: there is no such variable. The disk boots when it precedes the
  medium in the boot order (Proxmox' default: disk, then CD) or when the CD
  is gone.
- Eject: not before the reboot (the live system runs from the medium; that
  was the SQUASHFS flood). The engine writes the CD device to
  `/etc/neurox/eject-at-reboot`; a `systemd.shutdown` hook of the ISO
  ejects it as the last step of `systemd-shutdown`, with `--no-unmount`
  and the SCSI method (the mount still holds the door lock). USB sticks
  are not ejected. Then `systemctl reboot`.

**Interface changes** (to the engine interface of 01cc7b9): additions
only, including one new variant `InstallError::System(String)` for
failures outside a plan (remote session, reboot, reading the ISO's files;
an exhaustive `match` on `InstallError` must add it). Added: `Firmware`,
`default_system`, `closure_firmware`, `validate_answers`, `github_keys`,
`write_settings`, `live_addresses`, `live_host_key_fingerprints`,
`LIVE_USER`, `SYSTEM_FILE`, `BIOS_SYSTEM_FILE`, `TARGET`, the modules
`layout` and `remote`; in `disks`: the partition numbers,
`MIN_DISK_BYTES`, `parse_lsblk_all`, `check_install_disk`,
`install_candidates`, `is_on_disk`. `disks::confirms` also takes `yes`.

**`vm-install-uefi` / `vm-install-bios`** (`tests/vm/install.nix`): a QEMU
machine shaped like a default Proxmox VM (empty 25 GB disk on VirtIO SCSI,
the ISO on an IDE CD, boot order disk then CD; OVMF or SeaBIOS) plus a
`NEUROXCFG` medium with the snakeoil key. The ISO is the shipped one with
the serial console added. Phase 1 waits for the autoinstall to finish and
reboot (QEMU runs with `-no-reboot`) and checks the eject line; phase 2
boots the same disk with the CD still in and logs in as `alice` over SSH
(`neurox --version`, root on `/dev/sda3`, host name from the file, the
firmware marker, `virtio_scsi` loaded). The installed system is the
shipped closure without a test backdoor, so SSH goes from the test driver
through QEMU's user network (`hostfwd` on loopback) instead of from a
client node on the test VLAN, which has no DHCP server for it.
