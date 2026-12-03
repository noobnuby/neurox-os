//! The installer's state machine: screens, answers and what each key does
//! (ADR 0013 "Screens"). Drawing is in `ui`; side effects go through
//! [`Platform`].

use std::sync::mpsc::{self, Receiver, Sender};
use std::sync::Arc;

use crossterm::event::{KeyCode, KeyEvent, KeyEventKind, KeyModifiers};
use neurox_core::system_config::{self as sc, SystemConfig};
use neurox_provision::install::{
    Credential, InstallError, InstallPlan, Progress, RemoteSession, Reporter, Step,
};
use zeroize::Zeroizing;

use crate::credential::{self, Agent};
use crate::i18n::{Lang, Msg};
use crate::input::{Input, SecretInput};
use crate::keys::{KeyError, PublicKey};
use crate::platform::{LogDevice, Platform};
use crate::sysinfo::{self, SystemInfo};

pub const DEFAULT_USER: &str = "neurox";
pub const DEFAULT_HOST: &str = "neurox";
pub const DEFAULT_ZONE: &str = "Asia/Seoul";
/// Log lines kept for the log pane and the log view.
const LOG_LINES: usize = 2000;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Screen {
    Language,
    Check,
    Network,
    Remote,
    Disk,
    User,
    Keys,
    Agent,
    Host,
    Summary,
    Confirm,
    Progress,
    Failed,
    Log,
    SaveLog,
    Done,
}

/// The question screens in order; Esc goes one back.
pub const FLOW: [Screen; 10] = [
    Screen::Language,
    Screen::Check,
    Screen::Network,
    Screen::Remote,
    Screen::Disk,
    Screen::User,
    Screen::Keys,
    Screen::Agent,
    Screen::Host,
    Screen::Summary,
];

impl Screen {
    pub fn flow_index(self) -> Option<usize> {
        FLOW.iter().position(|s| *s == self)
    }

    pub fn title(self) -> Msg {
        match self {
            Screen::Language => Msg::TitleLanguage,
            Screen::Check => Msg::TitleCheck,
            Screen::Network => Msg::TitleNetwork,
            Screen::Remote => Msg::TitleRemote,
            Screen::Disk => Msg::TitleDisk,
            Screen::User => Msg::TitleUser,
            Screen::Keys => Msg::TitleKeys,
            Screen::Agent => Msg::TitleAgent,
            Screen::Host => Msg::TitleHost,
            Screen::Summary => Msg::TitleSummary,
            Screen::Confirm => Msg::TitleConfirm,
            Screen::Progress => Msg::TitleProgress,
            Screen::Failed => Msg::TitleFailed,
            Screen::Log => Msg::TitleLog,
            Screen::SaveLog => Msg::TitleSaveLog,
            Screen::Done => Msg::TitleDone,
        }
    }

    /// The key line at the bottom.
    pub fn help_line(self) -> Msg {
        match self {
            Screen::Language => Msg::HelpLineFirst,
            Screen::Progress => Msg::HelpLineProgress,
            Screen::Done => Msg::HelpLineDone,
            _ => Msg::HelpLine,
        }
    }

    pub fn help(self) -> Msg {
        match self {
            Screen::Language => Msg::HelpLanguage,
            Screen::Check => Msg::HelpCheck,
            Screen::Network => Msg::HelpNetwork,
            Screen::Remote => Msg::HelpRemote,
            Screen::Disk => Msg::HelpDisk,
            Screen::User => Msg::HelpUser,
            Screen::Keys => Msg::HelpKeys,
            Screen::Agent => Msg::HelpAgent,
            Screen::Host => Msg::HelpHost,
            Screen::Summary | Screen::Confirm => Msg::HelpSummary,
            Screen::Progress => Msg::HelpProgress,
            Screen::Failed | Screen::Log | Screen::SaveLog => Msg::HelpFailed,
            Screen::Done => Msg::HelpDone,
        }
    }
}

