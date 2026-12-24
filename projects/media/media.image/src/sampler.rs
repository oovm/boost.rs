//! Texture sampling semantics: colour interpretation, alpha encoding, wrap modes
//! and a CPU mip pyramid.
//!
//! A texture is consumed through a [`Sampler`] that records *how* its bytes are
//! to be read. Colour/albedo textures carry sRGB-encoded bytes and are decoded
//! to linear working space before interpolation; data textures (normals, masks,
//! roughness, metallic, AO) are already linear and must not be decoded. The alpha
//! encoding (straight vs premultiplied) is part of that record and is applied on
//! both the sample and the composite side.

use crate::Bitmap;

/// How stored texel bytes map to the working colour space.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum ColorInterpretation {
    /// Colour / albedo / emissive texture: bytes are sRGB encoded and are
    /// decoded to linear on read.
    #[default]
    Srgb,
    /// Data texture: normal, mask, roughness, metallic, AO. Bytes are already
    /// linear `0..=1` and must NOT be sRGB decoded.
    Linear,
}

/// Whether stored RGB is straight (non-premultiplied) or premultiplied by alpha.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum AlphaEncoding {
    /// Straight alpha: RGB is independent of alpha.
    #[default]
    NonPremultiplied,
    /// Premultiplied alpha: RGB already carries the alpha product.
    Premultiplied,
}

/// UV wrap behaviour outside the `[0, 1)` range.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Default)]
pub enum WrapMode {
    /// Tile the texture indefinitely.
    #[default]
    Repeat,
    /// Clamp to the edge texel.
    ClampToEdge,
    /// Mirror every other tile.
    MirroredRepeat,
}

/// Decodes one sRGB display byte to its linear `0..=1` value.
#[inline]
#[must_use]
pub fn srgb_byte_to_linear(byte: u8) -> f32 {
    let value = f32::from(byte) / 255.0;
    if value <= 0.040_45 {
        value / 12.92
    }
    else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

/// Encodes one linear `0..=1` value back to an sRGB display byte.
#[inline]
#[must_use]
pub fn linear_to_srgb_byte(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let srgb = if value <= 0.003_130_8 { 12.92 * value } else { 1.055 * value.powf(1.0 / 2.4) - 0.055 };
    (srgb.clamp(0.0, 1.0) * 255.0).round() as u8
}

/// Which interpretation a material slot's map carries.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Sampler {
    pub wrap_u: WrapMode,
    pub wrap_v: WrapMode,
    pub interpretation: ColorInterpretation,
    pub alpha: AlphaEncoding,
}

impl Default for Sampler {
    fn default() -> Self {
        Self { wrap_u: WrapMode::Repeat, wrap_v: WrapMode::Repeat, interpretation: ColorInterpretation::Srgb, alpha: AlphaEncoding::NonPremultiplied }
    }
}

impl Sampler {
    /// Base-colour / emissive map: sRGB decode, straight alpha, repeating wrap.
    #[must_use]
    pub fn base_colour() -> Self {
        Self::default()
    }

    /// Normal / mask / roughness / metallic map: linear bytes, repeating wrap.
    #[must_use]
    pub fn data() -> Self {
        Self { interpretation: ColorInterpretation::Linear, ..Self::default() }
    }

    /// Resolves a normalized coordinate to a pixel-centre coordinate, applying
    /// the wrap mode. Pixel-centre coordinates run `-0.5 .. size - 0.5`.
    fn wrap_coord(value: f32, size: f32, mode: WrapMode) -> f32 {
        let t = match mode {
            WrapMode::Repeat => value - value.floor(),
            WrapMode::ClampToEdge => value.clamp(0.0, 1.0),
            WrapMode::MirroredRepeat => {
                let doubled = value - (value / 2.0).floor() * 2.0;
                let frac = doubled - doubled.floor();
                if (doubled.floor() as i32).rem_euclid(2) == 0 { frac } else { 1.0 - frac }
            }
        };
        t * size - 0.5
    }

    /// Reads one texel in the recorded alpha encoding: straight RGB and alpha
    /// for non-premultiplied, alpha-weighted RGB for premultiplied.
    fn texel(&self, bitmap: &Bitmap, x: usize, y: usize) -> [f32; 4] {
        let i = (y * bitmap.width as usize + x) * 4;
        let a = f32::from(bitmap.rgba[i + 3]) / 255.0;
        let rgb = match self.interpretation {
            ColorInterpretation::Srgb => [
                srgb_byte_to_linear(bitmap.rgba[i]),
                srgb_byte_to_linear(bitmap.rgba[i + 1]),
                srgb_byte_to_linear(bitmap.rgba[i + 2]),
            ],
            ColorInterpretation::Linear => [
                f32::from(bitmap.rgba[i]) / 255.0,
                f32::from(bitmap.rgba[i + 1]) / 255.0,
                f32::from(bitmap.rgba[i + 2]) / 255.0,
            ],
        };
        match self.alpha {
            AlphaEncoding::Premultiplied => [rgb[0] * a, rgb[1] * a, rgb[2] * a, a],
            AlphaEncoding::NonPremultiplied => [rgb[0], rgb[1], rgb[2], a],
        }
    }

