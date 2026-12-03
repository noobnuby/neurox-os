//! The system side of updates: build, snapshot, install as a one-shot boot
//! entry, roll back. Every command goes through a [`Runner`].

use std::path::{Component, Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use neurox_core::api::{error_code, RollbackInfo};
use neurox_core::rpc::RpcError;

use super::boot::{self, BootEntry, Generation};
use super::{update_dir, write_json, Pending, UpdateConfig, PENDING_FILE};
use crate::deps::Runner;
use crate::util::failed;

/// File system locations, overridable for tests.
#[derive(Debug, Clone)]
pub struct SystemPaths {
    /// `/run/current-system`.
    pub current_system: PathBuf,
    /// efivarfs, `/sys/firmware/efi/efivars`.
    pub efivars: PathBuf,
    /// `<state_dir>/update`: files shared with the boot check.
    pub update_dir: PathBuf,
    /// The Nix store; `--system` must be a path in it.
    pub store_dir: PathBuf,
    /// The root file system that is snapshotted.
    pub root: PathBuf,
}

impl SystemPaths {
    pub fn new(state_dir: &Path) -> Self {
        Self {
            current_system: PathBuf::from("/run/current-system"),
            efivars: PathBuf::from("/sys/firmware/efi/efivars"),
            update_dir: update_dir(state_dir),
            store_dir: PathBuf::from("/nix/store"),
            root: PathBuf::from("/"),
        }
    }

    pub fn pending(&self) -> PathBuf {
        self.update_dir.join(PENDING_FILE)
    }

    pub fn last_check(&self) -> PathBuf {
        self.update_dir.join(super::CHECK_FILE)
    }
}

/// A system installed as a one-shot boot entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Installed {
    pub generation: u64,
    pub entry: String,
    /// The default entry, kept while the new one is tried.
    pub previous_entry: String,
    /// Root snapshot taken before switching (`None`: not btrfs).
    pub snapshot: Option<String>,
}

/// What `sys update` installs.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Source {
    /// A system that is already built.
    System(PathBuf),
    /// `<flake>#nixosConfigurations."<host>".config.system.build.toplevel`.
    Flake(String),
}

/// How long a reboot waits so the reply reaches the client first.
pub const REBOOT_DELAY: Duration = Duration::from_secs(2);

const NIX_FEATURES: [&str; 2] = ["--extra-experimental-features", "nix-command flakes"];

fn unsupported(message: impl Into<String>) -> RpcError {
    RpcError::new(error_code::FAILED, message)
}

fn invalid(message: impl Into<String>) -> RpcError {
    RpcError::new(RpcError::INVALID_PARAMS, message)
}

/// Checks a flake reference given to `nix build` (no option injection, no
/// attribute part: the attribute is ours).
pub fn validate_flake(flake: &str) -> Result<(), RpcError> {
    if flake.is_empty()
        || flake.starts_with('-')
        || flake.contains('#')
        || flake.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err(invalid(format!(
            "invalid flake reference {flake:?} (give the flake without `#attribute`)"
        )));
    }
    Ok(())
}

/// Checks a host name used as `nixosConfigurations.<host>`.
pub fn validate_host(host: &str) -> Result<(), RpcError> {
    if host.is_empty()
        || !host
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'_' || b == b'.')
    {
        return Err(invalid(format!("invalid host name {host:?}")));
    }
    Ok(())
}

/// The flake output attribute of the system.
pub fn toplevel_attr(flake: &str, host: &str) -> String {
    format!("{flake}#nixosConfigurations.\"{host}\".config.system.build.toplevel")
}

pub struct Updater {
    runner: Arc<dyn Runner>,
    pub cfg: UpdateConfig,
    pub paths: SystemPaths,
}

impl Updater {
    pub fn new(runner: Arc<dyn Runner>, cfg: UpdateConfig, paths: SystemPaths) -> Self {
        Self { runner, cfg, paths }
    }

    async fn run(&self, program: &str, args: &[&str]) -> Result<String, RpcError> {
        let args: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
        self.runner.run(program, &args).await
    }

    // --------------------------------------------------------- reading

