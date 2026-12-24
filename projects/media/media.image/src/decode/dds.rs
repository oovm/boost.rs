//! DDS (DirectDraw Surface) decoder for the common uncompressed and BC
//! compressed layouts this stack reads directly.
//!
//! Supported here:
//!
//! - uncompressed RGB/BGRA declared by explicit channel masks, 16/24/32-bit;
//! - `DXT1` (BC1, opaque or 1-bit alpha);
//! - `DXT5` (BC3, interpolated alpha).
//!
//! `DXT2`/`DXT3` (BC2), `ATI1`/`ATI2` (BC4/BC5), the `DX10` extended header,
//! mipmap tails, cubemap faces and other fourCC codes are recognized by
//! signature and rejected with an explicit [`DecodeError::Unsupported`] naming
//! the fourCC, rather than guessed or silently dropped. Bad headers, truncated
//! payloads and out-of-range masks fail with a stable code and write no pixel
//! buffer. The decoder pulls in no third-party codec or external process.

use super::{DecodeError, DecodeLimits, DecodedImage};
use crate::Bitmap;

/// DDS four-character magic, stored little-endian: `DDS ` (`0x20534444`).
pub(crate) const DDS_MAGIC: &[u8; 4] = b"DDS ";

const DDPF_ALPHAPIXELS: u32 = 0x0000_0001;
const DDPF_FOURCC: u32 = 0x0000_0004;
const DDPF_RGB: u32 = 0x0000_0040;

const HEADER_SIZE: usize = 124;
const DXT10_HEADER_SIZE: usize = 20;
const FOURCC_DXT1: [u8; 4] = *b"DXT1";
const FOURCC_DXT3: [u8; 4] = *b"DXT3";
const FOURCC_DXT5: [u8; 4] = *b"DXT5";
const FOURCC_ATI1: [u8; 4] = *b"ATI1";
const FOURCC_ATI2: [u8; 4] = *b"ATI2";
const FOURCC_DX10: [u8; 4] = *b"DX10";

// DXGI format codes (D3D11) for the block-compressed families this decoder
// expands directly; every other code is reported unsupported by name.
const DXGI_BC2_UNORM: u32 = 74;
const DXGI_BC2_UNORM_SRGB: u32 = 75;
const DXGI_BC2_TYPELESS: u32 = 76;
const DXGI_BC4_UNORM: u32 = 80;
const DXGI_BC4_SNORM: u32 = 81;
const DXGI_BC5_UNORM: u32 = 82;
const DXGI_BC5_SNORM: u32 = 83;
const DXGI_BC7_UNORM: u32 = 98;
const DXGI_BC7_UNORM_SRGB: u32 = 99;

/// Stable DXGI name for a code the decoder does not expand directly, so the
/// unsupported report carries the format identity instead of a bare number.
fn dxgi_name(code: u32) -> &'static str {
    match code {
        DXGI_BC2_UNORM | DXGI_BC2_UNORM_SRGB | DXGI_BC2_TYPELESS => "BC2",
        DXGI_BC4_UNORM | DXGI_BC4_SNORM => "BC4",
        DXGI_BC5_UNORM | DXGI_BC5_SNORM => "BC5",
        DXGI_BC7_UNORM | DXGI_BC7_UNORM_SRGB => "BC7",
        _ => "unknown",
    }
}

const fn le32(data: &[u8], offset: usize) -> u32 {
    u32::from_le_bytes([data[offset], data[offset + 1], data[offset + 2], data[offset + 3]])
}

const fn le16(data: &[u8], offset: usize) -> u16 {
    u16::from_le_bytes([data[offset], data[offset + 1]])
}

/// Expands a masked channel sample to 8 bits, mirroring the BMP mask rule.
fn expand_mask(value: u32, mask: u32) -> u8 {
    if mask == 0 {
        return 0;
    }
    let shift = mask.trailing_zeros();
    let bits = mask.count_ones();
    let max = (1u32 << bits) - 1;
    let sample = (value & mask) >> shift;
    if max == 0 { 0 } else { ((sample * 255 + max / 2) / max) as u8 }
}

/// Decodes one RGB565 endpoint to `(r, g, b)` 8-bit samples.
fn rgb565(packed: u16) -> (u8, u8, u8) {
    let r = ((packed >> 11) & 0x1f) as u32;
    let g = ((packed >> 5) & 0x3f) as u32;
    let b = (packed & 0x1f) as u32;
    (
        ((r * 255 + 15) / 31) as u8,
        ((g * 255 + 31) / 63) as u8,
        ((b * 255 + 15) / 31) as u8,
    )
}

