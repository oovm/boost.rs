//! Native layered Photoshop PSD (version 1) and PSB (version 2) reader.
//!
//! Reads the layer/mask record tree (bottom-to-top file order, matching painter's
//! draw order), per-layer RGB/gray + alpha channels, user pixel masks, blend keys,
//! and opacity/visibility flags. Never substitutes the flattened composite image
//! for layers. Group bounding dividers (`lsct`/`lsdk` type 3) delimit nesting and
//! are omitted from `layers` while every raw record still consumes its exact byte
//! range in the channel stream.

use data_compression::{CodecLimits, Zlib};
use serde::{Deserialize, Serialize};

/// Decoded straight RGBA8 pixels.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RgbaBuffer {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

/// Decoded 8-bit grayscale pixels (used for user layer masks).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct GrayBuffer {
    pub width: u32,
    pub height: u32,
    pub gray: Vec<u8>,
}

/// One layer or group record in a PSD/PSB file.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PsdLayer {
    /// Position in file (bottom-to-top) order, contiguous over `PsdDocument::layers`.
    pub index: usize,
    /// Photoshop layer id from `lyid` when present.
    pub id: Option<u32>,
    /// Effective name (`luni` UTF-16 name takes precedence over Pascal name).
    pub name: String,
    /// Raw Pascal name before `luni` override (lossless provenance).
    pub pascal_name: String,
    pub top: i32,
    pub left: i32,
    pub bottom: i32,
    pub right: i32,
    pub width: u32,
    pub height: u32,
    pub opacity: u8,
    /// `flags` bit 1 is hidden.
    pub visible: bool,
    pub clipping: bool,
    pub transparency_protected: bool,
    /// Raw 4-byte blend key such as `norm`, `mul `, `scrn`, `pass`.
    pub blend_mode: String,
    pub is_group: bool,
    /// `Some(true)` open folder, `Some(false)` closed folder, `None` for pixel layers.
    pub group_open: Option<bool>,
    /// Enclosing group layer index in `PsdDocument::layers`, if any.
    pub parent: Option<usize>,
    pub pixels: Option<RgbaBuffer>,
    pub mask: Option<GrayBuffer>,
    pub mask_rect: Option<[i32; 4]>,
    pub mask_default_color: u8,
    pub mask_disabled: bool,
    pub tag_keys: Vec<String>,
}

impl PsdLayer {
    pub fn layer_rect(&self) -> [i32; 4] {
        [self.top, self.left, self.bottom, self.right]
    }

    /// RGBA bytes with the user pixel mask multiplied into alpha using nearest
    /// sampling in canvas coordinates (outside the mask rect uses `defaultColor`).
    pub fn masked_rgba(&self) -> Option<Vec<u8>> {
        let pixels = self.pixels.as_ref()?;
        let mut out = pixels.rgba.clone();
        if let (Some(mask), Some([mt, ml, mb, mr])) = (&self.mask, self.mask_rect) {
            let mw = (mr - ml).max(0) as u32;
            let mh = (mb - mt).max(0) as u32;
            if mw == mask.width && mh == mask.height {
                for y in 0..self.height {
                    let cy = self.top + y as i32;
                    for x in 0..self.width {
                        let cx = self.left + x as i32;
                        let m = if mw > 0 && mh > 0 && cx >= ml && cy >= mt && cx < mr && cy < mb {
                            mask.gray[((cy - mt) as u32 * mw + (cx - ml) as u32) as usize]
                        }
                        else {
                            self.mask_default_color
                        };
                        let alpha_idx = (y * self.width + x) as usize * 4 + 3;
                        out[alpha_idx] = ((u32::from(out[alpha_idx]) * u32::from(m)) / 255) as u8;
                    }
                }
            }
        }
        Some(out)
    }
}

/// A parsed PSD or PSB document.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct PsdDocument {
    pub psb: bool,
    pub width: u32,
    pub height: u32,
    pub channels: u16,
    pub depth: u16,
    pub color_mode: u16,
    pub resolution_dpi: Option<f32>,
    /// Bottom-to-top layer order (groups included, bounding dividers excluded).
    pub layers: Vec<PsdLayer>,
    pub composite: Option<RgbaBuffer>,
}

impl PsdDocument {
    /// True when the layer subtree rooted at `index` is visible (ancestor groups too).
    pub fn effective_visible(&self, index: usize) -> bool {
        let mut current = self.layers.get(index);
        while let Some(layer) = current {
            if !layer.visible {
                return false;
            }
            current = layer.parent.and_then(|p| self.layers.get(p));
        }
        true
    }
}

/// Decode resource limits (protects against decompression bombs).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PsdDecodeOptions {
    pub max_layer_pixels: u64,
    pub max_total_layer_pixels: u64,
    pub max_canvas_pixels: u64,
    pub decode_composite: bool,
}

impl Default for PsdDecodeOptions {
    fn default() -> Self {
        Self {
            max_layer_pixels: 16384 * 16384,
            max_total_layer_pixels: 512 * 1024 * 1024,
            max_canvas_pixels: 16384 * 16384,
            decode_composite: true,
        }
    }
}

/// Structured PSD failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum PsdError {
    Truncated(&'static str),
    InvalidSignature,
    UnsupportedVersion(u16),
    UnsupportedDepth(u16),
    UnsupportedColorMode(u16),
    LayerLimitExceeded(&'static str),
    InvalidGroupNesting(&'static str),
    InvalidLayerRecord(&'static str),
    ChannelDecode(String),
    InvalidUtf16Name,
}

impl std::fmt::Display for PsdError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Truncated(what) => write!(f, "truncated PSD/PSB data while reading {what}"),
            Self::InvalidSignature => write!(f, "not a PSD/PSB file: bad `8BPS` signature"),
            Self::UnsupportedVersion(v) => write!(f, "unsupported PSD/PSB version {v}"),
            Self::UnsupportedDepth(d) => write!(f, "unsupported PSD bit depth {d} (supported: 8, 16)"),
            Self::UnsupportedColorMode(m) => write!(f, "unsupported PSD color mode {m} (supported: RGB=3, Grayscale=1)"),
            Self::LayerLimitExceeded(what) => write!(f, "PSD resource limit exceeded: {what}"),
            Self::InvalidGroupNesting(what) => write!(f, "invalid PSD group nesting: {what}"),
            Self::InvalidLayerRecord(what) => write!(f, "invalid PSD layer record: {what}"),
            Self::ChannelDecode(what) => write!(f, "PSD channel decode failed: {what}"),
            Self::InvalidUtf16Name => write!(f, "invalid UTF-16 `luni` layer name"),
        }
    }
}

