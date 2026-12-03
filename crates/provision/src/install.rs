//! The install engine (docs/decisions/0013 "Structure"): one plan in, an
//! installed system out. Every front end uses it: the TUI
//! (`neurox-installer`), the remote install session, the plain
//! `neurox-install` command and autoinstall.
//!
//! Layout (ADR 0012, ADR 0013): GPT with a BIOS boot partition, `BOOT`
//! (ESP) and `neurox` (btrfs with subvolumes). The system closure comes
//! from the ISO's store (offline `nixos-install`). UEFI machines get the
//! systemd-boot system (A/B updates); legacy BIOS machines get the GRUB
//! variant of the same system, with GRUB written to the disk here.

mod cmd;
pub mod layout;
pub mod remote;

use std::io::Write;
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};

use neurox_core::system_config::{self as sc, SystemConfig};

use crate::disks;
use cmd::Cmd;

/// Everything needed to install, as answered on the screens or read from
/// an autoinstall `neurox.toml`.
#[derive(Debug, Clone)]
pub struct InstallPlan {
    /// Whole disk to erase, e.g. `/dev/sda`.
    pub disk: String,
    /// What first boot applies on the installed system (user, SSH keys,
    /// agent, network, host name, time zone, …). Must hold at least one SSH
    /// key (ADR 0013 decision 1).
    pub config: SystemConfig,
    /// Credential for `config.agent.default`, imported by agentd at first
    /// start (root-only import file, ADR 0012); never written anywhere else.
    pub credential: Option<Credential>,
    /// System closure to install (default: the one shipped on the ISO,
    /// see [`default_system`]).
    pub system: PathBuf,
}

/// An agent credential; its value never appears in `Debug` output or logs.
#[derive(Clone)]
pub struct Credential {
    pub agent: String,
    value: String,
}

impl Credential {
    pub fn new(agent: impl Into<String>, value: impl Into<String>) -> Self {
        Self {
            agent: agent.into(),
            value: value.into(),
        }
    }

    pub fn expose(&self) -> &str {
        &self.value
    }
}

impl std::fmt::Debug for Credential {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("Credential")
            .field("agent", &self.agent)
            .field("value", &"***")
            .finish()
    }
}

/// Steps shown with a progress bar, in order.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Step {
    Partition,
    FileSystems,
    Copy,
    BootLoader,
    Settings,
}

impl Step {
    pub const ALL: [Step; 5] = [
        Step::Partition,
        Step::FileSystems,
        Step::Copy,
        Step::BootLoader,
        Step::Settings,
    ];
}

/// What the engine reports while it works.
#[derive(Debug, Clone, PartialEq)]
pub enum Progress {
    Started(Step),
    /// Fraction of the current step done, 0.0..=1.0, when known.
    Fraction(f32),
    /// One line for the log view (`Alt+F3`).
    Log(String),
    Finished(Step),
}

/// Receives progress; the TUI draws it, the plain command prints it.
pub trait Reporter {
    fn report(&mut self, progress: Progress);
}

#[derive(Debug, thiserror::Error)]
pub enum InstallError {
    #[error("{step:?}: {message}")]
    Step { step: Step, message: String },
    #[error("the plan is not valid: {0}")]
    Invalid(String),
    /// Something outside a plan failed: the remote session, the reboot,
    /// reading the ISO's files.
    #[error("{0}")]
    System(String),
}

/// How the machine was booted; it decides the boot loader of the installed
/// system.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Firmware {
    /// UEFI: systemd-boot, A/B updates (ADR 0012).
    Uefi,
    /// Legacy BIOS (e.g. Proxmox' default SeaBIOS): GRUB.
    Bios,
}

impl Firmware {
    /// The firmware the live system was booted with.
    pub fn detect() -> Self {
        if Path::new("/sys/firmware/efi").is_dir() {
            Firmware::Uefi
        } else {
            Firmware::Bios
        }
    }

    fn name(self) -> &'static str {
        match self {
            Firmware::Uefi => "uefi",
            Firmware::Bios => "bios",
        }
    }
}