    pub fn generations(&self) -> Result<Vec<Generation>, RpcError> {
        boot::list_generations(&self.cfg.profile)
            .map_err(|e| failed(format!("reading {}: {e}", self.cfg.profile.display())))
    }

    /// The running system and its generation (if it is one).
    pub fn current(&self) -> Result<(PathBuf, Option<u64>), RpcError> {
        let system = std::fs::read_link(&self.paths.current_system).map_err(|e| {
            failed(format!(
                "reading {}: {e}",
                self.paths.current_system.display()
            ))
        })?;
        let generation = boot::generation_of(&self.generations()?, &system);
        Ok((system, generation))
    }

    /// The running generation, `None` if it cannot be told.
    pub fn current_generation(&self) -> Option<u64> {
        self.current().ok().and_then(|(_, g)| g)
    }

    pub async fn boot_entries(&self) -> Result<Vec<BootEntry>, RpcError> {
        let out = self
            .run("bootctl", &["list", "--json=short", "--no-pager"])
            .await?;
        boot::parse_entries(&out).map_err(|e| failed(format!("bootctl list: {e}")))
    }

    /// The entry systemd-boot booted.
    pub fn booted_entry_var(&self) -> Option<String> {
        let bytes =
            std::fs::read(boot::loader_var(&self.paths.efivars, "LoaderEntrySelected")).ok()?;
        boot::parse_efi_string(&bytes)
    }

    /// A/B updates need systemd-boot on EFI.
    pub async fn check_supported(&self) -> Result<Vec<BootEntry>, RpcError> {
        if !self.paths.efivars.is_dir() {
            return Err(unsupported(
                "A/B updates need an EFI system booted with systemd-boot (no EFI variables here)",
            ));
        }
        let entries = self
            .boot_entries()
            .await
            .map_err(|e| unsupported(format!("A/B updates need systemd-boot: {}", e.message)))?;
        if !entries
            .iter()
            .any(|e| boot::entry_generation(&e.id).is_some())
        {
            return Err(unsupported(
                "A/B updates need systemd-boot with NixOS boot entries; none found",
            ));
        }
        Ok(entries)
    }

    /// Checks a `--system` path: a NixOS system in the Nix store.
    pub fn validate_system(&self, path: &Path) -> Result<PathBuf, RpcError> {
        let inside = path.is_absolute()
            && path.starts_with(&self.paths.store_dir)
            && path
                .components()
                .all(|c| matches!(c, Component::RootDir | Component::Normal(_)));
        if !inside {
            return Err(invalid(format!(
                "{} is not a path in {}",
                path.display(),
                self.paths.store_dir.display()
            )));
        }
        if !path.join("bin/switch-to-configuration").is_file() {
            return Err(invalid(format!(
                "{} is not a NixOS system (no bin/switch-to-configuration)",
                path.display()
            )));
        }
        Ok(path.to_path_buf())
    }

    // -------------------------------------------------------- building

    /// Builds the system of `flake` and returns its store path.
    pub async fn build(&self, flake: &str) -> Result<PathBuf, RpcError> {
        validate_flake(flake)?;
        validate_host(&self.cfg.host)?;
        let attr = toplevel_attr(flake, &self.cfg.host);
        let mut args: Vec<&str> = NIX_FEATURES.to_vec();
        args.extend(["build", "--no-link", "--print-out-paths", &attr]);
        tracing::info!(%attr, "building the new system");
        let out = self.run("nix", &args).await?;
        let path = out
            .lines()
            .rev()
            .map(str::trim)
            .find(|l| !l.is_empty())
            .ok_or_else(|| failed("nix build printed no store path"))?;
        self.validate_system(Path::new(path))
    }

    pub async fn resolve(&self, source: &Source) -> Result<PathBuf, RpcError> {
        match source {
            Source::System(path) => self.validate_system(path),
            Source::Flake(flake) => self.build(flake).await,
        }
    }

    // -------------------------------------------------------- snapshot

