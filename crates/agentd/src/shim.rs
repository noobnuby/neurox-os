//! Per-worktree supervisor (ADR 0004). Owns the PTY master like a tmux
//! server, so agentd can restart without the agent noticing.
//!
//! Protocol on the shim socket: the client sends one JSON line ([`Hello`]),
//! then binary [`neurox_core::stream`] frames follow for `attach`/`monitor`.

use std::collections::VecDeque;

use std::os::fd::OwnedFd;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use anyhow::Context;
use neurox_core::rpc;
use neurox_core::stream::{self, Frame};
use rustix::fs::{Mode, OFlags};
use rustix::pty::OpenptFlags;
use rustix::termios::Winsize;
use serde::{Deserialize, Serialize};

use tokio::io::{AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{broadcast, mpsc, watch};

/// Output kept for clients that attach later.
const REPLAY_BYTES: usize = 64 * 1024;
/// Delay between typing a message and pressing Enter, so TUIs do not treat
/// the Enter as part of a paste.
const SUBMIT_DELAY: Duration = Duration::from_millis(150);

/// First message on a shim connection.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "mode", rename_all = "snake_case")]
pub enum Hello {
    /// Interactive terminal: replay, then live frames both ways.
    Attach { rows: u16, cols: u16 },
    /// Type `data`, then Enter if `submit`.
    Send { data: String, submit: bool },
    /// Receive only the `Exit` frame.
    Monitor,
}

/// Everything the shim needs, written by agentd (root-only file: it may hold
/// the agent credential).
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ShimSpec {
    pub name: String,
    pub socket: PathBuf,
    pub transcript: PathBuf,
    pub exit_file: PathBuf,
    pub argv: Vec<String>,
    pub env: Vec<(String, String)>,
    pub uid: u32,
    pub gid: u32,
    pub initial_input: Option<String>,
}

/// Written when the agent exits.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct ExitRecord {
    pub code: i32,
    pub ts: i64,
}

impl ExitRecord {
    pub fn read(path: &Path) -> Option<Self> {
        std::fs::read(path)
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
    }
}

struct Shared {
    /// Kept for window-size ioctls; I/O goes through `tokio::fs::File` dups.
    master: OwnedFd,
    replay: Mutex<VecDeque<u8>>,
    output: broadcast::Sender<Vec<u8>>,
    input: mpsc::Sender<Vec<u8>>,
    exit: watch::Receiver<Option<i32>>,
}

impl Shared {
    fn resize(&self, rows: u16, cols: u16) {
        let size = |rows, cols| Winsize {
            ws_row: rows,
            ws_col: cols,
            ws_xpixel: 0,
            ws_ypixel: 0,
        };
        // Setting a different size first guarantees a SIGWINCH, so full-screen
        // agents redraw for the newly attached client.
        let _ =
            rustix::termios::tcsetwinsize(&self.master, size(rows, cols.saturating_sub(1).max(1)));
        let _ = rustix::termios::tcsetwinsize(&self.master, size(rows.max(1), cols.max(1)));
    }

    fn replay(&self) -> Vec<u8> {
        self.replay
            .lock()
            .map(|r| r.iter().copied().collect())
            .unwrap_or_default()
    }
}

fn open_pty(uid: u32) -> anyhow::Result<(OwnedFd, OwnedFd)> {
    let master =
        rustix::pty::openpt(OpenptFlags::RDWR | OpenptFlags::NOCTTY | OpenptFlags::CLOEXEC)?;
    rustix::pty::grantpt(&master)?;
    rustix::pty::unlockpt(&master)?;
    let name = rustix::pty::ptsname(&master, Vec::new())?;
    let slave = rustix::fs::open(
        name.as_c_str(),
        OFlags::RDWR | OFlags::NOCTTY | OFlags::CLOEXEC,
        Mode::empty(),
    )?;
    rustix::fs::fchown(&slave, Some(rustix::fs::Uid::from_raw(uid)), None)?;
    rustix::termios::tcsetwinsize(
        &master,
        Winsize {
            ws_row: 24,
            ws_col: 80,
            ws_xpixel: 0,
            ws_ypixel: 0,
        },
    )?;
    Ok((master, slave))
}

