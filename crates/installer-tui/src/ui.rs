//! Drawing: one function per screen, 80x25 at least, 16 colours, no mouse.
//! With `Options::ascii` only ASCII is drawn (borders, bars, markers).

use neurox_core::system_config::{check_ssh_key, looks_like_secret};
use neurox_provision::disks::{human_size, BOOT_LABEL, ESP_SIZE, ROOT_LABEL, SUBVOLUMES};
use neurox_provision::install::Step;
use ratatui::layout::{Constraint, Layout, Rect};
use ratatui::style::{Color, Modifier, Style};
use ratatui::symbols::border;
use ratatui::text::{Line, Span};
use ratatui::widgets::{Block, Clear, Paragraph};
use ratatui::Frame;

use crate::app::{
    AgentFocus, App, HostFocus, KeysFocus, NoteKind, Screen, StepState, FAILED_OPTIONS, FLOW,
};
use crate::credential::{Agent, CredentialKind};
use crate::i18n::{Lang, Msg};
use crate::input::Input;
use crate::sysinfo::{BootMode, Detected, MIN_DISK, MIN_MEMORY};

const ASCII_BORDER: border::Set = border::Set {
    top_left: "+",
    top_right: "+",
    bottom_left: "+",
    bottom_right: "+",
    vertical_left: "|",
    vertical_right: "|",
    horizontal_top: "-",
    horizontal_bottom: "-",
};

fn bold() -> Style {
    Style::default().add_modifier(Modifier::BOLD)
}

fn dim() -> Style {
    Style::default().fg(Color::DarkGray)
}

fn warn() -> Style {
    Style::default().fg(Color::Yellow)
}

fn bad() -> Style {
    Style::default().fg(Color::Red).add_modifier(Modifier::BOLD)
}

fn good() -> Style {
    Style::default().fg(Color::Green)
}

fn selected() -> Style {
    Style::default()
        .fg(Color::Black)
        .bg(Color::Cyan)
        .add_modifier(Modifier::BOLD)
}

fn width(s: &str) -> usize {
    Span::raw(s).width()
}

/// Greedy word wrap by display width (Hangul is two columns).
pub fn wrap(text: &str, max: usize) -> Vec<String> {
    let mut out = Vec::new();
    for para in text.split('\n') {
        // Indentation is kept on every line of the paragraph.
        let body = para.trim_start_matches(' ');
        let indent = " ".repeat(para.len() - body.len());
        let max = max.saturating_sub(indent.len()).max(8);
        let first = out.len();
        let mut line = String::new();
        for word in body.split(' ') {
            let candidate = if line.is_empty() {
                word.to_owned()
            } else {
                format!("{line} {word}")
            };
            if width(&candidate) <= max {
                line = candidate;
                continue;
            }
            if !line.is_empty() {
                out.push(std::mem::take(&mut line));
            }
            // A word longer than the line is cut.
            let mut rest = word.to_owned();
            while width(&rest) > max {
                let mut cut = String::new();
                for c in rest.chars() {
                    if width(&format!("{cut}{c}")) > max {
                        break;
                    }
                    cut.push(c);
                }
                rest = rest[cut.len()..].to_owned();
                out.push(cut);
            }
            line = rest;
        }
        out.push(line);
        for l in &mut out[first..] {
            l.insert_str(0, &indent);
        }
    }
    out
}

/// Lines of a screen, with the text cursor of the focused field.
struct Body {
    lines: Vec<Line<'static>>,
    width: usize,
    ascii: bool,
    cursor: Option<(u16, u16)>,
}

impl Body {
    fn new(width: u16, ascii: bool) -> Self {
        Self {
            lines: Vec::new(),
            width: width as usize,
            ascii,
            cursor: None,
        }
    }

    fn styled(&mut self, text: &str, style: Style) {
        for l in wrap(text, self.width) {
            self.lines.push(Line::styled(l, style));
        }
    }

    fn text(&mut self, text: &str) {
        self.styled(text, Style::default());
    }

    fn blank(&mut self) {
        self.lines.push(Line::default());
    }

    fn line(&mut self, line: Line<'static>) {
        self.lines.push(line);
    }

