//! Screen snapshots (ratatui's test backend, both languages) and the state
//! machine driven by key presses against a fake machine.

use std::path::PathBuf;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use crossterm::event::{KeyCode, KeyEvent, KeyModifiers};
use neurox_provision::install::{
    InstallError, InstallPlan, Progress, RemoteSession, Reporter, Step,
};
use ratatui::backend::TestBackend;
use ratatui::Terminal;

use crate::app::{App, KeysFocus, Options, Screen};
use crate::credential::Agent;
use crate::i18n::{Lang, Msg};
use crate::keys::TEST_KEY;
use crate::platform::{LogDevice, Platform};
use crate::sysinfo::{BootMode, Detected, DiskInfo, Interface, NetInfo, Partition, SystemInfo};

const SECRET: &str = "sk-ant-oat01-SECRETSECRETSECRET";

#[derive(Default)]
struct Fake {
    no_network: bool,
    invalid: Option<String>,
    fail: Option<(Step, String)>,
    log: Mutex<Vec<String>>,
    validated: Mutex<Vec<InstallPlan>>,
    rebooted: Mutex<bool>,
    saved: Mutex<Vec<String>>,
}

fn disk(path: &str, size: u64, model: &str, in_use: bool) -> DiskInfo {
    DiskInfo {
        path: path.into(),
        size,
        model: model.into(),
        in_use,
        partitions: Vec::new(),
        detected: Vec::new(),
    }
}

impl Platform for Fake {
    fn system_info(&self) -> SystemInfo {
        let mut win = disk("/dev/sdb", 256_000_000_000, "Samsung SSD", false);
        win.partitions = vec![Partition {
            name: "sdb1".into(),
            size: 255_000_000_000,
            fstype: Some("ntfs".into()),
            label: None,
        }];
        win.detected = vec![Detected::Windows];
        SystemInfo {
            boot: Some(BootMode::Uefi),
            memory: Some(4 * 1024 * 1024 * 1024),
            disks: vec![
                disk("/dev/sr0", 1_000_000_000, "QEMU DVD-ROM", true),
                disk("/dev/sda", 8_000_000_000, "small", false),
                win,
                disk("/dev/vda", 64_000_000_000, "VirtIO", false),
            ],
            net: if self.no_network {
                NetInfo::default()
            } else {
                NetInfo {
                    interfaces: vec![Interface {
                        name: "ens18".into(),
                        up: true,
                        addresses: vec!["192.168.1.20/24".into()],
                    }],
                    gateway: Some("192.168.1.1".into()),
                    dns: vec!["192.168.1.1".into()],
                }
            },
        }
    }

    fn time_zones(&self) -> Vec<String> {
        [
            "America/New_York",
            "Asia/Seoul",
            "Asia/Tokyo",
            "Europe/Berlin",
            "UTC",
        ]
        .map(String::from)
        .to_vec()
    }

    fn github_keys(&self, id: &str) -> Result<Vec<String>, String> {
        match id {
            "octocat" => Ok(vec![TEST_KEY.to_owned(), "garbage".to_owned()]),
            "nokeys" => Ok(Vec::new()),
            _ => Err("404".into()),
        }
    }

    fn enable_remote_session(&self) -> Result<RemoteSession, String> {
        Ok(RemoteSession {
            addresses: vec!["192.168.1.20".into()],
            user: "nixos".into(),
            password: "K7QM-2XPA".into(),
        })
    }

    fn default_system(&self) -> PathBuf {
        PathBuf::from("/nix/store/xxx-system")
    }

    fn validate(&self, plan: &InstallPlan) -> Result<(), String> {
        if let Ok(mut v) = self.validated.lock() {
            v.push(plan.clone());
        }
        match &self.invalid {
            Some(e) => Err(e.clone()),
            None => Ok(()),
        }
    }