    /// Takes a read-only snapshot of the root subvolume and keeps the newest
    /// `keep_snapshots`. `None` (with a warning) where `/` is not btrfs.
    pub async fn snapshot_root(
        &self,
        generation: u64,
        now: i64,
    ) -> Result<Option<String>, RpcError> {
        let root = self.paths.root.to_string_lossy().into_owned();
        let fstype = self.run("stat", &["-f", "-c", "%T", &root]).await?;
        if fstype.trim() != "btrfs" {
            tracing::warn!(
                fstype = fstype.trim(),
                "root is not btrfs; no snapshot before the update"
            );
            return Ok(None);
        }
        let dir = &self.cfg.snapshot_dir;
        std::fs::create_dir_all(dir)
            .map_err(|e| failed(format!("creating {}: {e}", dir.display())))?;
        let name = boot::snapshot_name(generation, now);
        let dest = dir.join(&name).to_string_lossy().into_owned();
        self.run("btrfs", &["subvolume", "snapshot", "-r", &root, &dest])
            .await?;
        tracing::info!(snapshot = %dest, "root snapshot taken");
        let names: Vec<String> = std::fs::read_dir(dir)
            .map_err(|e| failed(format!("reading {}: {e}", dir.display())))?
            .filter_map(Result::ok)
            .map(|e| e.file_name().to_string_lossy().into_owned())
            .collect();
        for old in boot::snapshots_to_delete(&names, self.cfg.keep_snapshots.max(1)) {
            let path = dir.join(&old).to_string_lossy().into_owned();
            if let Err(e) = self.run("btrfs", &["subvolume", "delete", &path]).await {
                tracing::warn!(snapshot = %path, error = %e.message, "cannot delete old root snapshot");
            }
        }
        Ok(Some(name))
    }

    // --------------------------------------------------------- install

    pub async fn set_default(&self, entry: &str) -> Result<(), RpcError> {
        self.run("bootctl", &["set-default", entry]).await.map(drop)
    }

    pub async fn set_oneshot(&self, entry: &str) -> Result<(), RpcError> {
        self.run("bootctl", &["set-oneshot", entry]).await.map(drop)
    }

    /// Points the profile back at `generation` (keeps the others).
    pub async fn switch_profile(&self, generation: u64) -> Result<(), RpcError> {
        let profile = self.cfg.profile.to_string_lossy().into_owned();
        let generation = generation.to_string();
        self.run(
            "nix-env",
            &["-p", &profile, "--switch-generation", &generation],
        )
        .await
        .map(drop)
    }

    /// Installs `system` as a new generation and boot entry that boots once;
    /// the running generation stays the default. Snapshots `/` first.
    pub async fn install(
        &self,
        system: &Path,
        current_generation: u64,
        now: i64,
    ) -> Result<Installed, RpcError> {
        let entries = self.check_supported().await?;
        let booted = boot::selected_entry(&entries, self.booted_entry_var());
        let previous_entry =
            boot::entry_for_generation(&entries, current_generation, booted.as_deref())
                .ok_or_else(|| {
                    failed(format!(
                        "no boot entry for the running generation {current_generation}"
                    ))
                })?;

        let snapshot = self.snapshot_root(current_generation, now).await?;

        let profile = self.cfg.profile.to_string_lossy().into_owned();
        let system_str = system.to_string_lossy().into_owned();
        self.run("nix-env", &["-p", &profile, "--set", &system_str])
            .await?;
        let generation = boot::generation_of(&self.generations()?, system).ok_or_else(|| {
            failed(format!(
                "{system_str} did not become a generation of {profile}"
            ))
        })?;
        tracing::info!(generation, system = %system_str, "new generation registered");

        let result = self
            .activate_boot(system, generation, &previous_entry, now)
            .await;
        if let Err(e) = &result {
            // Leave the machine as it was: old generation, old default.
            if let Err(e) = self.switch_profile(current_generation).await {
                tracing::warn!(error = %e.message, "cannot point the profile back");
            }
            if let Err(e) = self.set_default(&previous_entry).await {
                tracing::warn!(error = %e.message, "cannot restore the default boot entry");
            }
            tracing::warn!(error = %e.message, "installing the new system failed");
        }
        let entry = result?;
        Ok(Installed {
            generation,
            entry,
            previous_entry,
            snapshot,
        })
    }