    fn marker(&self, on: bool) -> &'static str {
        if on {
            "> "
        } else {
            "  "
        }
    }

    fn item(&mut self, text: &str, on: bool, enabled: bool) {
        let style = if on {
            selected()
        } else if enabled {
            Style::default()
        } else {
            dim()
        };
        let marker = self.marker(on);
        self.lines.push(Line::from(vec![
            Span::raw(marker),
            Span::styled(format!(" {text} "), style),
        ]));
    }

    /// `label [value]`; masked fields show `*`.
    fn input(&mut self, label: &str, input: &Input, focused: bool, masked: bool) {
        let shown: String = if masked {
            "*".repeat(input.value().chars().count())
        } else {
            input.value().to_owned()
        };
        let label = format!("{label}: ");
        let room = self.width.saturating_sub(width(&label) + 3).max(4);
        // Keep the cursor visible in long values (pasted keys).
        let chars: Vec<char> = shown.chars().collect();
        let start = input.cursor().saturating_sub(room.saturating_sub(1));
        let visible: String = chars.iter().skip(start).take(room).collect();
        let field_style = if focused {
            Style::default()
                .fg(Color::White)
                .bg(Color::Blue)
                .add_modifier(Modifier::BOLD)
        } else {
            Style::default().bg(Color::DarkGray)
        };
        let pad = room.saturating_sub(width(&visible));
        if focused {
            let before: String = chars
                .iter()
                .skip(start)
                .take(input.cursor() - start)
                .collect();
            let x = width(&label) + 1 + width(&before);
            self.cursor = Some((x as u16, self.lines.len() as u16));
        }
        let label_style = if focused { bold() } else { Style::default() };
        self.lines.push(Line::from(vec![
            Span::styled(label, label_style),
            Span::raw("["),
            Span::styled(format!("{visible}{}", " ".repeat(pad)), field_style),
            Span::raw("]"),
        ]));
    }

    fn buttons(&mut self, labels: &[&str], sel: usize) {
        let mut spans = vec![Span::raw("    ")];
        for (i, l) in labels.iter().enumerate() {
            let style = if i == sel {
                selected()
            } else {
                Style::default()
            };
            spans.push(Span::styled(format!("[ {l} ]"), style));
            spans.push(Span::raw("   "));
        }
        self.lines.push(Line::from(spans));
    }

    fn row(&mut self, label: &str, value: &str, label_width: usize) {
        let pad = label_width.saturating_sub(width(label));
        self.lines.push(Line::from(vec![
            Span::styled(format!("{label}{} ", " ".repeat(pad)), bold()),
            Span::raw(value.to_owned()),
        ]));
    }

    fn render(self, frame: &mut Frame, area: Rect) {
        if let Some((x, y)) = self.cursor {
            if y < area.height && x < area.width {
                frame.set_cursor_position((area.x + x, area.y + y));
            }
        }
        frame.render_widget(Paragraph::new(self.lines), area);
    }
}

/// `first..last` of `len` items so that `sel` is visible in `rows`.
fn window(len: usize, sel: usize, rows: usize) -> std::ops::Range<usize> {
    if len <= rows || rows == 0 {
        return 0..len;
    }
    let start = sel.saturating_sub(rows / 2).min(len - rows);
    start..start + rows
}

fn bar(fraction: f32, cells: usize, ascii: bool) -> String {
    let filled = ((fraction.clamp(0.0, 1.0) * cells as f32).round() as usize).min(cells);
    let (full, empty) = if ascii { ("#", ".") } else { ("█", "░") };
    format!("[{}{}]", full.repeat(filled), empty.repeat(cells - filled))
}

fn centered(area: Rect, w: u16, h: u16) -> Rect {
    let w = w.min(area.width);
    let h = h.min(area.height);
    Rect {
        x: area.x + (area.width - w) / 2,
        y: area.y + (area.height - h) / 2,
        width: w,
        height: h,
    }
}

fn block(app: &App, title: &str) -> Block<'static> {
    let set = if app.opts.ascii {
        ASCII_BORDER
    } else {
        border::PLAIN
    };
    Block::bordered()
        .border_set(set)
        .border_style(Style::default().fg(Color::Cyan))
        .title(Span::styled(format!(" {title} "), bold()))
}

