//! `neurox-installer`: the installer on the console of the live system
//! (tty1) and in the remote install session (ADR 0013).
//!
//! Environment: `NEUROX_TUI_CJK=1` when the terminal can show Hangul
//! (kmscon with a CJK font; any TERM other than `linux` counts too, `0`
//! forces it off), `NEUROX_TUI_ASCII=1` for ASCII-only borders and bars,
//! `NEUROX_TUI_KMSCON=1` on kmscon (complete repaints, see `console`).

use std::sync::Arc;
use std::time::Duration;

use anyhow::Context;
use crossterm::event::{self, DisableBracketedPaste, EnableBracketedPaste, Event};
use crossterm::execute;
use neurox_installer_tui::app::{App, Options};
use neurox_installer_tui::console::Repaint;
use neurox_installer_tui::i18n::cjk_capable;
use neurox_installer_tui::platform::Live;
use neurox_installer_tui::ui;

/// Diagnostics of the installer itself (not the installation log).
const TRACE_FILE: &str = "/tmp/neurox-installer.trace";

fn main() -> anyhow::Result<()> {
    if let Ok(file) = std::fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(TRACE_FILE)
    {
        tracing_subscriber::fmt()
            .with_writer(std::sync::Mutex::new(file))
            .with_ansi(false)
            .init();
    }
    let opts = Options {
        cjk: cjk_capable(
            std::env::var("NEUROX_TUI_CJK").ok().as_deref(),
            std::env::var("TERM").ok().as_deref(),
        ),
        ascii: std::env::var("NEUROX_TUI_ASCII").is_ok_and(|v| v == "1"),
    };
    tracing::info!(cjk = opts.cjk, ascii = opts.ascii, "starting");

    let mut app = App::new(Arc::new(Live), opts);
    let mut terminal = ratatui::init();
    let _ = execute!(std::io::stdout(), EnableBracketedPaste);
    let result = run(&mut terminal, &mut app);
    let _ = execute!(std::io::stdout(), DisableBracketedPaste);
    ratatui::restore();
    result
}

fn run(terminal: &mut ratatui::DefaultTerminal, app: &mut App) -> anyhow::Result<()> {
    // Set by the ISO's console launcher: on kmscon, changed frames must be
    // repainted completely or old Hangul stays on screen (console.rs).
    let mut repaint = std::env::var("NEUROX_TUI_KMSCON")
        .is_ok_and(|v| v == "1")
        .then(Repaint::new);
    loop {
        terminal
            .draw(|frame| {
                ui::draw(frame, app);
                if let Some(repaint) = repaint.as_mut() {
                    repaint.apply(frame.buffer_mut());
                }
            })
            .context("drawing")?;
        if app.has_pending() {
            // The busy note is on screen now; the task may take seconds.
            app.run_pending();
            continue;
        }
        if app.quit {
            return Ok(());
        }
        if event::poll(Duration::from_millis(100)).context("reading keys")? {
            match event::read().context("reading keys")? {
                Event::Key(key) => app.on_key(key),
                Event::Paste(text) => app.on_paste(&text),
                _ => {}
            }
        }
        app.tick();
    }
}