/// Where the ISO records the system closures to install
/// (`nixos/modules/installer-iso.nix`).
pub const SYSTEM_FILE: &str = "/etc/neurox/install-system";
pub const BIOS_SYSTEM_FILE: &str = "/etc/neurox/install-system-bios";

/// File in a system closure naming the firmware it boots with
/// (`environment.etc."neurox/boot-firmware"`: `uefi` or `bios`).
const CLOSURE_FIRMWARE: &str = "etc/neurox/boot-firmware";

/// Mount point of the system being installed.
pub const TARGET: &str = "/mnt";
/// Where the btrfs top level is mounted to create the subvolumes.
const TOP: &str = "/run/neurox-install/top";

/// The closure shipped on the ISO for the firmware this machine booted
/// with.
pub fn default_system() -> Result<PathBuf, InstallError> {
    let file = match Firmware::detect() {
        Firmware::Uefi => SYSTEM_FILE,
        Firmware::Bios => BIOS_SYSTEM_FILE,
    };
    let text = std::fs::read_to_string(file)
        .map_err(|e| InstallError::System(format!("reading {file}: {e}")))?;
    Ok(PathBuf::from(text.trim()))
}

/// The firmware a system closure is built for, if it says.
pub fn closure_firmware(system: &Path) -> Option<Firmware> {
    match std::fs::read_to_string(system.join(CLOSURE_FIRMWARE))
        .ok()?
        .trim()
    {
        "uefi" => Some(Firmware::Uefi),
        "bios" => Some(Firmware::Bios),
        _ => None,
    }
}

/// Checks a plan before anything is erased: the disk exists, is a whole
/// disk, is large enough and not in use; at least one SSH key; a valid
/// configuration (secret detection included); a credential of the right
/// form; a system closure for this machine's firmware.
pub fn validate(plan: &InstallPlan) -> Result<(), InstallError> {
    validate_answers(plan)?;
    validate_system(&plan.system, Firmware::detect())?;
    validate_disk(&plan.disk)?;
    Ok(())
}

/// The checks of [`validate`] that need no machine.
pub fn validate_answers(plan: &InstallPlan) -> Result<(), InstallError> {
    let invalid = |m: String| Err(InstallError::Invalid(m));
    if plan.config.user.ssh_keys.is_empty() {
        return invalid(
            "at least one SSH key is needed: the installed system accepts SSH keys only".into(),
        );
    }
    for (i, key) in plan.config.user.ssh_keys.iter().enumerate() {
        if let Err(e) = sc::check_ssh_key(key) {
            return invalid(format!("SSH key {}: {e}", i + 1));
        }
    }
    // What first boot will read must parse back (secret detection too).
    let text = plan
        .config
        .to_toml()
        .map_err(|e| InstallError::Invalid(format!("encoding neurox.toml: {e}")))?;
    if let Err(e) = SystemConfig::parse(&text) {
        return invalid(format!("neurox.toml: {e}"));
    }
    if let Some(cred) = &plan.credential {
        if !sc::valid_agent_name(&cred.agent) {
            return invalid(format!("invalid agent name {:?}", cred.agent));
        }
        let value = cred.expose();
        if value.is_empty() {
            return invalid(format!("the credential for {} is empty", cred.agent));
        }
        if value.chars().any(|c| c.is_whitespace() || c.is_control()) {
            return invalid(format!(
                "the credential for {} contains spaces or line breaks",
                cred.agent
            ));
        }
    }
    Ok(())
}

fn validate_system(system: &Path, firmware: Firmware) -> Result<(), InstallError> {
    if !system.join("init").exists() {
        return Err(InstallError::Invalid(format!(
            "{} is not a NixOS system closure",
            system.display()
        )));
    }
    match closure_firmware(system) {
        Some(f) if f != firmware => Err(InstallError::Invalid(format!(
            "{} boots with {} but this machine was started with {}",
            system.display(),
            f.name(),
            firmware.name()
        ))),
        _ => Ok(()),
    }
}