/// Draws a popup over the screen; `fill` adds the lines.
fn popup(frame: &mut Frame, app: &App, title: &str, w: u16, fill: impl FnOnce(&mut Body)) {
    let mut body = Body::new(w.saturating_sub(4), app.opts.ascii);
    fill(&mut body);
    let h = body.lines.len() as u16 + 2;
    let area = centered(frame.area(), w, h);
    frame.render_widget(Clear, area);
    let b = block(app, title).style(Style::default());
    let inner = b.inner(area);
    frame.render_widget(b, area);
    let inner = Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    };
    body.render(frame, inner);
}

pub fn draw(frame: &mut Frame, app: &App) {
    let [top, main, note, help] = Layout::vertical([
        Constraint::Length(1),
        Constraint::Min(5),
        Constraint::Length(1),
        Constraint::Length(1),
    ])
    .areas(frame.area());

    let step = app
        .screen
        .flow_index()
        .map(|i| format!("{}/{} ", i + 1, FLOW.len()))
        .unwrap_or_default();
    let title = format!(" {}", app.t(Msg::AppTitle));
    let gap = (top.width as usize).saturating_sub(width(&title) + width(&step));
    frame.render_widget(
        Paragraph::new(format!("{title}{}{step}", " ".repeat(gap))).style(
            Style::default()
                .fg(Color::White)
                .bg(Color::Blue)
                .add_modifier(Modifier::BOLD),
        ),
        top,
    );

    // The erase dialog is drawn over the summary.
    let under = if app.screen == Screen::Confirm {
        Screen::Summary
    } else {
        app.screen
    };
    let b = block(app, app.t(under.title()));
    let inner = b.inner(main);
    frame.render_widget(b, main);
    let inner = Rect {
        x: inner.x + 1,
        width: inner.width.saturating_sub(2),
        ..inner
    };
    let mut body = Body::new(inner.width, app.opts.ascii);
    let rows = inner.height as usize;
    match app.screen {
        Screen::Language => language(app, &mut body),
        Screen::Check => check(app, &mut body),
        Screen::Network => network(app, &mut body),
        Screen::Remote => remote(app, &mut body),
        Screen::Disk => disk(app, &mut body, rows),
        Screen::User => user(app, &mut body),
        Screen::Keys => keys(app, &mut body, rows),
        Screen::Agent => agent(app, &mut body),
        Screen::Host => host(app, &mut body, rows),
        Screen::Summary | Screen::Confirm => summary(app, &mut body),
        Screen::Progress => progress(app, &mut body, rows),
        Screen::Failed => failed(app, &mut body),
        Screen::Log => log_view(app, &mut body, rows),
        Screen::SaveLog => save_log(app, &mut body),
        Screen::Done => done(app, &mut body),
    }
    body.render(frame, inner);

    if let Some(n) = &app.note {
        let style = match n.kind {
            NoteKind::Error => bad(),
            NoteKind::Info => good(),
        };
        let text = wrap(&n.text, note.width as usize).join(" ");
        frame.render_widget(
            Paragraph::new(Line::styled(format!(" {text}"), style)),
            note,
        );
    }
    frame.render_widget(
        Paragraph::new(format!(" {}", app.t(app.screen.help_line())))
            .style(Style::default().fg(Color::Black).bg(Color::Gray)),
        help,
    );

    // Dialogs over the screen.
    if app.screen == Screen::Confirm {
        confirm(frame, app);
    }
    if let (Screen::Keys, Some(import)) = (app.screen, &app.import) {
        let text = app.tf(Msg::GithubConfirm, &[("id", &import.id)]);
        popup(frame, app, app.t(Msg::GithubConfirmTitle), 76, |b| {
            b.text(&text);
            b.blank();
            for k in import.keys.iter().take(10) {
                b.line(Line::raw(format!("  {}", k.describe())));
            }
            if import.keys.len() > 10 {
                b.line(Line::raw(format!("  ... +{}", import.keys.len() - 10)));
            }
            b.blank();
            b.buttons(&[app.t(Msg::Yes), app.t(Msg::No)], import.sel);
        });
    }
    if app.help {
        let text = app.t(app.screen.help());
        popup(frame, app, app.t(Msg::HelpTitle), 70, |b| {
            b.text(text);
            b.blank();
            b.text(app.t(Msg::HelpGeneral));
        });
    }
    if let Some(msg) = app.busy() {
        let text = app.t(msg);
        popup(frame, app, app.t(Msg::BusyTitle), 50, |b| b.text(text));
    }
}

