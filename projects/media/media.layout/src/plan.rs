//! The drawable page plan: one resolved, ordered sequence of drawing
//! operations per page. This crate never paints pixels — `media.render`'s
//! `layout-export` entry lowers a [`PagePlan`] through `media.raster` and
//! `media.text` onto a `media.image` frame, in exactly this order.

use geometry::Rgba;
use media_image::{Bitmap, Fit};
use media_text::FontId;
use media_types::Error;

use crate::{
    metrics::{BASELINE_FACTOR, LINE_HEIGHT_FACTOR, PAD_FACTOR, TextMeasure, text_box},
    model::{ComicDoc, Panel, TextItem, TextKind},
    paths,
};

/// Stroke width of every caption box and balloon outline (the source fixed).
pub const BOX_STROKE_WIDTH: f32 = 2.0;
/// Balloon corner radius is `box height / 3`, capped at [`BALLOON_MAX_RADIUS`].
pub const BALLOON_RADIUS_DIVISOR: f32 = 3.0;
/// Cap for the balloon corner radius.
pub const BALLOON_MAX_RADIUS: f32 = 12.0;

/// Explicit image resources: a panel image key resolves to decoded pixels.
///
/// The plan builder only checks resolvability — a missing or undecodable
/// image fails the whole page, the behaviour the source test
/// `a_missing_image_is_an_error` locks. The render lowering reads the same
/// store again for the pixels, so one resolution path serves both halves.
pub trait ImageStore {
    /// Resolves a panel image key, failing with an explicit error when the
    /// resource is absent or cannot be decoded.
    fn resolve(&mut self, key: &str) -> Result<&Bitmap, Error>;
}

/// One resolved drawing step. The variants map one-to-one onto the
/// `media.raster` `Paint` calls and `media.text` line draws the source made,
/// with the fixed call parameters (stroke progress 1.0, non-additive, image
/// alpha 1.0 and radius 0.0) already applied.
#[derive(Clone, Debug, PartialEq)]
pub enum DrawOp {
    FillRect { rect: [f32; 4], color: Rgba },
    FillRoundRect { rect: [f32; 4], radius: f32, color: Rgba },
    StrokePolyline { points: Vec<[f32; 2]>, width: f32, color: Rgba },
    FillPolygon { points: Vec<[f32; 2]>, color: Rgba },
    Image { key: String, rect: [f32; 4], fit: Fit },
    TextLine { text: String, x: f32, baseline: f32, size: f32, font: FontId, color: Rgba },
}

/// One page as a frame header plus its ordered operations.
#[derive(Clone, Debug, PartialEq)]
pub struct PagePlan {
    pub width: u32,
    pub height: u32,
    pub background: Rgba,
    pub ops: Vec<DrawOp>,
}

/// Builds the plan for one page. An unknown page index and an unresolvable
/// panel image are explicit errors; neither paints a partial page.
pub fn page_plan(comic: &ComicDoc, page: usize, text: &mut dyn TextMeasure, images: &mut dyn ImageStore) -> Result<PagePlan, Error> {
    let page = comic.pages.get(page).ok_or_else(|| Error::invalid_input(format!("no page {page}")))?;
    let mut ops = Vec::new();
    for panel in &page.panels {
        paint_panel(&mut ops, text, images, panel)?;
    }
    Ok(PagePlan { width: comic.width, height: comic.height, background: comic.background, ops })
}

/// The source paint order: fill rect, artwork, border, then texts.
fn paint_panel(ops: &mut Vec<DrawOp>, text: &mut dyn TextMeasure, images: &mut dyn ImageStore, panel: &Panel) -> Result<(), Error> {
    ops.push(DrawOp::FillRect { rect: panel.rect, color: panel.fill });
    if let Some(key) = &panel.image {
        images.resolve(key)?;
        ops.push(DrawOp::Image { key: key.clone(), rect: panel.rect, fit: panel.fit });
    }
    if let Some(border) = &panel.border {
        ops.push(DrawOp::StrokePolyline { points: paths::rect_path(panel.rect), width: border.width, color: border.color });
    }
    for item in &panel.texts {
        paint_text(ops, text, item);
    }
    Ok(())
}

/// The source text order: box fill, box outline, tail, then the lines. The
/// tail is drawn after the box outline so its fill opens the outline where it
/// joins — the call order the pixels confirm (the source's stale doc comment
/// claiming the opposite is deliberately not carried over).
fn paint_text(ops: &mut Vec<DrawOp>, text: &mut dyn TextMeasure, item: &TextItem) {
    let box_ = text_box(text, item);
    let [x0, y0, box_w, box_h] = box_.rect;
    match item.kind {
        TextKind::Caption => {
            ops.push(DrawOp::FillRect { rect: box_.rect, color: item.fill });
            ops.push(DrawOp::StrokePolyline { points: paths::rect_path(box_.rect), width: BOX_STROKE_WIDTH, color: item.stroke });
        }
        TextKind::Balloon => {
            let radius = (box_h / BALLOON_RADIUS_DIVISOR).min(BALLOON_MAX_RADIUS);
            ops.push(DrawOp::FillRoundRect { rect: box_.rect, radius, color: item.fill });
            ops.push(DrawOp::StrokePolyline { points: paths::round_rect_path(box_.rect, radius), width: BOX_STROKE_WIDTH, color: item.stroke });
            if let Some(tail) = item.tail {
                let [b0, b1] = paths::tail_base(box_.rect, tail);
                ops.push(DrawOp::FillPolygon { points: vec![b0, tail, b1], color: item.fill });
                ops.push(DrawOp::StrokePolyline { points: vec![b0, tail, b1], width: BOX_STROKE_WIDTH, color: item.stroke });
            }
        }
    }
    let font = if item.bold { FontId::Bold } else { FontId::Regular };
    let pad = item.size * PAD_FACTOR;
    let line_height = item.size * LINE_HEIGHT_FACTOR;
    let mut top = y0 + pad;
    for (line, width) in box_.lines.iter().zip(&box_.widths) {
        let x = match item.kind {
            TextKind::Caption => x0 + pad,
            TextKind::Balloon => x0 + (box_w - width) / 2.0,
        };
        ops.push(DrawOp::TextLine {
            text: line.clone(),
            x,
            baseline: top + item.size * BASELINE_FACTOR,
            size: item.size,
            font,
            color: item.color,
        });
        top += line_height;
    }
}

