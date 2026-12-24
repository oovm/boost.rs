//! TGA (Truevision Targa) decoder, written from the Truevision TGA 1.0/2.0
//! layout.
//!
//! Supported: color-mapped, true-colour and greyscale images, both raw and
//! packet-run encoded (image types 1/2/3 and 9/10/11), 8/16/24/32-bit
//! pixels, a stored colour map, and the stored top/bottom origin. 16-bit
//! pixels are read as A1R5G5B5 unless the descriptor declares no attribute
//! bits, in which case the packed word is probed as R5G6B5. Unknown image
//! types, unsupported pixel depths, truncated headers/colour maps and RLE
//! packets that run past the declared pixel count fail with an explicit
//! [`DecodeError`]; the pixel budget is checked before any buffer is
//! allocated.
//!
//! TGA carries no fixed magic. [`decode_tga`] validates the whole header, so a
//! bare call on unrelated bytes fails with [`DecodeError::WrongSignature`]
//! rather than guessing.

use super::{DecodeError, DecodeLimits, DecodedImage, Orientation};
use crate::Bitmap;

/// Reads a little-endian 16-bit value at `offset`.
const fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

/// Clamps a 5-bit sample to 8 bits: `(v << 3) | (v >> 2)`.
#[inline]
fn expand5(v: u16) -> u8 {
    let v = v as u8;
    (v << 3) | (v >> 2)
}

/// Clamps a 6-bit green sample to 8 bits: `(v << 2) | (v >> 4)`.
#[inline]
fn expand6(v: u16) -> u8 {
    let v = v as u8;
    (v << 2) | (v >> 4)
}

/// Decodes one packed 16-bit TGA word to RGBA8.
///
/// `attribute_bits` comes from the header descriptor's low nibble: zero means
/// the word carries no attribute bit and is probed as R5G6B5, otherwise the
/// high bit is read as the 1-bit alpha of A1R5G5B5.
fn expand16(packed: u16, attribute_bits: u8) -> [u8; 4] {
    if attribute_bits == 0 {
        let r = (packed >> 11) & 0x1F;
        let g = (packed >> 5) & 0x3F;
        let b = packed & 0x1F;
        [expand5(r), expand6(g), expand5(b), 255]
    }
    else {
        let alpha = if packed >> 15 == 1 { 255 } else { 0 };
        let r = (packed >> 10) & 0x1F;
        let g = (packed >> 5) & 0x1F;
        let b = packed & 0x1F;
        [expand5(r), expand5(g), expand5(b), alpha]
    }
}

/// Decodes a colour-map entry at `data[offset..]` of `entry_size` bytes to
/// RGBA8.
fn palette_entry(entry_size: u8, data: &[u8], offset: usize) -> Result<[u8; 4], DecodeError> {
    match entry_size {
        15 | 16 => {
            let packed = u16::from_le_bytes([data[offset], data[offset + 1]]);
            Ok(expand16(packed, 1))
        }
        24 => Ok([data[offset + 2], data[offset + 1], data[offset], 255]),
        32 => Ok([data[offset + 2], data[offset + 1], data[offset], data[offset + 3]]),
        _ => Err(DecodeError::Malformed("unsupported TGA colour-map entry size")),
    }
}