fn language(app: &App, b: &mut Body) {
    b.styled(Msg::LangPrompt.text(Lang::En), bold());
    if app.opts.cjk {
        b.styled(Msg::LangPrompt.text(Lang::Ko), bold());
    }
    b.blank();
    b.item("English", app.lang_sel == 0, true);
    if app.opts.cjk {
        b.item("한국어 (Korean)", app.lang_sel == 1, true);
    } else {
        b.item(
            Msg::KoreanUnavailable.text(Lang::En),
            app.lang_sel == 1,
            false,
        );
        b.blank();
        b.styled(Msg::LangNoCjk.text(Lang::En), dim());
    }
}

fn status(b: &mut Body, app: &App, label: &str, value: &str, problem: Option<&str>) {
    let (s, style) = match problem {
        None => (app.t(Msg::StatusOk), good()),
        Some(_) => (app.t(Msg::StatusWarn), warn()),
    };
    let lw = 16usize;
    let pad = lw.saturating_sub(width(label));
    let vw = 40usize;
    let vpad = vw.saturating_sub(width(value));
    b.line(Line::from(vec![
        Span::styled(format!("{label}{}", " ".repeat(pad)), bold()),
        Span::raw(format!("{value}{}", " ".repeat(vpad))),
        Span::styled(s.to_owned(), style),
    ]));
    if let Some(p) = problem {
        b.styled(&format!("  {p}"), warn());
    }
}

fn check(app: &App, b: &mut Body) {
    let info = &app.info;
    b.text(app.t(Msg::CheckIntro));
    b.blank();
    let boot = match info.boot {
        Some(BootMode::Uefi) => "UEFI",
        Some(BootMode::Bios) => "BIOS",
        None => "?",
    };
    status(b, app, app.t(Msg::CheckBoot), boot, None);
    let mem = info.memory.map(human_size).unwrap_or_else(|| "?".into());
    let mem_problem = match info.memory {
        Some(m) if m >= MIN_MEMORY => None,
        _ => Some(app.t(Msg::CheckMemoryLow)),
    };
    status(b, app, app.t(Msg::CheckMemory), &mem, mem_problem);
    let largest = info
        .disks
        .iter()
        .filter(|d| d.usable())
        .map(|d| d.size)
        .max();
    let disk_value = match largest {
        Some(size) => app.tf(
            Msg::CheckDiskValue,
            &[
                (
                    "n",
                    &info.disks.iter().filter(|d| d.usable()).count().to_string(),
                ),
                ("size", &human_size(size)),
            ],
        ),
        None => app.t(Msg::CheckDiskNone).to_owned(),
    };
    let disk_problem = match largest {
        Some(size) if size >= MIN_DISK => None,
        Some(_) => Some(app.t(Msg::CheckDiskSmall)),
        None => Some(app.t(Msg::DiskNone)),
    };
    status(b, app, app.t(Msg::CheckDisk), &disk_value, disk_problem);
    let addrs = info.net.addresses();
    let net_value = addrs.first().cloned().unwrap_or_else(|| "-".into());
    let net_problem = (!info.net.connected()).then(|| app.t(Msg::CheckNetworkNone));
    status(b, app, app.t(Msg::CheckNetwork), &net_value, net_problem);
    b.blank();
    b.styled(app.t(Msg::CheckFooter), dim());
}

fn network(app: &App, b: &mut Body) {
    let net = &app.info.net;
    b.text(app.t(Msg::NetIntro));
    b.blank();
    if net.interfaces.is_empty() {
        b.styled(app.t(Msg::NetNoInterface), warn());
    }
    for i in &net.interfaces {
        let state = if i.up {
            app.t(Msg::NetUp)
        } else {
            app.t(Msg::NetDown)
        };
        let addrs = if i.addresses.is_empty() {
            "-".to_owned()
        } else {
            i.addresses.join("  ")
        };
        b.text(&format!("{:<10} {:<8} {addrs}", i.name, state));
    }
    b.blank();
    let lw = 12;
    b.row(
        app.t(Msg::NetGateway),
        net.gateway.as_deref().unwrap_or("-"),
        lw,
    );
    let dns = if net.dns.is_empty() {
        "-".to_owned()
    } else {
        net.dns.join("  ")
    };
    b.row(app.t(Msg::NetDns), &dns, lw);
    b.blank();
    if !net.connected() {
        b.styled(app.t(Msg::CheckNetworkNone), warn());
    }
    b.styled(app.t(Msg::NetStaticLater), dim());
    b.blank();
    b.item(app.t(Msg::NetContinue), app.net_sel == 0, true);
    b.item(app.t(Msg::NetRefresh), app.net_sel == 1, true);
}

