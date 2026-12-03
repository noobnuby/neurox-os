//! First boot (docs/spec.md §13, ADR 0012): finds `neurox.toml`, applies it
//! and marks the machine configured.
//!
//! Sources, first match wins:
//! 1. `/boot/neurox.toml`, `/etc/neurox/neurox.toml` (installer, baked image),
//! 2. cloud-init NoCloud: a file system labelled `cidata`/`CIDATA` with
//!    `user-data`,
//! 3. the EC2-style metadata service (`169.254.169.254/latest/user-data`).
//!
//! Applies: the human user (created at runtime; `users.mutableUsers`), SSH
//! keys (plus GitHub keys), hostname, time zone, agentd settings (the local
//! settings file, then `agent.default` over the API), then writes
//! `/var/lib/neurox/firstboot.done`. Running it again changes nothing.

use std::net::SocketAddr;
use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::process::{Command, ExitCode};
use std::time::Duration;

use anyhow::{bail, Context};
use clap::Parser;
use neurox_core::api::{ConfigSet, ConfigSetParams};
use neurox_core::paths::DEFAULT_SOCKET_PATH;
use neurox_core::system_config::{
    SystemConfig, AGENTD_LOCAL_CONFIG_PATH, FIRSTBOOT_DONE_PATH, LOCAL_NEUROX_TOML_PATHS,
    NEUROX_TOML_PATH,
};
use neurox_provision::userdata::{self, UserData};
use neurox_provision::{http, keys, write_if_changed};

/// Applies neurox.toml on the first boot of a Neurox machine.
#[derive(Debug, Parser)]
#[command(name = "neurox-firstboot", version, about)]
struct Args {
    /// Only validate this neurox.toml and exit (0 valid, 2 invalid).
    #[arg(long, value_name = "FILE")]
    check: Option<PathBuf>,

    /// Use this file instead of searching the usual sources.
    #[arg(long, value_name = "FILE")]
    config: Option<PathBuf>,

    /// Apply again even if first boot already finished.
    #[arg(long)]
    force: bool,

    /// Marker written once everything is applied.
    #[arg(long, default_value = FIRSTBOOT_DONE_PATH)]
    done_file: PathBuf,

    /// agentd API socket.
    #[arg(long, default_value = DEFAULT_SOCKET_PATH)]
    socket: PathBuf,

    /// agentd settings derived from neurox.toml.
    #[arg(long, default_value = AGENTD_LOCAL_CONFIG_PATH)]
    agentd_local: PathBuf,

    /// The human user when neurox.toml names none.
    #[arg(long, default_value = "neurox")]
    default_user: String,

    /// Supplementary groups of the human user (the agentd group, wheel).
    #[arg(long, value_delimiter = ',', default_value = "neurox,wheel")]
    groups: Vec<String>,

    /// Primary group of a created user.
    #[arg(long, default_value = "users")]
    primary_group: String,

    /// Login shell of a created user.
    #[arg(long, default_value = "/run/current-system/sw/bin/bash")]
    shell: String,

    /// Host name when neurox.toml sets none.
    #[arg(long, default_value = "neurox")]
    default_hostname: String,

    /// Do not ask the metadata service.
    #[arg(long)]
    no_metadata: bool,

    /// Metadata service address.
    #[arg(long, default_value = http::METADATA_ADDR)]
    metadata: SocketAddr,

    /// agentd unit restarted when its settings change.
    #[arg(long, default_value = "agentd.service")]
    agentd_unit: String,
}

fn main() -> ExitCode {
    tracing_subscriber::fmt()
        .with_writer(std::io::stderr)
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_default_env()
                .unwrap_or_else(|_| tracing_subscriber::EnvFilter::new("info")),
        )
        .init();
    let args = Args::parse();
    if let Some(path) = &args.check {
        return check(path);
    }
    match run(&args) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            // Always on stderr (the journal), whatever RUST_LOG filters out.
            eprintln!("neurox-firstboot: first boot failed: {e:#}");
            ExitCode::FAILURE
        }
    }
}

fn check(path: &Path) -> ExitCode {
    let parsed = std::fs::read_to_string(path)
        .context("reading the file")
        .and_then(|text| SystemConfig::parse(&text).map_err(anyhow::Error::from));
    match parsed {
        Ok(_) => {
            println!("{}: ok", path.display());
            ExitCode::SUCCESS
        }
        Err(e) => {
            eprintln!("{}: {e:#}", path.display());
            ExitCode::from(2)
        }
    }
}