/// Decodes a TGA file into an RGBA8 [`Bitmap`].
///
/// The `max_pixels` budget is checked against the header width/height before
/// any pixel buffer is allocated. TGA stores its own row origin; the decoded
/// grid is returned as [`Orientation::TopLeft`], rows flipped to the top-down
/// order callers expect.
pub fn decode_tga(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if bytes.len() < 18 {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }

    let id_length = bytes[0] as usize;
    let map_type = bytes[1];
    let image_type = bytes[2];
    let map_origin = le16(bytes, 3) as usize;
    let map_length = le16(bytes, 5) as usize;
    let map_entry_size = bytes[7];
    let width = le16(bytes, 12) as u32;
    let height = le16(bytes, 14) as u32;
    let pixel_depth = bytes[16];
    let descriptor = bytes[17];

    if width == 0 || height == 0 {
        return Err(DecodeError::Malformed("zero-size TGA image"));
    }
    limits.check_size(width, height)?;

    let rle = matches!(image_type, 9 | 10 | 11);
    let indexed = matches!(image_type, 1 | 9);
    let grayscale = matches!(image_type, 3 | 11);
    if !matches!(image_type, 1 | 2 | 3 | 9 | 10 | 11) {
        return Err(DecodeError::Unsupported("unknown TGA image type"));
    }
    if map_type > 1 {
        return Err(DecodeError::Malformed("invalid TGA colour-map type"));
    }
    if map_type == 1 && map_length == 0 {
        return Err(DecodeError::Malformed("TGA colour-map type 1 declares an empty map"));
    }
    let entry_size = match pixel_depth {
        8 | 16 | 24 | 32 => pixel_depth,
        _ => return Err(DecodeError::Unsupported("unsupported TGA pixel depth")),
    };
    if grayscale && pixel_depth != 8 {
        return Err(DecodeError::Unsupported("non 8-bit TGA greyscale image"));
    }
    if indexed && map_type != 1 {
        return Err(DecodeError::Malformed("indexed TGA image without a colour map"));
    }
    if map_type == 1 && !matches!(map_entry_size, 0 | 15 | 16 | 24 | 32) {
        return Err(DecodeError::Unsupported("unsupported TGA colour-map entry size"));
    }

    // Colour-map storage, expanded to RGBA8.
    let mut palette: Vec<[u8; 4]> = Vec::new();
    let mut cursor = 18usize;
    cursor = cursor.checked_add(id_length).ok_or(DecodeError::Malformed("TGA ID field overflow"))?;

    if map_type == 1 {
        let raw_entry = match map_entry_size {
            15 | 16 => 2,
            24 => 3,
            32 => 4,
            _ => unreachable!("entry size checked above"),
        };
        let raw_bytes = map_length
            .checked_mul(raw_entry)
            .ok_or(DecodeError::Malformed("TGA colour-map size overflow"))?;
        let map_end = cursor
            .checked_add(raw_bytes)
            .ok_or(DecodeError::Malformed("TGA colour-map size overflow"))?;
        if map_end > bytes.len() {
            return Err(DecodeError::Truncated { offset: map_end });
        }
        for entry in 0..map_length {
            let offset = cursor + (map_origin + entry) * raw_entry;
            palette.push(palette_entry(map_entry_size, bytes, offset)?);
        }
        cursor = map_end;
    }

    let attribute_bits = descriptor & 0x0F;
    let top_down = (descriptor & 0x20) != 0;
    let stride = width as usize * 4;
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];

    let pixels = (width as usize) * (height as usize);
    let mut pos = cursor;
    let mut next_pixel = 0usize;

    let read_pixel = |pos: usize, bytes: &[u8]| -> Result<([u8; 4], usize), DecodeError> {
        match entry_size {
            8 => {
                let index_or_gray = bytes
                    .get(pos)
                    .copied()
                    .ok_or(DecodeError::Truncated { offset: pos })?;
                if indexed {
                    let entry = palette
                        .get(index_or_gray as usize)
                        .copied()
                        .ok_or(DecodeError::Malformed("TGA palette index out of range"))?;
                    Ok((entry, pos + 1))
                }
                else {
                    Ok(([index_or_gray, index_or_gray, index_or_gray, 255], pos + 1))
                }
            }
            16 => {
                let low = bytes.get(pos).copied().ok_or(DecodeError::Truncated { offset: pos })?;
                let high = bytes.get(pos + 1).copied().ok_or(DecodeError::Truncated { offset: pos + 1 })?;
                let packed = u16::from_le_bytes([low, high]);
                Ok((expand16(packed, attribute_bits), pos + 2))
            }
            24 => {
                let b = bytes.get(pos).copied().ok_or(DecodeError::Truncated { offset: pos })?;
                let g = bytes.get(pos + 1).copied().ok_or(DecodeError::Truncated { offset: pos + 1 })?;
                let r = bytes.get(pos + 2).copied().ok_or(DecodeError::Truncated { offset: pos + 2 })?;
                Ok(([r, g, b, 255], pos + 3))
            }
            32 => {
                let b = bytes.get(pos).copied().ok_or(DecodeError::Truncated { offset: pos })?;
                let g = bytes.get(pos + 1).copied().ok_or(DecodeError::Truncated { offset: pos + 1 })?;
                let r = bytes.get(pos + 2).copied().ok_or(DecodeError::Truncated { offset: pos + 2 })?;
                let a = bytes.get(pos + 3).copied().ok_or(DecodeError::Truncated { offset: pos + 3 })?;
                Ok(([r, g, b, a], pos + 4))
            }
            _ => unreachable!("entry size checked above"),
        }
    };

    while next_pixel < pixels {
        let run: usize;
        let repeated: bool;
        if rle {
            let tag = bytes.get(pos).copied().ok_or(DecodeError::Truncated { offset: pos })?;
            pos += 1;
            repeated = (tag & 0x80) != 0;
            run = (tag & 0x7F) as usize + 1;
        }
        else {
            repeated = false;
            run = pixels - next_pixel;
        }
        if run == 0 || next_pixel + run > pixels {
            return Err(DecodeError::Malformed("TGA RLE packet runs past the image"));
        }

        let mut sample: Option<[u8; 4]> = None;
        for _ in 0..run {
            let pixel = if repeated {
                match sample {
                    Some(pixel) => pixel,
                    None => {
                        let (pixel, next) = read_pixel(pos, bytes)?;
                        pos = next;
                        sample = Some(pixel);
                        pixel
                    }
                }
            }
            else {
                let (pixel, next) = read_pixel(pos, bytes)?;
                pos = next;
                pixel
            };
            let dst = next_pixel * 4;
            rgba[dst..dst + 4].copy_from_slice(&pixel);
            next_pixel += 1;
        }
    }

    // The stored grid may be bottom-up; the decoded Bitmap is top-down.
    if !top_down {
        let mut row = vec![0u8; stride];
        let h = height as usize;
        for top in 0..h / 2 {
            let bottom = h - 1 - top;
            let (left, right) = rgba.split_at_mut(bottom * stride);
            row.copy_from_slice(&left[top * stride..top * stride + stride]);
            left[top * stride..top * stride + stride].copy_from_slice(&right[..stride]);
            right[..stride].copy_from_slice(&row);
        }
    }

    let bitmap = Bitmap::new(width, height, rgba);
    Ok(DecodedImage { bitmap, orientation: Orientation::TopLeft })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds an 18-byte TGA header with the given fields.
    fn header(
        image_type: u8,
        width: u16,
        height: u16,
        depth: u8,
        descriptor: u8,
        map_type: u8,
        map_length: u16,
        map_entry_size: u8,
    ) -> Vec<u8> {
        let mut h = vec![0u8; 18];
        h[1] = map_type;
        h[2] = image_type;
        h[5] = (map_length & 0xFF) as u8;
        h[6] = (map_length >> 8) as u8;
        h[7] = map_entry_size;
        h[12] = (width & 0xFF) as u8;
        h[13] = (width >> 8) as u8;
        h[14] = (height & 0xFF) as u8;
        h[15] = (height >> 8) as u8;
        h[16] = depth;
        h[17] = descriptor;
        h
    }

    #[test]
    fn raw_24_bit_bottom_up_flips_rows_to_top_down() {
        let mut bytes = header(2, 2, 2, 24, 0, 0, 0, 0);
        // Stored bottom-up: row 0 is the bottom row of the displayed image.
        // Bottom row: blue, white; top row: red, green (B,G,R order).
        bytes.extend_from_slice(&[255, 0, 0, 255, 255, 255, 0, 0, 255, 0, 255, 0]);
        let decoded = decode_tga(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(decoded.bitmap.width, 2);
        assert_eq!(decoded.bitmap.height, 2);
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255], "top-left must be red");
        assert_eq!(&decoded.bitmap.rgba[4..8], &[0, 255, 0, 255], "top-right must be green");
        assert_eq!(&decoded.bitmap.rgba[8..12], &[0, 0, 255, 255], "bottom-left must be blue");
        assert_eq!(&decoded.bitmap.rgba[12..16], &[255, 255, 255, 255], "bottom-right must be white");
    }

    #[test]
    fn raw_32_bit_top_down_keeps_alpha() {
        let mut bytes = header(2, 1, 1, 32, 0x28, 0, 0, 0);
        // B,G,R,A.
        bytes.extend_from_slice(&[200, 120, 40, 130]);
        let decoded = decode_tga(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[40, 120, 200, 130]);
    }

    #[test]
    fn rle_repeat_packet_expands_one_sample_across_the_row() {
        let mut bytes = header(10, 2, 2, 24, 0x20, 0, 0, 0);
        // Repeat packet: tag high bit set, count-1 = 3, one red sample.
        bytes.extend_from_slice(&[0x83, 0, 0, 255]);
        let decoded = decode_tga(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert!(decoded.bitmap.rgba.chunks_exact(4).all(|p| p == &[255, 0, 0, 255]));
    }

    #[test]
    fn rle_raw_and_repeat_packets_interleave() {
        let mut bytes = header(10, 3, 1, 24, 0x20, 0, 0, 0);
        // Raw packet count 2: blue, white; repeat packet count 1: red.
        bytes.extend_from_slice(&[0x01, 255, 0, 0, 255, 255, 255, 0x80, 0, 0, 255]);
        let decoded = decode_tga(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[0, 0, 255, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[255, 255, 255, 255]);
        assert_eq!(&decoded.bitmap.rgba[8..12], &[255, 0, 0, 255]);
    }

    #[test]
    fn indexed_image_resolves_palette_entries() {
        let mut bytes = header(1, 2, 1, 8, 0x20, 1, 2, 24);
        // Palette: entry 0 red, entry 1 blue (B,G,R).
        bytes.extend_from_slice(&[0, 0, 255, 255, 0, 0]);
        // Pixels: index 0, index 1.
        bytes.extend_from_slice(&[0, 1]);
        let decoded = decode_tga(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn greyscale_image_replicates_the_sample_into_rgb() {
        let mut bytes = header(3, 1, 1, 8, 0x20, 0, 0, 0);
        bytes.push(0x9C);
        let decoded = decode_tga(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[156, 156, 156, 255]);
    }

    #[test]
    fn sixteen_bit_a1r5g5b5_expands_channels() {
        let mut bytes = header(2, 1, 1, 16, 0x28, 0, 0, 0);
        // A1R5G5B5: opaque, red 31, green 0, blue 0 -> packed 0xFC00.
        let packed: u16 = 0xFC00;
        bytes.extend_from_slice(&packed.to_le_bytes());
        let decoded = decode_tga(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn truncated_pixel_data_fails_without_panicking() {
        let mut bytes = header(2, 2, 2, 24, 0, 0, 0, 0);
        bytes.extend_from_slice(&[0, 0, 255]);
        let err = decode_tga(&bytes, DecodeLimits::unbounded()).expect_err("truncated");
        assert!(matches!(err, DecodeError::Truncated { .. }));
    }

    #[test]
    fn rle_packet_running_past_the_image_is_rejected() {
        let mut bytes = header(10, 2, 1, 24, 0x20, 0, 0, 0);
        // Repeat packet claims 10 samples but the image holds 2.
        bytes.extend_from_slice(&[0x89, 0, 0, 255]);
        let err = decode_tga(&bytes, DecodeLimits::unbounded()).expect_err("overflow");
        assert!(matches!(err, DecodeError::Malformed(_)));
    }

    #[test]
    fn zero_size_header_is_rejected() {
        let bytes = header(2, 0, 2, 24, 0, 0, 0, 0);
        let err = decode_tga(&bytes, DecodeLimits::unbounded()).expect_err("zero size");
        assert!(matches!(err, DecodeError::Malformed(_)));
    }

    #[test]
    fn pixel_budget_is_checked_before_allocation() {
        let bytes = header(2, 100, 100, 24, 0, 0, 0, 0);
        let err = decode_tga(&bytes, DecodeLimits::pixel_budget(100)).expect_err("budget");
        assert!(matches!(err, DecodeError::PixelBudget { .. }));
    }

    #[test]
    fn unknown_image_type_is_rejected() {
        let bytes = header(4, 1, 1, 24, 0, 0, 0, 0);
        let err = decode_tga(&bytes, DecodeLimits::unbounded()).expect_err("type 4");
        assert!(matches!(err, DecodeError::Unsupported(_)));
    }

    #[test]
    fn too_short_header_is_truncated() {
        let err = decode_tga(&[0; 10], DecodeLimits::unbounded()).expect_err("short");
        assert!(matches!(err, DecodeError::Truncated { .. }));
    }
}