    /// Bilinear sample at pixel-centre coordinates `(sx, sy)`, returning
    /// working-space linear RGBA in the sampler's recorded alpha encoding.
    ///
    /// Colour maps are decoded to linear before the interpolation, so a
    /// half-black / half-white boundary samples to the linear midpoint rather
    /// than the byte-space average. Straight alpha keeps RGB and alpha as
    /// independent channels; premultiplied alpha weights RGB by the decoded
    /// alpha first.
    #[must_use]
    pub fn sample(&self, bitmap: &Bitmap, uv: [f32; 2]) -> [f32; 4] {
        if bitmap.width == 0 || bitmap.height == 0 || bitmap.rgba.len() < (bitmap.width as usize) * (bitmap.height as usize) * 4 {
            return [0.0, 0.0, 0.0, 0.0];
        }
        let sx = Self::wrap_coord(uv[0], bitmap.width as f32, self.wrap_u);
        let sy = Self::wrap_coord(uv[1], bitmap.height as f32, self.wrap_v);
        let x0 = sx.floor();
        let y0 = sy.floor();
        let fx = sx - x0;
        let fy = sy - y0;
        let x0 = x0 as i32;
        let y0 = y0 as i32;
        let x1 = x0 + 1;
        let y1 = y0 + 1;
        let at = |px: i32, py: i32| -> [f32; 4] {
            let px = Self::clamp_index(px, bitmap.width as i32);
            let py = Self::clamp_index(py, bitmap.height as i32);
            self.texel(bitmap, px, py)
        };
        let p00 = at(x0, y0);
        let p10 = at(x1, y0);
        let p01 = at(x0, y1);
        let p11 = at(x1, y1);
        let mut out = [0.0f32; 4];
        for channel in 0..4 {
            let top = p00[channel] * (1.0 - fx) + p10[channel] * fx;
            let bottom = p01[channel] * (1.0 - fx) + p11[channel] * fx;
            out[channel] = top * (1.0 - fy) + bottom * fy;
        }
        out[3] = out[3].clamp(0.0, 1.0);
        out
    }

    fn clamp_index(index: i32, size: i32) -> usize {
        index.clamp(0, size - 1) as usize
    }
}

/// A CPU mip pyramid: level 0 is the source bitmap, every higher level halves
/// the previous one with a 2×2 box filter.
#[derive(Clone, Debug)]
pub struct MipSet {
    levels: Vec<Bitmap>,
}

impl MipSet {
    /// Builds the pyramid from `bitmap`, box-filtering in the bitmap's recorded
    /// interpretation (linear for data maps, decoded-linear for colour maps).
    #[must_use]
    pub fn from_bitmap(bitmap: Bitmap, interpretation: ColorInterpretation) -> Self {
        let mut levels = vec![bitmap];
        loop {
            let previous = levels.last().expect("at least the source level");
            if previous.width <= 1 && previous.height <= 1 {
                break;
            }
            let next = Self::downsample(previous, interpretation);
            levels.push(next);
        }
        Self { levels }
    }

