//! Minimal PNG writer (8-bit samples, no interlace).
//!
//! This crate owns only the PNG file layout: the signature, `IHDR`, filtered
//! scanlines, the zlib-compressed `IDAT` and `IEND` with CRC32 chunks. Each row
//! picks the filter that leaves the smallest signed byte sum, and the filtered
//! scanlines go through the shared deflate encoder, so a 1000 by 1000 review
//! frame is a few hundred kilobytes instead of four.
#![warn(missing_docs)]

use data_checksum::crc32;
use data_compression::{DeflateLevel, Zlib};

/// Everything that can go wrong while encoding or writing a PNG.
#[derive(Debug, boost_error::Error)]
pub enum Error {
    /// A zero width or height cannot describe an image.
    #[error("png: zero dimension")]
    ZeroDimension,
    /// The pixel buffer is shorter than the declared dimensions need.
    #[error("png: expected {expected} bytes, got {actual}")]
    ShortPixels {
        /// Bytes required by width, height and colour layout.
        expected: usize,
        /// Bytes handed in.
        actual: usize,
    },
    /// The file could not be written.
    #[error("png: io: {0}")]
    Io(#[from] std::io::Error),
}

/// Sample layout of an 8-bit PNG image.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PngColor {
    /// One gray sample per pixel.
    Gray,
    /// Red, green and blue samples per pixel.
    Rgb,
    /// Gray plus alpha samples per pixel.
    GrayAlpha,
    /// Red, green, blue and alpha samples per pixel.
    Rgba,
}

impl PngColor {
    /// PNG `IHDR` color type code.
    pub fn color_type(self) -> u8 {
        match self {
            Self::Gray => 0,
            Self::Rgb => 2,
            Self::GrayAlpha => 4,
            Self::Rgba => 6,
        }
    }

    /// Number of samples stored per pixel.
    pub fn channels(self) -> usize {
        match self {
            Self::Gray => 1,
            Self::Rgb => 3,
            Self::GrayAlpha => 2,
            Self::Rgba => 4,
        }
    }
}

fn chunk(out: &mut Vec<u8>, kind: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    let mut body = Vec::with_capacity(4 + data.len());
    body.extend_from_slice(kind);
    body.extend_from_slice(data);
    out.extend_from_slice(&body);
    out.extend_from_slice(&crc32(&body).to_be_bytes());
}

/// `Paeth` predictor from the PNG specification: the neighbour closest to
/// `left + above - upper_left`.
fn paeth(left: u8, above: u8, upper_left: u8) -> u8 {
    let estimate = i16::from(left) + i16::from(above) - i16::from(upper_left);
    let to_left = (estimate - i16::from(left)).abs();
    let to_above = (estimate - i16::from(above)).abs();
    let to_corner = (estimate - i16::from(upper_left)).abs();
    if to_left <= to_above && to_left <= to_corner {
        left
    }
    else if to_above <= to_corner {
        above
    }
    else {
        upper_left
    }
}

/// Applies one PNG row filter; `out` receives the filter byte and the row.
fn filter_row(kind: u8, row: &[u8], previous: &[u8], channels: usize, out: &mut Vec<u8>) {
    out.clear();
    out.push(kind);
    for index in 0..row.len() {
        let left = if index >= channels { row[index - channels] } else { 0 };
        let above = previous.get(index).copied().unwrap_or(0);
        let upper_left = if index >= channels { previous.get(index - channels).copied().unwrap_or(0) } else { 0 };
        let value = match kind {
            1 => row[index].wrapping_sub(left),
            2 => row[index].wrapping_sub(above),
            3 => row[index].wrapping_sub(((u16::from(left) + u16::from(above)) / 2) as u8),
            4 => row[index].wrapping_sub(paeth(left, above, upper_left)),
            _ => row[index],
        };
        out.push(value);
    }
}

/// Encodes RGBA8 pixels as PNG bytes.
///
/// # Errors
/// A zero dimension or a short pixel buffer returns [`Error::ZeroDimension`] or
/// [`Error::ShortPixels`].
pub fn encode_png(width: u32, height: u32, rgba: &[u8]) -> Result<Vec<u8>, Error> {
    encode_png_with_color(width, height, PngColor::Rgba, rgba)
}

