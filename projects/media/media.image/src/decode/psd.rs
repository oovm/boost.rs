//! Adobe Photoshop PSD composite-image decoder for the limited 8-bit case.
//!
//! This reader extracts only the merged composite image (`Image Data`), the
//! pixels Photoshop shows by default; layer records, masks, layer effects,
//! guides, paths and text are deliberately not reconstructed. Supported:
//!
//! - RGB documents with 3 or 4 channels;
//! - 8-bit depth;
//! - raw (`compression = 0`) and packed RLE (`compression = 1`) row data.
//!
//! 16/32-bit depths, CMYK/multichannel/duotone/grayscale-with-alpha variants,
//! ZIP (`Zip`/`ZipWithPrediction`) and other compression codes are recognized
//! by signature and rejected with an explicit [`DecodeError::Unsupported`]
//! instead of being silently dropped. A bad header, truncated channel data or
//! an out-of-range RLE packet fails with a stable code and writes no pixels.

use super::{DecodeError, DecodeLimits, DecodedImage, Orientation};
use crate::Bitmap;

/// PSD signature: the ASCII string `8BPS`.
pub(crate) const PSD_MAGIC: &[u8; 4] = b"8BPS";

const COMPRESSION_RAW: u16 = 0;
const COMPRESSION_RLE: u16 = 1;

fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

fn le32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

/// Skips one PSD length-prefixed block; returns the offset after the block.
fn skip_block(bytes: &[u8], offset: usize, context: &str) -> Result<usize, DecodeError> {
    if offset + 4 > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let length = le32(bytes, offset) as usize;
    let next = offset + 4 + length;
    if next > bytes.len() {
        return Err(DecodeError::Truncated { offset: context.len() });
    }
    Ok(next)
}

/// Decodes one PSD RLE packet stream into `out` (one planar channel).
fn decode_rle_channel(packets: &[u8], out: &mut [u8], row_stride: usize, height: usize) -> Result<(), DecodeError> {
    let mut cursor = 0usize;
    for row in 0..height {
        let target = row * row_stride;
        let mut written = 0usize;
        while written < row_stride {
            if cursor >= packets.len() {
                return Err(DecodeError::Truncated { offset: packets.len() });
            }
            let header = packets[cursor];
            cursor += 1;
            if header < 128 {
                let count = header as usize + 1;
                if cursor + count > packets.len() {
                    return Err(DecodeError::Truncated { offset: packets.len() });
                }
                for _ in 0..count {
                    if written < row_stride {
                        out[target + written] = packets[cursor];
                    }
                    written += 1;
                    cursor += 1;
                }
            }
            else {
                let count = 257 - header as usize;
                if cursor >= packets.len() {
                    return Err(DecodeError::Truncated { offset: packets.len() });
                }
                let value = packets[cursor];
                cursor += 1;
                for _ in 0..count {
                    if written < row_stride {
                        out[target + written] = value;
                    }
                    written += 1;
                }
            }
        }
    }
    Ok(())
}