    fn downsample(previous: &Bitmap, interpretation: ColorInterpretation) -> Bitmap {
        let w = (previous.width + 1) / 2;
        let h = (previous.height + 1) / 2;
        let mut rgba = vec![0u8; (w as usize) * (h as usize) * 4];
        for py in 0..h {
            for px in 0..w {
                let x0 = (px * 2) as usize;
                let y0 = (py * 2) as usize;
                let x1 = (x0 + 1).min(previous.width as usize - 1);
                let y1 = (y0 + 1).min(previous.height as usize - 1);
                let mut acc = [0.0f32; 4];
                for &(cx, cy) in &[(x0, y0), (x1, y0), (x0, y1), (x1, y1)] {
                    let i = (cy * previous.width as usize + cx) * 4;
                    let a = f32::from(previous.rgba[i + 3]) / 255.0;
                    let rgb = match interpretation {
                        ColorInterpretation::Srgb => [
                            srgb_byte_to_linear(previous.rgba[i]),
                            srgb_byte_to_linear(previous.rgba[i + 1]),
                            srgb_byte_to_linear(previous.rgba[i + 2]),
                        ],
                        ColorInterpretation::Linear => [
                            f32::from(previous.rgba[i]) / 255.0,
                            f32::from(previous.rgba[i + 1]) / 255.0,
                            f32::from(previous.rgba[i + 2]) / 255.0,
                        ],
                    };
                    acc[0] += rgb[0];
                    acc[1] += rgb[1];
                    acc[2] += rgb[2];
                    acc[3] += a;
                }
                let o = (py as usize * w as usize + px as usize) * 4;
                let encode = |linear: f32| -> u8 {
                    match interpretation {
                        ColorInterpretation::Srgb => linear_to_srgb_byte(linear / 4.0),
                        ColorInterpretation::Linear => ((linear / 4.0).clamp(0.0, 1.0) * 255.0).round() as u8,
                    }
                };
                rgba[o] = encode(acc[0]);
                rgba[o + 1] = encode(acc[1]);
                rgba[o + 2] = encode(acc[2]);
                rgba[o + 3] = ((acc[3] / 4.0).clamp(0.0, 1.0) * 255.0).round() as u8;
            }
        }
        Bitmap { width: w, height: h, rgba }
    }

    /// Number of pyramid levels.
    #[must_use]
    pub fn level_count(&self) -> usize {
        self.levels.len()
    }

    /// Level-0 pixel dimensions, as `(width, height)`.
    #[must_use]
    pub fn level0_size(&self) -> (usize, usize) {
        let level = &self.levels[0];
        (level.width as usize, level.height as usize)
    }

    /// Picks a level from the texel footprint one output pixel covers, in the
    /// worse axis. `footprint <= 1` keeps level 0; each doubling steps one level.
    #[must_use]
    pub fn select_level(&self, footprint: f32) -> usize {
        let footprint = footprint.max(1.0);
        let step = footprint.log2().floor() as usize;
        step.min(self.levels.len() - 1)
    }

    /// Samples the pyramid at an explicit level.
    #[must_use]
    pub fn sample_level(&self, sampler: &Sampler, uv: [f32; 2], level: usize) -> [f32; 4] {
        let level = level.min(self.levels.len() - 1);
        sampler.sample(&self.levels[level], uv)
    }

    /// Samples the pyramid, choosing the level from the worse-axis footprint.
    #[must_use]
    pub fn sample(&self, sampler: &Sampler, uv: [f32; 2], footprint: f32) -> [f32; 4] {
        let level = self.select_level(footprint);
        self.sample_level(sampler, uv, level)
    }
}