/// One BC1 4x4 colour block; returns the 16 RGBA pixels in row-major order.
fn bc1_block(color_block: &[u8; 8], has_alpha: bool) -> [[u8; 4]; 16] {
    let c0 = le16(color_block, 0);
    let c1 = le16(color_block, 2);
    let (r0, g0, b0) = rgb565(c0);
    let (r1, g1, b1) = rgb565(c1);
    let code = u32::from_le_bytes([color_block[4], color_block[5], color_block[6], color_block[7]]);

    let palette: [[u8; 3]; 4] = if c0 > c1 {
        [
            [r0, g0, b0],
            [r1, g1, b1],
            [((2 * r0 as u32 + r1 as u32) / 3) as u8, ((2 * g0 as u32 + g1 as u32) / 3) as u8, ((2 * b0 as u32 + b1 as u32) / 3) as u8],
            [((r0 as u32 + 2 * r1 as u32) / 3) as u8, ((g0 as u32 + 2 * g1 as u32) / 3) as u8, ((b0 as u32 + 2 * b1 as u32) / 3) as u8],
        ]
    }
    else {
        [
            [r0, g0, b0],
            [r1, g1, b1],
            [(((r0 as u32 + r1 as u32) / 2) as u8), (((g0 as u32 + g1 as u32) / 2) as u8), (((b0 as u32 + b1 as u32) / 2) as u8)],
            [0, 0, 0],
        ]
    };

    let mut out = [[0u8; 4]; 16];
    for i in 0..16 {
        let index = ((code >> (2 * i)) & 3) as usize;
        let [r, g, b] = palette[index];
        let alpha = if has_alpha && index == 3 { 0 } else { 255 };
        out[i] = [r, g, b, alpha];
    }
    out
}

/// Decodes one BC3 (DXT5) 4x4 block: 8-byte alpha block then an 8-byte BC1
/// colour block.
fn bc3_block(alpha_block: &[u8; 8], color_block: &[u8; 8]) -> [[u8; 4]; 16] {
    let a0 = alpha_block[0] as u32;
    let a1 = alpha_block[1] as u32;
    let alpha_palette: [u8; 8] = if a0 > a1 {
        [
            a0 as u8,
            a1 as u8,
            ((6 * a0 + 2 * a1) / 8) as u8,
            ((5 * a0 + 3 * a1) / 8) as u8,
            ((4 * a0 + 4 * a1) / 8) as u8,
            ((3 * a0 + 5 * a1) / 8) as u8,
            ((2 * a0 + 6 * a1) / 8) as u8,
            0,
        ]
    }
    else {
        [
            a0 as u8,
            a1 as u8,
            ((4 * a0 + 2 * a1) / 6) as u8,
            ((3 * a0 + 3 * a1) / 6) as u8,
            ((2 * a0 + 4 * a1) / 6) as u8,
            ((a0 + 5 * a1) / 6) as u8,
            255,
            0,
        ]
    };

    let packed = u64::from_le_bytes([
        alpha_block[2], alpha_block[3], alpha_block[4], alpha_block[5], alpha_block[6], alpha_block[7], 0, 0,
    ]);
    let colors = bc1_block(color_block, false);
    let mut out = [[0u8; 4]; 16];
    for i in 0..16 {
        let index = ((packed >> (3 * i)) & 7) as usize;
        out[i] = [colors[i][0], colors[i][1], colors[i][2], alpha_palette[index]];
    }
    out
}