fn validate_disk(disk: &str) -> Result<(), InstallError> {
    let invalid = InstallError::Invalid;
    let json =
        cmd::output(&Cmd::new("lsblk", disks::LSBLK_ARGS.iter().copied())).map_err(invalid)?;
    let devices = disks::parse_lsblk_all(&json)
        .map_err(|e| InstallError::Invalid(format!("reading lsblk output: {e}")))?;
    let found = disks::check_install_disk(&devices, disk).map_err(invalid)?;
    // Device mapper, RAID or LVM on top of the disk or its partitions.
    let mut names = vec![found.name.clone()];
    names.extend(found.children.iter().map(|c| c.name.clone()));
    for name in &names {
        let holders = if name == &found.name {
            format!("/sys/block/{name}/holders")
        } else {
            format!("/sys/block/{}/{name}/holders", found.name)
        };
        let busy = std::fs::read_dir(&holders).is_ok_and(|mut d| d.next().is_some());
        if busy {
            return Err(InstallError::Invalid(format!(
                "{} is in use (/dev/{name} belongs to RAID, LVM or an encrypted volume)",
                found.path
            )));
        }
    }
    // The installed system mounts by label: a second `neurox` or `BOOT`
    // file system elsewhere would make that ambiguous.
    for label in [disks::ROOT_LABEL, disks::BOOT_LABEL] {
        let listed = cmd::output(&Cmd::new(
            "blkid",
            [
                "-t".to_owned(),
                format!("LABEL={label}"),
                "-o".into(),
                "device".into(),
            ],
        ))
        .unwrap_or_default();
        if let Some(other) = foreign_devices(&found.path, &listed).first() {
            return Err(InstallError::Invalid(format!(
                "{other} on another disk is already labelled {label}; the installed system \
                 mounts its file systems by label, so remove or relabel it first"
            )));
        }
    }
    Ok(())
}

/// Devices of `blkid -o device` output that are not on `disk`.
fn foreign_devices(disk: &str, listed: &str) -> Vec<String> {
    listed
        .lines()
        .map(str::trim)
        .filter(|d| !d.is_empty() && !disks::is_on_disk(disk, d))
        .map(str::to_owned)
        .collect()
}

/// Imports the public keys of a GitHub user over HTTPS (ADR 0012), so the
/// installed system works without reaching GitHub. The front end shows
/// their fingerprints before accepting them.
pub fn github_keys(id: &str) -> Result<Vec<String>, InstallError> {
    if !sc::valid_github_id(id) {
        return Err(InstallError::Invalid(format!(
            "{id:?} is not a GitHub user name"
        )));
    }
    let url = format!("https://github.com/{id}.keys");
    let text = cmd::output(&Cmd::new(
        "curl",
        [
            "--fail",
            "--silent",
            "--show-error",
            "--location",
            "--max-time",
            "15",
            "--proto",
            "=https",
            url.as_str(),
        ],
    ))
    .map_err(|e| InstallError::System(format!("fetching {url}: {e}")))?;
    Ok(crate::keys::parse_github_keys(&text))
}

/// Erases `plan.disk` and installs. Call [`validate`] first.
pub fn install(plan: &InstallPlan, report: &mut dyn Reporter) -> Result<(), InstallError> {
    let firmware = Firmware::detect();
    let mut work = Work {
        report,
        step: Step::Partition,
    };
    work.report(Progress::Log(format!(
        "installing {} on {} ({} boot)",
        plan.system.display(),
        plan.disk,
        firmware.name()
    )));
    let result = work.run(plan, firmware);
    // Always leave nothing mounted, also after a failure.
    let _ = cmd::output(&Cmd::new("umount", ["--recursive", TARGET]));
    let _ = cmd::output(&Cmd::new("umount", [TOP]));
    if let Err(e) = &result {
        work.report(Progress::Log(format!("installation failed: {e}")));
        tracing::error!(error = %e, "installation failed");
    }
    result
}

struct Work<'a> {
    report: &'a mut dyn Reporter,
    step: Step,
}

