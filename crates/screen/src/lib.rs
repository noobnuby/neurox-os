//! Screenshots of a worktree's virtual display (docs/decisions/0010
//! "Screen"). Pure Rust: the X protocol through `x11rb`, PNG through `png`.
//!
//! Used inside the sandbox by `neurox mcp serve` (`screen_capture`) and by
//! agentd for `neurox screen capture`, which reaches the worktree's X
//! socket through `/proc/<xvfb pid>/root/tmp/.X11-unix/X0`. Both connect by
//! socket path; Xvfb runs with `-ac`, so no authorization is sent.
//!
//! The X server belongs to a worktree, so for agentd its replies are
//! untrusted input: sizes are checked before any buffer is used.

use std::os::unix::net::UnixStream;
use std::path::Path;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder};
use x11rb::rust_connection::{DefaultStream, RustConnection};

/// Largest screen accepted (pixels per side).
pub const MAX_SIDE: u32 = 8192;

#[derive(Debug, thiserror::Error)]
pub enum ScreenError {
    #[error("connecting to the X server at {path}: {source}")]
    Connect {
        path: String,
        #[source]
        source: std::io::Error,
    },
    #[error("X server handshake: {0}")]
    Handshake(String),
    #[error("X request failed: {0}")]
    Request(String),
    #[error("unsupported screen: {0}")]
    Format(String),
    #[error("encoding PNG: {0}")]
    Png(String),
}

/// An 8-bit RGB image, rows top to bottom.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Rgb {
    pub width: u32,
    pub height: u32,
    pub data: Vec<u8>,
}

/// How pixels are laid out in a ZPixmap image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PixelFormat {
    /// Bits per pixel in the image data (8, 16, 24 or 32).
    pub bits_per_pixel: u8,
    /// Scanlines are padded to this many bits.
    pub scanline_pad: u8,
    /// Byte order of a pixel value.
    pub big_endian: bool,
    pub red_mask: u32,
    pub green_mask: u32,
    pub blue_mask: u32,
}

impl PixelFormat {
    /// The usual 24-bit TrueColor of Xvfb: 32 bits per pixel, little
    /// endian, BGRX in memory.
    pub const BGRX: PixelFormat = PixelFormat {
        bits_per_pixel: 32,
        scanline_pad: 32,
        big_endian: false,
        red_mask: 0x00ff_0000,
        green_mask: 0x0000_ff00,
        blue_mask: 0x0000_00ff,
    };
}

/// PNG compression level.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Compression {
    Fast,
    Best,
}

/// One color channel out of a pixel value, scaled to 8 bits.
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

/// Converts ZPixmap image data to packed RGB.
pub fn to_rgb(
    data: &[u8],
    width: u32,
    height: u32,
    format: PixelFormat,
) -> Result<Vec<u8>, ScreenError> {
    let bpp = u32::from(format.bits_per_pixel);
    if !matches!(bpp, 8 | 16 | 24 | 32) {
        return Err(ScreenError::Format(format!("{bpp} bits per pixel")));
    }
    let pad = u32::from(format.scanline_pad).max(8);
    let stride = ((width * bpp).div_ceil(pad) * pad / 8) as usize;
    let bytes = (bpp / 8) as usize;
    let (w, h) = (width as usize, height as usize);
    if data.len() < stride * h || stride < w * bytes {
        return Err(ScreenError::Format(format!(
            "{} bytes of image data for {width}x{height}",
            data.len()
        )));
    }
    let mut out = Vec::with_capacity(w * h * 3);
    for row in data.chunks(stride).take(h) {
        let pixels = row.get(..w * bytes).unwrap_or_default();
        for px in pixels.chunks_exact(bytes) {
            let value = if format.big_endian {
                px.iter().fold(0u32, |v, b| (v << 8) | u32::from(*b))
            } else {
                px.iter().rev().fold(0u32, |v, b| (v << 8) | u32::from(*b))
            };
            out.push(channel(value, format.red_mask));
            out.push(channel(value, format.green_mask));
            out.push(channel(value, format.blue_mask));
        }
    }
    Ok(out)
}