/// Runs the shim until the agent exits.
pub async fn run(spec_path: &Path) -> anyhow::Result<()> {
    let spec: ShimSpec =
        serde_json::from_slice(&std::fs::read(spec_path).context("reading shim spec")?)
            .context("parsing shim spec")?;
    let (program, args) = spec.argv.split_first().context("empty argv")?;
    let (master, slave) = open_pty(spec.uid).context("creating pty")?;

    let mut child = tokio::process::Command::new(program)
        .args(args)
        .env_clear()
        .envs(spec.env.iter().map(|(k, v)| (k, v)))
        .uid(spec.uid)
        .gid(spec.gid)
        .current_dir("/")
        .stdin(Stdio::from(slave.try_clone()?))
        .stdout(Stdio::from(slave.try_clone()?))
        .stderr(Stdio::from(slave))
        .kill_on_drop(false)
        .spawn()
        .with_context(|| format!("starting {program}"))?;

    let (output, _) = broadcast::channel(256);
    let (input, mut input_rx) = mpsc::channel::<Vec<u8>>(64);
    let (exit_tx, exit_rx) = watch::channel(None);
    // The master stays blocking; tokio::fs::File runs reads and writes on
    // blocking threads, which needs no `unsafe` fd registration.
    let mut master_read = tokio::fs::File::from_std(std::fs::File::from(master.try_clone()?));
    let mut master_write = tokio::fs::File::from_std(std::fs::File::from(master.try_clone()?));
    let shared = Arc::new(Shared {
        master,
        replay: Mutex::new(VecDeque::with_capacity(REPLAY_BYTES)),
        output,
        input,
        exit: exit_rx,
    });

    // PTY output -> transcript, replay buffer, attached clients.
    let reader = tokio::spawn({
        let shared = shared.clone();
        let transcript = spec.transcript.clone();
        async move {
            let mut file = tokio::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&transcript)
                .await
                .ok();
            let mut buf = vec![0u8; 16 * 1024];
            loop {
                let n = match master_read.read(&mut buf).await {
                    Ok(0) | Err(_) => break, // EIO: every slave fd is closed
                    Ok(n) => n,
                };
                let data = buf[..n].to_vec();
                if let Some(f) = file.as_mut() {
                    let _ = f.write_all(&data).await;
                }
                if let Ok(mut replay) = shared.replay.lock() {
                    replay.extend(&data);
                    let excess = replay.len().saturating_sub(REPLAY_BYTES);
                    replay.drain(..excess);
                }
                let _ = shared.output.send(data);
            }
        }
    });

    // Client input -> PTY.
    tokio::spawn(async move {
        while let Some(data) = input_rx.recv().await {
            if master_write.write_all(&data).await.is_err() || master_write.flush().await.is_err() {
                return;
            }
        }
    });

    if let Some(text) = spec.initial_input.clone() {
        let shared = shared.clone();
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(500)).await;
            type_text(&shared, text, true).await;
        });
    }

    let listener = bind_socket(&spec.socket)?;
    let accept = tokio::spawn({
        let shared = shared.clone();
        async move {
            loop {
                if let Ok((stream, _)) = listener.accept().await {
                    let shared = shared.clone();
                    tokio::spawn(async move {
                        if let Err(e) = serve_client(stream, shared).await {
                            tracing::debug!(error = %e, "shim client ended");
                        }
                    });
                }
            }
        }
    });

    let status = child.wait().await?;
    let code = crate::confine::exit_code(status);
    // Let the last output reach the transcript.
    let _ = tokio::time::timeout(Duration::from_secs(2), reader).await;
    write_exit(
        &spec.exit_file,
        ExitRecord {
            code,
            ts: crate::util::now(),
        },
    )?;
    let _ = exit_tx.send(Some(code));
    tokio::time::sleep(Duration::from_millis(300)).await;
    accept.abort();
    let _ = std::fs::remove_file(&spec.socket);
    tracing::info!(name = %spec.name, code, "agent exited");
    Ok(())
}