    fn install(&self, plan: &InstallPlan, report: &mut dyn Reporter) -> Result<(), InstallError> {
        for step in Step::ALL {
            report.report(Progress::Started(step));
            report.report(Progress::Fraction(0.5));
            report.report(Progress::Log(format!(
                "working on {step:?} of {}",
                plan.disk
            )));
            if let Some(cred) = &plan.credential {
                // A careless engine line: the screen must not show it.
                report.report(Progress::Log(format!("token={}", cred.expose())));
            }
            if let Some((failing, message)) = &self.fail {
                if *failing == step {
                    return Err(InstallError::Step {
                        step,
                        message: message.clone(),
                    });
                }
            }
            report.report(Progress::Finished(step));
        }
        Ok(())
    }

    fn log_line(&self, line: &str) {
        if let Ok(mut log) = self.log.lock() {
            log.push(line.to_owned());
        }
    }

    fn log_devices(&self, _exclude: &str) -> Result<Vec<LogDevice>, String> {
        Ok(vec![LogDevice {
            path: "/dev/sdc1".into(),
            label: Some("STICK".into()),
            size: 8_000_000_000,
        }])
    }

    fn save_log(&self, device: &LogDevice) -> Result<String, String> {
        if let Ok(mut s) = self.saved.lock() {
            s.push(device.path.clone());
        }
        Ok("neurox-install-1.log".into())
    }

    fn reboot_into_installed(&self, _plan: &InstallPlan) -> Result<(), String> {
        if let Ok(mut r) = self.rebooted.lock() {
            *r = true;
        }
        Ok(())
    }
}

fn app_with(fake: Fake, cjk: bool) -> (App, Arc<Fake>) {
    let fake = Arc::new(fake);
    let platform: Arc<dyn Platform> = fake.clone();
    (App::new(platform, Options { cjk, ascii: false }), fake)
}

fn press(app: &mut App, code: KeyCode) {
    app.on_key(KeyEvent::new(code, KeyModifiers::NONE));
    app.run_pending();
    app.tick();
}

fn enter(app: &mut App) {
    press(app, KeyCode::Enter);
}

fn type_text(app: &mut App, text: &str) {
    for c in text.chars() {
        press(app, KeyCode::Char(c));
    }
}

fn render(app: &App) -> String {
    render_size(app, 80, 25)
}

fn render_size(app: &App, w: u16, h: u16) -> String {
    let Ok(mut terminal) = Terminal::new(TestBackend::new(w, h));
    if let Err(e) = terminal.draw(|f| crate::ui::draw(f, app)) {
        panic!("draw: {e}");
    }
    let buffer = terminal.backend().buffer();
    let mut out = String::new();
    for y in 0..buffer.area.height {
        let mut x = 0;
        while x < buffer.area.width {
            let symbol = buffer[(x, y)].symbol();
            out.push_str(symbol);
            // A wide character (Hangul) covers the next cell too.
            x += ratatui::text::Span::raw(symbol).width().max(1) as u16;
        }
        out.push('\n');
    }
    out
}

fn assert_shows(screen: &str, texts: &[&str]) {
    for t in texts {
        assert!(screen.contains(t), "{t:?} not on screen:\n{screen}");
    }
}

/// Goes from the language screen to `target` with defaults (one key added).
fn walk_to(app: &mut App, target: Screen) {
    for _ in 0..30 {
        if app.screen == target {
            return;
        }
        if app.screen == Screen::Keys && app.keys.is_empty() {
            app.on_paste(TEST_KEY);
            enter(app);
            assert_eq!(app.keys.len(), 1, "{:?}", app.note);
        }
        enter(app);
    }
    panic!(
        "did not reach {target:?}; stuck on {:?}: {:?}",
        app.screen, app.note
    );
}

fn korean(app: &mut App) {
    press(app, KeyCode::Down);
    enter(app);
    assert_eq!(app.lang, Lang::Ko);
}

// ------------------------------------------------------------ state machine

