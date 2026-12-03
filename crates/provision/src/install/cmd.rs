//! Running the installer's commands: every line they print goes to the
//! reporter's log, and a failure carries the last lines of output.
//!
//! No secret is ever passed as an argument: command lines are logged.

use std::io::{BufRead, BufReader, Read, Write};
use std::process::{Command, Stdio};
use std::sync::mpsc;

use super::{Progress, Reporter};

/// A program and its arguments.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Cmd {
    pub program: String,
    pub args: Vec<String>,
}

impl Cmd {
    pub fn new<I, S>(program: &str, args: I) -> Self
    where
        I: IntoIterator<Item = S>,
        S: Into<String>,
    {
        Self {
            program: program.to_owned(),
            args: args.into_iter().map(Into::into).collect(),
        }
    }

    /// `program arg …` for the log.
    pub fn line(&self) -> String {
        std::iter::once(self.program.as_str())
            .chain(self.args.iter().map(String::as_str))
            .collect::<Vec<_>>()
            .join(" ")
    }

    fn command(&self) -> Command {
        let mut command = Command::new(&self.program);
        command.args(&self.args);
        command
    }
}

/// Lines of output kept for an error message.
const TAIL: usize = 8;

/// Runs `cmd`, reporting `+ <command line>` and then each output line
/// (stdout and stderr) as [`Progress::Log`]; `on_line` sees every line too.
pub fn run_logged(
    cmd: &Cmd,
    report: &mut dyn Reporter,
    on_line: &mut dyn FnMut(&str, &mut dyn Reporter),
) -> Result<(), String> {
    report.report(Progress::Log(format!("+ {}", cmd.line())));
    tracing::info!(command = %cmd.line(), "running");
    let mut child = cmd
        .command()
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", cmd.program))?;
    let (tx, rx) = mpsc::channel::<String>();
    let mut readers = Vec::new();
    if let Some(out) = child.stdout.take() {
        readers.push(spawn_reader(out, tx.clone()));
    }
    if let Some(err) = child.stderr.take() {
        readers.push(spawn_reader(err, tx.clone()));
    }
    drop(tx);
    let mut tail: std::collections::VecDeque<String> = std::collections::VecDeque::new();
    for line in rx {
        on_line(&line, report);
        report.report(Progress::Log(line.clone()));
        if tail.len() == TAIL {
            tail.pop_front();
        }
        tail.push_back(line);
    }
    for reader in readers {
        let _ = reader.join();
    }
    let status = child
        .wait()
        .map_err(|e| format!("waiting for {}: {e}", cmd.program))?;
    if status.success() {
        Ok(())
    } else {
        let tail: Vec<String> = tail.into_iter().collect();
        Err(if tail.is_empty() {
            format!("{} failed ({status})", cmd.program)
        } else {
            format!("{} failed ({status}): {}", cmd.program, tail.join(" | "))
        })
    }
}

fn spawn_reader<R: Read + Send + 'static>(
    pipe: R,
    tx: mpsc::Sender<String>,
) -> std::thread::JoinHandle<()> {
    std::thread::spawn(move || {
        let mut reader = BufReader::new(pipe);
        let mut buf = Vec::new();
        loop {
            buf.clear();
            match reader.read_until(b'\n', &mut buf) {
                Ok(0) | Err(_) => break,
                Ok(_) => {
                    // Progress bars redraw with `\r`; keep the last state.
                    let text = String::from_utf8_lossy(&buf);
                    let text = text.trim_end_matches(['\n', '\r']);
                    let text = text.rsplit('\r').next().unwrap_or(text);
                    if tx.send(text.to_owned()).is_err() {
                        break;
                    }
                }
            }
        }
    })
}

/// Runs `cmd` and returns its standard output (not logged).
pub fn output(cmd: &Cmd) -> Result<String, String> {
    let out = cmd
        .command()
        .stdin(Stdio::null())
        .output()
        .map_err(|e| format!("cannot run {}: {e}", cmd.program))?;
    if !out.status.success() {
        return Err(format!(
            "{} failed ({}): {}",
            cmd.program,
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// Runs `cmd` with `input` on its standard input (for secrets: `chpasswd`).
/// Neither the input nor the output is logged.
pub fn run_with_input(cmd: &Cmd, input: &[u8]) -> Result<(), String> {
    let mut child = cmd
        .command()
        .stdin(Stdio::piped())
        .stdout(Stdio::null())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("cannot run {}: {e}", cmd.program))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(input)
            .map_err(|e| format!("writing to {}: {e}", cmd.program))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("waiting for {}: {e}", cmd.program))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(format!(
            "{} failed ({}): {}",
            cmd.program,
            out.status,
            String::from_utf8_lossy(&out.stderr).trim()
        ))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[derive(Default)]
    struct Log(Vec<Progress>);
    impl Reporter for Log {
        fn report(&mut self, progress: Progress) {
            self.0.push(progress);
        }
    }

    #[test]
    fn logs_command_and_output_lines() {
        let mut log = Log::default();
        let mut seen = Vec::new();
        let cmd = Cmd::new("sh", ["-c", "echo one; echo two >&2; printf 'a\\rb\\n'"]);
        let result = run_logged(&cmd, &mut log, &mut |l, _| seen.push(l.to_owned()));
        assert_eq!(result, Ok(()));
        assert_eq!(
            log.0.first(),
            Some(&Progress::Log(
                "+ sh -c echo one; echo two >&2; printf 'a\\rb\\n'".to_owned()
            ))
        );
        seen.sort();
        assert_eq!(seen, ["b", "one", "two"]);
    }

    #[test]
    fn failure_carries_the_last_lines() {
        let mut log = Log::default();
        let cmd = Cmd::new("sh", ["-c", "echo it broke; exit 3"]);
        let err = run_logged(&cmd, &mut log, &mut |_, _| {}).err();
        let err = err.unwrap_or_default();
        assert!(err.starts_with("sh failed"), "{err}");
        assert!(err.ends_with("it broke"), "{err}");
        assert!(run_logged(&Cmd::new("/nonexistent/x", ["a"]), &mut log, &mut |_, _| {}).is_err());
    }

    #[test]
    fn input_and_output() {
        assert_eq!(output(&Cmd::new("echo", ["hi"])).as_deref(), Ok("hi\n"));
        assert!(run_with_input(&Cmd::new("sh", ["-c", "read x; test \"$x\" = s"]), b"s\n").is_ok());
        assert!(
            run_with_input(&Cmd::new("sh", ["-c", "read x; test \"$x\" = s"]), b"t\n").is_err()
        );
    }
}