impl Work<'_> {
    fn report(&mut self, progress: Progress) {
        self.report.report(progress);
    }

    fn fail(&self, message: impl Into<String>) -> InstallError {
        InstallError::Step {
            step: self.step,
            message: message.into(),
        }
    }

    fn start(&mut self, step: Step) {
        self.step = step;
        self.report(Progress::Started(step));
        self.report(Progress::Fraction(0.0));
    }

    fn finish(&mut self) {
        self.report(Progress::Fraction(1.0));
        self.report(Progress::Finished(self.step));
    }

    fn sh(&mut self, cmd: &Cmd) -> Result<(), InstallError> {
        cmd::run_logged(cmd, self.report, &mut |_, _| {}).map_err(|m| self.fail(m))
    }

    /// Runs `cmds` as the current step's whole work.
    fn sh_all(&mut self, cmds: &[Cmd]) -> Result<(), InstallError> {
        let n = cmds.len().max(1) as f32;
        for (i, c) in cmds.iter().enumerate() {
            self.sh(c)?;
            self.report(Progress::Fraction((i + 1) as f32 / n));
        }
        Ok(())
    }

    fn mkdir(&self, dir: &str) -> Result<(), InstallError> {
        std::fs::create_dir_all(dir).map_err(|e| self.fail(format!("creating {dir}: {e}")))
    }

    fn run(&mut self, plan: &InstallPlan, firmware: Firmware) -> Result<(), InstallError> {
        let disk = plan.disk.as_str();
        let system = plan.system.to_string_lossy().into_owned();

        self.start(Step::Partition);
        self.sh_all(&layout::partition_commands(disk, firmware))?;
        self.finish();

        self.start(Step::FileSystems);
        self.sh_all(&layout::mkfs_commands(disk))?;
        let root = disks::partition_path(disk, disks::ROOT_PARTITION);
        self.mkdir(TOP)?;
        self.sh(&Cmd::new("mount", [root.as_str(), TOP]))?;
        let created = disks::SUBVOLUMES.iter().try_for_each(|(subvol, _)| {
            self.sh(&Cmd::new(
                "btrfs",
                [
                    "subvolume".to_owned(),
                    "create".into(),
                    format!("{TOP}/{subvol}"),
                ],
            ))
        });
        self.sh(&Cmd::new("umount", [TOP]))?;
        created?;
        for (mount, dir) in layout::mount_commands(disk, TARGET) {
            self.mkdir(&dir)?;
            self.sh(&mount)?;
        }
        self.finish();

        self.start(Step::Copy);
        let total = closure_size(&system);
        let mut copied = 0usize;
        let mut boot_loader_started = false;
        let install = layout::nixos_install_command(TARGET, &system);
        let result = cmd::run_logged(&install, self.report, &mut |line, report| {
            if boot_loader_started {
                return;
            }
            if line.contains("copying path") {
                copied += 1;
                if let Some(total) = total {
                    let f = (copied as f32 / total.max(1) as f32).min(0.99);
                    report.report(Progress::Fraction(f));
                }
            } else if line.contains("installing the boot loader") {
                boot_loader_started = true;
                report.report(Progress::Fraction(1.0));
                report.report(Progress::Finished(Step::Copy));
                report.report(Progress::Started(Step::BootLoader));
            }
        });
        if boot_loader_started {
            self.step = Step::BootLoader;
        }
        result.map_err(|m| self.fail(m))?;
        if !boot_loader_started {
            self.finish();
            self.start(Step::BootLoader);
        }
        if firmware == Firmware::Bios {
            self.sh(&layout::grub_bios_command(TARGET, disk))?;
        }
        self.finish();

        self.start(Step::Settings);
        write_settings(Path::new(TARGET), plan).map_err(|m| self.fail(m))?;
        self.report(Progress::Log(
            "wrote /etc/neurox/neurox.toml (applied at first boot)".into(),
        ));
        if let Some(cred) = &plan.credential {
            self.report(Progress::Log(format!(
                "stored the {} credential for agentd to import at first start",
                cred.agent
            )));
        }
        self.sh(&Cmd::new("sync", Vec::<String>::new()))?;
        self.finish();
        Ok(())
    }
}

/// Number of store paths in the closure, for the copy progress.
fn closure_size(system: &str) -> Option<usize> {
    cmd::output(&Cmd::new("nix-store", ["--query", "--requisites", system]))
        .ok()
        .map(|out| out.lines().filter(|l| !l.trim().is_empty()).count())
}