#[test]
fn enter_through_the_defaults_yields_a_plan() {
    let (mut app, fake) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Confirm);
    let plan = app.plan.clone();
    let Some(plan) = plan else {
        panic!("no plan");
    };
    // The first usable disk of 20 GB or more (sr0 in use, sda too small).
    assert_eq!(plan.disk, "/dev/sdb");
    assert_eq!(plan.config.user.name.as_deref(), Some("neurox"));
    assert_eq!(plan.config.user.ssh_keys, [TEST_KEY]);
    assert_eq!(plan.config.agent.default.as_deref(), Some("claude"));
    assert_eq!(plan.config.system.hostname.as_deref(), Some("neurox"));
    assert_eq!(plan.config.system.timezone.as_deref(), Some("Asia/Seoul"));
    assert!(plan.credential.is_none());
    assert_eq!(plan.system, PathBuf::from("/nix/store/xxx-system"));
    // The plan is a valid neurox.toml.
    let toml = plan.config.to_toml().unwrap_or_default();
    assert!(neurox_core::system_config::SystemConfig::parse(&toml).is_ok());
    assert_eq!(fake.validated.lock().map(|v| v.len()).unwrap_or(0), 1);

    // "No" is the default of the erase dialog: Enter goes back.
    enter(&mut app);
    assert_eq!(app.screen, Screen::Summary);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Confirm);
    press(&mut app, KeyCode::Left);
    enter(&mut app);
    assert!(app.wait_install(Duration::from_secs(5)));
    assert_eq!(app.screen, Screen::Done);
    assert_shows(&render(&app), &["ssh neurox@192.168.1.20", "Reboot now"]);
    enter(&mut app);
    assert!(fake.rebooted.lock().map(|r| *r).unwrap_or(false));
    assert!(app.rebooting);
}

#[test]
fn esc_goes_back() {
    let (mut app, _) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Host);
    for expected in [
        Screen::Agent,
        Screen::Keys,
        Screen::User,
        Screen::Disk,
        Screen::Remote,
        Screen::Network,
        Screen::Check,
        Screen::Language,
        Screen::Language,
    ] {
        press(&mut app, KeyCode::Esc);
        assert_eq!(app.screen, expected);
    }
}

#[test]
fn at_least_one_ssh_key_is_required() {
    let (mut app, _) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Keys);
    assert_eq!(app.keys_focus, KeysFocus::Github);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Keys);
    assert!(render(&app).contains("Add at least one key."));

    // A token is refused.
    app.on_paste("sk-ant-api03-abcdefghijklmnopqrstuvwxyz0123456789ABCDEFGH");
    enter(&mut app);
    assert!(app.keys.is_empty());
    assert!(render(&app).contains("private key or token"));

    // GitHub import: fingerprints shown, then confirmed.
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.keys_focus, KeysFocus::Github);
    type_text(&mut app, "octocat");
    enter(&mut app);
    let screen = render(&app);
    assert_shows(
        &screen,
        &[
            "Keys of GitHub user octocat",
            "SHA256:RtoQjJPl2/ATpJbPxrmp105YDfxRD57yCalZuVGIVDE",
        ],
    );
    assert!(app.keys.is_empty());
    enter(&mut app);
    assert_eq!(app.keys.len(), 1);
    assert_eq!(app.github_id.as_deref(), Some("octocat"));

    // Removing it makes the screen insist again.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Tab);
    assert_eq!(app.keys_focus, KeysFocus::List);
    press(&mut app, KeyCode::Delete);
    assert!(app.keys.is_empty());
    enter(&mut app);
    assert_eq!(app.screen, Screen::Keys);
}