    async fn activate_boot(
        &self,
        system: &Path,
        generation: u64,
        previous_entry: &str,
        now: i64,
    ) -> Result<String, RpcError> {
        let switch = system
            .join("bin/switch-to-configuration")
            .to_string_lossy()
            .into_owned();
        self.run(&switch, &["boot"]).await?;
        let entries = self.boot_entries().await?;
        let entry = boot::entry_for_generation(&entries, generation, None)
            .ok_or_else(|| failed(format!("no boot entry for the new generation {generation}")))?;
        // `switch-to-configuration boot` made the new entry the loader.conf
        // default; the EFI variable takes precedence and keeps the old one.
        self.set_default(previous_entry).await?;
        let pending = Pending {
            entry: entry.clone(),
            generation,
            previous_entry: previous_entry.to_owned(),
            ts: now,
        };
        write_json(&self.paths.pending(), &pending)
            .map_err(|e| failed(format!("writing {}: {e}", self.paths.pending().display())))?;
        self.set_oneshot(&entry).await?;
        Ok(entry)
    }

    // -------------------------------------------------------- rollback

    /// Makes the generation before the running one the default.
    pub async fn rollback(&self) -> Result<(RollbackInfo, String), RpcError> {
        let (_, current) = self.current()?;
        let current = current.ok_or_else(|| {
            failed("the running system is not a generation of the system profile")
        })?;
        let previous =
            boot::previous_generation(&self.generations()?, current).ok_or_else(|| {
                RpcError::new(
                    error_code::INVALID_STATE,
                    format!("generation {current} is the oldest; there is nothing to roll back to"),
                )
            })?;
        let entries = self.check_supported().await?;
        let entry = boot::entry_for_generation(&entries, previous, None)
            .ok_or_else(|| failed(format!("no boot entry for generation {previous}")))?;
        self.set_default(&entry).await?;
        // A pending trial of an update must not boot instead.
        if let Err(e) = self.run("bootctl", &["set-oneshot", ""]).await {
            tracing::warn!(error = %e.message, "cannot clear the one-shot boot entry");
        }
        if let Err(e) = std::fs::remove_file(self.paths.pending()) {
            if e.kind() != std::io::ErrorKind::NotFound {
                tracing::warn!(error = %e, "cannot remove the pending update");
            }
        }
        if let Err(e) = self.switch_profile(previous).await {
            tracing::warn!(error = %e.message, "cannot point the profile at the previous generation");
        }
        Ok((
            RollbackInfo {
                from_generation: current,
                to_generation: previous,
                reboot_required: true,
            },
            entry,
        ))
    }

