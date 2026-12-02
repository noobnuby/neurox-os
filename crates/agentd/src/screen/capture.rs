//! Screenshot of an X server reached through a Unix socket: `GetImage` of
//! the root window, converted to RGB and encoded as PNG.
//!
//! The X server belongs to a worktree, so its replies are untrusted input:
//! sizes are checked before any buffer is indexed, and the client library
//! (`x11rb`) is pure safe Rust.
//!
//! The coordinator plans to share this with the in-sandbox `screen_capture`
//! tool (`neurox-screen`); keep the entry point [`capture_rgb`] small.

use std::path::Path;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder};
use x11rb::rust_connection::{DefaultStream, RustConnection};

/// Largest screen accepted (pixels per side).
const MAX_SIDE: u32 = 8192;

#[derive(Debug, thiserror::Error)]
pub enum CaptureError {
    #[error("connecting to the X server: {0}")]
    Io(#[from] std::io::Error),
    #[error("connecting to the X server: {0}")]
    Connect(#[from] x11rb::errors::ConnectError),
    #[error("X connection: {0}")]
    Connection(#[from] x11rb::errors::ConnectionError),
    #[error("X request failed: {0}")]
    Reply(#[from] x11rb::errors::ReplyError),
    #[error("unsupported screen: {0}")]
    Format(String),
    #[error("encoding PNG: {0}")]
    Png(#[from] png::EncodingError),
}

/// An 8-bit RGB image, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// How pixels of a `ZPixmap` image are laid out.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    pub bits_per_pixel: u8,
    /// Each row is padded to a multiple of this many bits.
    pub scanline_pad: u8,
    /// Most significant byte first.
    pub msb_first: bool,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
}

/// One channel out of a pixel value, scaled to 8 bits.
fn channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones().min(16);
    let value = u64::from((pixel & mask) >> shift);
    let max = (1u64 << bits) - 1;
    u8::try_from(value * 255 / max).unwrap_or(u8::MAX)
}

/// `ZPixmap` data to RGB.
pub fn to_rgb(
    data: &[u8],
    width: u32,
    height: u32,
    f: PixelFormat,
) -> Result<Vec<u8>, CaptureError> {
    let bpp = u32::from(f.bits_per_pixel);
    if !matches!(bpp, 16 | 24 | 32) {
        return Err(CaptureError::Format(format!("{bpp} bits per pixel")));
    }
    let pad = u32::from(f.scanline_pad).max(8);
    let stride = ((width * bpp).div_ceil(pad) * pad / 8) as usize;
    let bytes = (bpp / 8) as usize;
    let (w, h) = (width as usize, height as usize);
    if data.len() < stride * h || stride < w * bytes {
        return Err(CaptureError::Format(format!(
            "image data of {} bytes for {width}x{height}",
            data.len()
        )));
    }
    let mut out = Vec::with_capacity(w * h * 3);
    for row in data.chunks(stride).take(h) {
        for px in row[..w * bytes].chunks_exact(bytes) {
            let pixel = if f.msb_first {
                px.iter().fold(0u32, |v, b| (v << 8) | u32::from(*b))
            } else {
                px.iter().rev().fold(0u32, |v, b| (v << 8) | u32::from(*b))
            };
            out.push(channel(pixel, f.red_mask));
            out.push(channel(pixel, f.green_mask));
            out.push(channel(pixel, f.blue_mask));
        }
    }
    Ok(out)
}

/// Grabs the root window of screen 0 of the X server at `socket`.
pub fn capture_rgb(socket: &Path) -> Result<Rgb, CaptureError> {
    let stream = std::os::unix::net::UnixStream::connect(socket)?;
    let (stream, _peer) = DefaultStream::from_unix_stream(stream)?;
    // Xvfb in the sandbox runs without access control (`-auth` unset).
    let conn = RustConnection::connect_to_stream_with_auth_info(stream, 0, Vec::new(), Vec::new())?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .first()
        .ok_or_else(|| CaptureError::Format("no screen".into()))?;
    let (width, height) = (screen.width_in_pixels, screen.height_in_pixels);
    if width == 0 || height == 0 || u32::from(width) > MAX_SIDE || u32::from(height) > MAX_SIDE {
        return Err(CaptureError::Format(format!("{width}x{height}")));
    }
    let reply = conn
        .get_image(ImageFormat::Z_PIXMAP, screen.root, 0, 0, width, height, !0)?
        .reply()?;
    let format = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == reply.depth)
        .ok_or_else(|| {
            CaptureError::Format(format!("no pixmap format for depth {}", reply.depth))
        })?;
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|d| d.visuals.iter())
        .find(|v| v.visual_id == reply.visual)
        .ok_or_else(|| CaptureError::Format("unknown visual".into()))?;
    let f = PixelFormat {
        bits_per_pixel: format.bits_per_pixel,
        scanline_pad: format.scanline_pad,
        msb_first: setup.image_byte_order == ImageOrder::MSB_FIRST,
        red_mask: visual.red_mask,
        green_mask: visual.green_mask,
        blue_mask: visual.blue_mask,
    };
    let (width, height) = (u32::from(width), u32::from(height));
    Ok(Rgb {
        width,
        height,
        data: to_rgb(&reply.data, width, height, f)?,
    })
}

/// PNG of an RGB image.
pub fn encode_png(image: &Rgb, best: bool) -> Result<Vec<u8>, CaptureError> {
    let mut out = Vec::new();
    let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
    encoder.set_color(png::ColorType::Rgb);
    encoder.set_depth(png::BitDepth::Eight);
    encoder.set_compression(if best {
        png::Compression::Best
    } else {
        png::Compression::Fast
    });
    let mut writer = encoder.write_header()?;
    writer.write_image_data(&image.data)?;
    writer.finish()?;
    Ok(out)
}

/// The image at half its size (2x2 box filter).
pub fn halve(image: &Rgb) -> Rgb {
    let (w, h) = ((image.width / 2).max(1), (image.height / 2).max(1));
    let src_w = image.width as usize;
    let at = |x: usize, y: usize, c: usize| {
        let x = x.min(src_w - 1);
        let y = y.min(image.height as usize - 1);
        u32::from(
            image
                .data
                .get((y * src_w + x) * 3 + c)
                .copied()
                .unwrap_or(0),
        )
    };
    let mut data = Vec::with_capacity(w as usize * h as usize * 3);
    for y in 0..h as usize {
        for x in 0..w as usize {
            for c in 0..3 {
                let sum = at(2 * x, 2 * y, c)
                    + at(2 * x + 1, 2 * y, c)
                    + at(2 * x, 2 * y + 1, c)
                    + at(2 * x + 1, 2 * y + 1, c);
                data.push(u8::try_from(sum / 4).unwrap_or(u8::MAX));
            }
        }
    }
    Rgb {
        width: w,
        height: h,
        data,
    }
}

/// A PNG of at most `max_bytes`: fast compression, then best, then halved
/// until it fits (an API frame is limited, ADR 0010). Returns the PNG and
/// the size it was encoded at.
pub fn fit(image: Rgb, max_bytes: usize) -> Result<(Vec<u8>, u32, u32), CaptureError> {
    let mut image = image;
    loop {
        let png = encode_png(&image, false)?;
        if png.len() <= max_bytes {
            return Ok((png, image.width, image.height));
        }
        let png = encode_png(&image, true)?;
        if png.len() <= max_bytes || (image.width <= 64 && image.height <= 64) {
            return Ok((png, image.width, image.height));
        }
        tracing::info!(
            width = image.width,
            height = image.height,
            bytes = png.len(),
            "screenshot too large for one frame; halving"
        );
        image = halve(&image);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    const BGRX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        scanline_pad: 32,
        msb_first: false,
        red_mask: 0x00ff_0000,
        green_mask: 0x0000_ff00,
        blue_mask: 0x0000_00ff,
    };

    #[test]
    fn little_endian_32_bit() -> Result<(), CaptureError> {
        // Two pixels: red, then (1, 2, 3); bytes are B G R X.
        let data = [0, 0, 255, 0, 3, 2, 1, 0];
        assert_eq!(to_rgb(&data, 2, 1, BGRX)?, [255, 0, 0, 1, 2, 3]);
        let msb = PixelFormat {
            msb_first: true,
            ..BGRX
        };
        // X R G B.
        assert_eq!(to_rgb(&[0, 9, 8, 7], 1, 1, msb)?, [9, 8, 7]);
        Ok(())
    }

    #[test]
    fn rows_are_padded_and_16_bit_is_scaled() -> Result<(), CaptureError> {
        // RGB565, one pixel per row, rows padded to 32 bits.
        let f = PixelFormat {
            bits_per_pixel: 16,
            scanline_pad: 32,
            msb_first: false,
            red_mask: 0xf800,
            green_mask: 0x07e0,
            blue_mask: 0x001f,
        };
        let white = 0xffffu16.to_le_bytes();
        let green = 0x07e0u16.to_le_bytes();
        let data = [white[0], white[1], 0, 0, green[0], green[1], 0, 0];
        assert_eq!(to_rgb(&data, 1, 2, f)?, [255, 255, 255, 0, 255, 0]);
        Ok(())
    }

    #[test]
    fn short_or_odd_data_is_refused() {
        assert!(to_rgb(&[0; 7], 2, 1, BGRX).is_err());
        let odd = PixelFormat {
            bits_per_pixel: 4,
            ..BGRX
        };
        assert!(to_rgb(&[0; 8], 2, 1, odd).is_err());
    }

    #[test]
    fn png_round_trip_and_fitting() -> Result<(), Box<dyn std::error::Error>> {
        // Noise does not compress: a small limit forces halving.
        let (w, h) = (128u32, 96u32);
        let mut seed = 7u32;
        let data = (0..w * h * 3)
            .map(|_| {
                seed = seed.wrapping_mul(1_103_515_245).wrapping_add(12345);
                (seed >> 16) as u8
            })
            .collect();
        let image = Rgb {
            width: w,
            height: h,
            data,
        };
        let (png, pw, ph) = fit(image.clone(), 1 << 20)?;
        assert_eq!((pw, ph), (w, h));
        let decoder = png::Decoder::new(std::io::Cursor::new(png));
        let reader = decoder.read_info()?;
        assert_eq!((reader.info().width, reader.info().height), (w, h));

        let (small, sw, sh) = fit(image, 12_000)?;
        assert!(small.len() <= 12_000, "{}", small.len());
        assert!(sw < w && sh < h);
        Ok(())
    }

    #[test]
    fn halving_averages() {
        let image = Rgb {
            width: 2,
            height: 2,
            data: vec![0, 0, 0, 100, 100, 100, 200, 200, 200, 100, 100, 100],
        };
        assert_eq!(
            halve(&image),
            Rgb {
                width: 1,
                height: 1,
                data: vec![100, 100, 100]
            }
        );
    }
}