fn bind_socket(path: &Path) -> anyhow::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    if let Some(dir) = path.parent() {
        std::fs::create_dir_all(dir)?;
    }
    let _ = std::fs::remove_file(path);
    let listener =
        UnixListener::bind(path).with_context(|| format!("binding {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(listener)
}

fn write_exit(path: &Path, record: ExitRecord) -> anyhow::Result<()> {
    let tmp = path.with_extension("tmp");
    std::fs::write(&tmp, serde_json::to_vec(&record)?)?;
    std::fs::rename(&tmp, path)?;
    Ok(())
}

async fn type_text(shared: &Shared, text: String, submit: bool) {
    if !text.is_empty() {
        let _ = shared.input.send(text.into_bytes()).await;
    }
    if submit {
        tokio::time::sleep(SUBMIT_DELAY).await;
        let _ = shared.input.send(b"\r".to_vec()).await;
    }
}

async fn serve_client(stream: UnixStream, shared: Arc<Shared>) -> anyhow::Result<()> {
    let (reader, mut writer) = tokio::io::split(stream);
    let mut reader = BufReader::new(reader);
    let mut line = Vec::new();
    if !rpc::read_frame(&mut reader, &mut line).await? {
        return Ok(());
    }
    let hello: Hello = serde_json::from_slice(&line)?;
    let mut exit = shared.exit.clone();
    match hello {
        Hello::Send { data, submit } => {
            type_text(&shared, data, submit).await;
            writer.shutdown().await?;
        }
        Hello::Monitor => {
            let code = exit.wait_for(Option::is_some).await.ok().and_then(|c| *c);
            if let Some(code) = code {
                stream::write_frame(&mut writer, &Frame::Exit(code)).await?;
            }
        }
        Hello::Attach { rows, cols } => {
            let mut output = shared.output.subscribe();
            stream::write_frame(&mut writer, &Frame::Data(shared.replay())).await?;
            shared.resize(rows, cols);
            loop {
                tokio::select! {
                    out = output.recv() => match out {
                        Ok(data) => stream::write_frame(&mut writer, &Frame::Data(data)).await?,
                        Err(broadcast::error::RecvError::Lagged(_)) => continue,
                        Err(broadcast::error::RecvError::Closed) => break,
                    },
                    frame = stream::read_frame(&mut reader) => match frame? {
                        Some(Frame::Data(data)) => { let _ = shared.input.send(data).await; }
                        Some(Frame::Resize { rows, cols }) => shared.resize(rows, cols),
                        Some(Frame::Exit(_)) => {}
                        None => break,
                    },
                    // Copy the code out so no watch guard lives across an await.
                    code = async { exit.wait_for(Option::is_some).await.ok().and_then(|c| *c) } => {
                        stream::write_frame(&mut writer, &Frame::Exit(code.unwrap_or(1))).await?;
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hello_wire_format() -> Result<(), serde_json::Error> {
        let hello = Hello::Send {
            data: "hi".into(),
            submit: true,
        };
        assert_eq!(
            serde_json::to_value(&hello)?,
            serde_json::json!({"mode": "send", "data": "hi", "submit": true})
        );
        assert_eq!(
            serde_json::from_str::<Hello>(r#"{"mode":"monitor"}"#)?,
            Hello::Monitor
        );
        Ok(())
    }

    #[test]
    fn exit_record_round_trips() -> Result<(), Box<dyn std::error::Error>> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("exit.json");
        assert_eq!(ExitRecord::read(&path), None);
        write_exit(&path, ExitRecord { code: 3, ts: 9 })?;
        assert_eq!(ExitRecord::read(&path), Some(ExitRecord { code: 3, ts: 9 }));
        Ok(())
    }
}