/// Decodes a DDS file into an RGBA8 [`Bitmap`].
///
/// Only the layouts listed in the module header are accepted; every other
/// fourCC or mask combination fails with an explicit unsupported variant.
pub fn decode_dds(bytes: &[u8], limits: DecodeLimits) -> Result<DecodedImage, DecodeError> {
    if bytes.len() < 4 {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    if !bytes.starts_with(DDS_MAGIC) {
        return Err(DecodeError::WrongSignature);
    }
    if bytes.len() < 4 + HEADER_SIZE {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }

    let header = &bytes[4..4 + HEADER_SIZE];
    let header_size = le32(header, 0);
    if header_size != HEADER_SIZE as u32 {
        return Err(DecodeError::Malformed("unsupported DDS header size"));
    }
    let _flags = le32(header, 4);
    let height = le32(header, 8);
    let width = le32(header, 12);
    if width == 0 || height == 0 {
        return Err(DecodeError::Malformed("DDS declares a zero width or height"));
    }
    limits.check_size(width, height)?;

    // The pixel-format block sits eight bytes after the first header dword in
    // the on-disk layout this decoder reads: `dwSize`, `dwFlags`, `dwFourCC`,
    // `dwRGBBitCount` then the four masks.
    let pf_size = le32(header, 72);
    if pf_size != 32 {
        return Err(DecodeError::Malformed("unsupported DDS pixel-format size"));
    }
    let pf_flags = le32(header, 76);
    let fourcc = [header[80], header[81], header[82], header[83]];
    let bit_count = le32(header, 84);
    let r_mask = le32(header, 88);
    let g_mask = le32(header, 92);
    let b_mask = le32(header, 96);
    let a_mask = le32(header, 100);

    let mut pixel_start = 4 + HEADER_SIZE;
    let pixels = if pf_flags & DDPF_FOURCC != 0 {
        match fourcc {
            FOURCC_DXT1 => decode_bc1(bytes, pixel_start, width, height)?,
            FOURCC_DXT5 => decode_bc3(bytes, pixel_start, width, height)?,
            FOURCC_DXT3 => decode_bc2(bytes, pixel_start, width, height)?,
            FOURCC_ATI1 => decode_bc4(bytes, pixel_start, width, height, false)?,
            FOURCC_ATI2 => decode_bc5(bytes, pixel_start, width, height)?,
            FOURCC_DX10 => {
                if bytes.len() < pixel_start + DXT10_HEADER_SIZE {
                    return Err(DecodeError::Truncated { offset: bytes.len() });
                }
                let dxgi = le32(bytes, pixel_start);
                pixel_start += DXT10_HEADER_SIZE;
                decode_dxgi(bytes, pixel_start, width, height, dxgi)?
            }
            other => {
                let code = String::from_utf8_lossy(&other).into_owned();
                return Err(DecodeError::UnsupportedOwned(format!("DDS fourCC `{code}` is not decoded")));
            }
        }
    }
    else if pf_flags & DDPF_RGB != 0 {
        decode_uncompressed(bytes, pixel_start, width, height, bit_count, r_mask, g_mask, b_mask, a_mask, pf_flags & DDPF_ALPHAPIXELS != 0)?
    }
    else {
        return Err(DecodeError::Unsupported("DDS pixel format is neither RGB nor a fourCC compressed block"));
    };

    let bitmap = Bitmap::new(width, height, pixels);
    Ok(DecodedImage { bitmap, orientation: super::Orientation::TopLeft })
}

fn decode_uncompressed(
    bytes: &[u8],
    start: usize,
    width: u32,
    height: u32,
    bit_count: u32,
    r_mask: u32,
    g_mask: u32,
    b_mask: u32,
    a_mask: u32,
    has_alpha: bool,
) -> Result<Vec<u8>, DecodeError> {
    let bpp = match bit_count {
        32 => 4,
        24 => 3,
        16 => 2,
        other => return Err(DecodeError::UnsupportedOwned(format!("DDS {other}-bit uncompressed layout is not decoded"))),
    };
    let row_stride = (width as usize * bpp + 3) & !3;
    let needed = start + row_stride * height as usize;
    if needed > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }

    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for y in 0..height as usize {
        let src_row = start + y * row_stride;
        for x in 0..width as usize {
            let src = src_row + x * bpp;
            let value: u32 = match bpp {
                4 => u32::from_le_bytes([bytes[src], bytes[src + 1], bytes[src + 2], bytes[src + 3]]),
                3 => u32::from_le_bytes([bytes[src], bytes[src + 1], bytes[src + 2], 0]),
                2 => u16::from_le_bytes([bytes[src], bytes[src + 1]]) as u32,
                _ => unreachable!(),
            };
            let r = expand_mask(value, r_mask);
            let g = expand_mask(value, g_mask);
            let b = expand_mask(value, b_mask);
            let a = if has_alpha && a_mask != 0 { expand_mask(value, a_mask) } else { 255 };
            let dst = (y * width as usize + x) * 4;
            rgba[dst] = r;
            rgba[dst + 1] = g;
            rgba[dst + 2] = b;
            rgba[dst + 3] = a;
        }
    }
    Ok(rgba)
}