    /// `systemctl reboot` after [`REBOOT_DELAY`], so the reply is sent first.
    pub fn reboot_soon(&self) {
        let runner = self.runner.clone();
        tokio::spawn(async move {
            tokio::time::sleep(REBOOT_DELAY).await;
            tracing::info!("rebooting");
            if let Err(e) = runner.run("systemctl", &["reboot".to_owned()]).await {
                tracing::error!(error = %e.message, "reboot failed");
            }
        });
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use crate::deps::RunFuture;
    use std::sync::Mutex;

    type TestResult = Result<(), Box<dyn std::error::Error>>;

    /// A fake machine: systemd-boot entries, the system profile and the
    /// commands that change them.
    pub struct FakeMachine {
        pub calls: Mutex<Vec<String>>,
        pub entries: Mutex<Vec<String>>,
        pub profile: PathBuf,
        pub fstype: String,
        /// Programs (first word of the call) that fail.
        pub failing: Vec<String>,
    }

    impl FakeMachine {
        pub fn calls(&self) -> Vec<String> {
            self.calls.lock().map(|c| c.clone()).unwrap_or_default()
        }
    }

    impl Runner for FakeMachine {
        fn run(&self, program: &str, args: &[String]) -> RunFuture {
            let call = std::iter::once(program.to_owned())
                .chain(args.iter().cloned())
                .collect::<Vec<_>>()
                .join(" ");
            if let Ok(mut calls) = self.calls.lock() {
                calls.push(call.clone());
            }
            let fail = self.failing.iter().any(|f| call.starts_with(f.as_str()));
            let result = if fail {
                Err(failed(format!("{program} failed")))
            } else {
                self.respond(program, args)
            };
            Box::pin(async move { result })
        }
    }

    impl FakeMachine {
        fn respond(&self, program: &str, args: &[String]) -> Result<String, RpcError> {
            let args: Vec<&str> = args.iter().map(String::as_str).collect();
            match (program, args.as_slice()) {
                ("bootctl", ["list", ..]) => {
                    let entries = self.entries.lock().map_err(|_| failed("lock"))?;
                    let list: Vec<serde_json::Value> = entries
                        .iter()
                        .map(|id| serde_json::json!({ "id": id }))
                        .collect();
                    Ok(serde_json::Value::Array(list).to_string())
                }
                ("nix-env", ["-p", _, "--set", system]) => {
                    let dir = self.profile.parent().ok_or_else(|| failed("no dir"))?;
                    let next = boot::list_generations(&self.profile)
                        .map_err(|e| failed(e.to_string()))?
                        .last()
                        .map_or(1, |g| g.number + 1);
                    std::os::unix::fs::symlink(system, dir.join(format!("system-{next}-link")))
                        .map_err(|e| failed(e.to_string()))?;
                    Ok(String::new())
                }
                (p, ["boot"]) if p.ends_with("/bin/switch-to-configuration") => {
                    let n = boot::list_generations(&self.profile)
                        .map_err(|e| failed(e.to_string()))?
                        .last()
                        .map_or(0, |g| g.number);
                    self.entries
                        .lock()
                        .map_err(|_| failed("lock"))?
                        .push(format!("nixos-generation-{n}.conf"));
                    Ok(String::new())
                }
                ("stat", _) => Ok(format!("{}\n", self.fstype)),
                ("btrfs", ["subvolume", "snapshot", "-r", _, dest]) => {
                    std::fs::create_dir(dest).map_err(|e| failed(e.to_string()))?;
                    Ok(String::new())
                }
                ("nix", _) => Ok("warning: something\n/nix/store/built-system\n".to_owned()),
                _ => Ok(String::new()),
            }
        }
    }

    pub struct Fixture {
        pub dir: tempfile::TempDir,
        pub machine: Arc<FakeMachine>,
        pub updater: Updater,
        pub good: PathBuf,
        pub base: PathBuf,
    }

    /// Generation 1 (`base`) running and booted; `good` built in the store.
    pub fn fixture(fstype: &str, failing: &[&str]) -> Result<Fixture, Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let root = dir.path();
        let store = root.join("store");
        let base = store.join("aaa-nixos-system-base");
        let good = store.join("bbb-nixos-system-good");
        for system in [&base, &good] {
            std::fs::create_dir_all(system.join("bin"))?;
            std::fs::write(system.join("bin/switch-to-configuration"), "")?;
        }
        let profiles = root.join("profiles");
        std::fs::create_dir_all(&profiles)?;
        std::os::unix::fs::symlink(&base, profiles.join("system-1-link"))?;
        std::os::unix::fs::symlink(&base, root.join("current-system"))?;
        let efivars = root.join("efivars");
        std::fs::create_dir_all(&efivars)?;
        let mut var = vec![6, 0, 0, 0];
        for u in "nixos-generation-1.conf".encode_utf16().chain([0]) {
            var.extend_from_slice(&u.to_le_bytes());
        }
        std::fs::write(boot::loader_var(&efivars, "LoaderEntrySelected"), var)?;
        let machine = Arc::new(FakeMachine {
            calls: Mutex::new(Vec::new()),
            entries: Mutex::new(vec![
                "nixos-generation-1.conf".to_owned(),
                "auto-reboot-to-firmware-setup".to_owned(),
            ]),
            profile: profiles.join("system"),
            fstype: fstype.to_owned(),
            failing: failing.iter().map(|s| (*s).to_owned()).collect(),
        });
        let cfg = UpdateConfig {
            profile: profiles.join("system"),
            snapshot_dir: root.join("snapshots"),
            ..UpdateConfig::default()
        };
        let paths = SystemPaths {
            current_system: root.join("current-system"),
            efivars,
            update_dir: root.join("state/update"),
            store_dir: store,
            root: PathBuf::from("/"),
        };
        let updater = Updater::new(machine.clone(), cfg, paths);
        Ok(Fixture {
            dir,
            machine,
            updater,
            good,
            base,
        })
    }