/// `/etc/neurox/neurox.toml` and the root-only credential import file
/// (ADR 0012) on the installed system under `root`.
pub fn write_settings(root: &Path, plan: &InstallPlan) -> Result<(), String> {
    let text = plan
        .config
        .to_toml()
        .map_err(|e| format!("encoding neurox.toml: {e}"))?;
    let etc = root.join("etc/neurox");
    std::fs::create_dir_all(&etc).map_err(|e| format!("creating {}: {e}", etc.display()))?;
    crate::write_if_changed(&etc.join("neurox.toml"), text.as_bytes(), 0o644)
        .map_err(|e| format!("writing neurox.toml: {e}"))?;

    if let Some(cred) = &plan.credential {
        if !sc::valid_agent_name(&cred.agent) {
            return Err(format!("invalid agent name {:?}", cred.agent));
        }
        // agentd moves it into its encrypted store on first start and
        // deletes it (ADR 0012). Root only until then.
        let dir = root.join(sc::CREDENTIAL_IMPORT_DIR.trim_start_matches('/'));
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)
            .map_err(|e| format!("creating {}: {e}", dir.display()))?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))
            .map_err(|e| format!("{}: {e}", dir.display()))?;
        let path = dir.join(format!("{}.key", cred.agent));
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(&path)
            .map_err(|e| format!("creating {}: {e}", path.display()))?;
        file.set_permissions(std::fs::Permissions::from_mode(0o600))
            .and_then(|()| file.write_all(cred.expose().as_bytes()))
            .and_then(|()| file.sync_all())
            .map_err(|e| format!("writing {}: {e}", path.display()))?;
    }
    Ok(())
}

/// How to reach the live installer from another computer (ADR 0013
/// decision 2).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RemoteSession {
    /// Addresses of the live system, e.g. `192.168.1.20`.
    pub addresses: Vec<String>,
    /// Login name for `ssh <user>@<address>`.
    pub user: String,
    /// One-time password, valid until the reboot.
    pub password: String,
}

/// The account of the live system the remote session logs in to (it has
/// password-less sudo to run the installer).
pub const LIVE_USER: &str = "nixos";

/// Turns on the remote install session: SSH into the *live installer* with
/// a fresh random password; it ends at the reboot. Calling it again makes
/// a new password. The password is never logged.
pub fn enable_remote_session() -> Result<RemoteSession, InstallError> {
    let system = InstallError::System;
    let password = remote::generate_password().map_err(system)?;
    cmd::run_with_input(
        &Cmd::new("chpasswd", Vec::<String>::new()),
        format!("{LIVE_USER}:{password}\n").as_bytes(),
    )
    .map_err(|e| InstallError::System(format!("setting the one-time password: {e}")))?;
    cmd::output(&Cmd::new("systemctl", ["start", "sshd.service"]))
        .map_err(|e| InstallError::System(format!("starting the SSH server: {e}")))?;
    tracing::info!(user = LIVE_USER, "remote install session enabled");
    Ok(RemoteSession {
        addresses: live_addresses()?,
        user: LIVE_USER.to_owned(),
        password,
    })
}

/// The live system's global addresses (they may change when the network
/// screen changes the settings).
pub fn live_addresses() -> Result<Vec<String>, InstallError> {
    let json = cmd::output(&Cmd::new("ip", ["-j", "addr"])).map_err(InstallError::System)?;
    remote::parse_ip_addresses(&json)
        .map_err(|e| InstallError::System(format!("reading `ip -j addr`: {e}")))
}

/// Fingerprints of the live system's SSH host keys (`ssh-keygen -l`), to
/// show next to the remote session's address.
pub fn live_host_key_fingerprints() -> Vec<String> {
    ["ed25519", "rsa"]
        .iter()
        .filter_map(|kind| {
            cmd::output(&Cmd::new(
                "ssh-keygen",
                [
                    "-l".to_owned(),
                    "-f".into(),
                    format!("/etc/ssh/ssh_host_{kind}_key.pub"),
                ],
            ))
            .ok()
        })
        .map(|l| l.trim().to_owned())
        .filter(|l| !l.is_empty())
        .collect()
}

