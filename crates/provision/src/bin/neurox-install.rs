//! Text installer for the Neurox ISO (docs/spec.md §13, ADR 0012).
//!
//! Plain prompts (no TUI): disk, SSH keys (pasted or from a GitHub id),
//! default agent, API key; then GPT (`BOOT` ESP + `neurox` btrfs with
//! subvolumes), `neurox.toml` at `/etc/neurox/neurox.toml` on the target,
//! the API key as a root-only import file for agentd, and an offline
//! `nixos-install` of the system closure shipped on the ISO. First boot on
//! the installed machine applies `neurox.toml`.
//!
//! Unattended: `neurox-install --config neurox.toml --disk /dev/sda --yes`.

use std::io::{BufRead, Write};
use std::os::unix::fs::{DirBuilderExt, OpenOptionsExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{bail, Context};
use clap::Parser;
use neurox_core::system_config::{self as sc, SystemConfig};
use neurox_provision::disks::{self, Disk};
use neurox_provision::keys;

/// Where the ISO records the system closure to install.
const SYSTEM_FILE: &str = "/etc/neurox/install-system";
const TARGET: &str = "/mnt";

/// Installs Neurox OS on a disk (erases it).
#[derive(Debug, Parser)]
#[command(name = "neurox-install", version, about)]
struct Args {
    /// neurox.toml to install with (skips the questions it answers).
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Disk to erase and install on, e.g. /dev/sda.
    #[arg(long, value_name = "DEV")]
    disk: Option<String>,

    /// Do not ask for confirmation (unattended installs; needs --config and --disk).
    #[arg(long)]
    yes: bool,

    /// Agent whose API key is in --api-key-file (default: agent.default).
    #[arg(long)]
    agent: Option<String>,

    /// File holding the API key for the default agent (never put it in neurox.toml).
    #[arg(long, value_name = "FILE")]
    api_key_file: Option<PathBuf>,

    /// System closure to install (default: the one shipped on the ISO).
    #[arg(long, value_name = "STORE_PATH")]
    system: Option<PathBuf>,
}

fn main() -> ExitCode {
    let args = Args::parse();
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("neurox-install: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn run(args: &Args) -> anyhow::Result<()> {
    if !rustix::process::geteuid().is_root() {
        bail!("run as root (sudo neurox-install)");
    }
    if args.yes && (args.config.is_none() || args.disk.is_none()) {
        bail!("--yes needs --config and --disk");
    }
    let interactive = !args.yes;
    let system = match &args.system {
        Some(p) => p.clone(),
        None => PathBuf::from(
            std::fs::read_to_string(SYSTEM_FILE)
                .with_context(|| format!("reading {SYSTEM_FILE} (use --system)"))?
                .trim(),
        ),
    };
    if !system.join("init").exists() {
        bail!("{} is not a NixOS system closure", system.display());
    }

    println!("Neurox OS installer\n");
    let disk = choose_disk(args)?;
    let mut config = match &args.config {
        Some(path) => {
            let text = std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?;
            SystemConfig::parse(&text)
                .with_context(|| format!("{} is not valid", path.display()))?
        }
        None => SystemConfig::default(),
    };
    if interactive {
        ask_missing(&mut config)?;
    }
    fetch_github_keys(&mut config);
    if config.user.ssh_keys.is_empty() {
        println!("warning: no SSH keys: you will not be able to log in over SSH.");
    }
    // Re-validate what the prompts produced (secret detection included).
    let toml_text = config.to_toml().context("encoding neurox.toml")?;
    SystemConfig::parse(&toml_text).context("the answers do not form a valid neurox.toml")?;

    let agent = args
        .agent
        .clone()
        .or_else(|| config.agent.default.clone())
        .unwrap_or_else(|| "claude".to_owned());
    if !sc::valid_agent_name(&agent) {
        bail!("invalid agent name {agent:?}");
    }
    let api_key = match &args.api_key_file {
        Some(path) => Some(
            std::fs::read_to_string(path)
                .with_context(|| format!("reading {}", path.display()))?
                .trim()
                .to_owned(),
        ),
        None if interactive => ask_secret(&format!(
            "API key for {agent} (empty: run `neurox agent login {agent}` after the first SSH login): "
        ))?,
        None => None,
    }
    .filter(|k| !k.is_empty());
    if api_key
        .as_deref()
        .is_some_and(|k| k.chars().any(char::is_whitespace))
    {
        bail!("the API key contains whitespace");
    }

    if interactive {
        println!(
            "\nThis ERASES {}. Type the disk name ({}) to continue:",
            disk.describe(),
            disk.name
        );
        let typed = prompt("> ")?;
        if !disks::confirms(&disk, &typed) {
            bail!("not confirmed; nothing was changed");
        }
    }

    partition(&disk.path)?;
    mount_target(&disk.path)?;
    let result = install(&system, &toml_text, &agent, api_key.as_deref());
    unmount_target();
    result?;
    println!("\nDone. Remove the installation medium and reboot.");
    println!("The network uses DHCP; log in with `ssh <user>@<address>`.");
    Ok(())
}

// --------------------------------------------------------------- prompts

fn prompt(question: &str) -> anyhow::Result<String> {
    print!("{question}");
    std::io::stdout().flush()?;
    let mut line = String::new();
    if std::io::stdin().lock().read_line(&mut line)? == 0 {
        bail!("input closed");
    }
    Ok(line.trim().to_owned())
}

fn prompt_default(question: &str, default: &str) -> anyhow::Result<String> {
    let answer = prompt(&format!("{question} [{default}]: "))?;
    Ok(if answer.is_empty() {
        default.to_owned()
    } else {
        answer
    })
}

/// Reads a line without echo (when stdin is a terminal).
fn ask_secret(question: &str) -> anyhow::Result<Option<String>> {
    use rustix::termios::{tcgetattr, tcsetattr, LocalModes, OptionalActions};
    print!("{question}");
    std::io::stdout().flush()?;
    let stdin = std::io::stdin();
    let saved = tcgetattr(&stdin).ok();
    if let Some(saved) = &saved {
        let mut quiet = saved.clone();
        quiet.local_modes.remove(LocalModes::ECHO);
        let _ = tcsetattr(&stdin, OptionalActions::Now, &quiet);
    }
    let mut line = String::new();
    let read = stdin.lock().read_line(&mut line);
    if let Some(saved) = &saved {
        let _ = tcsetattr(&stdin, OptionalActions::Now, saved);
    }
    println!();
    read?;
    let line = line.trim().to_owned();
    Ok((!line.is_empty()).then_some(line))
}

fn choose_disk(args: &Args) -> anyhow::Result<Disk> {
    let out = Command::new("lsblk")
        .args(disks::LSBLK_ARGS)
        .output()
        .context("running lsblk")?;
    if !out.status.success() {
        bail!(
            "lsblk failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    let all = disks::parse_lsblk(&String::from_utf8_lossy(&out.stdout))?;
    if let Some(wanted) = &args.disk {
        let disk = all
            .into_iter()
            .find(|d| &d.path == wanted || &d.name == wanted)
            .with_context(|| format!("{wanted} is not a writable disk"))?;
        if disk.in_use() {
            bail!("{} is in use (mounted)", disk.path);
        }
        return Ok(disk);
    }
    let free: Vec<Disk> = all.into_iter().filter(|d| !d.in_use()).collect();
    if free.is_empty() {
        bail!("no disk to install on (disks in use are not offered)");
    }
    println!("Disks:");
    for (i, d) in free.iter().enumerate() {
        println!("  {}) {}", i + 1, d.describe());
    }
    loop {
        let answer = prompt_default("Install on disk number", "1")?;
        match answer.parse::<usize>() {
            Ok(n) if (1..=free.len()).contains(&n) => return Ok(free[n - 1].clone()),
            _ => println!("Enter a number from 1 to {}.", free.len()),
        }
    }
}

fn ask_missing(config: &mut SystemConfig) -> anyhow::Result<()> {
    if config.user.name.is_none() {
        loop {
            let name = prompt_default("User name", "neurox")?;
            if sc::valid_user_name(&name) {
                config.user.name = Some(name);
                break;
            }
            println!("Use lowercase letters, digits, `_` or `-` (not root).");
        }
    }
    if config.user.ssh_keys.is_empty() && config.user.github.is_none() {
        println!("SSH public keys: paste one per line, or `github:<user>` to import from GitHub.");
        println!("An empty line finishes.");
        loop {
            let line = prompt("key> ")?;
            if line.is_empty() {
                break;
            }
            if let Some(id) = line.strip_prefix("github:") {
                if sc::valid_github_id(id.trim()) {
                    config.user.github = Some(id.trim().to_owned());
                } else {
                    println!("not a GitHub user name");
                }
                continue;
            }
            if sc::looks_like_secret(&line) && sc::check_ssh_key(&line).is_err() {
                println!("That looks like a private key or token, not a public key. Not used.");
                continue;
            }
            match sc::check_ssh_key(&line) {
                Ok(()) => config.user.ssh_keys.push(line),
                Err(e) => println!("not used: {e}"),
            }
        }
    }
    if config.agent.default.is_none() {
        loop {
            let agent = prompt_default("Default agent (claude, codex)", "claude")?;
            if sc::valid_agent_name(&agent) {
                config.agent.default = Some(agent);
                break;
            }
        }
    }
    if config.system.hostname.is_none() {
        let host = prompt_default("Host name", "neurox")?;
        if sc::valid_hostname(&host) {
            config.system.hostname = Some(host);
        }
    }
    if config.system.timezone.is_none() {
        let tz = prompt_default("Time zone", "UTC")?;
        if sc::valid_timezone(&tz) {
            config.system.timezone = Some(tz);
        }
    }
    Ok(())
}

/// Imports GitHub keys at install time (ADR 0012), so the installed system
/// works without reaching GitHub. First boot fetches them again.
fn fetch_github_keys(config: &mut SystemConfig) {
    let Some(id) = config.user.github.clone() else {
        return;
    };
    let url = format!("https://github.com/{id}.keys");
    let out = Command::new("curl")
        .args([
            "--fail",
            "--silent",
            "--location",
            "--max-time",
            "15",
            "--proto",
            "=https",
            &url,
        ])
        .output();
    match out {
        Ok(o) if o.status.success() => {
            let found = keys::parse_github_keys(&String::from_utf8_lossy(&o.stdout));
            println!("Imported {} key(s) from GitHub user {id}.", found.len());
            for key in found {
                if !config.user.ssh_keys.contains(&key) {
                    config.user.ssh_keys.push(key);
                }
            }
        }
        _ => println!("Could not reach GitHub now; first boot will try again."),
    }
}

// ----------------------------------------------------------- disk work

fn sh(program: &str, args: &[&str]) -> anyhow::Result<()> {
    println!("+ {program} {}", args.join(" "));
    let status = Command::new(program)
        .args(args)
        .status()
        .with_context(|| format!("running {program}"))?;
    if !status.success() {
        bail!("{program} failed ({status})");
    }
    Ok(())
}

fn partition(disk: &str) -> anyhow::Result<()> {
    let boot = disks::partition_path(disk, 1);
    let root = disks::partition_path(disk, 2);
    sh("wipefs", &["--all", disk])?;
    sh("sgdisk", &["--zap-all", disk])?;
    sh(
        "sgdisk",
        &[
            &format!("--new=1:0:+{}", disks::ESP_SIZE),
            "--typecode=1:ef00",
            &format!("--change-name=1:{}", disks::BOOT_LABEL),
            "--new=2:0:0",
            "--typecode=2:8300",
            &format!("--change-name=2:{}", disks::ROOT_LABEL),
            disk,
        ],
    )?;
    sh("partprobe", &[disk])?;
    sh("udevadm", &["settle"])?;
    sh("mkfs.vfat", &["-F", "32", "-n", disks::BOOT_LABEL, &boot])?;
    sh(
        "mkfs.btrfs",
        &["--force", "--label", disks::ROOT_LABEL, &root],
    )?;
    let top = Path::new("/run/neurox-install/top");
    std::fs::create_dir_all(top)?;
    sh("mount", &[&root, &top.to_string_lossy()])?;
    let created = disks::SUBVOLUMES.iter().try_for_each(|(subvol, _)| {
        sh(
            "btrfs",
            &["subvolume", "create", &top.join(subvol).to_string_lossy()],
        )
    });
    sh("umount", &[&top.to_string_lossy()])?;
    created
}

fn mount_target(disk: &str) -> anyhow::Result<()> {
    let root = disks::partition_path(disk, 2);
    let boot = disks::partition_path(disk, 1);
    for (subvol, mountpoint) in disks::SUBVOLUMES {
        let target = format!(
            "{TARGET}{}",
            if *mountpoint == "/" { "" } else { mountpoint }
        );
        std::fs::create_dir_all(&target)?;
        sh(
            "mount",
            &[
                "-o",
                &format!("subvol={subvol},{}", disks::MOUNT_OPTIONS),
                &root,
                &target,
            ],
        )?;
    }
    let boot_dir = format!("{TARGET}/boot");
    std::fs::create_dir_all(&boot_dir)?;
    sh("mount", &["-o", "umask=0077", &boot, &boot_dir])
}

fn unmount_target() {
    if let Err(e) = sh("umount", &["--recursive", TARGET]) {
        eprintln!("warning: {e:#}");
    }
}

fn install(
    system: &Path,
    toml_text: &str,
    agent: &str,
    api_key: Option<&str>,
) -> anyhow::Result<()> {
    let etc = Path::new(TARGET).join("etc/neurox");
    std::fs::create_dir_all(&etc)?;
    std::fs::write(etc.join("neurox.toml"), toml_text)?;
    std::fs::set_permissions(
        etc.join("neurox.toml"),
        std::fs::Permissions::from_mode(0o644),
    )?;

    if let Some(key) = api_key {
        // agentd moves it into its encrypted store on first start and
        // deletes it (ADR 0012). Root only until then.
        let dir = Path::new(TARGET).join("var/lib/neurox/import");
        std::fs::DirBuilder::new()
            .recursive(true)
            .mode(0o700)
            .create(&dir)?;
        std::fs::set_permissions(&dir, std::fs::Permissions::from_mode(0o700))?;
        let mut file = std::fs::OpenOptions::new()
            .write(true)
            .create(true)
            .truncate(true)
            .mode(0o600)
            .open(dir.join(format!("{agent}.key")))?;
        file.write_all(key.as_bytes())?;
        file.sync_all()?;
    }

    let system = system.to_string_lossy();
    sh(
        "nixos-install",
        &[
            "--root",
            TARGET,
            "--system",
            &system,
            "--no-root-passwd",
            "--no-channel-copy",
        ],
    )
}