fn remote(app: &App, b: &mut Body) {
    match &app.remote {
        None => {
            b.text(app.t(Msg::RemoteIntro));
            b.blank();
            b.item(app.t(Msg::RemoteNo), app.remote_sel == 0, true);
            b.item(
                app.t(Msg::RemoteYes),
                app.remote_sel == 1,
                app.info.net.connected(),
            );
            if !app.info.net.connected() {
                b.blank();
                b.styled(app.t(Msg::RemoteNeedsNetwork), warn());
            }
        }
        Some(session) => {
            b.text(app.t(Msg::RemoteOn));
            b.blank();
            for addr in &session.addresses {
                b.styled(&format!("    ssh {}@{addr}", session.user), bold());
            }
            b.blank();
            b.text(app.t(Msg::RemotePassword));
            // Spaced out and framed so it can be read from a distance.
            let spaced: String = session
                .password
                .chars()
                .map(|c| c.to_string())
                .collect::<Vec<_>>()
                .join(" ");
            let w = width(&spaced) + 4;
            let (h, v, c) = if b.ascii {
                ("-", "|", "+")
            } else {
                ("═", "║", "")
            };
            let corners: [&str; 4] = if b.ascii {
                [c, c, c, c]
            } else {
                ["╔", "╗", "╚", "╝"]
            };
            let big = Style::default()
                .fg(Color::Yellow)
                .add_modifier(Modifier::BOLD);
            b.line(Line::styled(
                format!("    {}{}{}", corners[0], h.repeat(w), corners[1]),
                big,
            ));
            b.line(Line::styled(format!("    {v}{}{v}", " ".repeat(w)), big));
            b.line(Line::styled(format!("    {v}  {spaced}  {v}"), big));
            b.line(Line::styled(format!("    {v}{}{v}", " ".repeat(w)), big));
            b.line(Line::styled(
                format!("    {}{}{}", corners[2], h.repeat(w), corners[3]),
                big,
            ));
            b.blank();
            b.text(app.t(Msg::RemoteStart));
            b.styled("    sudo neurox-installer", bold());
            b.blank();
            b.text(app.t(Msg::RemoteEnds));
            b.styled(app.t(Msg::RemoteContinue), dim());
        }
    }
}

fn detected_name(app: &App, d: Detected) -> &'static str {
    app.t(match d {
        Detected::Windows => Msg::OsWindows,
        Detected::Linux => Msg::OsLinux,
        Detected::MacOs => Msg::OsMacos,
        Detected::Neurox => Msg::OsNeurox,
    })
}

