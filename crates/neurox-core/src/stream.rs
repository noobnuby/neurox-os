//! Binary frames used after a connection is upgraded by `wt.attach`.
//!
//! Layout: `kind: u8`, `len: u32 (big endian)`, `payload: [u8; len]`.

use tokio::io::{AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt};

use crate::rpc::FrameError;

/// Largest payload accepted in one frame.
pub const MAX_PAYLOAD: usize = 1024 * 1024;

const KIND_DATA: u8 = 0;
const KIND_RESIZE: u8 = 1;
const KIND_EXIT: u8 = 2;

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Frame {
    /// Terminal bytes (input towards the agent, output towards the client).
    Data(Vec<u8>),
    /// Client terminal size.
    Resize { rows: u16, cols: u16 },
    /// The agent exited with this code.
    Exit(i32),
}

impl Frame {
    pub fn encode(&self) -> Vec<u8> {
        let (kind, payload): (u8, Vec<u8>) = match self {
            Frame::Data(data) => (KIND_DATA, data.clone()),
            Frame::Resize { rows, cols } => {
                let mut p = rows.to_be_bytes().to_vec();
                p.extend_from_slice(&cols.to_be_bytes());
                (KIND_RESIZE, p)
            }
            Frame::Exit(code) => (KIND_EXIT, code.to_be_bytes().to_vec()),
        };
        let len = u32::try_from(payload.len()).unwrap_or(u32::MAX);
        let mut out = Vec::with_capacity(5 + payload.len());
        out.push(kind);
        out.extend_from_slice(&len.to_be_bytes());
        out.extend_from_slice(&payload);
        out
    }
}

pub async fn write_frame<W: AsyncWrite + Unpin>(
    w: &mut W,
    frame: &Frame,
) -> Result<(), FrameError> {
    if let Frame::Data(data) = frame {
        if data.len() > MAX_PAYLOAD {
            return Err(FrameError::TooLarge);
        }
    }
    w.write_all(&frame.encode()).await?;
    w.flush().await?;
    Ok(())
}

/// Reads one frame; `Ok(None)` on a clean end of stream.
pub async fn read_frame<R: AsyncRead + Unpin>(r: &mut R) -> Result<Option<Frame>, FrameError> {
    let mut header = [0u8; 5];
    match r.read_exact(&mut header[..1]).await {
        Ok(_) => {}
        Err(e) if e.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(None),
        Err(e) => return Err(e.into()),
    }
    r.read_exact(&mut header[1..]).await?;
    let len = u32::from_be_bytes([header[1], header[2], header[3], header[4]]) as usize;
    if len > MAX_PAYLOAD {
        return Err(FrameError::TooLarge);
    }
    let mut payload = vec![0u8; len];
    r.read_exact(&mut payload).await?;
    let invalid = || FrameError::Io(std::io::Error::other("malformed stream frame"));
    match header[0] {
        KIND_DATA => Ok(Some(Frame::Data(payload))),
        KIND_RESIZE => match payload[..] {
            [r0, r1, c0, c1] => Ok(Some(Frame::Resize {
                rows: u16::from_be_bytes([r0, r1]),
                cols: u16::from_be_bytes([c0, c1]),
            })),
            _ => Err(invalid()),
        },
        KIND_EXIT => match payload[..] {
            [a, b, c, d] => Ok(Some(Frame::Exit(i32::from_be_bytes([a, b, c, d])))),
            _ => Err(invalid()),
        },
        _ => Err(invalid()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn frames_round_trip() -> Result<(), FrameError> {
        let frames = [
            Frame::Data(b"hello\r\n".to_vec()),
            Frame::Data(Vec::new()),
            Frame::Resize {
                rows: 50,
                cols: 200,
            },
            Frame::Exit(-3),
        ];
        let mut bytes = Vec::new();
        for f in &frames {
            write_frame(&mut bytes, f).await?;
        }
        let mut input: &[u8] = &bytes;
        for f in &frames {
            assert_eq!(read_frame(&mut input).await?.as_ref(), Some(f));
        }
        assert_eq!(read_frame(&mut input).await?, None);
        Ok(())
    }

    #[tokio::test]
    async fn rejects_oversized_and_unknown_frames() {
        let mut big: &[u8] = &[0, 0xff, 0xff, 0xff, 0xff];
        assert!(matches!(
            read_frame(&mut big).await,
            Err(FrameError::TooLarge)
        ));
        let mut unknown: &[u8] = &[9, 0, 0, 0, 0];
        assert!(read_frame(&mut unknown).await.is_err());
    }
}
