//! Terminal handling: raw mode for `wt attach`, hidden input for secrets.

use std::io::{BufRead, Write};

use rustix::termios::{self, LocalModes, OptionalActions, Termios};

pub fn stdin_is_tty() -> bool {
    termios::isatty(std::io::stdin())
}

/// Size of the controlling terminal (rows, cols), defaulting to 24x80.
pub fn size() -> (u16, u16) {
    match termios::tcgetwinsize(std::io::stdout()) {
        Ok(ws) if ws.ws_row > 0 && ws.ws_col > 0 => (ws.ws_row, ws.ws_col),
        _ => (24, 80),
    }
}

/// Restores the saved terminal settings when dropped.
pub struct RawGuard {
    saved: Termios,
}

impl RawGuard {
    pub fn enable() -> std::io::Result<Self> {
        let stdin = std::io::stdin();
        let saved = termios::tcgetattr(&stdin)?;
        let mut raw = saved.clone();
        raw.make_raw();
        termios::tcsetattr(&stdin, OptionalActions::Flush, &raw)?;
        Ok(Self { saved })
    }
}

impl Drop for RawGuard {
    fn drop(&mut self) {
        let _ = termios::tcsetattr(std::io::stdin(), OptionalActions::Flush, &self.saved);
    }
}

/// Reads one line from the terminal without echo.
pub fn read_hidden(prompt: &str) -> std::io::Result<String> {
    let stdin = std::io::stdin();
    let saved = termios::tcgetattr(&stdin)?;
    let mut quiet = saved.clone();
    quiet.local_modes.remove(LocalModes::ECHO);
    eprint!("{prompt}");
    std::io::stderr().flush()?;
    termios::tcsetattr(&stdin, OptionalActions::Flush, &quiet)?;
    let mut line = String::new();
    let result = stdin.lock().read_line(&mut line);
    let _ = termios::tcsetattr(&stdin, OptionalActions::Flush, &saved);
    eprintln!();
    result?;
    Ok(line.trim().to_owned())
}

/// Detects the detach sequence (Ctrl-b d) in a stream of key presses.
#[derive(Debug, Default)]
pub struct DetachDetector {
    pending_prefix: bool,
}

pub const PREFIX: u8 = 0x02; // Ctrl-b

impl DetachDetector {
    /// Returns the bytes to forward and whether to detach.
    pub fn feed(&mut self, input: &[u8]) -> (Vec<u8>, bool) {
        let mut out = Vec::with_capacity(input.len());
        for &b in input {
            if self.pending_prefix {
                self.pending_prefix = false;
                if b == b'd' {
                    return (out, true);
                }
                out.push(PREFIX);
                if b == PREFIX {
                    continue; // Ctrl-b Ctrl-b sends one Ctrl-b
                }
                out.push(b);
            } else if b == PREFIX {
                self.pending_prefix = true;
            } else {
                out.push(b);
            }
        }
        (out, false)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn detach_sequence() {
        let mut d = DetachDetector::default();
        assert_eq!(d.feed(b"ls\r"), (b"ls\r".to_vec(), false));
        assert_eq!(d.feed(&[b'x', PREFIX, b'd', b'y']), (b"x".to_vec(), true));
    }

    #[test]
    fn prefix_split_across_reads_and_escapes() {
        let mut d = DetachDetector::default();
        assert_eq!(d.feed(&[PREFIX]), (vec![], false));
        assert_eq!(d.feed(b"d"), (vec![], true));
        let mut d = DetachDetector::default();
        assert_eq!(d.feed(&[PREFIX, b'c']), (vec![PREFIX, b'c'], false));
        assert_eq!(d.feed(&[PREFIX, PREFIX]), (vec![PREFIX], false));
    }
}