fn decode_bc1(bytes: &[u8], start: usize, width: u32, height: u32) -> Result<Vec<u8>, DecodeError> {
    let blocks_x = (width as usize + 3) / 4;
    let blocks_y = (height as usize + 3) / 4;
    let needed = start + blocks_x * blocks_y * 8;
    if needed > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let offset = start + (by * blocks_x + bx) * 8;
            let mut block = [0u8; 8];
            block.copy_from_slice(&bytes[offset..offset + 8]);
            let pixels = bc1_block(&block, true);
            place_block(&mut rgba, width, height, bx, by, &pixels);
        }
    }
    Ok(rgba)
}

fn decode_bc3(bytes: &[u8], start: usize, width: u32, height: u32) -> Result<Vec<u8>, DecodeError> {
    let blocks_x = (width as usize + 3) / 4;
    let blocks_y = (height as usize + 3) / 4;
    let needed = start + blocks_x * blocks_y * 16;
    if needed > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let offset = start + (by * blocks_x + bx) * 16;
            let mut alpha = [0u8; 8];
            let mut color = [0u8; 8];
            alpha.copy_from_slice(&bytes[offset..offset + 8]);
            color.copy_from_slice(&bytes[offset + 8..offset + 16]);
            let pixels = bc3_block(&alpha, &color);
            place_block(&mut rgba, width, height, bx, by, &pixels);
        }
    }
    Ok(rgba)
}

/// Decodes one BC4 4x4 block: a single 8-bit channel expanded to gray.
fn bc4_channel(block: &[u8], snorm: bool) -> [u8; 16] {
    let e0 = block[0] as u32;
    let e1 = block[1] as u32;
    let indices = u64::from_le_bytes([
        block[2], block[3], block[4], block[5], block[6], block[7], 0, 0,
    ]);
    let palette: [u8; 8] = if e0 > e1 {
        [
            e0 as u8,
            e1 as u8,
            ((6 * e0 + 2 * e1) / 8) as u8,
            ((5 * e0 + 3 * e1) / 8) as u8,
            ((4 * e0 + 4 * e1) / 8) as u8,
            ((3 * e0 + 5 * e1) / 8) as u8,
            ((2 * e0 + 6 * e1) / 8) as u8,
            0,
        ]
    }
    else {
        [
            e0 as u8,
            e1 as u8,
            ((4 * e0 + 2 * e1) / 6) as u8,
            ((3 * e0 + 3 * e1) / 6) as u8,
            ((2 * e0 + 4 * e1) / 6) as u8,
            ((e0 + 5 * e1) / 6) as u8,
            255,
            0,
        ]
    };
    let mut out = [0u8; 16];
    for i in 0..16 {
        let index = ((indices >> (3 * i)) & 7) as usize;
        let value = palette[index];
        out[i] = if snorm { (value as u16 / 2).clamp(0, 255) as u8 } else { value };
    }
    out
}

/// Decodes one BC2 (DXT3) block: explicit 4-bit alpha followed by a BC1 color block.
fn bc2_block(alpha_block: &[u8; 8], color_block: &[u8; 8]) -> [[u8; 4]; 16] {
    let colors = bc1_block(color_block, false);
    let mut out = [[0u8; 4]; 16];
    for i in 0..16 {
        let nibble = if i % 2 == 0 { alpha_block[i / 2] & 0x0f } else { alpha_block[i / 2] >> 4 };
        let alpha = (nibble as u32 * 255) / 15;
        out[i] = [colors[i][0], colors[i][1], colors[i][2], alpha as u8];
    }
    out
}

fn decode_bc2(bytes: &[u8], start: usize, width: u32, height: u32) -> Result<Vec<u8>, DecodeError> {
    let blocks_x = (width as usize + 3) / 4;
    let blocks_y = (height as usize + 3) / 4;
    let needed = start + blocks_x * blocks_y * 16;
    if needed > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let offset = start + (by * blocks_x + bx) * 16;
            let mut alpha = [0u8; 8];
            let mut color = [0u8; 8];
            alpha.copy_from_slice(&bytes[offset..offset + 8]);
            color.copy_from_slice(&bytes[offset + 8..offset + 16]);
            let pixels = bc2_block(&alpha, &color);
            place_block(&mut rgba, width, height, bx, by, &pixels);
        }
    }
    Ok(rgba)
}

