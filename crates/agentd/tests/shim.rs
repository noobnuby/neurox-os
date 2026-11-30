//! Runs the real shim with a small program on a PTY (no root needed).

use std::path::Path;
use std::time::Duration;

use agentd::shim::{ExitRecord, Hello, ShimSpec};
use neurox_core::stream::{self, Frame};
use tokio::io::{AsyncWriteExt, BufReader};
use tokio::net::UnixStream;

type TestResult = Result<(), Box<dyn std::error::Error>>;

async fn wait_for(path: &Path) -> bool {
    for _ in 0..200 {
        if path.exists() {
            return true;
        }
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    false
}

async fn hello(socket: &Path, hello: &Hello) -> Result<UnixStream, Box<dyn std::error::Error>> {
    let mut stream = UnixStream::connect(socket).await?;
    let mut line = serde_json::to_vec(hello)?;
    line.push(b'\n');
    stream.write_all(&line).await?;
    Ok(stream)
}

#[tokio::test]
async fn shim_runs_program_on_a_pty_and_relays_io() -> TestResult {
    if !Path::new("/dev/ptmx").exists() {
        eprintln!("skipping: no /dev/ptmx");
        return Ok(());
    }
    let dir = tempfile::tempdir()?;
    let spec = ShimSpec {
        name: "t".into(),
        socket: dir.path().join("shim.sock"),
        transcript: dir.path().join("transcript.log"),
        exit_file: dir.path().join("exit.json"),
        argv: vec![
            "sh".into(),
            "-c".into(),
            "test -t 0 && echo IS_TTY; read line; echo GOT_$line; exit 7".into(),
        ],
        env: vec![("PATH".into(), std::env::var("PATH").unwrap_or_default())],
        uid: rustix::process::getuid().as_raw(),
        gid: rustix::process::getgid().as_raw(),
        initial_input: None,
    };
    let spec_path = dir.path().join("spec.json");
    std::fs::write(&spec_path, serde_json::to_vec(&spec)?)?;
    let mut shim = tokio::process::Command::new(env!("CARGO_BIN_EXE_agentd"))
        .arg("shim")
        .arg("--spec")
        .arg(&spec_path)
        .spawn()?;
    assert!(wait_for(&spec.socket).await, "shim socket did not appear");

    let monitor = hello(&spec.socket, &Hello::Monitor).await?;
    let attach = hello(
        &spec.socket,
        &Hello::Attach {
            rows: 30,
            cols: 100,
        },
    )
    .await?;
    drop(
        hello(
            &spec.socket,
            &Hello::Send {
                data: "abc".into(),
                submit: true,
            },
        )
        .await?,
    );

    let (r, _w) = tokio::io::split(attach);
    let mut r = BufReader::new(r);
    let mut seen = Vec::new();
    let mut exit = None;
    while let Ok(Ok(Some(frame))) =
        tokio::time::timeout(Duration::from_secs(10), stream::read_frame(&mut r)).await
    {
        match frame {
            Frame::Data(d) => seen.extend(d),
            Frame::Exit(code) => {
                exit = Some(code);
                break;
            }
            Frame::Resize { .. } => {}
        }
    }
    let seen = String::from_utf8_lossy(&seen);
    assert!(seen.contains("GOT_abc"), "attach output: {seen:?}");
    assert_eq!(exit, Some(7));

    let (mr, _mw) = tokio::io::split(monitor);
    let mut mr = BufReader::new(mr);
    assert_eq!(stream::read_frame(&mut mr).await?, Some(Frame::Exit(7)));

    assert!(shim.wait().await?.success());
    assert_eq!(ExitRecord::read(&spec.exit_file).map(|r| r.code), Some(7));
    let transcript = std::fs::read_to_string(&spec.transcript)?;
    assert!(transcript.contains("IS_TTY"), "{transcript:?}");
    assert!(transcript.contains("GOT_abc"));
    assert!(!spec.socket.exists());
    Ok(())
}