/// Decodes a PSD file into an RGBA8 [`Bitmap`].
///
/// Only the composite 8-bit RGB case is accepted; anything else returns an
/// explicit unsupported variant.
pub fn decode_psd(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if !bytes.starts_with(PSD_MAGIC) {
        return Err(DecodeError::WrongSignature);
    }
    if bytes.len() < 26 {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let version = le16(bytes, 4);
    if version != 1 {
        return Err(DecodeError::Unsupported("PSD version 2 (large document) is not decoded"));
    }
    let channels = le16(bytes, 12) as usize;
    let height = le32(bytes, 14);
    let width = le32(bytes, 18);
    let depth = le16(bytes, 22);
    let color_mode = le16(bytes, 24);
    if width == 0 || height == 0 {
        return Err(DecodeError::Malformed("PSD declares a zero width or height"));
    }
    limits.check_size(width, height)?;
    if depth != 8 {
        return Err(DecodeError::UnsupportedOwned(format!("PSD {depth}-bit depth is not decoded")));
    }
    if channels != 3 && channels != 4 {
        return Err(DecodeError::UnsupportedOwned(format!("PSD {channels}-channel document is not decoded")));
    }
    if color_mode != 3 {
        return Err(DecodeError::Unsupported("PSD non-RGB color mode is not decoded"));
    }

    // Color mode data, image resources, layer/mask info blocks.
    let mut offset = skip_block(bytes, 26, "color mode data")?;
    offset = skip_block(bytes, offset, "image resources")?;
    offset = skip_block(bytes, offset, "layer and mask info")?;

    if offset + 2 > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let compression = le16(bytes, offset);
    offset += 2;

    let pixels = decode_composite(bytes, offset, width, height, channels, compression)?;
    let bitmap = Bitmap::new(width, height, pixels);
    Ok(DecodedImage { bitmap, orientation: Orientation::TopLeft })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn psd_header(channels: u16, depth: u16) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(PSD_MAGIC);
        buf.extend_from_slice(&1u16.to_le_bytes()); // version
        buf.extend_from_slice(&[0u8; 6]); // reserved
        buf.extend_from_slice(&channels.to_le_bytes());
        buf.extend_from_slice(&1u32.to_le_bytes()); // height
        buf.extend_from_slice(&1u32.to_le_bytes()); // width
        buf.extend_from_slice(&depth.to_le_bytes());
        buf.extend_from_slice(&3u16.to_le_bytes()); // RGB color mode
        buf.extend_from_slice(&0u32.to_le_bytes()); // color mode data
        buf.extend_from_slice(&0u32.to_le_bytes()); // image resources
        buf.extend_from_slice(&0u32.to_le_bytes()); // layer/mask info
        buf
    }

    #[test]
    fn raw_rgb_composite_round_trips() {
        let mut buf = psd_header(3, 8);
        buf.extend_from_slice(&0u16.to_le_bytes()); // raw compression
        buf.extend_from_slice(&[20, 30, 10]); // R, G, B planar
        let image = decode_psd(&buf, DecodeLimits::unbounded()).expect("psd decodes");
        assert_eq!(image.bitmap.width, 1);
        assert_eq!(image.bitmap.height, 1);
        assert_eq!(&image.bitmap.rgba, &[20, 30, 10, 255]);
    }

    #[test]
    fn rle_rgba_composite_round_trips() {
        let mut buf = psd_header(4, 8);
        buf.extend_from_slice(&1u16.to_le_bytes()); // RLE compression
        // Per-channel row byte counts (one row, one 2-byte copy packet each).
        for _ in 0..4 {
            buf.extend_from_slice(&2u16.to_le_bytes());
        }
        // Packed packets: header 0 means copy the following 1 byte.
        for value in [20u8, 30, 10, 255] {
            buf.push(0);
            buf.push(value);
        }
        let image = decode_psd(&buf, DecodeLimits::unbounded()).expect("psd rle decodes");
        assert_eq!(&image.bitmap.rgba, &[20, 30, 10, 255]);
    }

    #[test]
    fn sixteen_bit_and_non_rgb_are_unsupported() {
        let limits = DecodeLimits::unbounded();
        let depth16 = psd_header(3, 16);
        assert!(matches!(decode_psd(&depth16, limits), Err(DecodeError::UnsupportedOwned(_))));
        let mut cmyk = psd_header(4, 8);
        // Overwrite color mode (offset 24) to 2 (CMYK).
        cmyk[24..26].copy_from_slice(&2u16.to_le_bytes());
        assert!(decode_psd(&cmyk, limits).is_err());
    }

    #[test]
    fn truncated_and_foreign_bytes_are_stable_errors() {
        let limits = DecodeLimits::unbounded();
        let mut buf = psd_header(3, 8);
        buf.extend_from_slice(&0u16.to_le_bytes());
        buf.extend_from_slice(&[20, 30, 10]);
        assert!(decode_psd(&buf[..10], limits).is_err());
        assert!(matches!(decode_psd(b"NOTPSD!!!!", limits), Err(DecodeError::WrongSignature)));
    }
}

fn decode_composite(
    bytes: &[u8],
    start: usize,
    width: u32,
    height: u32,
    channels: usize,
    compression: u16,
) -> Result<Vec<u8>, DecodeError> {
    let row_stride = width as usize;
    let channel_pixels = row_stride * height as usize;
    let mut planes: Vec<Vec<u8>> = (0..channels).map(|_| vec![0u8; channel_pixels]).collect();

    match compression {
        COMPRESSION_RAW => {
            let needed = start + channel_pixels * channels;
            if needed > bytes.len() {
                return Err(DecodeError::Truncated { offset: bytes.len() });
            }
            // Raw stores channels consecutively; copy each from its own slice.
            for (index, plane) in planes.iter_mut().enumerate() {
                let begin = start + index * channel_pixels;
                plane.copy_from_slice(&bytes[begin..begin + channel_pixels]);
            }
        }
        COMPRESSION_RLE => {
            // Per-channel row byte counts precede the packed data.
            let mut cursor = start;
            let mut row_counts: Vec<Vec<u16>> = Vec::with_capacity(channels);
            for _ in 0..channels {
                if cursor + height as usize * 2 > bytes.len() {
                    return Err(DecodeError::Truncated { offset: bytes.len() });
                }
                let mut counts = Vec::with_capacity(height as usize);
                for _ in 0..height as usize {
                    counts.push(le16(bytes, cursor));
                    cursor += 2;
                }
                row_counts.push(counts);
            }
            for (index, plane) in planes.iter_mut().enumerate() {
                let packed_len: usize = row_counts[index].iter().map(|count| *count as usize).sum();
                if cursor + packed_len > bytes.len() {
                    return Err(DecodeError::Truncated { offset: bytes.len() });
                }
                let packets = &bytes[cursor..cursor + packed_len];
                decode_rle_channel(packets, plane, row_stride, height as usize)?;
                cursor += packed_len;
            }
        }
        other => return Err(DecodeError::UnsupportedOwned(format!("PSD compression code {other} is not decoded"))),
    }

    let mut rgba = vec![0u8; channel_pixels * 4];
    for pixel in 0..channel_pixels {
        let r = planes[0][pixel];
        let g = planes[1][pixel];
        let b = planes[2][pixel];
        let a = if channels == 4 { planes[3][pixel] } else { 255 };
        let dst = pixel * 4;
        rgba[dst] = r;
        rgba[dst + 1] = g;
        rgba[dst + 2] = b;
        rgba[dst + 3] = a;
    }
    Ok(rgba)
}