/// Encodes 8-bit pixels in the given layout as PNG bytes.
///
/// `pixels` must hold `width * height * color.channels()` samples in row-major
/// order. Extra trailing bytes are ignored, a short buffer is an error.
///
/// # Errors
/// A zero dimension or a short pixel buffer returns [`Error::ZeroDimension`] or
/// [`Error::ShortPixels`].
pub fn encode_png_with_color(width: u32, height: u32, color: PngColor, pixels: &[u8]) -> Result<Vec<u8>, Error> {
    if width == 0 || height == 0 {
        return Err(Error::ZeroDimension);
    }
    let pixel_bytes = (width as usize) * (height as usize) * color.channels();
    if pixels.len() < pixel_bytes {
        return Err(Error::ShortPixels { expected: pixel_bytes, actual: pixels.len() });
    }

    let channels = color.channels();
    let stride = width as usize * channels;
    let mut raw = Vec::with_capacity((stride + 1) * height as usize);
    let mut previous = vec![0u8; stride];
    let mut candidate = vec![0u8; stride + 1];
    let mut best = vec![0u8; stride + 1];
    for y in 0..height as usize {
        let row = &pixels[y * stride..(y + 1) * stride];
        let mut best_score = u64::MAX;
        for kind in 0..=4u8 {
            filter_row(kind, row, &previous, channels, &mut candidate);
            let score: u64 = candidate[1..].iter().map(|byte| u64::from((*byte as i8).unsigned_abs())).sum();
            if score < best_score {
                best_score = score;
                best.copy_from_slice(&candidate);
            }
        }
        raw.extend_from_slice(&best);
        previous.copy_from_slice(row);
    }

    let zlib = Zlib::encode(&raw, DeflateLevel::Default);

    let mut out = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A];
    let mut ihdr = Vec::with_capacity(13);
    ihdr.extend_from_slice(&width.to_be_bytes());
    ihdr.extend_from_slice(&height.to_be_bytes());
    ihdr.extend_from_slice(&[8, color.color_type(), 0, 0, 0]); // 8-bit samples, deflate, adaptive filter, no interlace
    chunk(&mut out, b"IHDR", &ihdr);
    chunk(&mut out, b"IDAT", &zlib);
    chunk(&mut out, b"IEND", &[]);
    Ok(out)
}

/// Encodes RGBA8 pixels as a PNG file and writes it to `path`.
///
/// # Errors
/// Pixel validation fails or the file cannot be written.
pub fn write_png(path: &std::path::Path, width: u32, height: u32, rgba: &[u8]) -> Result<(), Error> {
    let bytes = encode_png(width, height, rgba)?;
    std::fs::write(path, bytes)?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_compression::{CodecLimits, Zlib};

    /// Concatenates the `IDAT` payload of a written PNG.
    fn idat(png: &[u8]) -> Vec<u8> {
        let mut at = 8;
        let mut payload = Vec::new();
        while at + 12 <= png.len() {
            let length = u32::from_be_bytes([png[at], png[at + 1], png[at + 2], png[at + 3]]) as usize;
            let kind = &png[at + 4..at + 8];
            let data = &png[at + 8..at + 8 + length];
            if kind == b"IDAT" {
                payload.extend_from_slice(data);
            }
            if kind == b"IEND" {
                break;
            }
            at += 12 + length;
        }
        payload
    }

    /// Undoes the per-row filters so a test can compare pixels.
    fn unfilter(raw: &[u8], width: usize, height: usize, channels: usize) -> Vec<u8> {
        let stride = width * channels;
        let mut pixels = vec![0u8; stride * height];
        let mut previous = vec![0u8; stride];
        for y in 0..height {
            let start = y * (stride + 1);
            let kind = raw[start];
            for index in 0..stride {
                let filtered = raw[start + 1 + index];
                let left = if index >= channels { pixels[y * stride + index - channels] } else { 0 };
                let above = previous[index];
                let upper_left = if index >= channels { previous[index - channels] } else { 0 };
                pixels[y * stride + index] = match kind {
                    1 => filtered.wrapping_add(left),
                    2 => filtered.wrapping_add(above),
                    3 => filtered.wrapping_add(((u16::from(left) + u16::from(above)) / 2) as u8),
                    4 => filtered.wrapping_add(paeth(left, above, upper_left)),
                    _ => filtered,
                };
            }
            previous.copy_from_slice(&pixels[y * stride..(y + 1) * stride]);
        }
        pixels
    }

    #[test]
    fn a_written_png_inflates_back_to_the_same_pixels() {
        let (width, height) = (37u32, 23u32);
        let mut pixels = Vec::new();
        for y in 0..height {
            for x in 0..width {
                pixels.extend_from_slice(&[(x * 7) as u8, (y * 11) as u8, ((x + y) * 3) as u8, 255 - (x % 4) as u8]);
            }
        }
        let png = encode_png(width, height, &pixels).expect("a png");
        let inflated = Zlib::decode(&idat(&png), CodecLimits::default()).expect("a zlib stream");
        assert_eq!(inflated.value.len(), (width as usize * 4 + 1) * height as usize);
        assert_eq!(unfilter(&inflated.value, width as usize, height as usize, 4), pixels, "every pixel survives the round trip");
    }

    #[test]
    fn a_flat_frame_compresses_far_below_its_raw_size() {
        let (width, height) = (256u32, 256u32);
        let mut pixels = Vec::with_capacity((width * height * 4) as usize);
        for _ in 0..width * height {
            pixels.extend_from_slice(&[220, 221, 226, 255]);
        }
        let png = encode_png(width, height, &pixels).expect("a png");
        assert!(png.len() < pixels.len() / 50, "a flat frame is not stored byte for byte: {} vs {}", png.len(), pixels.len());
        let error = encode_png(0, 10, &[]).expect_err("zero width");
        assert!(error.to_string().contains("zero dimension"));
        let error = encode_png(2, 2, &[0, 0, 0]).expect_err("short buffer");
        assert!(error.to_string().contains("expected 16 bytes"));
    }
}