/// After a successful install: make the installed disk the next boot (UEFI
/// `BootNext`, or the BIOS boot order), eject the installation medium and
/// reboot.
///
/// UEFI: `nixos-install` registered systemd-boot in the firmware and put it
/// first; `BootNext` makes sure the next boot is the installed disk even
/// when the medium is still attached and first in the order. BIOS: there
/// is no such variable; the disk boots when it comes before the medium in
/// the boot order (Proxmox' default) or the medium is ejected.
///
/// The medium is ejected by a system-shutdown hook at the end of the
/// reboot, not now: the live system runs from it until then.
pub fn reboot_into_installed(plan: &InstallPlan) -> Result<(), InstallError> {
    if Firmware::detect() == Firmware::Uefi {
        match set_boot_next(&plan.disk) {
            Ok(entry) => tracing::info!(entry, "next boot: the installed disk"),
            // The firmware's own order still has the installed entry first.
            Err(e) => tracing::warn!(error = %e, "could not set BootNext"),
        }
    }
    if let Err(e) = arm_eject() {
        tracing::warn!(error = %e, "the installation medium will not be ejected");
    }
    cmd::output(&Cmd::new("systemctl", ["--no-block", "reboot"]))
        .map_err(|e| InstallError::System(format!("rebooting: {e}")))?;
    Ok(())
}

/// `efibootmgr --bootnext` for the entry on the installed ESP.
fn set_boot_next(disk: &str) -> Result<String, String> {
    let esp = disks::partition_path(disk, disks::BOOT_PARTITION);
    let partuuid = cmd::output(&Cmd::new(
        "lsblk",
        ["--noheadings", "--output", "PARTUUID", esp.as_str()],
    ))?;
    let entries = cmd::output(&Cmd::new("efibootmgr", ["-v"]))?;
    let entry = remote::find_boot_entry(&entries, &partuuid)
        .ok_or_else(|| format!("no firmware boot entry on {esp}"))?;
    cmd::output(&Cmd::new("efibootmgr", ["--bootnext", entry.as_str()]))?;
    Ok(entry)
}

/// The installation medium if it is an optical drive (USB sticks are not
/// ejected; they are left to the boot order).
fn installation_medium() -> Option<String> {
    let mounts = std::fs::read_to_string("/proc/mounts").ok()?;
    let dev = remote::mount_source(&mounts, "/iso")?;
    let real = std::fs::canonicalize(&dev).ok()?;
    let name = real.file_name()?.to_str()?;
    name.starts_with("sr")
        .then(|| real.to_string_lossy().into_owned())
}

fn find_in_path(program: &str) -> Option<PathBuf> {
    std::env::split_paths(&std::env::var_os("PATH")?)
        .map(|dir| dir.join(program))
        .find(|p| p.is_file())
        .and_then(|p| std::fs::canonicalize(p).ok())
}