#[derive(Debug, Clone)]
enum Source {
    File(PathBuf),
    Cidata(String),
    Metadata,
}

impl std::fmt::Display for Source {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Source::File(p) => write!(f, "{}", p.display()),
            Source::Cidata(dev) => write!(f, "cloud-init NoCloud volume {dev}"),
            Source::Metadata => f.write_str("the metadata service"),
        }
    }
}

fn run(args: &Args) -> anyhow::Result<()> {
    if args.done_file.exists() && !args.force {
        tracing::info!(marker = %args.done_file.display(), "first boot already done");
        return Ok(());
    }
    let found = match &args.config {
        Some(path) => Some((
            Source::File(path.clone()),
            read_limited(path).with_context(|| format!("reading {}", path.display()))?,
        )),
        None => find_config(args)?,
    };
    let Some((source, text)) = found else {
        tracing::warn!(
            "no neurox.toml found (local files, a `cidata` volume, the metadata service); \
             nothing applied, trying again at the next boot"
        );
        return Ok(());
    };
    // Errors name keys and lines, never values (a pasted API key stays out
    // of the journal).
    let config = SystemConfig::parse(&text)
        .with_context(|| format!("neurox.toml from {source} is not valid; nothing applied"))?;
    tracing::info!(%source, "applying neurox.toml");

    let user_name = config
        .user
        .name
        .clone()
        .unwrap_or_else(|| args.default_user.clone());
    let user = ensure_user(args, &user_name)?;
    install_keys(&config, &user)?;
    set_hostname(
        config
            .system
            .hostname
            .as_deref()
            .unwrap_or(&args.default_hostname),
    );
    if let Some(tz) = &config.system.timezone {
        if let Err(e) = run_cmd(Command::new("timedatectl").args(["set-timezone", tz])) {
            tracing::warn!(timezone = %tz, error = %format!("{e:#}"), "could not set the time zone");
        }
    }
    apply_agentd(args, &config)?;

    // Keep the applied file where the system expects it (sys backup,
    // update_flake). It holds no secrets: parsing refused those.
    if !matches!(&source, Source::File(p) if p == Path::new(NEUROX_TOML_PATH)) {
        write_if_changed(Path::new(NEUROX_TOML_PATH), text.as_bytes(), 0o644)
            .with_context(|| format!("writing {NEUROX_TOML_PATH}"))?;
    }
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    write_if_changed(
        &args.done_file,
        format!("source = {source}\napplied_at = {now}\nuser = {user_name}\n").as_bytes(),
        0o644,
    )
    .with_context(|| format!("writing {}", args.done_file.display()))?;
    tracing::info!(user = %user_name, "first boot done");
    Ok(())
}

// ------------------------------------------------------------- sources

fn read_limited(path: &Path) -> anyhow::Result<String> {
    let meta = std::fs::metadata(path)?;
    if meta.len() > userdata::MAX_USER_DATA as u64 {
        bail!("{} is larger than 1 MiB", path.display());
    }
    Ok(std::fs::read_to_string(path)?)
}

fn find_config(args: &Args) -> anyhow::Result<Option<(Source, String)>> {
    for path in LOCAL_NEUROX_TOML_PATHS {
        let path = Path::new(path);
        if path.is_file() {
            let text = read_limited(path).with_context(|| format!("reading {}", path.display()))?;
            return Ok(Some((Source::File(path.to_path_buf()), text)));
        }
    }
    match from_cidata() {
        Ok(Some(found)) => return Ok(Some(found)),
        Ok(None) => {}
        Err(e) => tracing::warn!(error = %format!("{e:#}"), "reading the cidata volume failed"),
    }
    if args.no_metadata {
        return Ok(None);
    }
    from_metadata(args.metadata)
}

fn from_user_data(source: Source, data: &[u8]) -> Option<(Source, String)> {
    match userdata::classify(data) {
        UserData::Config(text) => Some((source, text)),
        UserData::Empty => {
            tracing::info!(%source, "user data is empty");
            None
        }
        UserData::Foreign(kind) => {
            tracing::warn!(
                %source,
                kind,
                "user data is not a neurox.toml; Neurox does not run cloud-init. \
                 Pass neurox.toml itself, or `#neurox-config` followed by it"
            );
            None
        }
    }
}

