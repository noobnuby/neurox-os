//! Screenshots of a worktree's virtual display (docs/decisions/0010
//! "Screen"). Pure Rust: the X protocol through `x11rb`, PNG through `png`.
//!
//! Used inside the sandbox by `neurox mcp serve` (`screen_capture`) and by
//! agentd for `neurox screen capture`, which reaches the worktree's X
//! socket through `/proc/<xvfb pid>/root/tmp/.X11-unix/X0`. Both connect by
//! socket path; Xvfb runs with `-ac`, so no authorization is sent.

use std::os::unix::net::UnixStream;
use std::path::Path;

use x11rb::connection::Connection;
use x11rb::protocol::xproto::{ConnectionExt, ImageFormat, ImageOrder};
use x11rb::rust_connection::{DefaultStream, RustConnection};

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
    #[error("unsupported pixel format: {0}")]
    Format(String),
    #[error("encoding PNG: {0}")]
    Png(String),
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

/// One color channel: shift and width taken from its mask, scaled to 8
/// bits.
fn channel(pixel: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = (mask >> shift).count_ones();
    let value = (pixel & mask) >> shift;
    if bits >= 8 {
        // Keep the top 8 bits.
        (value >> (bits - 8)) as u8
    } else {
        // Scale up: replicate the high bits.
        let max = (1u32 << bits) - 1;
        ((value * 255 + max / 2) / max) as u8
    }
}

/// Converts ZPixmap image data to packed RGB, row by row.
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
    let row_bits = width * bpp;
    let stride = row_bits.div_ceil(pad) * pad / 8;
    let bytes_per_pixel = (bpp / 8) as usize;
    let needed = stride as usize * height as usize;
    if data.len() < needed {
        return Err(ScreenError::Format(format!(
            "{} bytes of image data for {width}x{height} (need {needed})",
            data.len()
        )));
    }
    let mut out = Vec::with_capacity(width as usize * height as usize * 3);
    for y in 0..height as usize {
        let row = &data[y * stride as usize..];
        for x in 0..width as usize {
            let px = &row[x * bytes_per_pixel..(x + 1) * bytes_per_pixel];
            let mut value: u32 = 0;
            if format.big_endian {
                for b in px {
                    value = (value << 8) | u32::from(*b);
                }
            } else {
                for b in px.iter().rev() {
                    value = (value << 8) | u32::from(*b);
                }
            }
            out.push(channel(value, format.red_mask));
            out.push(channel(value, format.green_mask));
            out.push(channel(value, format.blue_mask));
        }
    }
    Ok(out)
}

/// Encodes packed RGB as a PNG.
pub fn encode_png(rgb: &[u8], width: u32, height: u32) -> Result<Vec<u8>, ScreenError> {
    let mut out = Vec::new();
    {
        let mut encoder = png::Encoder::new(&mut out, width, height);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        encoder.set_compression(png::Compression::Fast);
        let mut writer = encoder
            .write_header()
            .map_err(|e| ScreenError::Png(e.to_string()))?;
        writer
            .write_image_data(rgb)
            .map_err(|e| ScreenError::Png(e.to_string()))?;
        writer
            .finish()
            .map_err(|e| ScreenError::Png(e.to_string()))?;
    }
    Ok(out)
}

fn request<E: std::fmt::Display>(e: E) -> ScreenError {
    ScreenError::Request(e.to_string())
}

/// Screenshot of screen 0 of the X server listening on `socket`: width,
/// height and the PNG bytes.
pub fn capture_png(socket: &Path) -> Result<(u32, u32, Vec<u8>), ScreenError> {
    let stream = UnixStream::connect(socket).map_err(|source| ScreenError::Connect {
        path: socket.display().to_string(),
        source,
    })?;
    let (stream, _) =
        DefaultStream::from_unix_stream(stream).map_err(|source| ScreenError::Connect {
            path: socket.display().to_string(),
            source,
        })?;
    let conn = RustConnection::connect_to_stream(stream, 0)
        .map_err(|e| ScreenError::Handshake(e.to_string()))?;
    let setup = conn.setup();
    let screen = setup
        .roots
        .first()
        .ok_or_else(|| ScreenError::Format("the X server has no screen".to_owned()))?;
    let (width, height) = (screen.width_in_pixels, screen.height_in_pixels);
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
    let (w, h) = (u32::from(width), u32::from(height));
    let rgb = to_rgb(&reply.data, w, h, format)?;
    Ok((w, h, encode_png(&rgb, w, h)?))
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
            scanline_pad: 16,
            big_endian: false,
            red_mask: 0xf800,
            green_mask: 0x07e0,
            blue_mask: 0x001f,
        };
        // White, then pure green.
        let data = [0xff, 0xff, 0xe0, 0x07];
        assert_eq!(to_rgb(&data, 2, 1, format)?, [255, 255, 255, 0, 255, 0]);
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
        let rgb: Vec<u8> = (0..4 * 3 * 3).map(|i| i as u8).collect();
        let bytes = encode_png(&rgb, 4, 3)?;
        assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
        let decoder = png::Decoder::new(bytes.as_slice());
        let mut reader = decoder.read_info()?;
        let mut buf = vec![0; reader.output_buffer_size()];
        let info = reader.next_frame(&mut buf)?;
        assert_eq!((info.width, info.height), (4, 3));
        assert_eq!(info.color_type, png::ColorType::Rgb);
        assert_eq!(&buf[..info.buffer_size()], rgb.as_slice());
        Ok(())
    }

    #[test]
    fn no_server_is_a_connect_error() {
        let r = capture_png(Path::new("/nonexistent/X0"));
        assert!(matches!(r, Err(ScreenError::Connect { .. })), "{r:?}");
    }
}
