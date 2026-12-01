// 源自 OpenPixel（Apache-2.0, © OpenPixel Authors），索引语义逐值保持。

//! The indexed canvas and its tools.

use media_image::Bitmap;

use crate::palette::Palette;

/// A grid of palette indices.
///
/// Storage is `Vec<u8>` indices for the whole lifetime of the canvas:
/// every tool reads and writes indices, and colours appear only when
/// [`PixelCanvas::to_bitmap`] expands the sprite at the export boundary.
/// Index 0 is the transparent index.
#[derive(Clone, Debug)]
pub struct PixelCanvas {
    pub width: u32,
    pub height: u32,
    pixels: Vec<u8>,
}

impl PixelCanvas {
    /// Creates an empty (all-transparent) canvas. Zero dimensions clamp to
    /// one, exactly as the absorbed implementation does. The raw API is
    /// uncapped by design; the input budget for hostile sizes lives on the
    /// spec entry [`crate::spec::render_sprite`].
    #[must_use]
    pub fn new(width: u32, height: u32) -> Self {
        let (width, height) = (width.max(1), height.max(1));
        Self { width, height, pixels: vec![0; (width as usize) * (height as usize)] }
    }

    #[must_use]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Reads an index; out-of-bounds is transparent (0).
    ///
    /// Paired with [`PixelCanvas::set`]: the silent out-of-bounds contract
    /// is load-bearing for [`PixelCanvas::line`] and
    /// [`PixelCanvas::flood`], which feed it wrapped and negative-intent
    /// coordinates on purpose. Turning either into an error breaks those
    /// fills; the pair is locked by tests.
    #[must_use]
    pub fn get(&self, x: u32, y: u32) -> u8 {
        if x >= self.width || y >= self.height {
            return 0;
        }
        self.pixels[(y * self.width + x) as usize]
    }

    /// Writes an index; out-of-bounds is ignored.
    ///
    /// See [`PixelCanvas::get`] for why the silence is a contract, not an
    /// oversight.
    pub fn set(&mut self, x: u32, y: u32, index: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        self.pixels[(y * self.width + x) as usize] = index;
    }

    /// Bresenham line.
    pub fn line(&mut self, x0: u32, y0: u32, x1: u32, y1: u32, index: u8) {
        let (mut x0, mut y0) = (x0 as i32, y0 as i32);
        let (x1, y1) = (x1 as i32, y1 as i32);
        let dx = (x1 - x0).abs();
        let dy = -(y1 - y0).abs();
        let sx = if x0 < x1 { 1 } else { -1 };
        let sy = if y0 < y1 { 1 } else { -1 };
        let mut error = dx + dy;
        loop {
            if x0 >= 0 && y0 >= 0 {
                self.set(x0 as u32, y0 as u32, index);
            }
            if x0 == x1 && y0 == y1 {
                break;
            }
            let doubled = 2 * error;
            if doubled >= dy {
                error += dy;
                x0 += sx;
            }
            if doubled <= dx {
                error += dx;
                y0 += sy;
            }
        }
    }

    /// Rectangle outline or fill.
    pub fn rect(&mut self, x: u32, y: u32, w: u32, h: u32, index: u8, filled: bool) {
        if w == 0 || h == 0 {
            return;
        }
        if filled {
            for py in y..y + h {
                for px in x..x + w {
                    self.set(px, py, index);
                }
            }
            return;
        }
        self.line(x, y, x + w - 1, y, index);
        self.line(x, y + h - 1, x + w - 1, y + h - 1, index);
        self.line(x, y, x, y + h - 1, index);
        self.line(x + w - 1, y, x + w - 1, y + h - 1, index);
    }

    /// Four-way flood fill from a seed.
    ///
    /// Neighbours are pushed with `wrapping_sub`, so the stack legitimately
    /// carries `u32::MAX` coordinates at the edges. They are digested by
    /// the bounds checks here together with the silent out-of-bounds
    /// `get`/`set` contract — that is why the fill uses wrapping arithmetic
    /// without a panic or an error path. Replacing the silent contract with
    /// validation would require rewriting this loop; the pair is locked by
    /// `flood_survives_wrapped_neighbour_coordinates`.
    pub fn flood(&mut self, x: u32, y: u32, index: u8) {
        if x >= self.width || y >= self.height {
            return;
        }
        let target = self.get(x, y);
        if target == index {
            return;
        }
        let mut stack = vec![(x, y)];
        while let Some((px, py)) = stack.pop() {
            if px >= self.width || py >= self.height {
                continue;
            }
            if self.get(px, py) != target {
                continue;
            }
            self.set(px, py, index);
            stack.push((px.wrapping_sub(1), py));
            stack.push((px + 1, py));
            stack.push((px, py.wrapping_sub(1)));
            stack.push((px, py + 1));
        }
    }

    /// Nearest-neighbour upscale: the only correct way to enlarge pixel art.
    #[must_use]
    pub fn scale(&self, factor: u32) -> Self {
        let factor = factor.max(1);
        let mut out = Self::new(self.width * factor, self.height * factor);
        for y in 0..out.height {
            for x in 0..out.width {
                out.set(x, y, self.get(x / factor, y / factor));
            }
        }
        out
    }

    /// Expands the indices through the palette into an RGBA bitmap.
    ///
    /// This is the crate's only colour-producing edge; everything upstream
    /// of it stays in the index domain. Encoding the bitmap (PNG and
    /// friends) is composed by the caller with `media.codec`.
    #[must_use]
    pub fn to_bitmap(&self, palette: &Palette) -> Bitmap {
        let mut rgba = vec![0u8; self.pixels.len() * 4];
        for (pixel, slot) in self.pixels.iter().enumerate() {
            let color = palette.color(*slot);
            let offset = pixel * 4;
            rgba[offset..offset + 4].copy_from_slice(&color);
        }
        Bitmap::new(self.width, self.height, rgba)
    }

    /// Replaces every occurrence of one index; used for recolouring.
    pub fn replace(&mut self, from: u8, to: u8) {
        for slot in &mut self.pixels {
            if *slot == from {
                *slot = to;
            }
        }
    }
}

