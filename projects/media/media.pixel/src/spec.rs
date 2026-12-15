//! The sprite spec: a declarative input contract plus its replay.
//!
//! This is the upstream home of what the OpenPixel binding layer used to
//! own: the palette default (empty list → the warm sixteen), the export
//! scale default (absent → 1), hex colour parsing with explicit errors
//! and the ordered replay of drawing operations. A binding converts host
//! values into [`SpriteSpec`] and calls [`render_sprite`] — nothing else.
//! Writing the bitmap to a file is composed by the caller with
//! `media.codec`.

use media_image::Bitmap;
use media_types::Error;
use serde::Deserialize;

use crate::{canvas::PixelCanvas, palette::Palette};

/// Upper bound on both the canvas area and the exported area, in pixels,
/// accepted by [`render_sprite`].
///
/// The raw [`PixelCanvas`] API keeps the absorbed implementation's uncapped
/// behaviour; this budget guards the spec entry, where the OpenPixel
/// original had none and a hostile size went straight to an allocation
/// failure. 16 Mi index pixels bound the storage to 16 MiB and the RGBA
/// export to 64 MiB.
pub const MAX_SPRITE_PIXELS: usize = 16 * 1024 * 1024;

/// A whole sprite description: canvas size, optional palette, optional
/// export scale and the operations to replay in order.
#[derive(Clone, Debug, Deserialize)]
pub struct SpriteSpec {
    pub width: u32,
    pub height: u32,
    #[serde(default)]
    pub scale: Option<u32>,
    #[serde(default)]
    pub palette: Vec<String>,
    #[serde(default)]
    pub ops: Vec<PixelOp>,
}

/// One drawing operation of a [`SpriteSpec`].
#[derive(Clone, Debug, Deserialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum PixelOp {
    Pixel {
        x: u32,
        y: u32,
        index: u8,
    },
    Line {
        from: [u32; 2],
        to: [u32; 2],
        index: u8,
    },
    Rect {
        at: [u32; 2],
        size: [u32; 2],
        index: u8,
        #[serde(default)]
        filled: bool,
    },
    Flood {
        at: [u32; 2],
        index: u8,
    },
}

impl PixelOp {
    /// Applies one operation. Coordinates beyond the canvas stay silent by
    /// design — the same contract the raw tools document.
    pub fn apply(&self, canvas: &mut PixelCanvas) {
        match self {
            Self::Pixel { x, y, index } => canvas.set(*x, *y, *index),
            Self::Line { from, to, index } => canvas.line(from[0], from[1], to[0], to[1], *index),
            Self::Rect { at, size, index, filled } => canvas.rect(at[0], at[1], size[0], size[1], *index, *filled),
            Self::Flood { at, index } => canvas.flood(at[0], at[1], *index),
        }
    }
}

/// Executes a sprite spec into an RGBA bitmap: input budget, palette
/// resolution (empty → default table, malformed hex → explicit
/// `invalid_input`), ordered replay, nearest-neighbour export scale and
/// index expansion at the boundary.
pub fn render_sprite(spec: &SpriteSpec) -> Result<Bitmap, Error> {
    let width = spec.width.max(1);
    let height = spec.height.max(1);
    check_area(width, height)?;
    let palette = if spec.palette.is_empty() { Palette::default() } else { Palette::from_hex(&spec.palette)? };
    let mut canvas = PixelCanvas::new(spec.width, spec.height);
    for op in &spec.ops {
        op.apply(&mut canvas);
    }
    let factor = spec.scale.unwrap_or(1).max(1);
    let scaled_width =
        width.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("sprite scale {factor} overflows {width}x{height}")))?;
    let scaled_height =
        height.checked_mul(factor).ok_or_else(|| Error::invalid_input(format!("sprite scale {factor} overflows {width}x{height}")))?;
    check_area(scaled_width, scaled_height)?;
    let scaled = canvas.scale(factor);
    Ok(scaled.to_bitmap(&palette))
}

pub(crate) fn check_area(width: u32, height: u32) -> Result<(), Error> {
    let area =
        (width as usize).checked_mul(height as usize).ok_or_else(|| Error::invalid_input(format!("sprite area {width}x{height} overflows")))?;
    if area > MAX_SPRITE_PIXELS {
        return Err(Error::invalid_input(format!("sprite area {area} exceeds the {MAX_SPRITE_PIXELS} pixel budget")));
    }
    Ok(())
}

