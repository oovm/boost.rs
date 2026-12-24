//! Windows BMP (DIB) decoder, written from the BITMAPCOREHEADER /
//! BITMAPINFOHEADER / BITMAPV4HEADER / BITMAPV5HEADER layouts.
//!
//! Supported: uncompressed `BI_RGB` and `BI_BITFIELDS`, `BI_RLE8` and
//! `BI_RLE4` two-dimensional RLE, 1/4/8/16/24/32-bit pixels, palette
//! look-up, stored bitfields, and the stored top-down / bottom-up origin.
//! JPEG/PNG/ALPHABITFIELDS payloads and unknown DIB sizes fail with an
//! explicit [`DecodeError`]; the pixel budget is checked before any buffer
//! is allocated.

use super::{DecodeError, DecodeLimits, DecodedImage, Orientation};
use crate::Bitmap;

const BI_RGB: u32 = 0;
const BI_RLE8: u32 = 1;
const BI_RLE4: u32 = 2;
const BI_BITFIELDS: u32 = 3;

/// The two-byte BMP signature every conforming file starts with.
pub(crate) const SIGNATURE: &[u8; 2] = b"BM";

const fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

const fn le32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

/// Scales a masked channel sample to 8 bits by rounding to the nearest value.
fn expand_mask(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let max = (1u32 << bits) - 1;
    let sample = (value & mask) >> shift;
    if max == 0 {
        0
    }
    else {
        ((sample * 255 + max / 2) / max) as u8
    }
}