/// Encodes an RGB image as a PNG.
pub fn encode_png(image: &Rgb, level: Compression) -> Result<Vec<u8>, ScreenError> {
    let png_err = |e: png::EncodingError| ScreenError::Png(e.to_string());
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, image.width, image.height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(match level {
            Compression::Fast => png::Compression::Fast,
            Compression::Best => png::Compression::Best,
        });
        let mut writer = encoder.write_header().map_err(png_err)?;
        writer.write_image_data(&image.data).map_err(png_err)?;
        writer.finish().map_err(png_err)?;
    }
    Ok(out)
}

/// The image at half its size (2x2 box filter).
pub fn halve(image: &Rgb) -> Rgb {
    let (w, h) = ((image.width / 2).max(1), (image.height / 2).max(1));
    let src_w = (image.width as usize).max(1);
    let src_h = (image.height as usize).max(1);
    let at = |x: usize, y: usize, c: usize| {
        let (x, y) = (x.min(src_w - 1), y.min(src_h - 1));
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
pub fn fit(image: Rgb, max_bytes: usize) -> Result<(Vec<u8>, u32, u32), ScreenError> {
    let mut image = image;
    loop {
        let png = encode_png(&image, Compression::Fast)?;
        if png.len() <= max_bytes {
            return Ok((png, image.width, image.height));
        }
        let png = encode_png(&image, Compression::Best)?;
        if png.len() <= max_bytes || (image.width <= 64 && image.height <= 64) {
            return Ok((png, image.width, image.height));
        }
        image = halve(&image);
    }
}

fn request<E: std::fmt::Display>(e: E) -> ScreenError {
    ScreenError::Request(e.to_string())
}

/// Grabs the root window of screen 0 of the X server listening on `socket`.
pub fn capture_rgb(socket: &Path) -> Result<Rgb, ScreenError> {
    let connect = |source| ScreenError::Connect {
        path: socket.display().to_string(),
        source,
    };
    let stream = UnixStream::connect(socket).map_err(connect)?;
    let (stream, _) = DefaultStream::from_unix_stream(stream).map_err(connect)?;
    // Xvfb runs without access control (`-ac`): no authorization.
    let conn = RustConnection::connect_to_stream_with_auth_info(stream, 0, Vec::new(), Vec::new())
        .map_err(|e| ScreenError::Handshake(e.to_string()))?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .first()
        .ok_or_else(|| ScreenError::Format("the X server has no screen".to_owned()))?;
    let (width, height) = (screen.width_in_pixels, screen.height_in_pixels);
    let (w, h) = (u32::from(width), u32::from(height));
    if w == 0 || h == 0 || w > MAX_SIDE || h > MAX_SIDE {
        return Err(ScreenError::Format(format!("{w}x{h}")));
    }
    let reply = conn
        .get_image(
            ImageFormat::Z_PIXMAP,
            screen.root,
            0,
            0,
            width,
            height,
            u32::MAX,
        )
        .map_err(request)?
        .reply()
        .map_err(request)?;
    let pixmap = setup
        .pixmap_formats
        .iter()
        .find(|f| f.depth == reply.depth)
        .ok_or_else(|| {
            ScreenError::Format(format!("no pixmap format for depth {}", reply.depth))
        })?;
    let visual = screen
        .allowed_depths
        .iter()
        .flat_map(|d| d.visuals.iter())
        .find(|v| v.visual_id == reply.visual)
        .ok_or_else(|| ScreenError::Format(format!("unknown visual {}", reply.visual)))?;
    let format = PixelFormat {
        bits_per_pixel: pixmap.bits_per_pixel,
        scanline_pad: pixmap.scanline_pad,
        big_endian: setup.image_byte_order == ImageOrder::MSB_FIRST,
        red_mask: visual.red_mask,
        green_mask: visual.green_mask,
        blue_mask: visual.blue_mask,
    };
    Ok(Rgb {
        width: w,
        height: h,
        data: to_rgb(&reply.data, w, h, format)?,
    })
}

/// Screenshot of screen 0 of the X server listening on `socket`: width,
/// height and the PNG bytes.
pub fn capture_png(socket: &Path) -> Result<(u32, u32, Vec<u8>), ScreenError> {
    let image = capture_rgb(socket)?;
    let png = encode_png(&image, Compression::Fast)?;
    Ok((image.width, image.height, png))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bgrx_to_rgb() -> Result<(), ScreenError> {
        // Two pixels: red, then (1, 2, 3); the X byte is ignored.
        let data = [0, 0, 255, 0xaa, 3, 2, 1, 0xbb];
        let rgb = to_rgb(&data, 2, 1, PixelFormat::BGRX)?;
        assert_eq!(rgb, [255, 0, 0, 1, 2, 3]);
        Ok(())
    }

    #[test]
    fn big_endian_and_padding() -> Result<(), ScreenError> {
        let format = PixelFormat {
            big_endian: true,
            ..PixelFormat::BGRX
        };
        // XRGB in memory; one pixel per row, two rows.
        let data = [0, 10, 20, 30, 0, 40, 50, 60];
        assert_eq!(to_rgb(&data, 1, 2, format)?, [10, 20, 30, 40, 50, 60]);
        // 24 bits per pixel padded to 32-bit scanlines: 1 pixel = 3 bytes + 1 pad.
        let packed = PixelFormat {
            bits_per_pixel: 24,
            ..PixelFormat::BGRX
        };
        let data = [3, 2, 1, 0xff, 6, 5, 4, 0xff];
        assert_eq!(to_rgb(&data, 1, 2, packed)?, [1, 2, 3, 4, 5, 6]);
        Ok(())
    }

    #[test]
    fn rgb565_scales_to_8_bits() -> Result<(), ScreenError> {
        let format = PixelFormat {
            bits_per_pixel: 16,
            scanline_pad: 32,
            big_endian: false,
            red_mask: 0xf800,
            green_mask: 0x07e0,
            blue_mask: 0x001f,
        };
        // White, then pure green; rows padded to 32 bits.
        let data = [0xff, 0xff, 0, 0, 0xe0, 0x07, 0, 0];
        assert_eq!(to_rgb(&data, 1, 2, format)?, [255, 255, 255, 0, 255, 0]);
        Ok(())
    }

    #[test]
    fn short_data_and_bad_formats_are_errors() {
        assert!(to_rgb(&[0; 7], 2, 1, PixelFormat::BGRX).is_err());
        let odd = PixelFormat {
            bits_per_pixel: 12,
            ..PixelFormat::BGRX
        };
        assert!(to_rgb(&[0; 64], 2, 1, odd).is_err());
    }

    #[test]
    fn png_round_trip() -> Result<(), Box<dyn std::error::Error>> {
        let image = Rgb {
            width: 4,
            height: 3,
            data: (0..4 * 3 * 3).map(|i| i as u8).collect(),
        };
        let bytes = encode_png(&image, Compression::Fast)?;
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info()?;
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf)?;
        assert_eq!((info.width, info.height), (4, 3));
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(&buf[..info.buffer_size()], image.data.as_slice());
        Ok(())
    }

    #[test]
    fn fitting_halves_until_small_enough() -> Result<(), Box<dyn std::error::Error>> {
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
        let (_, pw, ph) = fit(image.clone(), 1 << 20)?;
        assert_eq!((pw, ph), (w, h));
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

    #[test]
    fn no_server_is_a_connect_error() {
        let r = capture_png(Path::new("/nonexistent/X0"));
        assert!(matches!(r, Err(ScreenError::Connect { .. })), "{r:?}");
    }
}