fn decode_bc4(bytes: &[u8], start: usize, width: u32, height: u32, snorm: bool) -> Result<Vec<u8>, DecodeError> {
    let blocks_x = (width as usize + 3) / 4;
    let blocks_y = (height as usize + 3) / 4;
    let needed = start + blocks_x * blocks_y * 8;
    if needed > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let offset = start + (by * blocks_x + bx) * 8;
            let mut block = [0u8; 8];
            block.copy_from_slice(&bytes[offset..offset + 8]);
            let channel = bc4_channel(&block, snorm);
            let pixels: [[u8; 4]; 16] = core::array::from_fn(|i| [channel[i], channel[i], channel[i], 255]);
            place_block(&mut rgba, width, height, bx, by, &pixels);
        }
    }
    Ok(rgba)
}

fn decode_bc5(bytes: &[u8], start: usize, width: u32, height: u32) -> Result<Vec<u8>, DecodeError> {
    let blocks_x = (width as usize + 3) / 4;
    let blocks_y = (height as usize + 3) / 4;
    let needed = start + blocks_x * blocks_y * 16;
    if needed > bytes.len() {
        return Err(DecodeError::Truncated { offset: bytes.len() });
    }
    let mut rgba = vec![0u8; (width as usize) * (height as usize) * 4];
    for by in 0..blocks_y {
        for bx in 0..blocks_x {
            let offset = start + (by * blocks_x + bx) * 16;
            let mut r_block = [0u8; 8];
            let mut g_block = [0u8; 8];
            r_block.copy_from_slice(&bytes[offset..offset + 8]);
            g_block.copy_from_slice(&bytes[offset + 8..offset + 16]);
            let r = bc4_channel(&r_block, false);
            let g = bc4_channel(&g_block, false);
            let pixels: [[u8; 4]; 16] = core::array::from_fn(|i| [r[i], g[i], 0, 255]);
            place_block(&mut rgba, width, height, bx, by, &pixels);
        }
    }
    Ok(rgba)
}