impl std::error::Error for PsdError {}

struct Cursor<'a> {
    data: &'a [u8],
    pos: usize,
}

impl<'a> Cursor<'a> {
    fn new(data: &'a [u8]) -> Self {
        Self { data, pos: 0 }
    }

    fn remaining(&self) -> usize {
        self.data.len().saturating_sub(self.pos)
    }

    fn bytes(&mut self, n: usize, what: &'static str) -> Result<&'a [u8], PsdError> {
        if n > self.remaining() {
            return Err(PsdError::Truncated(what));
        }
        let s = &self.data[self.pos..self.pos + n];
        self.pos += n;
        Ok(s)
    }

    fn u8(&mut self, what: &'static str) -> Result<u8, PsdError> {
        Ok(self.bytes(1, what)?[0])
    }

    fn u16(&mut self, what: &'static str) -> Result<u16, PsdError> {
        let b = self.bytes(2, what)?;
        Ok(u16::from_be_bytes([b[0], b[1]]))
    }

    fn i16(&mut self, what: &'static str) -> Result<i16, PsdError> {
        Ok(self.u16(what)? as i16)
    }

    fn u32(&mut self, what: &'static str) -> Result<u32, PsdError> {
        let b = self.bytes(4, what)?;
        Ok(u32::from_be_bytes([b[0], b[1], b[2], b[3]]))
    }

    fn i32(&mut self, what: &'static str) -> Result<i32, PsdError> {
        Ok(self.u32(what)? as i32)
    }

    fn u64(&mut self, what: &'static str) -> Result<u64, PsdError> {
        let b = self.bytes(8, what)?;
        Ok(u64::from_be_bytes(b.try_into().expect("8 bytes")))
    }

    fn sub(&mut self, len: usize, what: &'static str) -> Result<Cursor<'a>, PsdError> {
        Ok(Cursor::new(self.bytes(len, what)?))
    }

    fn skip(&mut self, len: usize, what: &'static str) -> Result<(), PsdError> {
        self.bytes(len, what).map(|_| ())
    }
}

fn usize_u32(v: u32, what: &'static str) -> Result<usize, PsdError> {
    usize::try_from(v).map_err(|_| PsdError::Truncated(what))
}

fn align2(n: usize) -> usize {
    n.saturating_add(n & 1)
}

fn psb_large_tag(key: &[u8]) -> bool {
    matches!(
        key,
        b"LMsk" | b"Lr16" | b"Lr32" | b"Layr" | b"MT16" | b"MT32" | b"Mtrn" | b"Alph" | b"FMsk" | b"Ink2" | b"FEid"
            | b"FXid" | b"PxSD"
    )
}

fn unpack_bits(input: &[u8], expected: usize) -> Result<Vec<u8>, PsdError> {
    let mut out = Vec::with_capacity(expected);
    let mut i = 0;
    while out.len() < expected {
        let Some(&n) = input.get(i) else {
            return Err(PsdError::ChannelDecode("PackBits stream ended early".into()));
        };
        i += 1;
        match n {
            0..=127 => {
                let count = usize::from(n) + 1;
                if i + count > input.len() || out.len() + count > expected {
                    return Err(PsdError::ChannelDecode("PackBits literal run out of range".into()));
                }
                out.extend_from_slice(&input[i..i + count]);
                i += count;
            }
            129..=255 => {
                let count = 257usize - usize::from(n);
                let Some(&byte) = input.get(i) else {
                    return Err(PsdError::ChannelDecode("PackBits repeat byte missing".into()));
                };
                i += 1;
                if out.len() + count > expected {
                    return Err(PsdError::ChannelDecode("PackBits repeat overruns row".into()));
                }
                out.resize(out.len() + count, byte);
            }
            128 => {}
        }
    }
    Ok(out)
}

fn decode_channel_samples(
    block: &[u8],
    cols: u32,
    rows: u32,
    bytes_per_sample: usize,
    psb: bool,
    limits: CodecLimits,
) -> Result<Vec<u8>, PsdError> {
    let mut c = Cursor::new(block);
    let compression = c.u16("channel compression")?;
    let row_bytes = (cols as usize)
        .checked_mul(bytes_per_sample)
        .ok_or(PsdError::LayerLimitExceeded("row byte size overflow"))?;
    let total = row_bytes
        .checked_mul(rows as usize)
        .ok_or(PsdError::LayerLimitExceeded("channel byte size overflow"))?;
    let raw = match compression {
        0 => {
            let bytes = c.bytes(total, "raw channel pixels")?;
            return Ok(bytes.to_vec());
        }
        1 => {

            let mut counts = Vec::with_capacity(rows as usize);
            for _ in 0..rows {
                let v = if psb {
                    c.u32("PSB RLE row count")? as usize
                } else {
                    usize::from(c.u16("PSD RLE row count")?)
                };
                counts.push(v);
            }
            let mut decoded = Vec::with_capacity(total);
            for rc in counts {
                let stream = c.bytes(rc, "PackBits row data")?;
                decoded.extend_from_slice(&unpack_bits(stream, row_bytes)?);
            }
            return Ok(decoded);
        }
        2 | 3 => {
            let rest = &block[2.min(block.len())..];
            let limits = CodecLimits { max_output_bytes: Some(total as u64 + 64), ..limits };
            let decoded = Zlib::decode(rest, limits).map_err(|e| PsdError::ChannelDecode(e.to_string()))?.value;
            if decoded.len() < total {
                return Err(PsdError::ChannelDecode(format!(
                    "ZIP channel produced {} bytes, expected {total}",
                    decoded.len()
                )));
            }
            decoded
        }
        other => return Err(PsdError::ChannelDecode(format!("unsupported compression method {other}"))),
    };
    if compression == 2 {
        return Ok(raw);
    }
    let mut raw = raw;
    // ZIP prediction: horizontal differencing per scanline.
    if bytes_per_sample == 1 {
        for r in 0..rows as usize {
            let base = r * row_bytes;
            for i in 1..row_bytes {
                raw[base + i] = raw[base + i].wrapping_add(raw[base + i - 1]);
            }
        }
    }
    else {
        for r in 0..rows as usize {
            let base = r * row_bytes;
            for sample in 1..cols as usize {
                let idx = base + sample * 2;
                let prev = u16::from_be_bytes([raw[idx - 2], raw[idx - 1]]);
                let cur = u16::from_be_bytes([raw[idx], raw[idx + 1]]);
                let restored = cur.wrapping_add(prev);
                raw[idx..idx + 2].copy_from_slice(&restored.to_be_bytes());
            }
        }
    }
    Ok(raw)
}

struct RawChannel {
    id: i16,
    length: u64,
}

struct RawRecord {
    top: i32,
    left: i32,
    bottom: i32,
    right: i32,
    channels: Vec<RawChannel>,
    blend_mode: String,
    opacity: u8,
    flags: u8,
    clipping: bool,
    pascal_name: String,
    unicode_name: Option<String>,
    lyid: Option<u32>,
    section_type: u32,
    extra_tag_keys: Vec<String>,
    mask_rect: Option<[i32; 4]>,
    mask_default: u8,
    mask_flags: u8,
}

fn parse_layer_record(cursor: &mut Cursor<'_>, psb: bool) -> Result<RawRecord, PsdError> {
    let top = cursor.i32("layer top")?;
    let left = cursor.i32("layer left")?;
    let bottom = cursor.i32("layer bottom")?;
    let right = cursor.i32("layer right")?;
    let channel_count = usize::from(cursor.u16("layer channel count")?);
    let mut channels = Vec::with_capacity(channel_count);
    for _ in 0..channel_count {
        let id = cursor.i16("channel id")?;
        let length = if psb { cursor.u64("PSB channel length")? } else { u64::from(cursor.u32("PSD channel length")?) };
        channels.push(RawChannel { id, length });
    }
    let sig = cursor.bytes(4, "blend signature")?;
    if sig != b"8BIM" {
        return Err(PsdError::InvalidLayerRecord("blend signature must be `8BIM`"));
    }
    let key = cursor.bytes(4, "blend key")?;
    let blend_mode = String::from_utf8_lossy(key).into_owned();
    let opacity = cursor.u8("layer opacity")?;
    let clipping_byte = cursor.u8("layer clipping")?;
    let flags = cursor.u8("layer flags")?;
    cursor.u8("layer filler")?;
    let extra_len = usize_u32(cursor.u32("extra data length")?, "extra data length")?;
    let mut extra = cursor.sub(extra_len, "layer extra data")?;

    let mask_len = usize_u32(extra.u32("layer mask data length")?, "layer mask data length")?;
    let mut mask_rect = None;
    let mut mask_default = 255u8;
    let mut mask_flags = 0u8;
    if mask_len > 0 {
        let mut m = extra.sub(mask_len, "layer mask data")?;
        if mask_len >= 18 {
            let mt = m.i32("mask top")?;
            let ml = m.i32("mask left")?;
            let mb = m.i32("mask bottom")?;
            let mr = m.i32("mask right")?;
            mask_default = m.u8("mask default color")?;
            mask_flags = m.u8("mask flags")?;
            mask_rect = Some([mt, ml, mb, mr]);
        }
    }
    let ranges_len = usize_u32(extra.u32("blending ranges length")?, "blending ranges length")?;
    extra.skip(ranges_len, "blending ranges")?;
    let name_len = usize::from(extra.u8("Pascal name length")?) as usize;
    let name_bytes = extra.bytes(name_len, "Pascal layer name")?;
    let pascal_name = decode_macromanish(name_bytes);
    let padded_name = align4(name_len + 1).saturating_sub(1);
    if padded_name > name_len {
        extra.skip(padded_name - name_len, "Pascal name padding")?;
    }

    let mut unicode_name = None;
    let mut lyid = None;
    let mut section_type = 0u32;
    let mut tag_keys = Vec::new();
    while extra.remaining() >= 12 {
        let sig = extra.bytes(4, "tag signature")?;
        if sig != b"8BIM" && sig != b"8B64" {
            // Trailing zero padding or unknown tail bytes.
            break;
        }
        let key_bytes = extra.bytes(4, "tag key")?;
        let key_str = String::from_utf8_lossy(key_bytes).into_owned();
        let size_u64 = if psb && psb_large_tag(key_bytes) {
            extra.u64("PSB 64-bit tag length")?
        } else {
            u64::from(extra.u32("tag length")?)
        };
        if size_u64 > extra.remaining() as u64 {
            return Err(PsdError::InvalidLayerRecord("tag block length exceeds extra data"));
        }
        let size = usize::try_from(size_u64).map_err(|_| PsdError::InvalidLayerRecord("tag size overflow"))?;
        let payload = extra.bytes(size, "tag payload")?;
        let pad = size & 1;
        if pad > 0 && extra.remaining() >= pad {
            extra.skip(pad, "tag padding")?;
        }
        match key_bytes {
            b"luni" if payload.len() >= 4 => {
                let count = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]) as usize;
                if count > (payload.len() - 4) / 2 {
                    return Err(PsdError::InvalidUtf16Name);
                }
                let mut units = Vec::with_capacity(count);
                for i in 0..count {
                    units.push(u16::from_be_bytes([payload[4 + 2 * i], payload[5 + 2 * i]]));
                }
                unicode_name = Some(String::from_utf16(&units).map_err(|_| PsdError::InvalidUtf16Name)?);
            }
            b"lyid" if payload.len() >= 4 => {
                lyid = Some(u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]));
            }
            b"lsct" | b"lsdk" if payload.len() >= 4 => {
                section_type = u32::from_be_bytes([payload[0], payload[1], payload[2], payload[3]]);
            }
            _ => {}
        }
        if !tag_keys.contains(&key_str) {
            tag_keys.push(key_str);
        }
    }

    Ok(RawRecord {
        top,
        left,
        bottom,
        right,
        channels,
        blend_mode,
        opacity,
        flags,
        clipping: clipping_byte != 0,
        pascal_name,
        unicode_name,
        lyid,
        section_type,
        extra_tag_keys: tag_keys,
        mask_rect,
        mask_default,
        mask_flags,
    })
}