#[test]
fn github_errors_are_shown() {
    let (mut app, _) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Keys);
    type_text(&mut app, "nokeys");
    enter(&mut app);
    assert!(render(&app).contains("GitHub user nokeys has no public keys."));
    app.github.clear();
    type_text(&mut app, "missing");
    enter(&mut app);
    assert!(render(&app).contains("Could not fetch keys from GitHub: 404"));
    app.github.clear();
    type_text(&mut app, "bad--id");
    enter(&mut app);
    assert!(render(&app).contains("Not a GitHub user name."));
    // Declining the import adds nothing.
    app.github.clear();
    type_text(&mut app, "octocat");
    enter(&mut app);
    press(&mut app, KeyCode::Right);
    enter(&mut app);
    assert!(app.keys.is_empty() && app.import.is_none());
}

#[test]
fn the_credential_stays_hidden() {
    let (mut app, fake) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Agent);
    press(&mut app, KeyCode::Tab);
    app.on_paste(SECRET);
    let screen = render(&app);
    assert!(!screen.contains("SECRET"), "{screen}");
    assert_shows(&screen, &["*****", "Claude subscription token"]);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Host);
    walk_to(&mut app, Screen::Confirm);
    let Some(plan) = app.plan.clone() else {
        panic!("no plan");
    };
    let Some(cred) = &plan.credential else {
        panic!("no credential");
    };
    assert_eq!(cred.agent, "claude");
    assert_eq!(cred.expose(), SECRET);
    assert!(!format!("{plan:?}").contains("SECRET"));
    assert!(!render(&app).contains("SECRET"));

    press(&mut app, KeyCode::Left);
    enter(&mut app);
    assert!(app.wait_install(Duration::from_secs(5)));
    // Neither the log pane nor the log file got it.
    assert!(app.log.iter().all(|l| !l.contains("SECRET")));
    assert!(app.log.iter().any(|l| l == "token=***"));
    let file = fake.log.lock().map(|l| l.clone()).unwrap_or_default();
    assert!(!file.is_empty());
    assert!(file.iter().all(|l| !l.contains("SECRET")));
}

#[test]
fn credential_form_is_checked() {
    let (mut app, _) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Agent);
    press(&mut app, KeyCode::Tab);
    type_text(&mut app, "sk-ant short");
    enter(&mut app);
    assert_eq!(app.screen, Screen::Agent);
    assert!(render(&app).contains("The credential contains spaces."));
    // The shell needs none; whatever was typed is dropped.
    press(&mut app, KeyCode::Tab);
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    assert_eq!(app.agent, Agent::Shell);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Host);
    assert!(app.build_plan().credential.is_none());
    assert_eq!(
        app.build_plan().config.agent.default.as_deref(),
        Some("shell")
    );
}

#[test]
fn user_and_host_are_validated() {
    let (mut app, _) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::User);
    type_text(&mut app, "X");
    enter(&mut app);
    assert_eq!(app.screen, Screen::User);
    assert!(render(&app).contains("Not a valid user name."));
    press(&mut app, KeyCode::Backspace);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Keys);

    walk_to(&mut app, Screen::Host);
    type_text(&mut app, "_bad");
    enter(&mut app);
    assert_eq!(app.screen, Screen::Host);
    for _ in 0..4 {
        press(&mut app, KeyCode::Backspace);
    }
    // Time zone search and choice.
    press(&mut app, KeyCode::Tab);
    type_text(&mut app, "tok");
    assert_eq!(app.zone, "Asia/Tokyo");
    type_text(&mut app, "zzz");
    enter(&mut app);
    assert_eq!(app.screen, Screen::Host);
    for _ in 0..6 {
        press(&mut app, KeyCode::Backspace);
    }
    press(&mut app, KeyCode::Down);
    assert_eq!(app.zone, "Europe/Berlin");
    enter(&mut app);
    assert_eq!(app.screen, Screen::Summary);
    assert_eq!(
        app.build_plan().config.system.timezone.as_deref(),
        Some("Europe/Berlin")
    );
}