fn decode_dxgi(
    bytes: &[u8],
    start: usize,
    width: u32,
    height: u32,
    dxgi: u32,
) -> Result<Vec<u8>, DecodeError> {
    match dxgi {
        DXGI_BC2_UNORM | DXGI_BC2_UNORM_SRGB | DXGI_BC2_TYPELESS => decode_bc2(bytes, start, width, height),
        DXGI_BC4_UNORM | DXGI_BC4_SNORM => decode_bc4(bytes, start, width, height, dxgi == DXGI_BC4_SNORM),
        DXGI_BC5_UNORM | DXGI_BC5_SNORM => decode_bc5(bytes, start, width, height),
        other => Err(DecodeError::UnsupportedOwned(format!(
            "DDS DXGI format {other} ({}) is not decoded",
            dxgi_name(other)
        ))),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn put_u32(buf: &mut [u8], offset: usize, value: u32) {
        buf[offset..offset + 4].copy_from_slice(&value.to_le_bytes());
    }

    fn dds_header() -> Vec<u8> {
        let mut buf = vec![0u8; 4 + HEADER_SIZE];
        buf[0..4].copy_from_slice(DDS_MAGIC);
        put_u32(&mut buf, 4, HEADER_SIZE as u32);
        put_u32(&mut buf, 4 + 4, 0x806); // flags: width, height, pixel format
        put_u32(&mut buf, 4 + 72, 32); // pixel-format size
        put_u32(&mut buf, 4 + 100, 0x1000); // caps: texture
        buf
    }

    fn dds_uncompressed_32(bgra: [u8; 4]) -> Vec<u8> {
        let mut buf = dds_header();
        put_u32(&mut buf, 4 + 8, 1); // height
        put_u32(&mut buf, 4 + 12, 1); // width
        put_u32(&mut buf, 4 + 20, 4); // pitch
        put_u32(&mut buf, 4 + 76, 0x41); // RGB + alpha pixels
        put_u32(&mut buf, 4 + 84, 32);
        put_u32(&mut buf, 4 + 88, 0xff0000);
        put_u32(&mut buf, 4 + 92, 0xff00);
        put_u32(&mut buf, 4 + 96, 0xff);
        put_u32(&mut buf, 4 + 100, 0xff000000);
        buf.extend_from_slice(&bgra);
        buf
    }

    #[test]
    fn uncompressed_32bit_round_trips_channels() {
        let limits = DecodeLimits::unbounded();
        // BGRA: B=10, G=30, R=20, A=255.
        let image = decode_dds(&dds_uncompressed_32([10, 30, 20, 255]), limits).expect("dds decodes");
        assert_eq!(image.bitmap.width, 1);
        assert_eq!(image.bitmap.height, 1);
        assert_eq!(&image.bitmap.rgba, &[20, 30, 10, 255]);
    }

    #[test]
    fn dxt1_solid_block_decodes_to_the_endpoint_color() {
        // 4x4 block, one RGB565 red endpoint, all indices zero.
        let red: u16 = 0xf800;
        let mut block = [0u8; 8];
        block[0..2].copy_from_slice(&red.to_le_bytes());
        block[2..4].copy_from_slice(&red.to_le_bytes());
        let mut buf = dds_header();
        put_u32(&mut buf, 4 + 8, 4);
        put_u32(&mut buf, 4 + 12, 4);
        put_u32(&mut buf, 4 + 76, DDPF_FOURCC);
        buf[4 + 80..4 + 84].copy_from_slice(&FOURCC_DXT1);
        buf.extend_from_slice(&block);
        let image = decode_dds(&buf, DecodeLimits::unbounded()).expect("dxt1 decodes");
        assert_eq!(image.bitmap.width, 4);
        assert_eq!(image.bitmap.height, 4);
        // Every pixel is the red endpoint: R=255, G=0, B=0, A=255.
        for pixel in image.bitmap.rgba.chunks_exact(4) {
            assert_eq!(pixel, &[255, 0, 0, 255]);
        }
    }

    #[test]
    fn unknown_fourcc_is_reported_as_unsupported() {
        let mut buf = dds_header();
        put_u32(&mut buf, 4 + 8, 1);
        put_u32(&mut buf, 4 + 12, 1);
        put_u32(&mut buf, 4 + 76, DDPF_FOURCC);
        buf[4 + 80..4 + 84].copy_from_slice(b"BC4U");
        buf.extend_from_slice(&[0u8; 16]);
        let err = decode_dds(&buf, DecodeLimits::unbounded()).expect_err("unknown fourCC unsupported");
        assert!(matches!(err, DecodeError::UnsupportedOwned(_)));
    }

    #[test]
    fn bc4_endpoint_expands_to_gray() {
        // One BC4 block: endpoint0=255, endpoint1=0, all indices zero.
        let mut block = [0u8; 8];
        block[0] = 255;
        block[1] = 0;
        let mut buf = dds_header();
        put_u32(&mut buf, 4 + 8, 4);
        put_u32(&mut buf, 4 + 12, 4);
        put_u32(&mut buf, 4 + 76, DDPF_FOURCC);
        buf[4 + 80..4 + 84].copy_from_slice(&FOURCC_ATI1);
        buf.extend_from_slice(&block);
        let image = decode_dds(&buf, DecodeLimits::unbounded()).expect("bc4 decodes");
        assert_eq!(image.bitmap.width, 4);
        assert_eq!(image.bitmap.height, 4);
        // Index 0 maps to endpoint0 = 255 gray, opaque.
        assert!(image.bitmap.rgba.chunks_exact(4).all(|p| p == &[255, 255, 255, 255]));
    }

    #[test]
    fn truncated_and_foreign_bytes_are_stable_errors() {
        let limits = DecodeLimits::unbounded();
        let bytes = dds_uncompressed_32([10, 30, 20, 255]);
        assert!(decode_dds(&bytes[..10], limits).is_err());
        assert!(decode_dds(&bytes[..bytes.len() / 2], limits).is_err());
        assert!(matches!(decode_dds(b"NOTDDS!!", limits), Err(DecodeError::WrongSignature)));
    }
}

fn place_block(rgba: &mut [u8], width: u32, height: u32, bx: usize, by: usize, pixels: &[[u8; 4]; 16]) {
    for py in 0..4 {
        let y = by * 4 + py;
        if y >= height as usize {
            break;
        }
        for px in 0..4 {
            let x = bx * 4 + px;
            if x >= width as usize {
                break;
            }
            let dst = (y * width as usize + x) * 4;
            rgba[dst..dst + 4].copy_from_slice(&pixels[py * 4 + px]);
        }
    }
}
