//! Plain installer for the Neurox ISO (docs/spec.md §13, ADR 0012, ADR
//! 0013): a thin front end over the install engine
//! (`neurox_provision::install`), like the TUI.
//!
//! - Interactive: `sudo neurox-install` asks for what is missing (disk,
//!   SSH keys, agent, credential), confirms, installs and offers to reboot.
//! - Unattended: `neurox-install --config neurox.toml --disk /dev/sda --yes`.
//! - Autoinstall: `neurox-install --autoinstall` (run at ISO boot by
//!   `neurox-autoinstall.service`) looks for an autoinstall medium and, if
//!   there is one, installs from it without questions (see
//!   `neurox_provision::autoinstall`).

use std::io::{BufRead, Write};
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};

use anyhow::{bail, Context};
use clap::Parser;
use neurox_core::system_config::{self as sc, SystemConfig};
use neurox_provision::autoinstall::{self, Autoinstall, Finish, Found};
use neurox_provision::disks::{self, Disk};
use neurox_provision::install::{self, Credential, InstallPlan, Progress, Reporter, Step};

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

    /// System closure to install (default: the one shipped on the ISO for
    /// this machine's firmware).
    #[arg(long, value_name = "STORE_PATH")]
    system: Option<PathBuf>,

    /// Install from an autoinstall medium if one is attached (ISO boot).
    #[arg(long, conflicts_with_all = ["config", "disk", "yes", "agent", "api_key_file"])]
    autoinstall: bool,
}

fn main() -> ExitCode {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("warn")),
        )
        .with_writer(std::io::stderr)
        .try_init();
    let args = Args::parse();
    let result = if args.autoinstall {
        run_autoinstall(&args)
    } else {
        run(&args)
    };
    match result {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("neurox-install: {e:#}");
            ExitCode::FAILURE
        }
    }
}

/// Prints progress for a terminal (or the console, under autoinstall).
struct Printer {
    /// Last printed tenth of the current step.
    tenth: i32,
}

impl Reporter for Printer {
    fn report(&mut self, progress: Progress) {
        match progress {
            Progress::Started(step) => {
                self.tenth = 0;
                println!("\n==> {}", step_title(step));
            }
            Progress::Fraction(f) => {
                let tenth = (f * 10.0).floor() as i32;
                if tenth > self.tenth && tenth < 10 {
                    self.tenth = tenth;
                    println!("    {}%", tenth * 10);
                }
            }
            Progress::Log(line) => println!("    {line}"),
            Progress::Finished(step) => println!("    {} done", step_title(step)),
        }
        let _ = std::io::stdout().flush();
    }
}

fn step_title(step: Step) -> &'static str {
    match step {
        Step::Partition => "Partitions",
        Step::FileSystems => "File systems",
        Step::Copy => "Copying the system",
        Step::BootLoader => "Boot loader",
        Step::Settings => "Settings",
    }
}

fn need_root() -> anyhow::Result<()> {
    if !rustix::process::geteuid().is_root() {
        bail!("run as root (sudo neurox-install)");
    }
    Ok(())
}

fn system_closure(args: &Args) -> anyhow::Result<PathBuf> {
    match &args.system {
        Some(p) => Ok(p.clone()),
        None => Ok(install::default_system()?),
    }
}

fn run(args: &Args) -> anyhow::Result<()> {
    need_root()?;
    if args.yes && (args.config.is_none() || args.disk.is_none()) {
        bail!("--yes needs --config and --disk");
    }
    let interactive = !args.yes;
    let system = system_closure(args)?;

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
    add_github_keys(&mut config);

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
            "API key or token for {agent} (empty: run `neurox agent login {agent}` after the first SSH login): "
        ))?,
        None => None,
    }
    .filter(|k| !k.is_empty());

    let plan = InstallPlan {
        disk: disk.path.clone(),
        config,
        credential: api_key.map(|k| Credential::new(agent, k)),
        system,
    };
    install::validate(&plan)?;

    if interactive {
        println!(
            "\nThis ERASES {}. Type `yes` or the disk name ({}) to continue:",
            disk.describe(),
            disk.name
        );
        let typed = prompt("> ")?;
        if !disks::confirms(&disk, &typed) {
            bail!("not confirmed; nothing was changed");
        }
    }

    install::install(&plan, &mut Printer { tenth: 0 })?;
    println!("\nNeurox OS is installed on {}.", plan.disk);
    println!("The network uses DHCP; log in with `ssh <user>@<address>` and your SSH key.");
    if interactive {
        let answer = prompt_default("Reboot into the installed system now?", "Y/n")?;
        if !answer.to_ascii_lowercase().starts_with('n') {
            install::reboot_into_installed(&plan)?;
        }
    }
    Ok(())
}

