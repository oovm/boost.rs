//! The numbered contact-sheet plan: every page scaled into a cell, tiled and
//! labelled like a shot card. Pure geometry — painting and encoding live in
//! `media.render`'s `layout-export` entry.
//!
//! The geometry is absorbed value-for-value from the OpenComic core's `sheet`:
//! a fixed 16 px gutter, cells of `round(page × scale).max(1)`, label height
//! `cell_h / 8`, bold page numbers at `(x + 4, y + label)` in ink
//! `(20, 20, 24, 235)` over a `(236, 236, 238)` sheet, and an empty document
//! still producing a one-row sheet.

use geometry::Rgba;
use media_text::FontId;
use media_types::Error;

use crate::{
    model::ComicDoc,
    spec::{MAX_SHEET_SCALE, MIN_SHEET_SCALE},
};

/// Fixed gutter between cells and around the sheet edge.
pub const SHEET_GUTTER: u32 = 16;
/// Sheet background colour.
pub const SHEET_BACKGROUND: Rgba = Rgba([236, 236, 238, 255]);
/// Page-number label colour.
pub const SHEET_LABEL_INK: Rgba = Rgba([20, 20, 24, 235]);
/// Horizontal label offset inside the cell.
pub const SHEET_LABEL_OFFSET_X: f32 = 4.0;
/// Label height is the cell height divided by this.
pub const SHEET_LABEL_DIVISOR: u32 = 8;

/// One tiled page: where its scaled picture goes and what it is labelled.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetCell {
    pub page: usize,
    pub x: u32,
    pub y: u32,
    pub width: u32,
    pub height: u32,
    pub label: String,
}

/// The whole sheet as a paintable plan.
#[derive(Clone, Debug, PartialEq)]
pub struct SheetPlan {
    pub width: u32,
    pub height: u32,
    pub background: Rgba,
    pub cells: Vec<SheetCell>,
    /// Label text size in pixels (the source `cell_h / 8`).
    pub label_size: u32,
    pub label_font: FontId,
    pub label_color: Rgba,
    pub label_offset_x: f32,
}

/// Lays out the sheet. The scale and column count are validated instead of
/// the source's silent clamps.
pub fn sheet_plan(comic: &ComicDoc, scale: f32, cols: usize) -> Result<SheetPlan, Error> {
    if !scale.is_finite() || !(MIN_SHEET_SCALE..=MAX_SHEET_SCALE).contains(&scale) {
        return Err(Error::invalid_input(format!("sheet scale {scale}: must be finite and within {MIN_SHEET_SCALE}..={MAX_SHEET_SCALE}")));
    }
    if cols < 1 {
        return Err(Error::invalid_input("sheet cols must be at least 1"));
    }
    let cell_w = (comic.width as f32 * scale).round().max(1.0) as u32;
    let cell_h = (comic.height as f32 * scale).round().max(1.0) as u32;
    let rows = if comic.pages.is_empty() { 1 } else { (comic.pages.len() + cols - 1) / cols };
    let cells: Vec<SheetCell> = (0..comic.pages.len())
        .map(|index| {
            let col = (index % cols) as u32;
            let row = (index / cols) as u32;
            SheetCell {
                page: index,
                x: SHEET_GUTTER + col * (cell_w + SHEET_GUTTER),
                y: SHEET_GUTTER + row * (cell_h + SHEET_GUTTER),
                width: cell_w,
                height: cell_h,
                label: (index + 1).to_string(),
            }
        })
        .collect();
    Ok(SheetPlan {
        width: SHEET_GUTTER * (cols as u32 + 1) + cell_w * cols as u32,
        height: SHEET_GUTTER * (rows as u32 + 1) + cell_h * rows as u32,
        background: SHEET_BACKGROUND,
        cells,
        label_size: cell_h / SHEET_LABEL_DIVISOR,
        label_font: FontId::Bold,
        label_color: SHEET_LABEL_INK,
        label_offset_x: SHEET_LABEL_OFFSET_X,
    })
}