#[test]
fn disks_in_use_cannot_be_chosen() {
    let (mut app, _) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Disk);
    assert_eq!(app.chosen_disk().map(|d| d.path.as_str()), Some("/dev/sdb"));
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.chosen_disk().map(|d| d.path.as_str()), Some("/dev/sr0"));
    enter(&mut app);
    assert_eq!(app.screen, Screen::Disk);
    press(&mut app, KeyCode::Up);
    assert_eq!(app.chosen_disk().map(|d| d.path.as_str()), Some("/dev/vda"));
    enter(&mut app);
    assert_eq!(app.screen, Screen::User);
}

#[test]
fn validation_errors_stop_at_the_summary() {
    let fake = Fake {
        invalid: Some("/dev/sdb is in use".into()),
        ..Fake::default()
    };
    let (mut app, _) = app_with(fake, false);
    walk_to(&mut app, Screen::Summary);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Summary);
    assert!(render(&app).contains("The answers cannot be installed: /dev/sdb is in use"));
}

#[test]
fn failures_offer_retry_log_and_usb() {
    let fake = Fake {
        fail: Some((Step::Copy, "nixos-install failed (exit 1)".into())),
        ..Fake::default()
    };
    let (mut app, fake) = app_with(fake, false);
    walk_to(&mut app, Screen::Confirm);
    press(&mut app, KeyCode::Left);
    enter(&mut app);
    assert!(app.wait_install(Duration::from_secs(5)));
    assert_eq!(app.screen, Screen::Failed);
    let screen = render(&app);
    assert_shows(
        &screen,
        &[
            "The installation failed at: Copying the system",
            "nixos-install failed (exit 1)",
            "Retry",
            "Show the log",
            "Save the log to a USB stick",
        ],
    );
    // Show the log.
    press(&mut app, KeyCode::Down);
    press(&mut app, KeyCode::Down);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Log);
    assert!(render(&app).contains("working on Copy of /dev/sdb"));
    press(&mut app, KeyCode::Esc);
    assert_eq!(app.screen, Screen::Failed);
    // Save it.
    press(&mut app, KeyCode::Down);
    enter(&mut app);
    assert_eq!(app.screen, Screen::SaveLog);
    assert!(render(&app).contains("/dev/sdc1"));
    enter(&mut app);
    assert!(render(&app).contains("neurox-install-1.log"));
    assert_eq!(
        fake.saved.lock().map(|s| s.clone()).unwrap_or_default(),
        ["/dev/sdc1"]
    );
    press(&mut app, KeyCode::Esc);
    // Retry runs again.
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    press(&mut app, KeyCode::Up);
    enter(&mut app);
    assert!(app.wait_install(Duration::from_secs(5)));
    assert_eq!(app.screen, Screen::Failed);
}

#[test]
fn remote_session_shows_the_command_and_password() {
    let (mut app, _) = app_with(Fake::default(), false);
    walk_to(&mut app, Screen::Remote);
    press(&mut app, KeyCode::Down);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Remote);
    assert_shows(
        &render(&app),
        &["ssh nixos@192.168.1.20", "K 7 Q M - 2 X P A"],
    );
    enter(&mut app);
    assert_eq!(app.screen, Screen::Disk);

    let fake = Fake {
        no_network: true,
        ..Fake::default()
    };
    let (mut app, _) = app_with(fake, false);
    walk_to(&mut app, Screen::Remote);
    press(&mut app, KeyCode::Down);
    enter(&mut app);
    assert!(app.remote.is_none());
    assert!(render(&app).contains("needs a network address"));
}

#[test]
fn korean_needs_a_capable_terminal() {
    let (mut app, _) = app_with(Fake::default(), false);
    press(&mut app, KeyCode::Down);
    enter(&mut app);
    assert_eq!(app.screen, Screen::Language);
    assert_eq!(app.lang, Lang::En);
    let screen = render(&app);
    let hangul = |c: char| ('\u{AC00}'..='\u{D7A3}').contains(&c);
    assert!(!screen.chars().any(hangul), "{screen}");
    assert!(screen.contains("not available on this console"));

    let (mut app, _) = app_with(Fake::default(), true);
    assert!(render(&app).contains("한국어"));
    korean(&mut app);
    assert_eq!(app.screen, Screen::Check);
}

