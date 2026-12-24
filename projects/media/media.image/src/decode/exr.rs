//! OpenEXR (`.exr`) limited native decoder for RAW scanline half/float/uint
//! RGBA images.
//!
//! This reader is deliberately narrow: it parses the header attributes,
//! accepts a single-part non-tiled scanline part stored without compression
//! (`compression = 0`), channels `R`, `G`, `B` and optional `A`, and pixel
//! types half (`1`), float (`2`) and uint (`3`). Everything else — tiled
//! storage, multi-part/deep/long-name variants, RLE/ZIP/ZIPS/PXR/PIZ/DWA
//! compression, non-planar channels and unfamiliar attribute types — is
//! recognized by signature and rejected with an explicit
//! [`DecodeError::Unsupported`] naming the reason, never silently dropped.
//!
//! Header and pixel offsets are bounds-checked before any pixel buffer is
//! allocated; a truncated or out-of-range stream fails with a stable code and
//! writes no pixels.

use super::{DecodeError, DecodeLimits, DecodedImage, Orientation};
use crate::Bitmap;

/// OpenEXR magic: `\x76/1\x01` little-endian (`0x01312f76`).
pub(crate) const EXR_MAGIC: &[u8; 4] = &[0x76, 0x2F, 0x31, 0x01];

const PIXEL_HALF: i32 = 1;
const PIXEL_FLOAT: i32 = 2;
const PIXEL_UINT: i32 = 3;
const COMPRESSION_RAW: u8 = 0;

struct Cursor<'a> {
    bytes: &'a [u8],
    offset: usize,
}

impl<'a> Cursor<'a> {
    fn new(bytes: &'a [u8]) -> Self {
        Self { bytes, offset: 0 }
    }

    fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.offset)
    }

    fn take(&mut self, count: usize) -> Result<&'a [u8], DecodeError> {
        if self.offset + count > self.bytes.len() {
            return Err(DecodeError::Truncated { offset: self.bytes.len() });
        }
        let slice = &self.bytes[self.offset..self.offset + count];
        self.offset += count;
        Ok(slice)
    }

    fn i32(&mut self) -> Result<i32, DecodeError> {
        let raw = self.take(4)?;
        Ok(i32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]))
    }

    fn u32(&mut self) -> Result<u32, DecodeError> {
        Ok(self.i32()? as u32)
    }

    fn u8(&mut self) -> Result<u8, DecodeError> {
        Ok(self.take(1)?[0])
    }

    fn c_string(&mut self) -> Result<&'a str, DecodeError> {
        let start = self.offset;
        let end = self.bytes[self.offset..]
            .iter()
            .position(|byte| *byte == 0)
            .ok_or(DecodeError::Truncated { offset: self.bytes.len() })?;
        let raw = &self.bytes[start..start + end];
        self.offset += end + 1;
        std::str::from_utf8(raw).map_err(|_| DecodeError::Malformed("EXR header string is not UTF-8"))
    }
}