// ------------------------------------------------------------ autoinstall

const MEDIUM_DIR: &str = "/run/neurox-autoinstall/medium";
const ESP_DIR: &str = "/run/neurox-autoinstall/esp";

/// One autoinstall medium, read while mounted.
struct Medium {
    device: PathBuf,
    name: String,
    text: String,
}

fn run_autoinstall(args: &Args) -> anyhow::Result<()> {
    need_root()?;
    let Some(medium) = find_medium()? else {
        println!("neurox-autoinstall: no autoinstall medium");
        return Ok(());
    };
    println!(
        "neurox-autoinstall: found {} on {}",
        medium.name,
        medium.device.display()
    );
    let auto = autoinstall::parse(&medium.name, &medium.text)?;
    let credential = match &auto.install.credential_file {
        Some(file) => Some(with_mounted(&medium.device, MEDIUM_DIR, "ro", |dir| {
            Ok(autoinstall::read_credential(&dir.join(file))?)
        })?),
        None => None,
    };
    let disk = autoinstall_disk(&auto)?;
    if already_installed(&disk, &auto.digest) {
        println!(
            "neurox-autoinstall: {disk} was already installed from this file; not installing \
             again (change the file to install anew). Remove the medium to use the installer."
        );
        return Ok(());
    }
    let mut config = auto.config.clone();
    add_github_keys(&mut config);
    let plan = InstallPlan {
        disk: disk.clone(),
        config,
        credential: credential.map(|c| Credential::new(auto.credential_agent(), c)),
        system: system_closure(args)?,
    };
    install::validate(&plan)?;
    println!("neurox-autoinstall: installing on {disk} (erasing it)");
    install::install(&plan, &mut Printer { tenth: 0 })?;
    if let Err(e) = mark_installed(&disk, &auto.digest) {
        eprintln!("neurox-autoinstall: warning: {e:#}");
    }
    println!("neurox-autoinstall: installed Neurox OS on {disk}");
    match auto.install.finish {
        Finish::Reboot => {
            println!("neurox-autoinstall: rebooting into the installed system");
            install::reboot_into_installed(&plan)?;
        }
        Finish::Poweroff => {
            println!("neurox-autoinstall: powering off");
            let _ = Command::new("systemctl")
                .args(["--no-block", "poweroff"])
                .status();
        }
        Finish::None => {}
    }
    Ok(())
}

/// The first autoinstall medium: `NEUROXCFG` with `autoinstall.toml`, else
/// a `cidata` volume whose user data has the autoinstall header.
fn find_medium() -> anyhow::Result<Option<Medium>> {
    let by_label = |label: &str| {
        let link = Path::new("/dev/disk/by-label").join(label);
        std::fs::canonicalize(link).ok()
    };
    if let Some(dev) = by_label(autoinstall::LABEL) {
        let text = with_mounted(&dev, MEDIUM_DIR, "ro", |dir| {
            read_small(&dir.join(autoinstall::FILE))
        })?;
        return Ok(Some(Medium {
            device: dev,
            name: autoinstall::FILE.to_owned(),
            text,
        }));
    }
    for label in autoinstall::CIDATA_LABELS {
        let Some(dev) = by_label(label) else { continue };
        let text = with_mounted(&dev, MEDIUM_DIR, "ro", |dir| {
            read_small(&dir.join(autoinstall::CIDATA_FILE))
        });
        match text.map(|t| autoinstall::classify_user_data(&t)) {
            Ok(Found::Autoinstall(text)) => {
                return Ok(Some(Medium {
                    device: dev,
                    name: autoinstall::CIDATA_FILE.to_owned(),
                    text,
                }))
            }
            Ok(Found::NotOurs) => println!(
                "neurox-autoinstall: {} has user data without {}; left for first boot",
                dev.display(),
                autoinstall::HEADER
            ),
            Err(e) => println!("neurox-autoinstall: {}: {e:#}", dev.display()),
        }
    }
    Ok(None)
}