/// Installs the system-shutdown hook that ejects the medium.
fn arm_eject() -> Result<(), String> {
    let Some(device) = installation_medium() else {
        return Ok(());
    };
    let eject = find_in_path("eject").ok_or("eject is not installed")?;
    let script = remote::eject_hook_script(&eject.to_string_lossy(), &device);
    let path = Path::new(remote::SHUTDOWN_HOOK_DIR).join(remote::EJECT_HOOK);
    crate::write_if_changed(&path, script.as_bytes(), 0o755)
        .map_err(|e| format!("writing {}: {e}", path.display()))?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    const KEY: &str =
        "ssh-ed25519 AAAAC3NzaC1lZDI1NTE5AAAAIKbYQ+GiZ4ULW8oS5UZfZcf0shmKlYBXGsU6SZY3V5r8 me";

    fn plan() -> InstallPlan {
        let mut config = SystemConfig::default();
        config.user.ssh_keys.push(KEY.to_owned());
        InstallPlan {
            disk: "/dev/sda".into(),
            config,
            credential: None,
            system: PathBuf::from("/nix/store/x"),
        }
    }

    fn invalid(plan: &InstallPlan) -> String {
        match validate_answers(plan) {
            Err(InstallError::Invalid(m)) => m,
            other => format!("unexpected: {other:?}"),
        }
    }

    #[test]
    fn answers_need_a_key() {
        assert!(validate_answers(&plan()).is_ok());
        let mut p = plan();
        p.config.user.ssh_keys.clear();
        assert!(invalid(&p).contains("at least one SSH key"));
        p.config
            .user
            .ssh_keys
            .push("ssh-ed25519 not base64!".into());
        assert!(invalid(&p).starts_with("SSH key 1:"), "{}", invalid(&p));
    }

    #[test]
    fn secrets_in_the_config_are_refused() {
        let mut p = plan();
        p.config.system.hostname = Some("sk-ant-api03-abcdef".into());
        let m = invalid(&p);
        assert!(m.starts_with("neurox.toml:"), "{m}");
        assert!(!m.contains("abcdef"), "the error repeats the secret: {m}");
    }

    #[test]
    fn credential_form() {
        let mut p = plan();
        p.credential = Some(Credential::new("claude", "sk-ant-oat01-xyz"));
        assert!(validate_answers(&p).is_ok());
        p.credential = Some(Credential::new("claude", "two words"));
        assert!(invalid(&p).contains("contains spaces"));
        p.credential = Some(Credential::new("claude", ""));
        assert!(invalid(&p).contains("is empty"));
        p.credential = Some(Credential::new("../x", "k"));
        assert!(invalid(&p).contains("invalid agent name"));
        assert!(!format!("{:?}", Credential::new("a", "secret-value")).contains("secret-value"));
    }

    #[test]
    fn system_closure_and_firmware() -> std::io::Result<()> {
        let dir = tempfile::tempdir()?;
        let sys = dir.path();
        let err = validate_system(sys, Firmware::Uefi)
            .err()
            .map(|e| e.to_string());
        assert!(err
            .unwrap_or_default()
            .contains("not a NixOS system closure"));
        std::fs::write(sys.join("init"), "")?;
        assert!(validate_system(sys, Firmware::Uefi).is_ok());
        std::fs::create_dir_all(sys.join("etc/neurox"))?;
        std::fs::write(sys.join("etc/neurox/boot-firmware"), "bios\n")?;
        assert_eq!(closure_firmware(sys), Some(Firmware::Bios));
        assert!(validate_system(sys, Firmware::Bios).is_ok());
        let err = validate_system(sys, Firmware::Uefi)
            .err()
            .map(|e| e.to_string());
        assert!(err
            .unwrap_or_default()
            .contains("boots with bios but this machine was started with uefi"));
        Ok(())
    }

    #[test]
    fn labels_on_other_disks() {
        assert!(foreign_devices("/dev/sda", "/dev/sda3\n").is_empty());
        assert_eq!(
            foreign_devices("/dev/sda", "/dev/sda3\n/dev/sdb2\n"),
            ["/dev/sdb2"]
        );
        assert!(foreign_devices("/dev/sda", "").is_empty());
    }

    #[test]
    fn settings_files() -> Result<(), String> {
        let dir = tempfile::tempdir().map_err(|e| e.to_string())?;
        let mut p = plan();
        p.credential = Some(Credential::new("claude", "sk-ant-oat01-xyz"));
        write_settings(dir.path(), &p)?;
        let toml = std::fs::read_to_string(dir.path().join("etc/neurox/neurox.toml"))
            .map_err(|e| e.to_string())?;
        assert!(toml.contains(KEY));
        assert!(!toml.contains("sk-ant"));
        let key = dir.path().join("var/lib/neurox/import/claude.key");
        assert_eq!(
            std::fs::read_to_string(&key).ok().as_deref(),
            Some("sk-ant-oat01-xyz")
        );
        let mode = |p: &Path| {
            std::fs::metadata(p)
                .map(|m| m.permissions().mode() & 0o777)
                .ok()
        };
        assert_eq!(mode(&key), Some(0o600));
        assert_eq!(mode(&dir.path().join("var/lib/neurox/import")), Some(0o700));
        assert_eq!(
            mode(&dir.path().join("etc/neurox/neurox.toml")),
            Some(0o644)
        );
        Ok(())
    }
}