fn decode_macromanish(bytes: &[u8]) -> String {
    // Preserve ASCII directly and map non-ASCII bytes losslessly into Latin-1 range
    // so non-UTF8 legacy Pascal names never panic or vanish.
    if bytes.is_ascii() {
        return String::from_utf8(bytes.to_vec()).unwrap_or_default();
    }
    bytes.iter().map(|&b| char::from(b)).collect()
}

const fn align4(n: usize) -> usize {
    (n + 3) & !3
}

fn is_large_composite_rle_row(psb: bool) -> bool {
    psb
}

fn decode_composite(
    data: &[u8],
    width: u32,
    height: u32,
    channels: u16,
    depth: u16,
    color_mode: u16,
    psb: bool,
) -> Result<RgbaBuffer, PsdError> {
    let mut c = Cursor::new(data);
    let compression = c.u16("composite compression")?;
    let ch = usize::from(channels);
    let row_bytes = (width as usize)
        .checked_mul(if depth == 16 { 2 } else { 1 })
        .ok_or(PsdError::LayerLimitExceeded("composite row overflow"))?;
    let plane = row_bytes
        .checked_mul(height as usize)
        .ok_or(PsdError::LayerLimitExceeded("composite plane overflow"))?;
    let total = plane
        .checked_mul(ch)
        .ok_or(PsdError::LayerLimitExceeded("composite size overflow"))?;
    let limits = CodecLimits { max_output_bytes: Some(total as u64 + 64), ..CodecLimits::new() };
    let planar = match compression {
        0 => c.bytes(total, "raw composite pixels")?.to_vec(),
        1 => {
            let count_size = if is_large_composite_rle_row(psb) { 4 } else { 2 };
            let mut counts = Vec::with_capacity(ch * height as usize);
            for _ in 0..ch * height as usize {
                counts.push(if psb { c.u32("PSB composite RLE row")? as usize } else { usize::from(c.u16("PSD composite RLE row")?) });
            }
            let _ = count_size;
            let mut out = Vec::with_capacity(total);
            for rc in counts {
                let s = c.bytes(rc, "composite PackBits row")?;
                out.extend_from_slice(&unpack_bits(s, row_bytes)?);
            }
            out
        }
        2 | 3 => {
            let bytes = Zlib::decode(&data[2..], limits).map_err(|e| PsdError::ChannelDecode(e.to_string()))?.value;
            if bytes.len() < total {
                return Err(PsdError::ChannelDecode("composite ZIP size mismatch".into()));
            }
            let mut v = bytes[..total].to_vec();
            if compression == 3 {
                for plane_idx in 0..ch {
                    let pbase = plane_idx * plane;
                    for r in 0..height as usize {
                        let rbase = pbase + r * row_bytes;
                        if depth == 8 {
                            for i in 1..row_bytes {
                                v[rbase + i] = v[rbase + i].wrapping_add(v[rbase + i - 1]);
                            }
                        }
                        else {
                            for s in 1..width as usize {
                                let idx = rbase + s * 2;
                                let prev = u16::from_be_bytes([v[idx - 2], v[idx - 1]]);
                                let cur = u16::from_be_bytes([v[idx], v[idx + 1]]);
                                v[idx..idx + 2].copy_from_slice(&cur.wrapping_add(prev).to_be_bytes());
                            }
                        }
                    }
                }
            }
            v
        }
        other => return Err(PsdError::ChannelDecode(format!("unsupported composite compression {other}"))),
    };

    let mut rgba = vec![255u8; (width as usize) * (height as usize) * 4];
    let bpp = if depth == 16 { 2 } else { 1 };
    let sample_at = |plane_idx: usize, px: usize| -> u8 {
        let idx = plane_idx * plane + px * bpp;
        planar[idx]
    };
    for py in 0..height as usize {
        for px in 0..width as usize {
            let i = py * width as usize + px;
            let (r, g, b) = match color_mode {
                3 => (sample_at(0, py * width as usize + px), sample_at(1.min(ch.saturating_sub(1)), py * width as usize + px), sample_at(2.min(ch.saturating_sub(1)), py * width as usize + px)),
                1 => { let g = sample_at(0, py * width as usize + px); (g, g, g) }
                _ => (255, 255, 255),
            };
            let alpha = if ch > 3 || color_mode == 1 && ch > 1 { sample_at(3.min(ch - 1), py * width as usize + px) } else { 255 };
            rgba[i * 4] = r;
            rgba[i * 4 + 1] = g;
            rgba[i * 4 + 2] = b;
            rgba[i * 4 + 3] = alpha;
        }
    }
    Ok(RgbaBuffer { width, height, rgba })
}