fn disk(app: &App, b: &mut Body, rows: usize) {
    b.text(app.t(Msg::DiskIntro));
    b.blank();
    let disks = &app.info.disks;
    if disks.is_empty() {
        b.styled(app.t(Msg::DiskNone), bad());
        return;
    }
    let sel = app.disk_sel.unwrap_or(0);
    for i in window(disks.len(), sel, rows.saturating_sub(12).max(3)) {
        let d = &disks[i];
        let contents = if d.partitions.is_empty() {
            app.t(Msg::DiskEmpty).to_owned()
        } else {
            let mut s = app.tf(
                Msg::DiskPartitions,
                &[("n", &d.partitions.len().to_string())],
            );
            if !d.detected.is_empty() {
                let names: Vec<&str> = d.detected.iter().map(|o| detected_name(app, *o)).collect();
                s.push_str(": ");
                s.push_str(&names.join(", "));
            }
            s
        };
        let mut text = format!(
            "{:<14} {:>10}  {:<18} {contents}",
            d.path,
            human_size(d.size),
            d.model.chars().take(18).collect::<String>()
        );
        if d.in_use {
            text.push_str(&format!("  ({})", app.t(Msg::DiskInUseShort)));
        } else if d.size < MIN_DISK {
            text.push_str(&format!("  ({})", app.t(Msg::DiskSmallShort)));
        }
        b.item(&text, Some(i) == app.disk_sel, d.usable());
    }
    if let Some(d) = app.chosen_disk() {
        b.blank();
        b.styled(&app.tf(Msg::DiskLayout, &[("disk", &d.path)]), bold());
        let esp = 512 * 1024 * 1024;
        let rest = human_size(d.size.saturating_sub(esp));
        let mounts: Vec<&str> = SUBVOLUMES.iter().map(|(_, m)| *m).collect();
        b.text(&format!(
            "  1  {BOOT_LABEL:<8} {:>10}  {}",
            ESP_SIZE.replace('M', " MiB"),
            app.t(Msg::DiskEsp)
        ));
        b.text(&format!(
            "  2  {ROOT_LABEL:<8} {rest:>10}  btrfs: {}",
            mounts.join(" ")
        ));
        b.blank();
        b.styled(app.t(Msg::DiskErased), warn());
    }
}

fn user(app: &App, b: &mut Body) {
    b.text(app.t(Msg::UserIntro));
    b.blank();
    b.input(app.t(Msg::UserLabel), &app.user, true, false);
    b.blank();
    b.styled(app.t(Msg::UserRule), dim());
}

fn keys(app: &App, b: &mut Body, rows: usize) {
    b.text(app.t(Msg::KeysIntro));
    b.blank();
    b.input(
        app.t(Msg::KeysGithubLabel),
        &app.github,
        app.keys_focus == KeysFocus::Github,
        false,
    );
    b.styled(&format!("  {}", app.t(Msg::KeysGithubHint)), dim());
    b.input(
        app.t(Msg::KeysPasteLabel),
        &app.paste,
        app.keys_focus == KeysFocus::Paste,
        // A token pasted by mistake is not shown.
        check_ssh_key(app.paste.value()).is_err() && looks_like_secret(app.paste.value()),
    );
    b.styled(&format!("  {}", app.t(Msg::KeysPasteHint)), dim());
    b.blank();
    b.styled(
        &app.tf(Msg::KeysList, &[("n", &app.keys.len().to_string())]),
        bold(),
    );
    if app.keys.is_empty() {
        b.styled(&format!("  {}", app.t(Msg::KeysNone)), warn());
    }
    let room = rows.saturating_sub(b.lines.len() + 2).max(2);
    for i in window(app.keys.len(), app.key_sel, room) {
        let on = app.keys_focus == KeysFocus::List && i == app.key_sel;
        b.item(&app.keys[i].describe(), on, true);
    }
    if let Some(id) = &app.github_id {
        b.styled(&app.tf(Msg::KeysGithubSet, &[("id", id)]), dim());
    }
}

fn agent_name(app: &App, a: Agent) -> &'static str {
    app.t(match a {
        Agent::Claude => Msg::AgentClaude,
        Agent::Codex => Msg::AgentCodex,
        Agent::Shell => Msg::AgentShell,
    })
}

fn agent(app: &App, b: &mut Body) {
    b.text(app.t(Msg::AgentIntro));
    b.blank();
    for a in Agent::ALL {
        b.item(
            agent_name(app, a),
            a == app.agent && app.agent_focus == AgentFocus::List
                || a == app.agent && app.agent_focus == AgentFocus::Credential,
            true,
        );
    }
    b.blank();
    if !app.agent.needs_credential() {
        b.styled(app.t(Msg::AgentNoCredential), dim());
        return;
    }
    b.input(
        app.t(Msg::CredentialLabel),
        &app.credential.0,
        app.agent_focus == AgentFocus::Credential,
        true,
    );
    let value = app.credential.0.value();
    if !value.is_empty() {
        let kind = CredentialKind::of(value);
        let name = app.t(match kind {
            CredentialKind::AnthropicApiKey => Msg::CredAnthropicKey,
            CredentialKind::ClaudeToken => Msg::CredClaudeToken,
            CredentialKind::OpenAiApiKey => Msg::CredOpenAiKey,
            CredentialKind::Unknown => Msg::CredUnknown,
        });
        if kind.fits(app.agent) {
            b.styled(&format!("  {name}"), good());
        } else if kind == CredentialKind::Unknown {
            b.styled(&format!("  {name}"), warn());
        } else {
            b.styled(
                &format!("  {}", app.tf(Msg::CredWrongAgent, &[("kind", name)])),
                warn(),
            );
        }
    }
    b.blank();
    match app.agent {
        Agent::Claude => b.text(app.t(Msg::AgentClaudeHint)),
        _ => b.text(app.t(Msg::AgentCodexHint)),
    }
    b.styled(
        &app.tf(Msg::AgentLater, &[("agent", app.agent.name())]),
        dim(),
    );
}