/// cloud-init NoCloud: a vfat or iso9660 volume labelled `cidata`.
fn from_cidata() -> anyhow::Result<Option<(Source, String)>> {
    let device = ["cidata", "CIDATA"].iter().find_map(|label| {
        Command::new("blkid")
            .args(["-L", label])
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
            .filter(|d| !d.is_empty())
    });
    let Some(device) = device else {
        return Ok(None);
    };
    let dir = Path::new("/run/neurox-firstboot/cidata");
    std::fs::create_dir_all(dir)?;
    std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o700))?;
    run_cmd(
        Command::new("mount")
            .args(["-o", "ro,nosuid,nodev,noexec", &device])
            .arg(dir),
    )
    .with_context(|| format!("mounting {device}"))?;
    let data = (|| -> anyhow::Result<Option<Vec<u8>>> {
        let file = dir.join("user-data");
        match std::fs::metadata(&file) {
            Ok(m) if m.len() > userdata::MAX_USER_DATA as u64 => bail!("user-data is too large"),
            Ok(_) => Ok(Some(std::fs::read(&file)?)),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e.into()),
        }
    })();
    if let Err(e) = run_cmd(Command::new("umount").arg(dir)) {
        tracing::warn!(error = %format!("{e:#}"), "unmounting the cidata volume");
    }
    let source = Source::Cidata(device);
    match data? {
        Some(data) => Ok(from_user_data(source, &data)),
        None => {
            tracing::warn!(%source, "no user-data file on the volume");
            Ok(None)
        }
    }
}

fn from_metadata(addr: SocketAddr) -> anyhow::Result<Option<(Source, String)>> {
    let mut last = None;
    for attempt in 1..=3 {
        match http::fetch_user_data(addr, Duration::from_secs(2)) {
            Ok(Some(data)) => return Ok(from_user_data(Source::Metadata, &data)),
            Ok(None) => {
                tracing::info!("the metadata service has no user data");
                return Ok(None);
            }
            Err(e) => {
                tracing::debug!(attempt, error = %e, "metadata service not reachable");
                last = Some(e);
                std::thread::sleep(Duration::from_secs(2));
            }
        }
    }
    if let Some(e) = last {
        tracing::info!(error = %e, "no metadata service");
    }
    Ok(None)
}

// ------------------------------------------------------------- applying