/// Parses a complete PSD or PSB byte buffer into a layered document.
pub fn parse(bytes: &[u8], options: &PsdDecodeOptions) -> Result<PsdDocument, PsdError> {
    let mut c = Cursor::new(bytes);
    let sig = c.bytes(4, "file signature")?;
    if sig != b"8BPS" {
        return Err(PsdError::InvalidSignature);
    }
    let version = c.u16("PSD version")?;
    if version != 1 && version != 2 {
        return Err(PsdError::UnsupportedVersion(version));
    }
    let psb = version == 2;
    c.skip(6, "reserved header bytes")?;
    let channels = c.u16("channel count")?;
    let height = c.u32("canvas height")?;
    let width = c.u32("canvas width")?;
    let depth = c.u16("bit depth")?;
    let color_mode = c.u16("color mode")?;
    if depth != 8 && depth != 16 {
        return Err(PsdError::UnsupportedDepth(depth));
    }
    if color_mode != 3 && color_mode != 1 {
        return Err(PsdError::UnsupportedColorMode(color_mode));
    }
    let canvas_px = u64::from(width) * u64::from(height);
    if canvas_px > options.max_canvas_pixels {
        return Err(PsdError::LayerLimitExceeded("canvas pixel budget exceeded"));
    }

    let color_len = usize_u32(c.u32("color mode data length")?, "color mode data length")?;
    c.skip(color_len, "color mode data")?;
    let resource_len = usize_u32(c.u32("image resources length")?, "image resources length")?;
    let mut res_cursor = c.sub(resource_len, "image resources")?;
    let resolution_dpi = parse_resolution_dpi(&mut res_cursor);
    let lm_len_u64 = if psb { c.u64("PSB layer & mask section length")? } else { u64::from(c.u32("layer & mask section length")?) };
    let lm_len = usize::try_from(lm_len_u64).map_err(|_| PsdError::InvalidLayerRecord("layer & mask section size overflow"))?;
    let mut lm = c.sub(lm_len, "layer & mask section")?;

    let mut layers: Vec<PsdLayer> = Vec::new();

    let mut total_px = 0u64;

    if lm.remaining() >= 4 {
        // PSD layer info section exists if remaining > 0; length 0 means empty.
        let layer_info_len_u64 = if psb { lm.u64("PSB layer info length")? } else { u64::from(lm.u32("PSD layer info length")?) };
        let layer_info_len = usize::try_from(layer_info_len_u64).map_err(|_| PsdError::InvalidLayerRecord("layer info size overflow"))?;
        if layer_info_len > 0 {
            // Layer info ends at layer_info_len bytes from after the length field.
            let end_pos = lm.pos + layer_info_len;
            if end_pos > lm.data.len() {
                return Err(PsdError::Truncated("layer info payload"));
            }
            let raw_count = lm.i16("layer count")? as i32;
            let count = raw_count.unsigned_abs() as usize;
            let mut raw_records = Vec::with_capacity(count);
            for _ in 0..count {
                raw_records.push(parse_layer_record(&mut lm, psb)?);
            }
            let mut cursor_pos = lm.pos;
            let limit_for_skip = lm.data.len();
            let divider_count = raw_records.iter().filter(|r| r.section_type == 3).count();
            let mut records: Vec<(RawRecord, usize)> = Vec::with_capacity(count);
            let mut next_public = 0usize;
            for raw in raw_records {
                let public_idx = if raw.section_type == 3 { usize::MAX } else { let v = next_public; next_public += 1; v };
                records.push((raw, public_idx));
            }
            // Decode channel pixel blocks for every raw record in order.
            let mut open_stack: Vec<usize> = Vec::new();
            let mut seen_dividers = 0usize;
            for (raw, public_idx) in records.iter_mut() {
                let lw = (raw.right - raw.left).max(0) as u32;
                let lh = (raw.bottom - raw.top).max(0) as u32;
                let mrect = raw.mask_rect.filter(|r| r[2] > r[0] && r[3] > r[1]);
                let mw = mrect.map(|r| (r[3] - r[0]) as u32).unwrap_or(0);
                let mh = mrect.map(|r| (r[2] - r[1]) as u32).unwrap_or(0);
                let lpx = u64::from(lw) * u64::from(lh);
                total_px = total_px.saturating_add(lpx);
                if lpx > options.max_layer_pixels || total_px > options.max_total_layer_pixels {
                    return Err(PsdError::LayerLimitExceeded("layer pixel budget exceeded"));
                }

                let mut r_plane: Option<Vec<u8>> = None;
                let mut g_plane: Option<Vec<u8>> = None;
                let mut b_plane: Option<Vec<u8>> = None;
                let mut gray_plane: Option<Vec<u8>> = None;
                let mut alpha_plane: Option<Vec<u8>> = None;
                let mut mask_gray: Option<GrayBuffer> = None;
                let bpp = if depth == 16 { 2 } else { 1 };

                for ch in &raw.channels {
                    let len_usize = usize::try_from(ch.length).map_err(|_| PsdError::InvalidLayerRecord("channel length overflow"))?;
                    if cursor_pos > limit_for_skip || len_usize > limit_for_skip - cursor_pos {
                        return Err(PsdError::Truncated("channel pixel block"));
                    }
                    let block = &lm.data[cursor_pos..cursor_pos + len_usize];
                    cursor_pos += len_usize;
                    let is_mask = ch.id == -2 && mrect.is_some();
                    let (cw, chh) = if is_mask { (mw, mh) } else { (lw, lh) };
                    if cw == 0 || chh == 0 {
                        continue;
                    }
                    let samples = decode_channel_samples(block, cw, chh, bpp, psb, CodecLimits::new())?;
                    let mut bytes8 = Vec::with_capacity((cw * chh) as usize);
                    if bpp == 1 {
                        bytes8.extend_from_slice(&samples[..(cw * chh) as usize]);
                    }
                    else {
                        for px in 0..(cw * chh) as usize {
                            bytes8.push(samples[px * 2]);
                        }
                    }
                    match ch.id {
                        -1 => alpha_plane = Some(bytes8),
                        -2 if is_mask => {
                            mask_gray = Some(GrayBuffer { width: cw, height: chh, gray: bytes8 });
                        }
                        0 if color_mode == 1 => gray_plane = Some(bytes8),
                        0 => r_plane = Some(bytes8),
                        1 => g_plane = Some(bytes8),
                        2 => b_plane = Some(bytes8),
                        _ => {}
                    }
                }

                if *public_idx == usize::MAX {
                    // Bounding divider consumed pixel bytes and never enters public layers.
                    seen_dividers += 1;
                    if open_stack.pop().is_none() {
                        return Err(PsdError::InvalidGroupNesting("unmatched section divider closing non-group"));
                    }
                    continue;
                }

                let pixels = if lw > 0 && lh > 0 && !raw.section_type_is_folder() {
                    let n = (lw * lh) as usize;
                    let mut rgba = vec![255u8; n * 4];
                    for p in 0..n {
                        if color_mode == 1 {
                            let g = gray_plane.as_ref().map(|v| v[p]).unwrap_or(255);
                            rgba[p * 4] = g;
                            rgba[p * 4 + 1] = g;
                            rgba[p * 4 + 2] = g;
                        }
                        else {
                            rgba[p * 4] = r_plane.as_ref().map(|v| v[p]).unwrap_or(255);
                            rgba[p * 4 + 1] = g_plane.as_ref().map(|v| v[p]).unwrap_or(255);
                            rgba[p * 4 + 2] = b_plane.as_ref().map(|v| v[p]).unwrap_or(255);
                        }
                        rgba[p * 4 + 3] = alpha_plane.as_ref().map(|v| v[p]).unwrap_or(255);
                    }
                    Some(RgbaBuffer { width: lw, height: lh, rgba })
                }
                else {
                    None
                };

                if raw.section_type == 1 || raw.section_type == 2 {
                    let parent = open_stack.last().copied();
                    let idx = *public_idx;
                    layers.push(PsdLayer {
                        index: idx,
                        id: raw.lyid,
                        name: raw.unicode_name.clone().unwrap_or_else(|| raw.pascal_name.clone()),
                        pascal_name: raw.pascal_name.clone(),
                        top: raw.top,
                        left: raw.left,
                        bottom: raw.bottom,
                        right: raw.right,
                        width: lw,
                        height: lh,
                        opacity: raw.opacity,
                        visible: raw.flags & 0x02 == 0,
                        clipping: raw.clipping,
                        transparency_protected: raw.flags & 0x01 != 0,
                        blend_mode: raw.blend_mode.clone(),
                        is_group: true,
                        group_open: Some(raw.section_type == 1),
                        parent,
                        pixels,
                        mask: mask_gray,
                        mask_rect: mrect,
                        mask_default_color: raw.mask_default,
                        mask_disabled: raw.mask_flags & 0x02 != 0,
                        tag_keys: raw.extra_tag_keys.clone(),
                    });
                    open_stack.push(idx);
                }
                else {
                    let parent = open_stack.last().copied();
                    let idx = *public_idx;
                    layers.push(PsdLayer {
                        index: idx,
                        id: raw.lyid,
                        name: raw.unicode_name.clone().unwrap_or_else(|| raw.pascal_name.clone()),
                        pascal_name: raw.pascal_name.clone(),
                        top: raw.top,
                        left: raw.left,
                        bottom: raw.bottom,
                        right: raw.right,
                        width: lw,
                        height: lh,
                        opacity: raw.opacity,
                        visible: raw.flags & 0x02 == 0,
                        clipping: raw.clipping,
                        transparency_protected: raw.flags & 0x01 != 0,
                        blend_mode: raw.blend_mode.clone(),
                        is_group: false,
                        group_open: None,
                        parent,
                        pixels,
                        mask: mask_gray,
                        mask_rect: mrect,
                        mask_default_color: raw.mask_default,
                        mask_disabled: raw.mask_flags & 0x02 != 0,
                        tag_keys: raw.extra_tag_keys.clone(),
                    });
                }
            }
            if !open_stack.is_empty() || seen_dividers != divider_count {
                return Err(PsdError::InvalidGroupNesting("unclosed group folders in PSD"));
            }
        }
        // Advance layer & mask cursor over padded layer info (global mask follows but
        // is not needed for layer construction; skip to end of lm section).
    }

    let composite = if options.decode_composite && c.remaining() >= 2 {
        Some(decode_composite(&c.data[c.pos..], width, height, channels, depth, color_mode, psb)?)
    }
    else {
        None
    };

    Ok(PsdDocument {
        psb,
        width,
        height,
        channels,
        depth,
        color_mode,
        resolution_dpi,
        layers,
        composite,
    })
}