fn host(app: &App, b: &mut Body, rows: usize) {
    b.input(
        app.t(Msg::HostLabel),
        &app.host,
        app.host_focus == HostFocus::Name,
        false,
    );
    b.styled(&format!("  {}", app.t(Msg::HostRule)), dim());
    b.blank();
    b.row(app.t(Msg::ZoneLabel), &app.zone, 0);
    b.input(
        app.t(Msg::ZoneSearch),
        &app.zone_filter,
        app.host_focus == HostFocus::Zone,
        false,
    );
    let zones = app.filtered_zones();
    if zones.is_empty() {
        b.styled(app.t(Msg::ZoneNone), warn());
        return;
    }
    let sel = zones.iter().position(|z| *z == app.zone).unwrap_or(0);
    let room = rows.saturating_sub(b.lines.len() + 1).max(3);
    for i in window(zones.len(), sel, room) {
        b.item(zones[i], i == sel, true);
    }
}

fn summary(app: &App, b: &mut Body) {
    b.text(app.t(Msg::SummaryIntro));
    b.blank();
    let lw = 14;
    let lang = match app.lang {
        Lang::En => "English",
        Lang::Ko => "한국어",
    };
    b.row(app.t(Msg::SumLanguage), lang, lw);
    let disk = app
        .chosen_disk()
        .map(|d| {
            format!(
                "{} {} {} ({})",
                d.path,
                human_size(d.size),
                d.model,
                app.t(Msg::SumErased)
            )
        })
        .unwrap_or_default();
    b.row(app.t(Msg::SumDisk), &disk, lw);
    b.row(app.t(Msg::SumUser), app.user.value(), lw);
    let mut keys = app.tf(Msg::SumKeys, &[("n", &app.keys.len().to_string())]);
    if let Some(id) = &app.github_id {
        keys.push_str(&format!(" (GitHub: {id})"));
    }
    b.row(app.t(Msg::SumKeysLabel), &keys, lw);
    b.row(app.t(Msg::SumAgent), agent_name(app, app.agent), lw);
    if app.agent.needs_credential() {
        let cred = if app.credential.0.is_empty() {
            app.t(Msg::SumCredentialLater)
        } else {
            app.t(Msg::SumCredentialGiven)
        };
        b.row(app.t(Msg::SumCredential), cred, lw);
    }
    b.row(app.t(Msg::SumHost), app.host.value(), lw);
    b.row(app.t(Msg::SumZone), &app.zone, lw);
    b.row(app.t(Msg::SumNetwork), "DHCP", lw);
    let remote = if app.remote.is_some() {
        app.t(Msg::SumOn)
    } else {
        app.t(Msg::SumOff)
    };
    b.row(app.t(Msg::SumRemote), remote, lw);
    b.blank();
    b.styled(app.t(Msg::SummaryInstall), bold());
}

fn confirm(frame: &mut Frame, app: &App) {
    let Some(d) = app.chosen_disk() else {
        return;
    };
    let erase = app.tf(Msg::ConfirmErase, &[("disk", &d.path)]);
    let describe = format!("{} {} {}", d.path, human_size(d.size), d.model);
    popup(frame, app, app.t(Msg::TitleConfirm), 60, |b| {
        b.blank();
        b.styled(&erase, bad());
        b.text(&describe);
        b.blank();
        b.text(app.t(Msg::ConfirmQuestion));
        b.blank();
        b.buttons(&[app.t(Msg::Yes), app.t(Msg::No)], app.confirm_sel);
    });
}