    #[tokio::test]
    async fn installs_as_one_shot_and_keeps_the_default() -> TestResult {
        let f = fixture("ext2/ext3", &[])?;
        assert_eq!(f.updater.current()?, (f.base.clone(), Some(1)));
        let installed = f.updater.install(&f.good, 1, 1000).await?;
        assert_eq!(
            installed,
            Installed {
                generation: 2,
                entry: "nixos-generation-2.conf".into(),
                previous_entry: "nixos-generation-1.conf".into(),
                snapshot: None,
            }
        );
        let calls = f.machine.calls();
        let pos = |needle: &str| calls.iter().position(|c| c == needle);
        let switch = format!("{}/bin/switch-to-configuration boot", f.good.display());
        let set = format!(
            "nix-env -p {} --set {}",
            f.updater.cfg.profile.display(),
            f.good.display()
        );
        let order = [
            pos(&set),
            pos(&switch),
            pos("bootctl set-default nixos-generation-1.conf"),
            pos("bootctl set-oneshot nixos-generation-2.conf"),
        ];
        assert!(order.iter().all(Option::is_some), "{calls:#?}");
        assert!(order.windows(2).all(|w| w[0] < w[1]), "{calls:#?}");
        // Not btrfs: no snapshot.
        assert!(!calls.iter().any(|c| c.starts_with("btrfs")), "{calls:#?}");
        let pending: Pending =
            super::super::read_json(&f.updater.paths.pending()).ok_or("no pending file")?;
        assert_eq!(pending.entry, "nixos-generation-2.conf");
        assert_eq!(pending.previous_entry, "nixos-generation-1.conf");
        assert_eq!(pending.generation, 2);
        Ok(())
    }

    #[tokio::test]
    async fn snapshots_btrfs_roots_and_keeps_three() -> TestResult {
        let f = fixture("btrfs", &[])?;
        let snaps = &f.updater.cfg.snapshot_dir;
        std::fs::create_dir_all(snaps)?;
        for name in [
            "system-1-10",
            "system-1-20",
            "system-1-30",
            "system-1-40",
            "unrelated",
        ] {
            std::fs::create_dir(snaps.join(name))?;
        }
        let installed = f.updater.install(&f.good, 1, 1000).await?;
        assert_eq!(installed.snapshot.as_deref(), Some("system-1-1000"));
        let calls = f.machine.calls();
        assert!(calls.contains(&format!(
            "btrfs subvolume snapshot -r / {}",
            snaps.join("system-1-1000").display()
        )));
        // 1000, 40 and 30 stay; the two oldest go.
        assert!(!calls.iter().any(|c| c.ends_with("system-1-30")));
        assert!(calls.contains(&format!(
            "btrfs subvolume delete {}",
            snaps.join("system-1-10").display()
        )));
        assert!(calls.contains(&format!(
            "btrfs subvolume delete {}",
            snaps.join("system-1-20").display()
        )));
        assert!(!calls.iter().any(|c| c.contains("unrelated")));
        Ok(())
    }

    #[tokio::test]
    async fn failed_activation_restores_profile_and_default() -> TestResult {
        let f = fixture("ext2/ext3", &[])?;
        // `failing` matches calls that start with the text: make the switch fail.
        let switch_prefix = format!("{}/bin/switch-to-configuration", f.good.display());
        let machine = Arc::new(FakeMachine {
            calls: Mutex::new(Vec::new()),
            entries: Mutex::new(vec!["nixos-generation-1.conf".to_owned()]),
            profile: f.machine.profile.clone(),
            fstype: "ext2/ext3".into(),
            failing: vec![switch_prefix],
        });
        let updater = Updater::new(
            machine.clone(),
            f.updater.cfg.clone(),
            f.updater.paths.clone(),
        );
        let err = updater
            .install(&f.good, 1, 1000)
            .await
            .err()
            .ok_or("expected failure")?;
        assert_eq!(err.code, error_code::FAILED);
        let calls = machine.calls();
        assert!(
            calls.iter().any(|c| c.ends_with("--switch-generation 1")),
            "{calls:#?}"
        );
        assert!(calls.contains(&"bootctl set-default nixos-generation-1.conf".to_owned()));
        assert!(!calls.iter().any(|c| c.starts_with("bootctl set-oneshot")));
        assert!(!updater.paths.pending().exists());
        Ok(())
    }

