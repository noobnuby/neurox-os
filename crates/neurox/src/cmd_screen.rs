//! `neurox screen capture|view` (spec §10, ADR 0010): look at a worktree's
//! virtual display. Agents never use these; they read structure instead.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context};
use neurox_core::api::{ScreenCapture, ScreenView, ScreenViewParams, WtRef};
use neurox_core::names::WtName;
use serde::Serialize;
use tokio::io::AsyncReadExt;

use crate::Client;

/// Standard base64 (RFC 4648) with or without padding.
pub fn base64_decode(text: &str) -> anyhow::Result<Vec<u8>> {
    fn value(c: u8) -> Option<u32> {
        Some(u32::from(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' => 62,
            b'/' => 63,
            _ => return None,
        }))
    }
    let bytes = text.trim_end_matches('=').as_bytes();
    let mut out = Vec::with_capacity(bytes.len() / 4 * 3 + 3);
    for chunk in bytes.chunks(4) {
        if chunk.len() == 1 {
            bail!("invalid base64 length");
        }
        let mut n = 0u32;
        for (i, c) in chunk.iter().enumerate() {
            let v = value(*c).with_context(|| format!("invalid base64 character {c:#x}"))?;
            n |= v << (18 - 6 * i);
        }
        let [_, b0, b1, b2] = n.to_be_bytes();
        out.push(b0);
        if chunk.len() > 2 {
            out.push(b1);
        }
        if chunk.len() > 3 {
            out.push(b2);
        }
    }
    Ok(out)
}

/// `<wt>-<unix seconds>.png` in the current directory (`/` in nested names
/// becomes `_`).
pub fn default_file(name: &WtName, now: i64) -> PathBuf {
    PathBuf::from(format!("{}-{now}.png", name.id()))
}

#[derive(Debug, Serialize)]
struct Saved<'a> {
    path: &'a Path,
    width: u32,
    height: u32,
}

pub async fn capture(
    json: bool,
    c: &mut Client,
    name: &WtName,
    output: Option<&Path>,
) -> anyhow::Result<()> {
    let image = c
        .call::<ScreenCapture>(WtRef { name: name.clone() })
        .await?;
    let png = base64_decode(&image.png_base64).context("decoding the screenshot")?;
    let now = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| i64::try_from(d.as_secs()).unwrap_or(i64::MAX))
        .unwrap_or(0);
    let path = match output {
        Some(p) => p.to_path_buf(),
        None => default_file(name, now),
    };
    std::fs::write(&path, png).with_context(|| format!("writing {}", path.display()))?;
    if json {
        return crate::print_json(&Saved {
            path: &path,
            width: image.width,
            height: image.height,
        });
    }
    println!(
        "saved {} ({}x{})",
        path.display(),
        image.width,
        image.height
    );
    Ok(())
}

/// `ssh -L` line for reaching `port` on this machine.
pub fn ssh_hint(port: u16, user: &str, host: &str) -> String {
    format!("ssh -L {port}:127.0.0.1:{port} {user}@{host}")
}

fn this_host() -> String {
    std::fs::read_to_string("/proc/sys/kernel/hostname")
        .map(|h| h.trim().to_owned())
        .ok()
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

/// Starts the VNC relay and keeps it open until Ctrl-C (or until agentd
/// closes it, e.g. because the worktree stopped).
pub async fn view(json: bool, mut c: Client, name: &WtName, control: bool) -> anyhow::Result<()> {
    let info = c
        .call::<ScreenView>(ScreenViewParams {
            name: name.clone(),
            control,
        })
        .await?;
    let user = std::env::var("USER").unwrap_or_else(|_| "user".to_owned());
    let hint = ssh_hint(info.port, &user, &this_host());
    if json {
        crate::print_json(&serde_json::json!({
            "host": info.host,
            "port": info.port,
            "control": control,
            "ssh": hint,
        }))?;
    } else {
        println!("{}:{}", info.host, info.port);
        println!(
            "VNC ({}) of {name}. From your computer: {hint}",
            if control { "control" } else { "view only" }
        );
        println!(
            "then open a VNC viewer on 127.0.0.1:{}. Ctrl-C closes it.",
            info.port
        );
    }
    // The relay lives as long as this connection.
    let (mut reader, _writer) = c.into_parts();
    let closed = async {
        let mut buf = [0u8; 256];
        while let Ok(n) = reader.read(&mut buf).await {
            if n == 0 {
                break;
            }
        }
    };
    tokio::select! {
        r = tokio::signal::ctrl_c() => {
            r.context("waiting for Ctrl-C")?;
        }
        () = closed => {
            if !json {
                eprintln!("neurox: the view of {name} was closed by agentd");
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn base64_round_trips_agentd_encoding() -> anyhow::Result<()> {
        for input in [
            &b""[..],
            b"f",
            b"fo",
            b"foo",
            b"foob",
            b"\x89PNG\r\n\x1a\n\xff",
        ] {
            let encoded = agentd::github::base64(input);
            assert_eq!(base64_decode(&encoded)?, input, "{encoded}");
        }
        assert!(base64_decode("a").is_err());
        assert!(base64_decode("ab$=").is_err());
        Ok(())
    }

    #[test]
    fn file_names_and_hint() -> anyhow::Result<()> {
        let name = WtName::parse("login/fix")?;
        assert_eq!(
            default_file(&name, 1700),
            PathBuf::from("login_fix-1700.png")
        );
        assert_eq!(
            ssh_hint(5901, "me", "box"),
            "ssh -L 5901:127.0.0.1:5901 me@box"
        );
        Ok(())
    }
}