fn read_small(path: &Path) -> anyhow::Result<String> {
    let meta = std::fs::metadata(path).with_context(|| format!("reading {}", path.display()))?;
    if meta.len() > autoinstall::MAX_SIZE {
        bail!("{} is too large", path.display());
    }
    std::fs::read_to_string(path).with_context(|| format!("reading {}", path.display()))
}

/// Mounts `device` at `dir` with `options` for the duration of `f`.
fn with_mounted<T>(
    device: &Path,
    dir: &str,
    options: &str,
    f: impl FnOnce(&Path) -> anyhow::Result<T>,
) -> anyhow::Result<T> {
    std::fs::create_dir_all(dir).with_context(|| format!("creating {dir}"))?;
    let status = Command::new("mount")
        .args(["-o", options])
        .arg(device)
        .arg(dir)
        .status()
        .context("running mount")?;
    if !status.success() {
        bail!("mounting {} failed ({status})", device.display());
    }
    let result = f(Path::new(dir));
    let _ = Command::new("umount").arg(dir).status();
    result
}

/// The disk named in `[install]`, or with `auto` the only usable one.
fn autoinstall_disk(auto: &Autoinstall) -> anyhow::Result<String> {
    if !auto.wants_auto_disk() {
        return Ok(auto.install.disk.clone());
    }
    let candidates = disks::install_candidates(&lsblk()?);
    match candidates.as_slice() {
        [one] => Ok(one.path.clone()),
        [] => bail!("install.disk = \"auto\": no disk can be used (at least 20 GB, not in use)"),
        many => bail!(
            "install.disk = \"auto\": several disks could be used ({}); name one",
            many.iter()
                .map(|d| d.path.as_str())
                .collect::<Vec<_>>()
                .join(", ")
        ),
    }
}

fn esp_of(disk: &str) -> PathBuf {
    PathBuf::from(disks::partition_path(disk, disks::BOOT_PARTITION))
}

/// The disk's ESP carries the marker of this autoinstall file.
fn already_installed(disk: &str, digest: &str) -> bool {
    let esp = esp_of(disk);
    if !esp.exists() {
        return false;
    }
    with_mounted(&esp, ESP_DIR, "ro", |dir| {
        Ok(std::fs::read_to_string(dir.join(autoinstall::MARKER))
            .is_ok_and(|m| autoinstall::marker_matches(&m, digest)))
    })
    .unwrap_or(false)
}

fn mark_installed(disk: &str, digest: &str) -> anyhow::Result<()> {
    with_mounted(&esp_of(disk), ESP_DIR, "rw,umask=0077", |dir| {
        let path = dir.join(autoinstall::MARKER);
        std::fs::write(&path, autoinstall::marker_text(digest))
            .with_context(|| format!("writing {}", path.display()))
    })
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

fn lsblk() -> anyhow::Result<Vec<Disk>> {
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
    Ok(disks::parse_lsblk_all(&String::from_utf8_lossy(
        &out.stdout,
    ))?)
}

fn choose_disk(args: &Args) -> anyhow::Result<Disk> {
    let all = lsblk()?;
    if let Some(wanted) = &args.disk {
        return disks::check_install_disk(&all, wanted).map_err(anyhow::Error::msg);
    }
    let free = disks::install_candidates(&all);
    if free.is_empty() {
        bail!("no disk to install on (at least 20 GB and not in use)");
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
    while config.user.ssh_keys.is_empty() && config.user.github.is_none() {
        println!("SSH public keys (at least one): paste one per line, or `github:<user>` to import from GitHub.");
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

/// GitHub keys are imported at install time (ADR 0012), so the installed
/// system works without reaching GitHub. First boot fetches them again.
fn add_github_keys(config: &mut SystemConfig) {
    let Some(id) = config.user.github.clone() else {
        return;
    };
    match install::github_keys(&id) {
        Ok(found) => {
            println!("Imported {} key(s) from GitHub user {id}.", found.len());
            for key in found {
                if !config.user.ssh_keys.contains(&key) {
                    config.user.ssh_keys.push(key);
                }
            }
        }
        Err(e) => {
            println!("Could not import keys from GitHub now ({e}); first boot will try again.")
        }
    }
}