fn run_cmd(cmd: &mut Command) -> anyhow::Result<String> {
    let program = cmd.get_program().to_string_lossy().into_owned();
    let out = cmd.output().with_context(|| format!("running {program}"))?;
    if !out.status.success() {
        bail!(
            "{program} failed ({}): {}",
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

fn ensure_user(args: &Args, name: &str) -> anyhow::Result<nix::unistd::User> {
    use nix::unistd::{Group, User};
    let groups: Vec<&str> = args
        .groups
        .iter()
        .map(String::as_str)
        .filter(|g| match Group::from_name(g) {
            Ok(Some(_)) => true,
            _ => {
                tracing::warn!(group = %g, "group does not exist; not adding the user to it");
                false
            }
        })
        .collect();
    let group_list = groups.join(",");
    match User::from_name(name).context("looking up the user")? {
        Some(user) => {
            if user.uid.as_raw() < 1000 {
                bail!(
                    "{name} is a system account (uid {}); choose another user name",
                    user.uid
                );
            }
            if !group_list.is_empty() {
                run_cmd(Command::new("usermod").args(["-a", "-G", &group_list, name]))?;
            }
            tracing::info!(user = %name, "user exists; groups updated");
        }
        None => {
            let mut cmd = Command::new("useradd");
            cmd.args(["--create-home", "--gid", &args.primary_group]);
            if !group_list.is_empty() {
                cmd.args(["--groups", &group_list]);
            }
            // `*`: no password login, but not "locked" (sshd refuses locked
            // accounts even for keys).
            cmd.args([
                "--shell",
                &args.shell,
                "--password",
                "*",
                "--comment",
                "Neurox user",
                name,
            ]);
            run_cmd(&mut cmd)?;
            tracing::info!(user = %name, groups = %group_list, "user created");
        }
    }
    User::from_name(name)?.with_context(|| format!("user {name} missing after creation"))
}

fn install_keys(config: &SystemConfig, user: &nix::unistd::User) -> anyhow::Result<()> {
    let mut wanted = config.user.ssh_keys.clone();
    if let Some(id) = &config.user.github {
        match github_keys(id) {
            Ok(found) if found.is_empty() => {
                tracing::warn!(github = %id, "GitHub lists no public keys for this account")
            }
            Ok(found) => {
                tracing::info!(github = %id, count = found.len(), "fetched GitHub keys");
                wanted.extend(found);
            }
            Err(e) => {
                tracing::warn!(github = %id, error = %format!("{e:#}"), "could not fetch GitHub keys")
            }
        }
    }
    if wanted.is_empty() {
        tracing::warn!(user = %user.name, "no SSH keys in neurox.toml; nobody can log in over SSH yet");
        return Ok(());
    }
    let ssh_dir = user.dir.join(".ssh");
    match std::fs::symlink_metadata(&ssh_dir) {
        Ok(m) if m.is_dir() => {}
        Ok(_) => bail!("{} is not a directory", ssh_dir.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => std::fs::create_dir(&ssh_dir)?,
        Err(e) => return Err(e.into()),
    }
    std::fs::set_permissions(&ssh_dir, std::fs::Permissions::from_mode(0o700))?;
    std::os::unix::fs::chown(&ssh_dir, Some(user.uid.as_raw()), Some(user.gid.as_raw()))?;
    let file = ssh_dir.join("authorized_keys");
    let existing = match std::fs::symlink_metadata(&file) {
        Ok(m) if m.is_file() => std::fs::read_to_string(&file)?,
        Ok(_) => bail!("{} is not a regular file", file.display()),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => String::new(),
        Err(e) => return Err(e.into()),
    };
    let merged = keys::merge_authorized_keys(&existing, &wanted);
    write_if_changed(&file, merged.as_bytes(), 0o600)?;
    std::os::unix::fs::chown(&file, Some(user.uid.as_raw()), Some(user.gid.as_raw()))?;
    tracing::info!(user = %user.name, keys = wanted.len(), "SSH keys installed");
    Ok(())
}

fn github_keys(id: &str) -> anyhow::Result<Vec<String>> {
    // HTTPS needs TLS; curl is part of the system closure.
    let url = format!("https://github.com/{id}.keys");
    let out = run_cmd(Command::new("curl").args([
        "--fail",
        "--silent",
        "--show-error",
        "--location",
        "--max-time",
        "15",
        "--retry",
        "2",
        "--proto",
        "=https",
        &url,
    ]))?;
    Ok(keys::parse_github_keys(&out))
}

fn set_hostname(name: &str) {
    match run_cmd(Command::new("hostnamectl").args(["set-hostname", name])) {
        Ok(_) => tracing::info!(hostname = %name, "host name set"),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "hostnamectl failed; writing /etc/hostname");
            let written = write_if_changed(
                Path::new("/etc/hostname"),
                format!("{name}\n").as_bytes(),
                0o644,
            )
            .map_err(anyhow::Error::from)
            .and_then(|_| run_cmd(Command::new("hostname").arg(name)).map(drop));
            if let Err(e) = written {
                tracing::warn!(error = %format!("{e:#}"), "could not set the host name");
            }
        }
    }
}

fn apply_agentd(args: &Args, config: &SystemConfig) -> anyhow::Result<()> {
    let local = config.agentd_local();
    let mut text = String::from(
        "# Written by neurox-firstboot from neurox.toml (docs/decisions/0012).\n\
         # Layered over /etc/neurox/agentd.toml; change with care.\n",
    );
    text.push_str(&toml::to_string(&local).context("encoding agentd settings")?);
    let changed = write_if_changed(&args.agentd_local, text.as_bytes(), 0o644)
        .with_context(|| format!("writing {}", args.agentd_local.display()))?;
    if changed {
        tracing::info!(path = %args.agentd_local.display(), "agentd settings written; restarting agentd");
        run_cmd(Command::new("systemctl").args(["try-restart", &args.agentd_unit]))?;
    }
    let Some(agent) = &config.agent.default else {
        return Ok(());
    };
    let rt = tokio::runtime::Builder::new_current_thread()
        .enable_all()
        .build()?;
    let entry = rt
        .block_on(neurox_provision::agentd::call_when_up::<ConfigSet>(
            &args.socket,
            ConfigSetParams {
                key: "agent.default".to_owned(),
                value: agent.clone(),
            },
            Duration::from_secs(90),
        ))
        .context("setting agent.default")?;
    tracing::info!(value = %entry.value, "agent.default set");
    Ok(())
}