fn step_name(app: &App, step: Step) -> &'static str {
    app.t(match step {
        Step::Partition => Msg::StepPartition,
        Step::FileSystems => Msg::StepFileSystems,
        Step::Copy => Msg::StepCopy,
        Step::BootLoader => Msg::StepBootLoader,
        Step::Settings => Msg::StepSettings,
    })
}

fn progress(app: &App, b: &mut Body, rows: usize) {
    let disk = app.plan.as_ref().map(|p| p.disk.as_str()).unwrap_or("");
    b.text(&app.tf(Msg::ProgressIntro, &[("disk", disk)]));
    b.blank();
    for (step, state) in Step::ALL.iter().zip(app.steps.iter()) {
        let (mark, fraction, style) = match state {
            StepState::Waiting => (" ", 0.0, dim()),
            StepState::Running(f) => (">", f.unwrap_or(0.0), bold()),
            StepState::Done => ("x", 1.0, good()),
            StepState::Failed => ("!", 0.0, bad()),
        };
        let name = step_name(app, *step);
        let pad = 22usize.saturating_sub(width(name));
        let pct = match state {
            StepState::Running(None) => "  ...".to_owned(),
            _ => format!("{:>4}%", (fraction * 100.0).round() as u32),
        };
        b.line(Line::styled(
            format!(
                "[{mark}] {name}{} {} {pct}",
                " ".repeat(pad),
                bar(fraction, 30, b.ascii)
            ),
            style,
        ));
    }
    b.blank();
    b.styled(app.t(Msg::LogTitle), bold());
    let room = rows.saturating_sub(b.lines.len()).max(1);
    let start = app.log.len().saturating_sub(room);
    for line in &app.log[start..] {
        let cut: String = line.chars().take(b.width).collect();
        b.styled(&cut, dim());
    }
}

fn failed(app: &App, b: &mut Body) {
    if let Some(f) = &app.failure {
        let at = match f.step {
            Some(step) => app.tf(Msg::FailedAt, &[("step", step_name(app, step))]),
            None => app.t(Msg::FailedUnknown).to_owned(),
        };
        b.styled(&at, bad());
        b.blank();
        for l in f.message.lines().take(6) {
            b.styled(l, warn());
        }
    }
    b.blank();
    for (i, msg) in FAILED_OPTIONS.iter().enumerate() {
        b.item(app.t(*msg), i == app.failed_sel, true);
    }
    b.blank();
    b.styled(app.t(Msg::FailedShell), dim());
}

fn log_view(app: &App, b: &mut Body, rows: usize) {
    if app.log.is_empty() {
        b.styled(app.t(Msg::LogEmpty), dim());
        return;
    }
    let end = app.log.len().saturating_sub(app.log_scroll);
    let start = end.saturating_sub(rows);
    for line in &app.log[start..end] {
        let cut: String = line.chars().take(b.width).collect();
        b.line(Line::raw(cut));
    }
}

fn save_log(app: &App, b: &mut Body) {
    b.text(app.t(Msg::SaveLogIntro));
    b.blank();
    if app.usb.is_empty() {
        b.styled(app.t(Msg::SaveLogNone), warn());
        b.blank();
    }
    for (i, d) in app.usb.iter().enumerate() {
        b.item(
            &format!(
                "{:<14} {:<12} {:>10}",
                d.path,
                d.label.as_deref().unwrap_or(""),
                human_size(d.size)
            ),
            i == app.usb_sel,
            true,
        );
    }
    b.item(app.t(Msg::NetRefresh), app.usb_sel == app.usb.len(), true);
}

fn done(app: &App, b: &mut Body) {
    let disk = app.plan.as_ref().map(|p| p.disk.as_str()).unwrap_or("");
    b.styled(&app.tf(Msg::DoneIntro, &[("disk", disk)]), good());
    b.blank();
    b.text(app.t(Msg::DoneSsh));
    b.blank();
    b.styled(&format!("    {}", app.ssh_command()), bold());
    b.blank();
    b.styled(app.t(Msg::DoneAddress), dim());
    b.text(app.t(Msg::DoneMedium));
    b.blank();
    b.item(app.t(Msg::DoneReboot), !app.rebooting, true);
}