    #[tokio::test]
    async fn needs_systemd_boot() -> TestResult {
        let f = fixture("ext2/ext3", &["bootctl list"])?;
        let err = f
            .updater
            .install(&f.good, 1, 1)
            .await
            .err()
            .ok_or("expected failure")?;
        assert!(err.message.contains("systemd-boot"), "{}", err.message);
        std::fs::remove_dir_all(&f.updater.paths.efivars)?;
        let err = f
            .updater
            .check_supported()
            .await
            .err()
            .ok_or("expected failure")?;
        assert!(err.message.contains("EFI"), "{}", err.message);
        Ok(())
    }

    #[tokio::test]
    async fn validates_sources() -> TestResult {
        let f = fixture("ext2/ext3", &[])?;
        assert_eq!(f.updater.validate_system(&f.good)?, f.good);
        for bad in [
            PathBuf::from("/etc"),
            f.good.join("../aaa-nixos-system-base"),
            f.dir.path().join("store/missing"),
            PathBuf::from("relative"),
        ] {
            let err = f
                .updater
                .validate_system(&bad)
                .err()
                .ok_or("expected failure")?;
            assert_eq!(err.code, RpcError::INVALID_PARAMS, "{}", bad.display());
        }
        assert!(validate_flake("github:me/os").is_ok());
        assert!(validate_flake("/etc/nixos").is_ok());
        for bad in ["", "--impure", "github:me/os#x", "a b"] {
            assert!(validate_flake(bad).is_err(), "{bad}");
        }
        assert!(validate_host("neurox").is_ok());
        assert!(validate_host("a\"b").is_err());
        assert_eq!(
            toplevel_attr("github:me/os", "box"),
            "github:me/os#nixosConfigurations.\"box\".config.system.build.toplevel"
        );
        // The fake nix prints a path outside the fixture store: rejected.
        let err = f
            .updater
            .build("github:me/os")
            .await
            .err()
            .ok_or("expected failure")?;
        assert_eq!(err.code, RpcError::INVALID_PARAMS);
        let calls = f.machine.calls();
        assert!(calls.iter().any(|c| c.starts_with("nix --extra-experimental-features nix-command flakes build --no-link --print-out-paths github:me/os#nixosConfigurations.\"neurox\"")), "{calls:#?}");
        Ok(())
    }

    #[tokio::test]
    async fn rolls_back_to_the_previous_generation() -> TestResult {
        let f = fixture("ext2/ext3", &[])?;
        let err = f.updater.rollback().await.err().ok_or("expected failure")?;
        assert_eq!(err.code, error_code::INVALID_STATE);

        f.updater.install(&f.good, 1, 1000).await?;
        // Boot into generation 2.
        let link = &f.updater.paths.current_system;
        std::fs::remove_file(link)?;
        std::os::unix::fs::symlink(&f.good, link)?;
        assert_eq!(f.updater.current_generation(), Some(2));

        let (info, entry) = f.updater.rollback().await?;
        assert_eq!((info.from_generation, info.to_generation), (2, 1));
        assert_eq!(entry, "nixos-generation-1.conf");
        let calls = f.machine.calls();
        let last: Vec<&String> = calls.iter().rev().take(3).collect();
        assert!(
            last.iter().any(|c| c.ends_with("--switch-generation 1")),
            "{calls:#?}"
        );
        assert!(
            calls.contains(&"bootctl set-oneshot ".to_owned()),
            "{calls:#?}"
        );
        assert!(!f.updater.paths.pending().exists());
        Ok(())
    }
}
