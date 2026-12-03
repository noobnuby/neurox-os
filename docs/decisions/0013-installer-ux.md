# 0013. Installer that you can follow on screen

- Status: accepted as a plan (2026-12-03); not implemented yet.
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