impl Bitmap {
    /// Replicates opaque RGB into neighbouring transparent texels, `iterations`
    /// times, so a clamped or edge-filtered transparent boundary does not pull
    /// black (or white) fringe from an adjacent empty texel.
    ///
    /// The propagation is alpha-weighted: an opaque neighbour's colour only
    /// spreads into texels that are themselves transparent.
    pub fn bleed_transparent(&mut self, iterations: usize) {
        for _ in 0..iterations {
            let source = self.rgba.clone();
            let w = self.width as usize;
            let h = self.height as usize;
            for y in 0..h {
                for x in 0..w {
                    let i = (y * w + x) * 4;
                    if source[i + 3] != 0 {
                        continue;
                    }
                    let mut acc = [0.0f32; 3];
                    let mut weight = 0.0f32;
                    for dy in -1..=1 {
                        for dx in -1..=1 {
                            if dx == 0 && dy == 0 {
                                continue;
                            }
                            let nx = (x as i32 + dx).clamp(0, w as i32 - 1) as usize;
                            let ny = (y as i32 + dy).clamp(0, h as i32 - 1) as usize;
                            let n = (ny * w + nx) * 4;
                            let alpha = f32::from(source[n + 3]) / 255.0;
                            if alpha <= 0.0 {
                                continue;
                            }
                            acc[0] += f32::from(source[n]) * alpha;
                            acc[1] += f32::from(source[n + 1]) * alpha;
                            acc[2] += f32::from(source[n + 2]) * alpha;
                            weight += alpha;
                        }
                    }
                    if weight > 1e-6 {
                        self.rgba[i] = (acc[0] / weight).round() as u8;
                        self.rgba[i + 1] = (acc[1] / weight).round() as u8;
                        self.rgba[i + 2] = (acc[2] / weight).round() as u8;
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bitmap(rgba: &[u8]) -> Bitmap {
        Bitmap::new(2, 2, rgba.to_vec())
    }

    /// Black 0,0,0 and white 255,255,255 side by side; the midpoint must be the
    /// linear-space midpoint, which encodes to byte 188, not the byte-space
    /// average 128.
    #[test]
    fn black_white_boundary_interpolates_in_linear_space() {
        let map = bitmap(&[
            0, 0, 0, 255, 255, 255, 255, 255, // top row: black, white
            0, 0, 0, 255, 255, 255, 255, 255, // bottom row: black, white
        ]);
        let sampler = Sampler::base_colour();
        let [r, g, b, a] = sampler.sample(&map, [0.5, 0.5]);
        assert_eq!(a, 1.0);
        let byte = linear_to_srgb_byte(r);
        assert_eq!(byte, 188, "linear midpoint encodes to 188, got {byte}");
        assert_eq!(g, r);
        assert_eq!(b, r);
    }

    /// A data texture keeps its bytes linear: the same midpoint averages the
    /// bytes to 128.
    #[test]
    fn data_texture_interpolates_bytes_as_linear() {
        let map = bitmap(&[
            0, 0, 0, 255, 255, 255, 255, 255,
            0, 0, 0, 255, 255, 255, 255, 255,
        ]);
        let sampler = Sampler::data();
        let [r, _, _, a] = sampler.sample(&map, [0.5, 0.5]);
        assert_eq!(a, 1.0);
        assert!((r - 0.5).abs() < 1e-4, "linear data midpoint is 0.5, got {r}");
    }

    #[test]
    fn wrap_modes_handle_negative_and_out_of_range_uv() {
        let map = bitmap(&[
            10, 20, 30, 255, 40, 50, 60, 255,
            70, 80, 90, 255, 100, 110, 120, 255,
        ]);
        // Repeat: -0.25 wraps to 0.75, same as 0.75.
        let repeat = Sampler { wrap_u: WrapMode::Repeat, ..Sampler::data() };
        let a = repeat.sample(&map, [-0.25, 0.5]);
        let b = repeat.sample(&map, [0.75, 0.5]);
        assert_eq!(a, b);
        // Clamp: -0.25 and 1.25 both land on the edge texels.
        let clamp = Sampler { wrap_u: WrapMode::ClampToEdge, ..Sampler::data() };
        let left = clamp.sample(&map, [-0.25, 0.5]);
        let right = clamp.sample(&map, [1.25, 0.5]);
        assert!(left[0] < 0.3 && right[0] > 0.15, "left edge {:?}, right edge {:?}", left, right);
        // Mirror: -0.5 mirrors onto 0.5.
        let mirror = Sampler { wrap_u: WrapMode::MirroredRepeat, ..Sampler::data() };
        let m1 = mirror.sample(&map, [-0.5, 0.5]);
        let m2 = mirror.sample(&map, [0.5, 0.5]);
        assert_eq!(m1, m2);
    }

    #[test]
    fn transparent_edge_bleed_leaves_no_black_or_white_fringe() {
        // Left opaque red, right fully transparent. Bleed copies the red into
        // the empty texel so a clamped edge sample reads red, not black.
        let mut map = Bitmap::new(2, 1, vec![255, 0, 0, 255, 255, 255, 255, 0]);
        map.bleed_transparent(1);
        // The empty texel now carries the opaque neighbour's red, not white.
        assert_eq!([map.rgba[4], map.rgba[5], map.rgba[6]], [255, 0, 0]);
        let sampler = Sampler::base_colour();
        let edge = sampler.sample(&map, [1.0, 0.5]);
        assert!(edge[0] > 0.7, "bleeded edge keeps the opaque red: {edge:?}");
        // The filtered empty texel is red-dominant rather than black or white,
        // so neither a dark fringe over a light background nor a light fringe
        // over a dark background is introduced at the boundary.
        let mix = sampler.sample(&map, [0.75, 0.5]);
        assert!(mix[0] > mix[1] && mix[0] > mix[2], "filtered boundary stays red: {mix:?}");
    }

    #[test]
    fn mip_pyramid_holds_halving_levels_and_picks_by_footprint() {
        let mut rgba = Vec::new();
        for y in 0..8 {
            for x in 0..8 {
                let value = if (x + y) % 2 == 0 { 255 } else { 0 };
                rgba.extend_from_slice(&[value, value, value, 255]);
            }
        }
        let map = Bitmap::new(8, 8, rgba);
        let mips = MipSet::from_bitmap(map, ColorInterpretation::Linear);
        assert_eq!(mips.level_count(), 4);
        let sampler = Sampler::data();
        let coarse = mips.sample(&sampler, [0.5, 0.5], 8.0);
        assert!(coarse[0] > 0.3 && coarse[0] < 0.7, "minified checker averages to mid grey: {coarse:?}");
    }
}