/// How the terminal can draw.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Options {
    /// Hangul can be shown (kmscon, an SSH session): Korean is offered.
    pub cjk: bool,
    /// ASCII borders and bars only.
    pub ascii: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NoteKind {
    Info,
    Error,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Note {
    pub kind: NoteKind,
    pub text: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum Task {
    Refresh,
    FetchGithub(String),
    EnableRemote,
    Validate,
    ListUsb,
    SaveLog(usize),
    Reboot,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum KeysFocus {
    Github,
    Paste,
    List,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AgentFocus {
    List,
    Credential,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum HostFocus {
    Name,
    Zone,
}

/// Keys fetched from GitHub, waiting for the fingerprints to be confirmed.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Import {
    pub id: String,
    pub keys: Vec<PublicKey>,
    /// 0 = Yes, 1 = No.
    pub sel: usize,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StepState {
    Waiting,
    Running(Option<f32>),
    Done,
    Failed,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Failure {
    pub step: Option<Step>,
    pub message: String,
}

enum WorkerEvent {
    Progress(Progress),
    Finished(Result<(), String>, Option<Step>),
}

/// Options of the failure screen, in order.
pub const FAILED_OPTIONS: [Msg; 4] = [
    Msg::FailedRetry,
    Msg::FailedBack,
    Msg::FailedShowLog,
    Msg::FailedSaveLog,
];

pub struct App {
    platform: Arc<dyn Platform>,
    pub opts: Options,
    pub lang: Lang,
    pub screen: Screen,
    pub info: SystemInfo,
    pub help: bool,
    pub note: Option<Note>,
    pub quit: bool,
    pending: Option<Task>,

    pub lang_sel: usize,
    pub net_sel: usize,
    pub remote_sel: usize,
    pub remote: Option<RemoteSession>,
    pub disk_sel: Option<usize>,
    pub user: Input,
    pub keys_focus: KeysFocus,
    pub github: Input,
    pub paste: Input,
    pub keys: Vec<PublicKey>,
    pub key_sel: usize,
    pub github_id: Option<String>,
    pub import: Option<Import>,
    pub agent: Agent,
    pub agent_focus: AgentFocus,
    pub credential: SecretInput,
    pub host: Input,
    pub host_focus: HostFocus,
    pub zone_filter: Input,
    pub zones: Vec<String>,
    pub zone: String,
    pub confirm_sel: usize,

    pub plan: Option<InstallPlan>,
    pub steps: [StepState; 5],
    pub log: Vec<String>,
    worker: Option<Receiver<WorkerEvent>>,
    pub failure: Option<Failure>,
    pub failed_sel: usize,
    pub log_scroll: usize,
    log_return: Screen,
    pub usb: Vec<LogDevice>,
    pub usb_sel: usize,
    pub rebooting: bool,
}

impl App {
    pub fn new(platform: Arc<dyn Platform>, opts: Options) -> Self {
        let info = platform.system_info();
        let mut zones = platform.time_zones();
        if !zones.iter().any(|z| z == DEFAULT_ZONE) {
            zones.push(DEFAULT_ZONE.to_owned());
            zones.sort();
        }
        let disk_sel = sysinfo::default_disk(&info.disks);
        Self {
            platform,
            opts,
            lang: Lang::En,
            screen: Screen::Language,
            info,
            help: false,
            note: None,
            quit: false,
            pending: None,
            lang_sel: 0,
            net_sel: 0,
            remote_sel: 0,
            remote: None,
            disk_sel,
            user: Input::new(DEFAULT_USER, 32),
            keys_focus: KeysFocus::Github,
            github: Input::new("", 39),
            paste: Input::new("", 16 * 1024),
            keys: Vec::new(),
            key_sel: 0,
            github_id: None,
            import: None,
            agent: Agent::Claude,
            agent_focus: AgentFocus::List,
            credential: SecretInput(Input::new("", 4096)),
            host: Input::new(DEFAULT_HOST, 64),
            host_focus: HostFocus::Name,
            zone_filter: Input::new("", 40),
            zones,
            zone: DEFAULT_ZONE.to_owned(),
            confirm_sel: 1,
            plan: None,
            steps: [StepState::Waiting; 5],
            log: Vec::new(),
            worker: None,
            failure: None,
            failed_sel: 0,
            log_scroll: 0,
            log_return: Screen::Failed,
            usb: Vec::new(),
            usb_sel: 0,
            rebooting: false,
        }
    }

    // ------------------------------------------------------------ helpers

    pub fn t(&self, msg: Msg) -> &'static str {
        msg.text(self.lang)
    }

    pub fn tf(&self, msg: Msg, args: &[(&str, &str)]) -> String {
        msg.format(self.lang, args)
    }

    fn error(&mut self, text: String) {
        self.note = Some(Note {
            kind: NoteKind::Error,
            text,
        });
    }

    fn info_note(&mut self, text: String) {
        self.note = Some(Note {
            kind: NoteKind::Info,
            text,
        });
    }

    fn go(&mut self, screen: Screen) {
        tracing::info!(screen = ?screen, "screen");
        self.screen = screen;
        self.help = false;
    }

    fn back(&mut self) {
        if let Some(i) = self.screen.flow_index() {
            if i > 0 {
                self.go(FLOW[i - 1]);
            }
        }
    }

    pub fn chosen_disk(&self) -> Option<&sysinfo::DiskInfo> {
        self.disk_sel.and_then(|i| self.info.disks.get(i))
    }

    /// Time zones matching the filter.
    pub fn filtered_zones(&self) -> Vec<&str> {
        let filter = self.zone_filter.value().to_ascii_lowercase();
        self.zones
            .iter()
            .map(String::as_str)
            .filter(|z| filter.is_empty() || z.to_ascii_lowercase().contains(&filter))
            .collect()
    }

    /// `ssh <user>@<address>` for the installed system.
    pub fn ssh_command(&self) -> String {
        let addr = self
            .info
            .net
            .addresses()
            .into_iter()
            .next()
            .unwrap_or_else(|| self.t(Msg::AddressPlaceholder).to_owned());
        format!("ssh {}@{addr}", self.user.value())
    }

    /// A text for the busy overlay while a task runs.
    pub fn busy(&self) -> Option<Msg> {
        self.pending.as_ref().map(|t| match t {
            Task::Refresh => Msg::BusyRefresh,
            Task::FetchGithub(_) => Msg::BusyGithub,
            Task::EnableRemote => Msg::BusyRemote,
            Task::Validate => Msg::BusyValidate,
            Task::ListUsb => Msg::BusyUsb,
            Task::SaveLog(_) => Msg::BusySaveLog,
            Task::Reboot => Msg::BusyReboot,
        })
    }

    pub fn has_pending(&self) -> bool {
        self.pending.is_some()
    }

    /// The answers as an install plan (ADR 0013 "Structure").
    pub fn build_plan(&self) -> InstallPlan {
        let mut config = SystemConfig::default();
        config.user.name = Some(self.user.value().to_owned());
        config.user.ssh_keys = self.keys.iter().map(|k| k.line.clone()).collect();
        config.user.github = self.github_id.clone();
        config.agent.default = Some(self.agent.name().to_owned());
        config.system.hostname = Some(self.host.value().to_owned());
        config.system.timezone = Some(self.zone.clone());
        let secret = self.credential.0.value();
        let credential = (self.agent.needs_credential() && !secret.is_empty())
            .then(|| Credential::new(self.agent.name(), secret));
        InstallPlan {
            disk: self
                .chosen_disk()
                .map(|d| d.path.clone())
                .unwrap_or_default(),
            config,
            credential,
            system: self.platform.default_system(),
        }
    }

    // --------------------------------------------------------------- keys

    pub fn on_paste(&mut self, text: &str) {
        if self.pending.is_some() {
            return;
        }
        match self.screen {
            Screen::Keys if self.import.is_none() => match self.keys_focus {
                // A GitHub id goes to its field; anything else pasted is a key.
                KeysFocus::Github if sc::valid_github_id(text.trim()) => {
                    self.github.insert_str(text.trim());
                }
                KeysFocus::Github | KeysFocus::Paste | KeysFocus::List => {
                    let lines: Vec<&str> = text
                        .lines()
                        .map(str::trim)
                        .filter(|l| !l.is_empty())
                        .collect();
                    if lines.len() > 1 {
                        for line in lines {
                            self.add_key(line);
                        }
                    } else {
                        self.keys_focus = KeysFocus::Paste;
                        self.paste.insert_str(text.trim());
                    }
                }
            },
            Screen::User => self.user.insert_str(text.trim()),
            Screen::Agent if self.agent.needs_credential() => {
                self.agent_focus = AgentFocus::Credential;
                self.credential.0.insert_str(text.trim());
            }
            Screen::Host => match self.host_focus {
                HostFocus::Name => self.host.insert_str(text.trim()),
                HostFocus::Zone => self.zone_filter.insert_str(text.trim()),
            },
            _ => {}
        }
    }

    pub fn on_key(&mut self, key: KeyEvent) {
        if key.kind != KeyEventKind::Press || self.pending.is_some() {
            return;
        }
        if key.modifiers.contains(KeyModifiers::CONTROL)
            && key.code == KeyCode::Char('c')
            && self.screen != Screen::Progress
        {
            self.quit = true;
            return;
        }
        if key.code == KeyCode::F(1) {
            self.help = !self.help;
            return;
        }
        if self.help {
            if matches!(key.code, KeyCode::Esc | KeyCode::Enter) {
                self.help = false;
            }
            return;
        }
        self.note = None;
        match self.screen {
            Screen::Language => self.key_language(key),
            Screen::Check => self.key_simple(key, Screen::Network),
            Screen::Network => self.key_network(key),
            Screen::Remote => self.key_remote(key),
            Screen::Disk => self.key_disk(key),
            Screen::User => self.key_user(key),
            Screen::Keys => self.key_keys(key),
            Screen::Agent => self.key_agent(key),
            Screen::Host => self.key_host(key),
            Screen::Summary => self.key_summary(key),
            Screen::Confirm => self.key_confirm(key),
            Screen::Progress => {}
            Screen::Failed => self.key_failed(key),
            Screen::Log => self.key_log(key),
            Screen::SaveLog => self.key_save_log(key),
            Screen::Done => self.key_done(key),
        }
    }

    fn key_simple(&mut self, key: KeyEvent, next: Screen) {
        match key.code {
            KeyCode::Enter => self.go(next),
            KeyCode::Esc => self.back(),
            _ => {}
        }
    }

    fn key_language(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                self.lang_sel = 1 - self.lang_sel;
            }
            KeyCode::Enter => {
                if self.lang_sel == 1 && !self.opts.cjk {
                    self.error(Msg::KoreanUnavailable.text(Lang::En).to_owned());
                    return;
                }
                self.lang = if self.lang_sel == 1 {
                    Lang::Ko
                } else {
                    Lang::En
                };
                self.pending = Some(Task::Refresh);
                self.go(Screen::Check);
            }
            _ => {}
        }
    }

    fn key_network(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab => {
                self.net_sel = 1 - self.net_sel;
            }
            KeyCode::Enter if self.net_sel == 1 => self.pending = Some(Task::Refresh),
            KeyCode::Enter => self.go(Screen::Remote),
            KeyCode::Esc => self.back(),
            _ => {}
        }
    }

    fn key_remote(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up | KeyCode::Down | KeyCode::Tab | KeyCode::BackTab
                if self.remote.is_none() =>
            {
                self.remote_sel = 1 - self.remote_sel;
            }
            KeyCode::Enter if self.remote.is_none() && self.remote_sel == 1 => {
                if self.info.net.connected() {
                    self.pending = Some(Task::EnableRemote);
                } else {
                    self.error(self.t(Msg::RemoteNeedsNetwork).to_owned());
                }
            }
            KeyCode::Enter => self.go(Screen::Disk),
            KeyCode::Esc => self.back(),
            _ => {}
        }
    }

    fn key_disk(&mut self, key: KeyEvent) {
        let n = self.info.disks.len();
        match key.code {
            KeyCode::Up | KeyCode::BackTab if n > 0 => {
                self.disk_sel = Some(self.disk_sel.map_or(0, |i| (i + n - 1) % n));
            }
            KeyCode::Down | KeyCode::Tab if n > 0 => {
                self.disk_sel = Some(self.disk_sel.map_or(0, |i| (i + 1) % n));
            }
            KeyCode::Enter => match self.chosen_disk() {
                None => self.error(self.t(Msg::DiskNone).to_owned()),
                Some(d) if !d.usable() => self.error(self.t(Msg::DiskInUse).to_owned()),
                Some(_) => self.go(Screen::User),
            },
            KeyCode::Esc => self.back(),
            _ => {}
        }
    }

    fn key_user(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                if sc::valid_user_name(self.user.value()) {
                    self.go(Screen::Keys);
                } else {
                    self.error(self.t(Msg::UserInvalid).to_owned());
                }
            }
            KeyCode::Esc => self.back(),
            _ => {
                self.user.handle(key);
            }
        }
    }

    fn add_key(&mut self, line: &str) -> bool {
        match PublicKey::parse(line) {
            Ok(key) => {
                if self.keys.iter().any(|k| k.fingerprint == key.fingerprint) {
                    self.error(self.t(Msg::KeyDuplicate).to_owned());
                    false
                } else {
                    self.keys.push(key);
                    true
                }
            }
            Err(KeyError::Secret) => {
                self.error(self.t(Msg::KeySecret).to_owned());
                false
            }
            Err(KeyError::Format(_) | KeyError::Mismatch) => {
                self.error(self.t(Msg::KeyInvalid).to_owned());
                false
            }
        }
    }

    fn keys_next(&mut self) {
        if self.keys.is_empty() {
            self.error(self.t(Msg::KeysNeeded).to_owned());
        } else {
            self.go(Screen::Agent);
        }
    }

    fn key_keys(&mut self, key: KeyEvent) {
        if let Some(import) = &mut self.import {
            match key.code {
                KeyCode::Left
                | KeyCode::Right
                | KeyCode::Up
                | KeyCode::Down
                | KeyCode::Tab
                | KeyCode::BackTab => import.sel = 1 - import.sel,
                KeyCode::Enter if import.sel == 0 => {
                    let import = self.import.take();
                    if let Some(import) = import {
                        let added = import
                            .keys
                            .into_iter()
                            .filter(|k| !self.keys.iter().any(|o| o.fingerprint == k.fingerprint))
                            .collect::<Vec<_>>();
                        let n = added.len();
                        self.keys.extend(added);
                        self.github_id = Some(import.id);
                        self.github.clear();
                        self.info_note(self.tf(Msg::KeysAdded, &[("n", &n.to_string())]));
                    }
                }
                KeyCode::Enter | KeyCode::Esc => self.import = None,
                _ => {}
            }
            return;
        }
        let order = [KeysFocus::Github, KeysFocus::Paste, KeysFocus::List];
        let count = if self.keys.is_empty() { 2 } else { 3 };
        let pos = order
            .iter()
            .position(|f| *f == self.keys_focus)
            .unwrap_or(0);
        match key.code {
            KeyCode::Tab => self.keys_focus = order[(pos + 1) % count],
            KeyCode::BackTab => self.keys_focus = order[(pos + count - 1) % count],
            KeyCode::Down if self.keys_focus == KeysFocus::List => {
                if self.key_sel + 1 < self.keys.len() {
                    self.key_sel += 1;
                }
            }
            KeyCode::Up if self.keys_focus == KeysFocus::List && self.key_sel > 0 => {
                self.key_sel -= 1;
            }
            KeyCode::Down => self.keys_focus = order[(pos + 1).min(count - 1)],
            KeyCode::Up => self.keys_focus = order[pos.saturating_sub(1)],
            KeyCode::Delete | KeyCode::Backspace if self.keys_focus == KeysFocus::List => {
                if self.key_sel < self.keys.len() {
                    self.keys.remove(self.key_sel);
                    self.key_sel = self.key_sel.min(self.keys.len().saturating_sub(1));
                    if self.keys.is_empty() {
                        self.keys_focus = KeysFocus::Github;
                    }
                }
            }
            KeyCode::Esc => self.back(),
            KeyCode::Enter => match self.keys_focus {
                KeysFocus::Github if !self.github.is_empty() => {
                    let id = self.github.value().trim().to_owned();
                    if sc::valid_github_id(&id) {
                        self.pending = Some(Task::FetchGithub(id));
                    } else if sc::looks_like_secret(&id) {
                        self.github.clear();
                        self.error(self.t(Msg::KeySecret).to_owned());
                    } else {
                        self.error(self.t(Msg::GithubInvalid).to_owned());
                    }
                }
                KeysFocus::Paste if !self.paste.is_empty() => {
                    let line = self.paste.value().to_owned();
                    if self.add_key(&line) {
                        self.paste.clear();
                        self.key_sel = self.keys.len() - 1;
                    } else if sc::check_ssh_key(&line).is_err() && sc::looks_like_secret(&line) {
                        // A token pasted here is not kept around.
                        self.paste.clear();
                    }
                }
                _ => self.keys_next(),
            },
            _ => {
                match self.keys_focus {
                    KeysFocus::Github => self.github.handle(key),
                    KeysFocus::Paste => self.paste.handle(key),
                    KeysFocus::List => false,
                };
            }
        }
    }

    fn key_agent(&mut self, key: KeyEvent) {
        let n = Agent::ALL.len();
        let pos = Agent::ALL
            .iter()
            .position(|a| *a == self.agent)
            .unwrap_or(0);
        match (key.code, self.agent_focus) {
            (KeyCode::Esc, _) => self.back(),
            (KeyCode::Enter, _) => {
                if !self.agent.needs_credential() {
                    self.credential.0.clear();
                }
                match credential::check(self.credential.0.value()) {
                    Ok(()) => self.go(Screen::Host),
                    Err(credential::CredentialError::Whitespace) => {
                        self.error(self.t(Msg::CredentialWhitespace).to_owned());
                    }
                    Err(credential::CredentialError::TooShort) => {
                        self.error(self.t(Msg::CredentialShort).to_owned());
                    }
                }
            }
            (KeyCode::Tab | KeyCode::BackTab, AgentFocus::List)
                if self.agent.needs_credential() =>
            {
                self.agent_focus = AgentFocus::Credential;
            }
            (KeyCode::Tab | KeyCode::BackTab | KeyCode::Up, AgentFocus::Credential) => {
                self.agent_focus = AgentFocus::List;
            }
            (KeyCode::Up, AgentFocus::List) => self.agent = Agent::ALL[(pos + n - 1) % n],
            (KeyCode::Down, AgentFocus::List) => {
                if pos + 1 == n && self.agent.needs_credential() {
                    self.agent_focus = AgentFocus::Credential;
                } else {
                    self.agent = Agent::ALL[(pos + 1) % n];
                }
            }
            (_, AgentFocus::Credential) => {
                self.credential.0.handle(key);
            }
            _ => {}
        }
        if !self.agent.needs_credential() {
            self.agent_focus = AgentFocus::List;
        }
    }

    fn key_host(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Esc => self.back(),
            KeyCode::Tab | KeyCode::BackTab => {
                self.host_focus = match self.host_focus {
                    HostFocus::Name => HostFocus::Zone,
                    HostFocus::Zone => HostFocus::Name,
                };
            }
            KeyCode::Up | KeyCode::Down | KeyCode::PageUp | KeyCode::PageDown => {
                let zones = self.filtered_zones();
                if zones.is_empty() {
                    return;
                }
                let pos = zones.iter().position(|z| *z == self.zone).unwrap_or(0);
                let step = if matches!(key.code, KeyCode::PageUp | KeyCode::PageDown) {
                    10
                } else {
                    1
                };
                let next = if matches!(key.code, KeyCode::Up | KeyCode::PageUp) {
                    pos.saturating_sub(step)
                } else {
                    (pos + step).min(zones.len() - 1)
                };
                self.zone = zones[next].to_owned();
            }
            KeyCode::Enter => {
                if !sc::valid_hostname(self.host.value()) || self.host.is_empty() {
                    self.error(self.t(Msg::HostInvalid).to_owned());
                } else if !self.filtered_zones().contains(&self.zone.as_str()) {
                    self.error(self.t(Msg::ZoneNone).to_owned());
                } else {
                    self.go(Screen::Summary);
                }
            }
            _ => match self.host_focus {
                HostFocus::Name => {
                    self.host.handle(key);
                }
                HostFocus::Zone => {
                    if self.zone_filter.handle(key) {
                        let first = self.filtered_zones().first().map(|z| (*z).to_owned());
                        if !self.filtered_zones().contains(&self.zone.as_str()) {
                            if let Some(first) = first {
                                self.zone = first;
                            }
                        }
                    }
                }
            },
        }
    }

    fn key_summary(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Enter => {
                self.plan = Some(self.build_plan());
                self.pending = Some(Task::Validate);
            }
            KeyCode::Esc => self.back(),
            _ => {}
        }
    }

    fn key_confirm(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Left
            | KeyCode::Right
            | KeyCode::Up
            | KeyCode::Down
            | KeyCode::Tab
            | KeyCode::BackTab => self.confirm_sel = 1 - self.confirm_sel,
            KeyCode::Enter if self.confirm_sel == 0 => self.start_install(),
            KeyCode::Enter | KeyCode::Esc => self.go(Screen::Summary),
            _ => {}
        }
    }

    fn key_failed(&mut self, key: KeyEvent) {
        let n = FAILED_OPTIONS.len();
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.failed_sel = (self.failed_sel + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => self.failed_sel = (self.failed_sel + 1) % n,
            KeyCode::Enter => match FAILED_OPTIONS[self.failed_sel] {
                Msg::FailedRetry => self.start_install(),
                Msg::FailedBack => self.go(Screen::Summary),
                Msg::FailedShowLog => {
                    self.log_return = Screen::Failed;
                    self.log_scroll = 0;
                    self.go(Screen::Log);
                }
                _ => {
                    self.usb_sel = 0;
                    self.pending = Some(Task::ListUsb);
                    self.go(Screen::SaveLog);
                }
            },
            _ => {}
        }
    }

    fn key_log(&mut self, key: KeyEvent) {
        match key.code {
            KeyCode::Up => self.log_scroll += 1,
            KeyCode::PageUp => self.log_scroll += 10,
            KeyCode::Down => self.log_scroll = self.log_scroll.saturating_sub(1),
            KeyCode::PageDown => self.log_scroll = self.log_scroll.saturating_sub(10),
            KeyCode::Esc | KeyCode::Enter => self.go(self.log_return),
            _ => {}
        }
        self.log_scroll = self.log_scroll.min(self.log.len());
    }

    fn key_save_log(&mut self, key: KeyEvent) {
        // The devices, then "Refresh".
        let n = self.usb.len() + 1;
        match key.code {
            KeyCode::Up | KeyCode::BackTab => self.usb_sel = (self.usb_sel + n - 1) % n,
            KeyCode::Down | KeyCode::Tab => self.usb_sel = (self.usb_sel + 1) % n,
            KeyCode::Enter if self.usb_sel < self.usb.len() => {
                self.pending = Some(Task::SaveLog(self.usb_sel));
            }
            KeyCode::Enter => self.pending = Some(Task::ListUsb),
            KeyCode::Esc => self.go(Screen::Failed),
            _ => {}
        }
    }

    fn key_done(&mut self, key: KeyEvent) {
        if key.code == KeyCode::Enter && !self.rebooting {
            self.pending = Some(Task::Reboot);
        }
    }

    // -------------------------------------------------------------- tasks

    /// Runs the task a key started (the caller draws the busy note first).
    pub fn run_pending(&mut self) {
        let Some(task) = self.pending.take() else {
            return;
        };
        match task {
            Task::Refresh => self.refresh(),
            Task::FetchGithub(id) => match self.platform.github_keys(&id) {
                Ok(lines) => {
                    let keys: Vec<PublicKey> = lines
                        .iter()
                        .filter_map(|l| PublicKey::parse(l).ok())
                        .collect();
                    if keys.is_empty() {
                        self.error(self.tf(Msg::GithubNoKeys, &[("id", &id)]));
                    } else {
                        self.import = Some(Import { id, keys, sel: 0 });
                    }
                }
                Err(e) => self.error(self.tf(Msg::GithubFailed, &[("error", &e)])),
            },
            Task::EnableRemote => match self.platform.enable_remote_session() {
                Ok(session) => self.remote = Some(session),
                Err(e) => self.error(self.tf(Msg::RemoteFailed, &[("error", &e)])),
            },
            Task::Validate => {
                let result = match &self.plan {
                    Some(plan) => self.platform.validate(plan),
                    None => Err("no plan".to_owned()),
                };
                match result {
                    Ok(()) => {
                        self.confirm_sel = 1;
                        self.go(Screen::Confirm);
                    }
                    Err(e) => self.error(self.tf(Msg::SummaryInvalid, &[("error", &e)])),
                }
            }
            Task::ListUsb => {
                let disk = self
                    .plan
                    .as_ref()
                    .map(|p| p.disk.clone())
                    .unwrap_or_default();
                match self.platform.log_devices(&disk) {
                    Ok(devices) => {
                        self.usb = devices;
                        self.usb_sel = 0;
                    }
                    Err(e) => {
                        self.usb.clear();
                        self.error(self.tf(Msg::SaveLogFailed, &[("error", &e)]));
                    }
                }
            }
            Task::SaveLog(i) => {
                let Some(device) = self.usb.get(i).cloned() else {
                    return;
                };
                match self.platform.save_log(&device) {
                    Ok(file) => self.info_note(self.tf(
                        Msg::SaveLogDone,
                        &[("file", &file), ("device", &device.path)],
                    )),
                    Err(e) => self.error(self.tf(Msg::SaveLogFailed, &[("error", &e)])),
                }
            }
            Task::Reboot => {
                let result = match &self.plan {
                    Some(plan) => self.platform.reboot_into_installed(plan),
                    None => Err("no plan".to_owned()),
                };
                match result {
                    Ok(()) => {
                        self.rebooting = true;
                        self.info_note(self.t(Msg::Rebooting).to_owned());
                    }
                    Err(e) => self.error(self.tf(Msg::RebootFailed, &[("error", &e)])),
                }
            }
        }
    }

    fn refresh(&mut self) {
        let chosen = self.chosen_disk().map(|d| d.path.clone());
        self.info = self.platform.system_info();
        self.disk_sel = chosen
            .and_then(|p| self.info.disks.iter().position(|d| d.path == p))
            .or_else(|| sysinfo::default_disk(&self.info.disks));
    }

    fn start_install(&mut self) {
        let Some(plan) = self.plan.clone() else {
            self.go(Screen::Summary);
            return;
        };
        self.steps = [StepState::Waiting; 5];
        self.log.clear();
        self.failure = None;
        self.failed_sel = 0;
        let (tx, rx) = mpsc::channel();
        self.worker = Some(rx);
        let platform = Arc::clone(&self.platform);
        let secret = plan
            .credential
            .as_ref()
            .map(|c| Zeroizing::new(c.expose().to_owned()));
        tracing::info!(disk = %plan.disk, "installing");
        self.go(Screen::Progress);
        std::thread::spawn(move || {
            let mut reporter = WorkerReporter {
                tx: tx.clone(),
                platform: Arc::clone(&platform),
                secret,
                step: None,
            };
            let result = platform.install(&plan, &mut reporter);
            let (result, step) = match result {
                Ok(()) => (Ok(()), None),
                Err(InstallError::Step { step, message }) => {
                    (Err(reporter.clean(&message)), Some(step))
                }
                Err(e) => (Err(reporter.clean(&e.to_string())), reporter.step),
            };
            if let Err(message) = &result {
                platform.log_line(&format!("FAILED: {message}"));
            }
            let _ = tx.send(WorkerEvent::Finished(result, step));
        });
    }

    /// Takes what the install worker reported; call between key events.
    pub fn tick(&mut self) {
        let Some(rx) = &self.worker else {
            return;
        };
        let events: Vec<WorkerEvent> = rx.try_iter().collect();
        for event in events {
            self.apply(event);
        }
    }

    /// Waits for the install worker to finish (tests and the VM test).
    pub fn wait_install(&mut self, timeout: std::time::Duration) -> bool {
        let deadline = std::time::Instant::now() + timeout;
        while self.screen == Screen::Progress {
            let Some(rx) = &self.worker else {
                return false;
            };
            let left = deadline.saturating_duration_since(std::time::Instant::now());
            match rx.recv_timeout(left) {
                Ok(event) => self.apply(event),
                Err(_) => return false,
            }
        }
        true
    }

    fn apply(&mut self, event: WorkerEvent) {
        match event {
            WorkerEvent::Progress(Progress::Started(step)) => {
                self.set_step(step, StepState::Running(None));
            }
            WorkerEvent::Progress(Progress::Fraction(f)) => {
                if let Some(state) = self
                    .steps
                    .iter_mut()
                    .find(|s| matches!(s, StepState::Running(_)))
                {
                    *state = StepState::Running(Some(f.clamp(0.0, 1.0)));
                }
            }
            WorkerEvent::Progress(Progress::Finished(step)) => {
                self.set_step(step, StepState::Done);
            }
            WorkerEvent::Progress(Progress::Log(line)) => {
                self.log.push(line);
                if self.log.len() > LOG_LINES {
                    self.log.drain(..self.log.len() - LOG_LINES);
                }
            }
            WorkerEvent::Finished(Ok(()), _) => {
                self.worker = None;
                self.go(Screen::Done);
            }
            WorkerEvent::Finished(Err(message), step) => {
                self.worker = None;
                let step = step.or_else(|| {
                    Step::ALL
                        .iter()
                        .zip(self.steps.iter())
                        .find(|(_, s)| matches!(s, StepState::Running(_)))
                        .map(|(step, _)| *step)
                });
                if let Some(step) = step {
                    self.set_step(step, StepState::Failed);
                }
                self.failure = Some(Failure { step, message });
                self.go(Screen::Failed);
            }
        }
    }

    fn set_step(&mut self, step: Step, state: StepState) {
        if let Some(i) = Step::ALL.iter().position(|s| *s == step) {
            self.steps[i] = state;
        }
    }

    /// The selected item of the failure screen.
    pub fn failed_option(&self) -> Msg {
        FAILED_OPTIONS[self.failed_sel]
    }
}

/// Forwards the engine's progress to the screen and the log file, with the
/// credential removed from every line.
struct WorkerReporter {
    tx: Sender<WorkerEvent>,
    platform: Arc<dyn Platform>,
    secret: Option<Zeroizing<String>>,
    step: Option<Step>,
}

impl WorkerReporter {
    fn clean(&self, line: &str) -> String {
        let mut line: String = line
            .chars()
            .map(|c| if c.is_control() { ' ' } else { c })
            .collect();
        if let Some(secret) = &self.secret {
            if !secret.is_empty() {
                line = line.replace(secret.as_str(), "***");
            }
        }
        line
    }
}

impl Reporter for WorkerReporter {
    fn report(&mut self, progress: Progress) {
        let progress = match progress {
            Progress::Log(line) => {
                let line = self.clean(&line);
                self.platform.log_line(&line);
                Progress::Log(line)
            }
            Progress::Started(step) => {
                self.step = Some(step);
                self.platform.log_line(&format!("== {step:?}"));
                progress
            }
            other => other,
        };
        let _ = self.tx.send(WorkerEvent::Progress(progress));
    }
}