// ---------------------------------------------------------------- snapshots

/// Every screen in both languages: titles and key texts are there.
#[test]
fn every_screen_in_both_languages() {
    for lang in [Lang::En, Lang::Ko] {
        let (mut app, _) = app_with(
            Fake {
                fail: Some((Step::BootLoader, "no ESP".into())),
                ..Fake::default()
            },
            true,
        );
        let t = |m: Msg| m.text(lang);
        let screen = render(&app);
        assert_shows(
            &screen,
            &[
                "English",
                "한국어",
                "Choose a language.",
                "언어를 고르세요.",
            ],
        );
        if lang == Lang::Ko {
            korean(&mut app);
        } else {
            enter(&mut app);
        }
        let checks: &[(Screen, &[Msg])] = &[
            (
                Screen::Check,
                &[Msg::TitleCheck, Msg::CheckBoot, Msg::CheckFooter],
            ),
            (
                Screen::Network,
                &[Msg::TitleNetwork, Msg::NetGateway, Msg::NetContinue],
            ),
            (
                Screen::Remote,
                &[Msg::TitleRemote, Msg::RemoteNo, Msg::RemoteYes],
            ),
            (
                Screen::Disk,
                &[
                    Msg::TitleDisk,
                    Msg::DiskErased,
                    Msg::DiskEsp,
                    Msg::OsWindows,
                ],
            ),
            (Screen::User, &[Msg::TitleUser, Msg::UserLabel]),
            (
                Screen::Keys,
                &[Msg::TitleKeys, Msg::KeysGithubLabel, Msg::KeysPasteLabel],
            ),
            (
                Screen::Agent,
                &[Msg::TitleAgent, Msg::AgentShell, Msg::CredentialLabel],
            ),
            (
                Screen::Host,
                &[Msg::TitleHost, Msg::HostLabel, Msg::ZoneLabel],
            ),
            (
                Screen::Summary,
                &[Msg::TitleSummary, Msg::SumKeysLabel, Msg::SummaryInstall],
            ),
            (
                Screen::Confirm,
                &[Msg::TitleConfirm, Msg::ConfirmQuestion, Msg::Yes, Msg::No],
            ),
        ];
        for (screen, msgs) in checks {
            walk_to(&mut app, *screen);
            let shown = render(&app);
            let texts: Vec<&str> = msgs.iter().map(|m| t(*m)).collect();
            assert_shows(&shown, &texts);
            assert_shows(&shown, &[t(Msg::AppTitle), t(Msg::HelpLine)]);
        }
        let shown = render(&app);
        assert!(shown.contains(&Msg::ConfirmErase.format(lang, &[("disk", "/dev/sdb")])));

        // Progress, drawn while steps run.
        press(&mut app, KeyCode::Left);
        enter(&mut app);
        assert_eq!(app.screen, Screen::Progress);
        let shown = render(&app);
        assert_shows(
            &shown,
            &[
                t(Msg::TitleProgress),
                t(Msg::StepPartition),
                t(Msg::StepSettings),
            ],
        );
        assert!(app.wait_install(Duration::from_secs(5)));
        assert_eq!(app.screen, Screen::Failed);
        let shown = render(&app);
        assert_shows(
            &shown,
            &[
                t(Msg::TitleFailed),
                t(Msg::FailedRetry),
                t(Msg::FailedSaveLog),
                &Msg::FailedAt.format(lang, &[("step", t(Msg::StepBootLoader))]),
                "no ESP",
            ],
        );
        press(&mut app, KeyCode::Down);
        press(&mut app, KeyCode::Down);
        enter(&mut app);
        assert_shows(&render(&app), &[t(Msg::TitleLog), "working on"]);
        press(&mut app, KeyCode::Esc);
        press(&mut app, KeyCode::Down);
        enter(&mut app);
        assert_shows(
            &render(&app),
            &[t(Msg::TitleSaveLog), t(Msg::SaveLogIntro), "STICK"],
        );

        // F1 help.
        press(&mut app, KeyCode::F(1));
        assert_shows(&render(&app), &[t(Msg::HelpTitle)]);
        press(&mut app, KeyCode::Esc);
        assert!(!app.help);

        // Done (fresh run without failure).
        let (mut app, _) = app_with(Fake::default(), true);
        if lang == Lang::Ko {
            korean(&mut app);
        }
        walk_to(&mut app, Screen::Confirm);
        press(&mut app, KeyCode::Left);
        enter(&mut app);
        assert!(app.wait_install(Duration::from_secs(5)));
        let shown = render(&app);
        assert_shows(
            &shown,
            &[
                t(Msg::TitleDone),
                t(Msg::DoneReboot),
                "ssh neurox@192.168.1.20",
            ],
        );
    }
}