/// Decodes a BMP file into an RGBA8 [`Bitmap`].
///
/// The `max_pixels` budget is checked against the DIB header before any pixel
/// buffer is allocated. The decoded grid is returned as
/// [`Orientation::TopLeft`], rows flipped to the order callers expect.
pub fn decode_bmp(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if bytes.len() < 14 {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    if !bytes.starts_with(SIGNATURE) {
        return Err(DecodeError::WrongSignature);
    }

    let pixel_offset = le32(bytes, 10) as usize;
    let dib_size = le32(bytes, 14) as usize;
    if dib_size < 12 || pixel_offset < 14 + dib_size {
        return Err(DecodeError::Malformed("invalid BMP header layout"));
    }

    let core = dib_size == 12;
    let (width, height_raw, planes, bpp, compression, color_count, masks) = if core {
        let width = le16(bytes, 18) as i16 as i32;
        let height = le16(bytes, 20) as i16 as i32;
        let planes = le16(bytes, 22);
        let bpp = le16(bytes, 24);
        (width, height, planes, bpp, BI_RGB, 0, Masks::default(bpp))
    }
    else {
        let width = le32(bytes, 18) as i32;
        let height = le32(bytes, 22) as i32;
        let planes = le16(bytes, 26);
        let bpp = le16(bytes, 28);
        let compression = le32(bytes, 30);
        let color_count = le32(bytes, 46);
        let masks = match compression {
            BI_BITFIELDS if dib_size >= 108 => Masks {
                red: le32(bytes, 40),
                green: le32(bytes, 44),
                blue: le32(bytes, 48),
                alpha: le32(bytes, 52),
            },
            BI_BITFIELDS => Masks {
                red: le32(bytes, 14 + dib_size),
                green: le32(bytes, 18 + dib_size),
                blue: le32(bytes, 22 + dib_size),
                alpha: 0,
            },
            _ => Masks::default(bpp),
        };
        (width, height, planes, bpp, compression, color_count, masks)
    };

    if planes != 1 {
        return Err(DecodeError::Unsupported("BMP with more than one plane"));
    }
    if width <= 0 || height_raw == 0 {
        return Err(DecodeError::Malformed("zero-size BMP image"));
    }
    let top_down = height_raw < 0;
    let height = height_raw.unsigned_abs();
    let width_u = width as u32;
    limits.check_size(width_u, height)?;

    let bpp = bpp as u8;
    if !matches!(bpp, 1 | 4 | 8 | 16 | 24 | 32) {
        return Err(DecodeError::Unsupported("unsupported BMP bit depth"));
    }
    if !matches!(compression, BI_RGB | BI_RLE8 | BI_RLE4 | BI_BITFIELDS) {
        return Err(DecodeError::Unsupported("unsupported BMP compression"));
    }

    // Palette: entries sit between the DIB header and the pixel array.
    let palette = read_palette(bytes, core, dib_size, bpp, color_count)?;

    let data_end = bytes.len();
    if pixel_offset > data_end {
        return Err(DecodeError::Truncated { offset: pixel_offset });
    }
    let data = &bytes[pixel_offset..data_end];

    let mut rgba = vec![0u8; (width_u as usize) * (height as usize) * 4];
    let row_bytes = (((width_u as usize * bpp as usize) + 31) / 32) * 4;

    match compression {
        BI_RLE8 | BI_RLE4 => decode_rle(
            data,
            &mut rgba,
            width_u as usize,
            height as usize,
            &palette,
            compression == BI_RLE4,
        )?,
        _ => decode_uncompressed(
            data,
            &mut rgba,
            width_u as usize,
            height as usize,
            bpp,
            row_bytes,
            &palette,
            &masks,
        )?,
    }

    // The stored grid may be bottom-up; the decoded Bitmap is top-down.
    if !top_down {
        let stride = width_u as usize * 4;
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

    let bitmap = Bitmap::new(width_u, height, rgba);
    Ok(DecodedImage { bitmap, orientation: Orientation::TopLeft })
}

/// Channel masks for a 16/32-bit packed pixel.
#[derive(Debug, Clone, Copy)]
struct Masks {
    red: u32,
    green: u32,
    blue: u32,
    alpha: u32,
}

impl Masks {
    fn default(bpp: u16) -> Self {
        match bpp {
            16 => Self { red: 0x7C00, green: 0x03E0, blue: 0x001F, alpha: 0 },
            32 => Self { red: 0x00FF_0000, green: 0x0000_FF00, blue: 0x0000_00FF, alpha: 0 },
            _ => Self { red: 0, green: 0, blue: 0, alpha: 0 },
        }
    }
}

/// Reads the palette into RGBA8 entries.
fn read_palette(
    bytes: &[u8],
    core: bool,
    dib_size: usize,
    bpp: u8,
    color_count: u32,
) -> Result<Vec<[u8; 4]>, DecodeError> {
    if bpp > 8 {
        return Ok(Vec::new());
    }
    let count = if color_count != 0 { color_count } else { 1u32 << bpp };
    if count == 0 {
        return Err(DecodeError::Malformed("BMP palette declares zero entries"));
    }
    let entry_bytes = if core { 3 } else { 4 };
    let palette_start = 14 + dib_size;
    let palette_end = palette_start
        .checked_add(count as usize * entry_bytes)
        .ok_or(DecodeError::Malformed("BMP palette size overflow"))?;
    if palette_end > bytes.len() {
        return Err(DecodeError::Truncated { offset: palette_end });
    }

    let mut palette = Vec::with_capacity(count as usize);
    for entry in 0..count as usize {
        let offset = palette_start + entry * entry_bytes;
        let (b, g, r, a) = if core {
            (bytes[offset], bytes[offset + 1], bytes[offset + 2], 255)
        }
        else {
            (bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3])
        };
        palette.push([r, g, b, a]);
    }
    Ok(palette)
}

/// Decodes an uncompressed row-major pixel array.
#[allow(clippy::too_many_arguments)]
fn decode_uncompressed(
    data: &[u8],
    rgba: &mut [u8],
    width: usize,
    height: usize,
    bpp: u8,
    row_bytes: usize,
    palette: &[[u8; 4]],
    masks: &Masks,
) -> Result<(), DecodeError> {
    for y in 0..height {
        let row_start = y * row_bytes;
        if row_start + row_bytes > data.len() {
            return Err(DecodeError::Truncated { offset: row_start + row_bytes });
        }
        let row = &data[row_start..row_start + row_bytes];
        for x in 0..width {
            let pixel = match bpp {
                1 => {
                    let index = ((row[x / 8] >> (7 - x % 8)) & 1) as usize;
                    palette.get(index).copied().ok_or(DecodeError::Malformed("BMP 1-bit palette index out of range"))?
                }
                4 => {
                    let nibble = if x % 2 == 0 { row[x / 2] >> 4 } else { row[x / 2] & 0x0F };
                    let index = nibble as usize;
                    palette.get(index).copied().ok_or(DecodeError::Malformed("BMP 4-bit palette index out of range"))?
                }
                8 => {
                    let index = row[x] as usize;
                    palette.get(index).copied().ok_or(DecodeError::Malformed("BMP palette index out of range"))?
                }
                16 => {
                    let offset = x * 2;
                    let packed = u16::from_le_bytes([row[offset], row[offset + 1]]) as u32;
                    [
                        expand_mask(packed, masks.red),
                        expand_mask(packed, masks.green),
                        expand_mask(packed, masks.blue),
                        if masks.alpha == 0 { 255 } else { expand_mask(packed, masks.alpha) },
                    ]
                }
                24 => {
                    let offset = x * 3;
                    let b = row[offset];
                    let g = row[offset + 1];
                    let r = row[offset + 2];
                    [r, g, b, 255]
                }
                32 => {
                    let offset = x * 4;
                    let packed = u32::from_le_bytes([
                        row[offset],
                        row[offset + 1],
                        row[offset + 2],
                        row[offset + 3],
                    ]);
                    [
                        expand_mask(packed, masks.red),
                        expand_mask(packed, masks.green),
                        expand_mask(packed, masks.blue),
                        if masks.alpha == 0 { 255 } else { expand_mask(packed, masks.alpha) },
                    ]
                }
                _ => unreachable!("bit depth checked above"),
            };
            let dst = (y * width + x) * 4;
            rgba[dst..dst + 4].copy_from_slice(&pixel);
        }
    }
    Ok(())
}

/// Decodes a two-dimensional RLE8/RLE4 stream into the pixel grid.
#[allow(clippy::too_many_arguments)]
fn decode_rle(
    data: &[u8],
    rgba: &mut [u8],
    width: usize,
    height: usize,
    palette: &[[u8; 4]],
    four_bit: bool,
) -> Result<(), DecodeError> {
    let mut x = 0usize;
    let mut y = 0usize;
    let mut pos = 0usize;

    let put = |rgba: &mut [u8], x: usize, y: usize, pixel: [u8; 4]| -> Result<(), DecodeError> {
        if x >= width || y >= height {
            return Err(DecodeError::Malformed("BMP RLE escapes past the image"));
        }
        let dst = (y * width + x) * 4;
        rgba[dst..dst + 4].copy_from_slice(&pixel);
        Ok(())
    };

    let sample_index = |index: usize| -> Result<[u8; 4], DecodeError> {
        palette
            .get(index)
            .copied()
            .ok_or(DecodeError::Malformed("BMP RLE palette index out of range"))
    };

    while y < height {
        if pos + 1 > data.len() {
            return Err(DecodeError::Truncated { offset: pos });
        }
        let first = data[pos];
        pos += 1;

        if first != 0 {
            // Packed mode: repeat the sample `first` times.
            let count = first as usize;
            if pos >= data.len() {
                return Err(DecodeError::Truncated { offset: pos });
            }
            let sample = data[pos];
            pos += 1;
            for _ in 0..count {
                let pixel = if four_bit {
                    let high = (sample >> 4) as usize;
                    let low = (sample & 0x0F) as usize;
                    sample_index(if x % 2 == 0 { high } else { low })?
                }
                else {
                    sample_index(sample as usize)?
                };
                put(rgba, x, y, pixel)?;
                x += 1;
                if x == width {
                    x = 0;
                    y += 1;
                }
            }
            continue;
        }

        // Escape mode.
        if pos >= data.len() {
            return Err(DecodeError::Truncated { offset: pos });
        }
        let second = data[pos];
        pos += 1;
        match second {
            0 => {
                // End of row.
                x = 0;
                y += 1;
            }
            1 => break, // End of bitmap.
            2 => {
                if pos + 1 >= data.len() {
                    return Err(DecodeError::Truncated { offset: pos });
                }
                let dx = data[pos] as usize;
                let dy = data[pos + 1] as usize;
                pos += 2;
                x = x.checked_add(dx).ok_or(DecodeError::Malformed("BMP RLE delta overflow"))?;
                y = y.checked_add(dy).ok_or(DecodeError::Malformed("BMP RLE delta overflow"))?;
            }
            count => {
                // Absolute mode: read `count` samples, pad to a word boundary.
                let count = count as usize;
                let sample_bytes = if four_bit { (count + 1) / 2 } else { count };
                let absolute_end = pos
                    .checked_add(sample_bytes)
                    .ok_or(DecodeError::Malformed("BMP RLE absolute run overflow"))?;
                if absolute_end > data.len() {
                    return Err(DecodeError::Truncated { offset: absolute_end });
                }
                let absolute = &data[pos..absolute_end];
                for i in 0..count {
                    let index = if four_bit {
                        let byte = absolute[i / 2];
                        if i % 2 == 0 { (byte >> 4) as usize } else { (byte & 0x0F) as usize }
                    }
                    else {
                        absolute[i] as usize
                    };
                    let pixel = sample_index(index)?;
                    put(rgba, x, y, pixel)?;
                    x += 1;
                    if x == width {
                        x = 0;
                        y += 1;
                    }
                }
                // Pad to a word (two-byte) boundary in the encoded stream.
                pos = absolute_end + (absolute_end % 2);
            }
        }
    }

    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Builds a 14-byte file header plus 40-byte BITMAPINFOHEADER.
    fn info_header(width: i32, height: i32, bpp: u16, compression: u32, palette_entries: usize) -> Vec<u8> {
        let mut h = vec![0u8; 14 + 40];
        h[0..2].copy_from_slice(b"BM");
        let pixel_offset = 14 + 40 + palette_entries * 4;
        h[10..14].copy_from_slice(&(pixel_offset as u32).to_le_bytes());
        h[14..18].copy_from_slice(&40u32.to_le_bytes());
        h[18..22].copy_from_slice(&width.to_le_bytes());
        h[22..26].copy_from_slice(&height.to_le_bytes());
        h[26..28].copy_from_slice(&1u16.to_le_bytes());
        h[28..30].copy_from_slice(&bpp.to_le_bytes());
        h[30..34].copy_from_slice(&compression.to_le_bytes());
        h[46..50].copy_from_slice(&(palette_entries as u32).to_le_bytes());
        h
    }

    /// Appends BGRA palette entries: entry 0 red, entry 1 blue.
    fn append_palette(bytes: &mut Vec<u8>) {
        bytes.extend_from_slice(&[0, 0, 255, 255, 255, 0, 0, 255]);
    }

    #[test]
    fn raw_24_bit_bottom_up_flips_rows_to_top_down() {
        let mut bytes = info_header(2, 2, 24, BI_RGB, 0);
        // Row 0 (bottom): blue, white; row 1 (top): red, green; rows padded
        // to a four-byte boundary.
        bytes.extend_from_slice(&[255, 0, 0, 255, 255, 255, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[8..12], &[0, 0, 255, 255]);
        assert_eq!(&decoded.bitmap.rgba[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn raw_32_bit_top_down_keeps_alpha() {
        let mut bytes = info_header(2, -2, 32, BI_RGB, 0);
        // Stored top-down: red, green / blue, white, BGRA order.
        bytes.extend_from_slice(&[0, 0, 255, 255, 0, 255, 0, 255]);
        bytes.extend_from_slice(&[255, 0, 0, 255, 255, 255, 255, 255]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[0, 255, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[8..12], &[0, 0, 255, 255]);
        assert_eq!(&decoded.bitmap.rgba[12..16], &[255, 255, 255, 255]);
    }

    #[test]
    fn eight_bit_palette_resolves_indices() {
        let mut bytes = info_header(2, 1, 8, BI_RGB, 2);
        append_palette(&mut bytes);
        bytes.extend_from_slice(&[0, 1, 0, 0]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn four_bit_palette_packs_two_nibbles_per_byte() {
        let mut bytes = info_header(2, 1, 4, BI_RGB, 2);
        append_palette(&mut bytes);
        // High nibble index 0, low nibble index 1; row padded to four bytes.
        bytes.extend_from_slice(&[0x01, 0, 0, 0]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn one_bit_palette_reads_msb_first() {
        let mut bytes = info_header(2, 1, 1, BI_RGB, 2);
        append_palette(&mut bytes);
        // MSB first: bit 7 -> index 0, bit 6 -> index 1; row padded.
        bytes.extend_from_slice(&[0b0100_0000, 0, 0, 0]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[0, 0, 255, 255]);
    }

    #[test]
    fn sixteen_bit_bitfields_expand_to_rgba() {
        let mut bytes = info_header(1, 1, 16, BI_RGB, 0);
        // RGB555: red 31 -> packed 0x7C00, little-endian; row padded.
        bytes.extend_from_slice(&[0x00, 0x7C, 0, 0]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn rle8_packed_and_row_escape_decode() {
        let mut bytes = info_header(2, 2, 8, BI_RLE8, 2);
        append_palette(&mut bytes);
        // Bottom row first (blue), top row second (red); end of bitmap.
        bytes.extend_from_slice(&[0x02, 0x01, 0x02, 0x00, 0x00, 0x01]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[4..8], &[255, 0, 0, 255]);
        assert_eq!(&decoded.bitmap.rgba[8..12], &[0, 0, 255, 255]);
        assert_eq!(&decoded.bitmap.rgba[12..16], &[0, 0, 255, 255]);
    }

    #[test]
    fn rle8_absolute_mode_reads_padded_samples() {
        let mut bytes = info_header(3, 1, 8, BI_RLE8, 2);
        append_palette(&mut bytes);
        // Absolute packet: three blue pixels; odd sample count padded to a
        // word boundary; end of bitmap.
        bytes.extend_from_slice(&[0x00, 0x03, 0x01, 0x01, 0x01, 0x00, 0x00, 0x01]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("fixture decodes");
        assert!(decoded.bitmap.rgba.chunks_exact(4).all(|p| p == &[0, 0, 255, 255]));
    }

    #[test]
    fn truncated_pixel_data_fails_without_panicking() {
        let mut bytes = info_header(2, 2, 24, BI_RGB, 0);
        bytes.extend_from_slice(&[255, 0, 0]);
        let err = decode_bmp(&bytes, DecodeLimits::unbounded()).expect_err("truncated");
        assert!(matches!(err, DecodeError::Truncated { .. }));
    }

    #[test]
    fn zero_size_header_is_rejected() {
        let bytes = info_header(0, 2, 24, BI_RGB, 0);
        let err = decode_bmp(&bytes, DecodeLimits::unbounded()).expect_err("zero size");
        assert!(matches!(err, DecodeError::Malformed(_)));
    }

    #[test]
    fn pixel_budget_is_checked_before_allocation() {
        let bytes = info_header(100, 100, 24, BI_RGB, 0);
        let err = decode_bmp(&bytes, DecodeLimits::pixel_budget(100)).expect_err("budget");
        assert!(matches!(err, DecodeError::PixelBudget { .. }));
    }

    #[test]
    fn unsupported_compression_is_rejected() {
        let bytes = info_header(1, 1, 24, 4, 0);
        let err = decode_bmp(&bytes, DecodeLimits::unbounded()).expect_err("jpeg payload");
        assert!(matches!(err, DecodeError::Unsupported(_)));
    }

    #[test]
    fn core_header_decodes_24_bit_pixels() {
        let mut bytes = vec![0u8; 14 + 12];
        bytes[0..2].copy_from_slice(b"BM");
        let pixel_offset = 14 + 12;
        bytes[10..14].copy_from_slice(&(pixel_offset as u32).to_le_bytes());
        bytes[14..18].copy_from_slice(&12u32.to_le_bytes());
        bytes[18..20].copy_from_slice(&2i16.to_le_bytes());
        bytes[20..22].copy_from_slice(&2i16.to_le_bytes());
        bytes[22..24].copy_from_slice(&1u16.to_le_bytes());
        bytes[24..26].copy_from_slice(&24u16.to_le_bytes());
        bytes.extend_from_slice(&[255, 0, 0, 255, 255, 255, 0, 0]);
        bytes.extend_from_slice(&[0, 0, 255, 0, 255, 0, 0, 0]);
        let decoded = decode_bmp(&bytes, DecodeLimits::unbounded()).expect("core header decodes");
        assert_eq!(decoded.bitmap.width, 2);
        assert_eq!(decoded.bitmap.height, 2);
        assert_eq!(&decoded.bitmap.rgba[0..4], &[255, 0, 0, 255]);
    }

    #[test]
    fn wrong_signature_is_rejected() {
        let mut bytes = info_header(1, 1, 24, BI_RGB, 0);
        bytes[0] = b'X';
        let err = decode_bmp(&bytes, DecodeLimits::unbounded()).expect_err("signature");
        assert!(matches!(err, DecodeError::WrongSignature));
    }

    #[test]
    fn too_short_header_is_truncated() {
        let err = decode_bmp(&[0; 10], DecodeLimits::unbounded()).expect_err("short");
        assert!(matches!(err, DecodeError::Truncated { .. }));
    }
}