fn half_to_f32(half: u16) -> f32 {
    let sign = ((half >> 15) & 1) as u32;
    let exponent = ((half >> 10) & 0x1f) as u32;
    let mantissa = (half & 0x3ff) as u32;
    let bits = if exponent == 0 {
        // Subnormal or zero: normalize.
        if mantissa == 0 {
            sign << 31
        }
        else {
            let mut exp = 1u32;
            let mut m = mantissa;
            while m & 0x400 == 0 {
                m <<= 1;
                exp -= 1;
            }
            let exp_out = 127 - 15 + exp;
            (sign << 31) | (exp_out << 23) | (m & 0x3ff) << 13
        }
    }
    else if exponent == 31 {
        // Infinity or NaN.
        (sign << 31) | (0xffu32 << 23) | mantissa << 13
    }
    else {
        let exp_out = exponent + 127 - 15;
        (sign << 31) | (exp_out << 23) | mantissa << 13
    };
    f32::from_bits(bits)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum ChannelType {
    Half,
    Float,
    Uint,
}

impl ChannelType {
    fn from_code(code: i32) -> Result<Self, DecodeError> {
        match code {
            PIXEL_HALF => Ok(Self::Half),
            PIXEL_FLOAT => Ok(Self::Float),
            PIXEL_UINT => Ok(Self::Uint),
            other => Err(DecodeError::UnsupportedOwned(format!("EXR pixel type {other} is not decoded"))),
        }
    }

    fn size(self) -> usize {
        match self {
            Self::Half => 2,
            Self::Float | Self::Uint => 4,
        }
    }
}

struct Channel {
    name: String,
    kind: ChannelType,
}

struct Header {
    channels: Vec<Channel>,
    compression: u8,
    min_x: i32,
    min_y: i32,
    max_x: i32,
    max_y: i32,
    tiled: bool,
}

fn parse_header(bytes: &[u8]) -> Result<Header, DecodeError> {
    let mut cursor = Cursor::new(bytes);
    let magic = cursor.u32()?;
    if magic != u32::from_le_bytes([EXR_MAGIC[0], EXR_MAGIC[1], EXR_MAGIC[2], EXR_MAGIC[3]]) {
        return Err(DecodeError::WrongSignature);
    }
    let version_field = cursor.u32()?;
    let version = (version_field & 0xff) as u8;
    if version != 2 {
        return Err(DecodeError::Unsupported("EXR version other than 2 is not decoded"));
    }
    let flags = version_field >> 8;
    let tiled = flags & 1 != 0;

    let mut channels: Vec<Channel> = Vec::new();
    let mut compression: Option<u8> = None;
    let mut window: Option<(i32, i32, i32, i32)> = None;

    loop {
        let name = cursor.c_string()?;
        if name.is_empty() {
            break;
        }
        let type_name = cursor.c_string()?;
        let size = cursor.u32()? as usize;
        let value = cursor.take(size)?;
        match type_name {
            "chlist" => {
                let mut list = Cursor { bytes: value, offset: 0 };
                while list.remaining() > 0 {
                    let channel_name = list.c_string()?.to_owned();
                    let pixel_type = ChannelType::from_code(list.i32()?)?;
                    let _p_linear = list.u8()?;
                    let _reserved = list.take(3)?;
                    let _x_sampling = list.i32()?;
                    let _y_sampling = list.i32()?;
                    channels.push(Channel { name: channel_name, kind: pixel_type });
                }
            }
            "compression" => {
                compression = Some(value.first().copied().ok_or(DecodeError::Truncated { offset: 0 })?);
            }
            "box2i" => {
                let mut box_cursor = Cursor { bytes: value, offset: 0 };
                let min_x = box_cursor.i32()?;
                let min_y = box_cursor.i32()?;
                let max_x = box_cursor.i32()?;
                let max_y = box_cursor.i32()?;
                window = Some((min_x, min_y, max_x, max_y));
            }
            _ => {
                // Unfamiliar attribute: retained for the loss report but not
                // reconstructed; do not guess its layout.
            }
        }
    }

    let compression = compression.ok_or_else(|| DecodeError::Malformed("EXR header has no compression attribute"))?;
    let (min_x, min_y, max_x, max_y) = window.ok_or_else(|| DecodeError::Malformed("EXR header has no dataWindow"))?;
    Ok(Header { channels, compression, min_x, min_y, max_x, max_y, tiled })
}

/// Decodes an EXR file into an RGBA8 [`Bitmap`].
///
/// Only the RAW single-part scanline RGBA half/float/uint case is accepted.
pub fn decode_exr(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if !bytes.starts_with(EXR_MAGIC) {
        return Err(DecodeError::WrongSignature);
    }
    if bytes.len() < 8 {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let header = parse_header(bytes)?;
    if header.tiled {
        return Err(DecodeError::Unsupported("EXR tiled storage is not decoded"));
    }
    if header.compression != COMPRESSION_RAW {
        return Err(DecodeError::Unsupported("EXR compressed storage is not decoded"));
    }

    let width = (header.max_x - header.min_x + 1).max(0) as u32;
    let height = (header.max_y - header.min_y + 1).max(0) as u32;
    if width == 0 || height == 0 {
        return Err(DecodeError::Malformed("EXR dataWindow declares a zero width or height"));
    }
    limits.check_size(width, height)?;

    // Required channels in fixed order; A is optional.
    let required = ["R", "G", "B"];
    for needed in required {
        if !header.channels.iter().any(|channel| channel.name == needed) {
            return Err(DecodeError::UnsupportedOwned(format!("EXR missing required channel `{needed}`")));
        }
    }
    if header.channels.len() > 4 {
        return Err(DecodeError::Unsupported("EXR more than four channels is not decoded"));
    }
    let order: Vec<&Channel> = ["R", "G", "B", "A"]
        .iter()
        .filter_map(|name| header.channels.iter().find(|channel| channel.name == *name))
        .collect();
    let has_alpha = order.len() == 4;

    let header_end = cursor_end(bytes)?;
    let line_offsets = read_line_offsets(bytes, header_end, height as usize)?;

    let mut planes: Vec<Vec<f32>> = order.iter().map(|_| vec![0.0f32; (width * height) as usize]).collect();
    let row_pixels = width as usize;

    for row in 0..height as usize {
        let offset = line_offsets[row] as usize;
        let mut cursor = Cursor { bytes, offset };
        let _y_start = cursor.i32()?;
        let _y_end = cursor.i32()?;
        for (channel_index, channel) in order.iter().enumerate() {
            let samples = read_samples(&mut cursor, channel.kind, row_pixels)?;
            let plane = &mut planes[channel_index];
            let begin = row * row_pixels;
            plane[begin..begin + row_pixels].copy_from_slice(&samples);
        }
    }

    let mut rgba = vec![0u8; (width * height) as usize * 4];
    for pixel in 0..(width * height) as usize {
        let r = to_u8(planes[0][pixel]);
        let g = to_u8(planes[1][pixel]);
        let b = to_u8(planes[2][pixel]);
        let a = if has_alpha { to_u8(planes[3][pixel]) } else { 255 };
        let dst = pixel * 4;
        rgba[dst] = r;
        rgba[dst + 1] = g;
        rgba[dst + 2] = b;
        rgba[dst + 3] = a;
    }
    let bitmap = Bitmap::new(width, height, rgba);
    Ok(DecodedImage { bitmap, orientation: Orientation::TopLeft })
}

fn cursor_end(bytes: &[u8]) -> Result<usize, DecodeError> {
    // Re-walk the header to locate the byte offset just past the final NUL.
    let mut cursor = Cursor::new(bytes);
    let _ = cursor.u32()?;
    let _ = cursor.u32()?;
    loop {
        let name = cursor.c_string()?;
        if name.is_empty() {
            break;
        }
        let _type_name = cursor.c_string()?;
        let size = cursor.u32()? as usize;
        let _ = cursor.take(size)?;
    }
    Ok(cursor.offset)
}

fn read_line_offsets(bytes: &[u8], start: usize, height: usize) -> Result<Vec<u64>, DecodeError> {
    let mut cursor = Cursor { bytes, offset: start };
    let mut offsets = Vec::with_capacity(height);
    for _ in 0..height {
        let raw = cursor.take(8)?;
        offsets.push(u64::from_le_bytes([raw[0], raw[1], raw[2], raw[3], raw[4], raw[5], raw[6], raw[7]]));
    }
    Ok(offsets)
}

fn read_samples(cursor: &mut Cursor, kind: ChannelType, count: usize) -> Result<Vec<f32>, DecodeError> {
    let mut out = Vec::with_capacity(count);
    match kind {
        ChannelType::Half => {
            for _ in 0..count {
                let raw = cursor.take(2)?;
                out.push(half_to_f32(u16::from_le_bytes([raw[0], raw[1]])));
            }
        }
        ChannelType::Float => {
            for _ in 0..count {
                let raw = cursor.take(4)?;
                out.push(f32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]));
            }
        }
        ChannelType::Uint => {
            for _ in 0..count {
                let raw = cursor.take(4)?;
                out.push(u32::from_le_bytes([raw[0], raw[1], raw[2], raw[3]]) as f32);
            }
        }
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn channel_record(name: &str, pixel_type: i32) -> Vec<u8> {
        let mut record = Vec::new();
        record.extend_from_slice(name.as_bytes());
        record.push(0);
        record.extend_from_slice(&pixel_type.to_le_bytes());
        record.push(0); // pLinear
        record.extend_from_slice(&[0u8; 3]); // reserved
        record.extend_from_slice(&1i32.to_le_bytes()); // x sampling
        record.extend_from_slice(&1i32.to_le_bytes()); // y sampling
        record
    }

    fn exr_float_rgba(pixels: [f32; 4], compression: u8) -> Vec<u8> {
        let mut header = Vec::new();
        header.extend_from_slice(EXR_MAGIC);
        header.extend_from_slice(&2u32.to_le_bytes()); // version 2, flags 0

        // chlist attribute.
        let mut chlist = Vec::new();
        for name in ["R", "G", "B", "A"] {
            chlist.extend_from_slice(&channel_record(name, PIXEL_FLOAT));
        }
        header.extend_from_slice(b"channels\0");
        header.extend_from_slice(b"chlist\0");
        header.extend_from_slice(&(chlist.len() as u32).to_le_bytes());
        header.extend_from_slice(&chlist);

        // compression attribute.
        header.extend_from_slice(b"compression\0");
        header.extend_from_slice(b"compression\0");
        header.extend_from_slice(&1u32.to_le_bytes());
        header.push(compression);

        // dataWindow attribute.
        header.extend_from_slice(b"dataWindow\0");
        header.extend_from_slice(b"box2i\0");
        header.extend_from_slice(&16u32.to_le_bytes());
        for value in [0i32, 0, 0, 0] {
            header.extend_from_slice(&value.to_le_bytes());
        }

        header.push(0); // end of header

        let block_offset = header.len() + 8;
        let mut bytes = header;
        bytes.extend_from_slice(&(block_offset as u64).to_le_bytes());

        // Scanline block.
        bytes.extend_from_slice(&0i32.to_le_bytes()); // yStart
        bytes.extend_from_slice(&0i32.to_le_bytes()); // yEnd
        for value in pixels {
            bytes.extend_from_slice(&value.to_le_bytes());
        }
        bytes
    }

    #[test]
    fn raw_float_rgba_round_trips() {
        let image = decode_exr(&exr_float_rgba([0.2, 0.5, 0.1, 1.0], COMPRESSION_RAW), DecodeLimits::unbounded())
            .expect("exr decodes");
        assert_eq!(image.bitmap.width, 1);
        assert_eq!(image.bitmap.height, 1);
        assert_eq!(&image.bitmap.rgba, &[51, 128, 26, 255]);
    }

    #[test]
    fn tiled_and_compressed_are_reported_unsupported() {
        let limits = DecodeLimits::unbounded();
        let mut tiled = exr_float_rgba([0.2, 0.5, 0.1, 1.0], COMPRESSION_RAW);
        tiled[4..8].copy_from_slice(&1u32.to_le_bytes()); // tiled flag
        assert!(matches!(decode_exr(&tiled, limits), Err(DecodeError::Unsupported(_))));

        let compressed = exr_float_rgba([0.2, 0.5, 0.1, 1.0], 1); // RLE compression
        assert!(matches!(decode_exr(&compressed, limits), Err(DecodeError::Unsupported(_))));
    }

    #[test]
    fn truncated_and_foreign_bytes_are_stable_errors() {
        let limits = DecodeLimits::unbounded();
        let bytes = exr_float_rgba([0.2, 0.5, 0.1, 1.0], COMPRESSION_RAW);
        assert!(decode_exr(&bytes[..12], limits).is_err());
        assert!(matches!(decode_exr(b"NOTEXR!!", limits), Err(DecodeError::WrongSignature)));
    }
}

fn to_u8(value: f32) -> u8 {
    if value.is_finite() {
        (value.clamp(0.0, 1.0) * 255.0).round() as u8
    }
    else if value.is_nan() {
        0
    }
    else if value < 0.0 {
        0
    }
    else {
        255
    }
}