#[test]
fn screens_fit_80x25_and_ascii() {
    let fake = Fake::default();
    let fake = Arc::new(fake);
    let platform: Arc<dyn Platform> = fake;
    let mut app = App::new(
        platform,
        Options {
            cjk: false,
            ascii: true,
        },
    );
    let mut seen = 0;
    loop {
        let shown = render_size(&app, 80, 25);
        assert!(shown.is_ascii(), "{:?} is not ASCII:\n{shown}", app.screen);
        // The help line is the last row on every screen.
        assert!(shown.lines().last().is_some_and(|l| l.contains("F1")));
        seen += 1;
        if app.screen == Screen::Summary {
            break;
        }
        let next = crate::app::FLOW[app.screen.flow_index().unwrap_or(0) + 1];
        walk_to(&mut app, next);
    }
    assert_eq!(seen, 10);
}

#[test]
fn wrapping_keeps_indentation_and_counts_hangul_twice() {
    use crate::ui::wrap;
    assert_eq!(wrap("    ssh a@b", 40), ["    ssh a@b"]);
    assert_eq!(
        wrap("  one two three four", 12),
        ["  one two", "  three four"]
    );
    // Ten Hangul syllables are 20 columns.
    assert_eq!(
        wrap("가나다라마 바사아자차", 12),
        ["가나다라마", "바사아자차"]
    );
    assert_eq!(wrap("a\nb", 10), ["a", "b"]);
}

/// Prints every screen for a look by eye:
/// `cargo test -p neurox-installer-tui print_screens -- --ignored --nocapture`.
#[test]
#[ignore]
fn print_screens() {
    for ko in [false, true] {
        let (mut app, _) = app_with(Fake::default(), true);
        println!("{}", render(&app));
        if ko {
            korean(&mut app);
        } else {
            enter(&mut app);
        }
        while app.screen != Screen::Confirm {
            println!("{}", render(&app));
            match app.screen {
                Screen::Remote if app.remote.is_none() => {
                    press(&mut app, KeyCode::Down);
                    enter(&mut app);
                    continue;
                }
                Screen::Keys if app.keys.is_empty() => {
                    type_text(&mut app, "octocat");
                    enter(&mut app);
                    println!("{}", render(&app));
                    enter(&mut app);
                    continue;
                }
                Screen::Agent if app.credential.0.is_empty() => {
                    press(&mut app, KeyCode::Tab);
                    app.on_paste(SECRET);
                    continue;
                }
                _ => enter(&mut app),
            }
        }
        println!("{}", render(&app));
        press(&mut app, KeyCode::Left);
        enter(&mut app);
        println!("{}", render(&app));
        app.wait_install(Duration::from_secs(5));
        println!("{}", render(&app));
    }
}