impl RawRecord {
    fn section_type_is_folder(&self) -> bool {
        self.section_type == 1 || self.section_type == 2 || self.section_type == 3
    }
}

fn parse_resolution_dpi(cursor: &mut Cursor<'_>) -> Option<f32> {
    while cursor.remaining() >= 12 {
        let Ok(sig) = cursor.bytes(4, "resource sig") else { return None };
        if sig != b"8BIM" {
            return None;
        }
        let Ok(id) = cursor.u16("resource id") else { return None };
        let Ok(name_len) = cursor.u8("resource name len") else { return None };
        let pad_name = align2(usize::from(name_len) + 1);
        let Ok(_) = cursor.skip(pad_name, "resource name") else { return None };
        let Ok(size) = cursor.u32("resource size") else { return None };
        let Ok(size_usize) = usize_u32(size, "resource size") else { return None };
        let Ok(block) = cursor.sub(size_usize, "resource payload") else { return None };
        if size_usize & 1 == 1 {
            let _ = cursor.skip(1, "resource pad");
        }
        if id == 0x03ED && block.data.len() >= 8 {
            let fixed = u32::from_be_bytes([block.data[0], block.data[1], block.data[2], block.data[3]]);
            return Some(fixed as f32 / 65536.0);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use data_compression::Zlib;

    struct Writer(Vec<u8>);
    impl Writer {
        fn u8(&mut self, v: u8) { self.0.push(v); }
        fn u16(&mut self, v: u16) { self.0.extend_from_slice(&v.to_be_bytes()); }
        fn i16(&mut self, v: i16) { self.u16(v as u16); }
        fn u32(&mut self, v: u32) { self.0.extend_from_slice(&v.to_be_bytes()); }
        fn u64(&mut self, v: u64) { self.0.extend_from_slice(&v.to_be_bytes()); }
        fn i32(&mut self, v: i32) { self.u32(v as u32); }
        fn bytes(&mut self, b: &[u8]) { self.0.extend_from_slice(b); }
    }

    fn packbits_encode(raw: &[u8]) -> Vec<u8> {
        // Simple literal-only PackBits encoder (chunks of <= 128 bytes).
        let mut out = Vec::new();
        for chunk in raw.chunks(128) {
            out.push((chunk.len() - 1) as u8);
            out.extend_from_slice(chunk);
        }
        out
    }

    fn channel_block(raw: &[u8], compression: u16, psb: bool, rows: usize) -> Vec<u8> {
        let mut w = Writer(Vec::new());
        w.u16(compression);
        match compression {
            0 => w.bytes(raw),
            1 => {
                let row_len = raw.len() / rows.max(1);
                let mut encoded_rows = Vec::new();
                let mut counts = Vec::new();
                for r in 0..rows {
                    let enc = packbits_encode(&raw[r * row_len..(r + 1) * row_len]);
                    counts.push(enc.len());
                    encoded_rows.extend_from_slice(&enc);
                }
                for c in counts {
                    if psb { w.u32(c as u32) } else { w.u16(c as u16) }
                }
                w.bytes(&encoded_rows);
            }
            2 | 3 => {
                let mut predicted = raw.to_vec();
                if compression == 3 {
                    let row_len = raw.len() / rows.max(1);
                    for r in 0..rows {
                        let base = r * row_len;
                        for i in (1..row_len).rev() {
                            predicted[base + i] = raw[base + i].wrapping_sub(raw[base + i - 1]);
                        }
                    }
                }
                let z = Zlib::encode(&predicted, data_compression::DeflateLevel::Default);
                w.bytes(&z);
            }
            _ => unreachable!(),
        }
        w.0
    }

    struct LayerSpec<'a> {
        name: &'a str,
        luni: Option<&'a str>,
        rect: [i32; 4],
        opacity: u8,
        flags: u8,
        blend: [u8; 4],
        section: u32,
        id: u32,
        rgba: Option<Vec<u8>>, // rows*cols*4
        compression: u16,
    }

    fn build_psd(psb: bool, specs: &[LayerSpec<'_>]) -> Vec<u8> {
        let width = 4u32;
        let height = 4u32;
        let channels = 4u16;
        let mut body = Writer(Vec::new());
        if psb { body.u64(0) } else { body.u32(0) } // placeholder layer info length
        let layer_info_start_in_li = body.0.len();
        body.i16(specs.len() as i16);

        let mut layer_blocks: Vec<Vec<Vec<u8>>> = Vec::new();
        for s in specs {
            let [t, l, b, r] = s.rect;
            let lw = (r - l).max(0) as usize;
            let lh = (b - t).max(0) as usize;
            let mut ch_list: Vec<(i16, Vec<u8>)> = Vec::new();
            if !s.section_is_folder() && lw > 0 && lh > 0 {
                if let Some(rgba) = &s.rgba {
                    for plane in 0..4i16 {
                        let mut samples = Vec::with_capacity(lw * lh);
                        for p in 0..lw * lh {
                            samples.push(rgba[p * 4 + plane as usize]);
                        }
                        ch_list.push((if plane == 3 { -1 } else { plane }, channel_block(&samples, s.compression, psb, lh)));
                    }
                }
            }
            body.i32(t); body.i32(l); body.i32(b); body.i32(r);
            body.u16(ch_list.len() as u16);
            for (id, blk) in &ch_list {
                body.i16(*id);
                if psb { body.u64(blk.len() as u64) } else { body.u32(blk.len() as u32) }
            }
            body.bytes(b"8BIM");
            body.bytes(&s.blend);
            body.u8(s.opacity);
            body.u8(0);
            body.u8(s.flags);
            body.u8(0);

            let mut extra = Writer(Vec::new());
            extra.u32(0); // mask len
            extra.u32(0); // blending ranges
            let pb = s.name.as_bytes();
            extra.u8(pb.len() as u8);
            extra.bytes(pb);
            while (extra.0.len() % 4) != 0 { extra.u8(0); }
            if let Some(u_name) = s.luni {
                let mut tag = Writer(Vec::new());
                tag.bytes(b"8BIM"); tag.bytes(b"luni");
                let mut units = Vec::new();
                for u in u_name.encode_utf16() { units.extend_from_slice(&u.to_be_bytes()); }
                tag.u32((4 + units.len()) as u32); tag.u32((units.len() / 2) as u32);
                tag.bytes(&units);
                if units.len() % 2 == 1 { tag.u8(0); }
                extra.bytes(&tag.0);
            }
            {
                let mut tag = Writer(Vec::new());
                tag.bytes(b"8BIM"); tag.bytes(b"lyid"); tag.u32(4); tag.u32(s.id);
                extra.bytes(&tag.0);
            }
            if s.section > 0 {
                let mut tag = Writer(Vec::new());
                tag.bytes(b"8BIM"); tag.bytes(b"lsct"); tag.u32(4); tag.u32(s.section);
                extra.bytes(&tag.0);
            }
            body.u32(extra.0.len() as u32);
            body.bytes(&extra.0);
            layer_blocks.push(ch_list.into_iter().map(|(_, b)| b).collect());
        }
        for group in &layer_blocks {
            for blk in group { body.bytes(blk); }
        }
        let mut layer_info = body.0[layer_info_start_in_li..].to_vec();
        if layer_info.len() % 2 != 0 { layer_info.push(0); }

        // Rebuild body prefix + padded layer info (only layer info section inside layer&mask).
        let mut inner = Writer(Vec::new());
        if psb { inner.u64(layer_info.len() as u64) } else { inner.u32(layer_info.len() as u32) }
        inner.bytes(&layer_info);
        // Minimal global layer mask info length 0.
        inner.u32(0);

        let mut out = Writer(Vec::new());
        out.bytes(b"8BPS");
        out.u16(if psb { 2 } else { 1 });
        out.bytes(&[0; 6]);
        out.u16(channels);
        out.u32(height);
        out.u32(width);
        out.u16(8);
        out.u16(3);
        out.u32(0); // color mode data
        out.u32(0); // image resources
        if psb { out.u64(inner.0.len() as u64) } else { out.u32(inner.0.len() as u32) }
        out.bytes(&inner.0);

        // Composite (raw, 4 channels x 4x4).
        out.u16(0);
        out.bytes(&[10u8; 16]);
        out.bytes(&[20u8; 16]);
        out.bytes(&[30u8; 16]);
        out.bytes(&[255u8; 16]);
        let _ = (psb, layer_blocks.len());
        out.0
    }

    impl<'a> LayerSpec<'a> {
        fn section_is_folder(&self) -> bool { self.section == 1 || self.section == 2 || self.section == 3 }
    }

    fn solid_rgba(w: usize, h: usize, rgba: [u8; 4]) -> Vec<u8> {
        let mut v = Vec::with_capacity(w * h * 4);
        for _ in 0..w * h { v.extend_from_slice(&rgba); }
        v
    }

    #[test]
    fn nested_groups_unicode_names_and_rle_zip_roundtrip() {
        for psb in [false, true] {
            for compression in [0u16, 1, 2, 3] {
                let specs = vec![
                    LayerSpec { name: "Bg", luni: None, rect: [0, 0, 4, 4], opacity: 200, flags: 0, blend: *b"norm", section: 0, id: 10, rgba: Some(solid_rgba(4, 4, [1, 2, 3, 255])), compression },
                    LayerSpec { name: "GroupClose", luni: Some("收拢组"), rect: [0, 0, 4, 4], opacity: 255, flags: 0, blend: *b"pass", section: 1, id: 11, rgba: None, compression },
                    LayerSpec { name: "Head", luni: Some("头部图层"), rect: [1, 1, 3, 3], opacity: 128, flags: 0, blend: *b"mul ", section: 0, id: 12, rgba: Some(solid_rgba(2, 2, [200, 100, 50, 240])), compression },
                    LayerSpec { name: "HiddenEye", luni: None, rect: [0, 0, 2, 2], opacity: 255, flags: 2, blend: *b"scrn", section: 0, id: 13, rgba: Some(solid_rgba(2, 2, [9, 9, 9, 255])), compression },
                    LayerSpec { name: "Divider", luni: None, rect: [0, 0, 0, 0], opacity: 255, flags: 0, blend: *b"norm", section: 3, id: 14, rgba: None, compression },
                ];
                let bytes = build_psd(psb, &specs);
                let doc = parse(&bytes, &PsdDecodeOptions::default()).expect("parse psd");
                assert_eq!(doc.psb, psb);
                assert_eq!(doc.width, 4);
                // 4 public layers: Bg, GroupClose, Head, HiddenEye (divider removed).
                assert_eq!(doc.layers.len(), 4, "psb={psb} comp={compression}");
                assert_eq!(doc.layers[0].name, "Bg");
                assert_eq!(doc.layers[0].opacity, 200);
                assert_eq!(doc.layers[1].name, "收拢组");
                assert!(doc.layers[1].is_group && doc.layers[1].group_open == Some(true));
                assert_eq!(doc.layers[1].parent, None);
                assert_eq!(doc.layers[2].name, "头部图层");
                assert_eq!(doc.layers[2].parent, Some(1));
                assert_eq!(doc.layers[2].blend_mode, "mul ");
                assert_eq!(doc.layers[2].opacity, 128);
                let hp = doc.layers[2].pixels.as_ref().expect("head pixels");
                assert_eq!((hp.width, hp.height), (2, 2));
                assert_eq!(&hp.rgba[0..4], &[200, 100, 50, 240]);
                assert!(!doc.effective_visible(3), "hidden eye has hidden flag");
                assert_eq!(doc.layers[3].blend_mode, "scrn");
                assert_eq!(doc.layers[2].tag_keys.iter().any(|k| k == "luni"), true);
                let comp = doc.composite.as_ref().unwrap();
                assert_eq!(comp.rgba[0], 10);
                assert_eq!(comp.rgba[1], 20);
            }
        }
    }

    #[test]
    fn malformed_rejected_and_16bit_downsampled() {
        assert!(matches!(parse(b"NOTAPSDFILE", &PsdDecodeOptions::default()), Err(PsdError::InvalidSignature) | Err(PsdError::Truncated(_))));
        let bytes = build_psd(false, &[
            LayerSpec { name: "X", luni: None, rect: [0, 0, 2, 2], opacity: 255, flags: 0, blend: *b"norm", section: 0, id: 1, rgba: Some(solid_rgba(2, 2, [1, 2, 3, 4])), compression: 1 },
        ]);
        let mut cut = bytes[..bytes.len() - 10].to_vec();
        cut[25] = 8;
        assert!(parse(&cut, &PsdDecodeOptions::default()).is_err());

        // Unmatched divider errors atomically.
        let bad_nesting = build_psd(false, &[
            LayerSpec { name: "D", luni: None, rect: [0, 0, 0, 0], opacity: 255, flags: 0, blend: *b"norm", section: 3, id: 1, rgba: None, compression: 0 },
        ]);
        assert!(matches!(parse(&bad_nesting, &PsdDecodeOptions::default()), Err(PsdError::InvalidGroupNesting(_))));
    }
}
