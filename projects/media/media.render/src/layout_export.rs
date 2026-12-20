//! Layout export: the authoritative layout-plus-raster-plus-text-plus-codec
//! composition.
//!
//! A [`media_layout::ComicSpec`] resolves through `media.layout` into the
//! document model, a page plan or a contact-sheet plan is built with explicit
//! font and image resources, the plan is lowered through `media.raster` and
//! the `paint` layer of `media.text`, and the frame is encoded through
//! `media.codec` as PNG. The page and the overview are the two artifacts of
//! one deterministic pipeline: same spec, same font bytes, same image bytes,
//! same pixels, byte for byte.
//!
//! File IO and font decoding are gated behind the `layout-export` feature,
//! mirroring the scene, sfx, image-pipeline, vector-export and voxel-export
//! entries. Resources are always explicit inputs: this entry never probes a
//! system path for fonts and never opens a panel image by itself — hosts
//! inject font bytes and an [`media_layout::ImageStore`] (the codec-backed
//! [`MediaImages`] is provided for path-style artwork).

use std::{collections::HashMap, path::Path, rc::Rc};

use media_codec::{DecodeLimits, MediaLibrary};
use media_image::{Bitmap, Frame};
use media_layout::{
    BookSpread, ComicDoc, ComicSpec, DrawOp, ImageStore, PagePlan, SheetPlan, SpreadPlan, book_spreads, page_plan, sheet_plan, spread_plan,
};
use media_raster::Paint;
use media_text::Fonts;
use media_types::Error;

/// Explicit font bytes for the three roles `media.text` rasterizes through.
/// There is no discovery and no default: a host that wants system fonts reads
/// the files itself and passes the bytes here.
#[derive(Clone, Copy, Debug)]
pub struct FontAssets<'a> {
    pub regular: &'a [u8],
    pub bold: &'a [u8],
    pub mono: &'a [u8],
}

/// Everything the pipeline pulls from the host: font bytes and an image store.
pub struct LayoutAssets<'a> {
    pub fonts: FontAssets<'a>,
    pub images: &'a mut dyn ImageStore,
}

/// An [`ImageStore`] over the codec's [`MediaLibrary`]: panel image keys are
/// file paths decoded through the host codecs, cached per store, and a
/// missing or undecodable resource fails the whole page with the source's
/// `image {path}: …` message shape.
pub struct MediaImages<'a> {
    library: &'a mut MediaLibrary,
    limits: DecodeLimits,
    cache: HashMap<String, Rc<Bitmap>>,
}

impl<'a> MediaImages<'a> {
    /// Wraps a library with the unbounded decode budget, matching the
    /// historical per-render `MediaLibrary` behaviour.
    #[must_use]
    pub fn new(library: &'a mut MediaLibrary) -> Self {
        Self::with_limits(library, DecodeLimits::unbounded())
    }

    #[must_use]
    pub fn with_limits(library: &'a mut MediaLibrary, limits: DecodeLimits) -> Self {
        Self { library, limits, cache: HashMap::new() }
    }
}

impl ImageStore for MediaImages<'_> {
    fn resolve(&mut self, key: &str) -> Result<&Bitmap, Error> {
        if !self.cache.contains_key(key) {
            let bitmap = self.library.image(key, self.limits).map_err(|e| Error::io(format!("image {key}: {e}")))?;
            self.cache.insert(key.to_string(), bitmap);
        }
        Ok(&self.cache[key])
    }
}

/// Facts about a finished layout export run.
#[derive(Debug, data_model::ToData)]
pub struct ExportedPage {
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

/// Lowers one page plan through `media.raster` and `media.text`.
///
/// Every sizing, anchoring and tail decision already happened in the
/// `media.layout` plan, so this function only dispatches resolved operations
/// onto the `Paint` trait and the line drawer, exactly as the absorbed paint
/// loops did.
pub fn render_page(plan: &PagePlan, fonts: &mut Fonts, images: &mut dyn ImageStore) -> Result<Frame, Error> {
    let mut frame = Frame::new(plan.width, plan.height);
    frame.fill(plan.background);
    for op in &plan.ops {
        match op {
            DrawOp::FillRect { rect, color } => frame.rect(rect[0], rect[1], rect[2], rect[3], *color),
            DrawOp::FillRoundRect { rect, radius, color } => frame.round_rect(rect[0], rect[1], rect[2], rect[3], *radius, *color),
            DrawOp::StrokePolyline { points, width, color } => frame.stroke_polyline(points, *width, *color, 1.0, false),
            DrawOp::FillPolygon { points, color } => frame.fill_polygon(points, *color, false),
            DrawOp::Image { key, rect, fit } => {
                let bitmap = images.resolve(key)?;
                frame.draw_bitmap(bitmap, rect[0], rect[1], rect[2], rect[3], *fit, 1.0, 0.0);
            }
            DrawOp::TextLine { text, x, baseline, size, font, color } => fonts.draw_line(&mut frame, text, *x, *baseline, *size, *font, *color),
        }
    }
    Ok(frame)
}

/// Paints the whole contact sheet: each cell renders its page through the
/// same plan-and-lower path, scaled into the cell and labelled like the
/// source shot card.
pub fn render_overview(comic: &ComicDoc, plan: &SheetPlan, fonts: &mut Fonts, images: &mut dyn ImageStore) -> Result<Frame, Error> {
    let mut sheet = Frame::new(plan.width, plan.height);
    sheet.fill(plan.background);
    for cell in &plan.cells {
        let page = page_plan(comic, cell.page, fonts, images)?;
        let frame = render_page(&page, fonts, images)?;
        let bitmap = Bitmap::new(frame.width, frame.height, frame.pixels);
        sheet.draw_bitmap(&bitmap, cell.x as f32, cell.y as f32, cell.width as f32, cell.height as f32, media_image::Fit::Stretch, 1.0, 0.0);
        fonts.draw_line(
            &mut sheet,
            &cell.label,
            cell.x as f32 + plan.label_offset_x,
            cell.y as f32 + plan.label_size as f32,
            plan.label_size as f32,
            plan.label_font,
            plan.label_color,
        );
    }
    Ok(sheet)
}

/// Resolves the spec, builds the page plan and writes one PNG.
///
/// The input contract is validated before any font byte is parsed, so a
/// malformed colour reports as `invalid_input` regardless of the assets.
pub fn write_page(spec: &ComicSpec, page: usize, assets: &mut LayoutAssets, out: &Path) -> Result<ExportedPage, Error> {
    let comic = spec.resolve()?;
    let mut fonts = Fonts::from_bytes(assets.fonts.regular, assets.fonts.bold, assets.fonts.mono)?;
    let plan = page_plan(&comic, page, &mut fonts, &mut *assets.images)?;
    let frame = render_page(&plan, &mut fonts, &mut *assets.images)?;
    let bytes = export_png(&frame, out)?;
    Ok(ExportedPage { out: out.display().to_string(), width: frame.width, height: frame.height, bytes })
}

/// Resolves the spec, lays out the numbered overview and writes one PNG.
pub fn write_overview(spec: &ComicSpec, scale: f32, cols: usize, assets: &mut LayoutAssets, out: &Path) -> Result<ExportedPage, Error> {
    let comic = spec.resolve()?;
    let plan = sheet_plan(&comic, scale, cols)?;
    let mut fonts = Fonts::from_bytes(assets.fonts.regular, assets.fonts.bold, assets.fonts.mono)?;
    let frame = render_overview(&comic, &plan, &mut fonts, &mut *assets.images)?;
    let bytes = export_png(&frame, out)?;
    Ok(ExportedPage { out: out.display().to_string(), width: frame.width, height: frame.height, bytes })
}

/// Paints a two-page spread: both pages at native size, one gutter apart.
///
/// The plan decides the canvas and page origins, so this lowering only renders
/// each page through the same plan-and-lower path a single page uses.
pub fn render_spread(comic: &ComicDoc, plan: &SpreadPlan, fonts: &mut Fonts, images: &mut dyn ImageStore) -> Result<Frame, Error> {
    let mut frame = Frame::new(plan.width, plan.height);
    frame.fill(plan.background);
    for slot in &plan.pages {
        let page = page_plan(comic, slot.page, fonts, images)?;
        let rendered = render_page(&page, fonts, images)?;
        let bitmap = Bitmap::new(rendered.width, rendered.height, rendered.pixels);
        frame.draw_bitmap(&bitmap, slot.x as f32, 0.0, rendered.width as f32, rendered.height as f32, media_image::Fit::Stretch, 1.0, 0.0);
    }
    Ok(frame)
}

/// Resolves the spec, lays out the facing pages and writes one PNG.
pub fn write_spread(
    spec: &ComicSpec,
    left: usize,
    right: Option<usize>,
    gutter: u32,
    assets: &mut LayoutAssets,
    out: &Path,
) -> Result<ExportedPage, Error> {
    let comic = spec.resolve()?;
    let plan = spread_plan(&comic, left, right, gutter)?;
    let mut fonts = Fonts::from_bytes(assets.fonts.regular, assets.fonts.bold, assets.fonts.mono)?;
    let frame = render_spread(&comic, &plan, &mut fonts, &mut *assets.images)?;
    let bytes = export_png(&frame, out)?;
    Ok(ExportedPage { out: out.display().to_string(), width: frame.width, height: frame.height, bytes })
}

/// Facts about one written spread of a book.
#[derive(Debug, data_model::ToData)]
pub struct BookSpreadFile {
    pub index: usize,
    pub left: usize,
    pub right: Option<usize>,
    pub out: String,
    pub width: u32,
    pub height: u32,
    pub bytes: u64,
}

/// Facts about a finished book run: the directory and one file per spread.
#[derive(Debug, data_model::ToData)]
pub struct BookExport {
    pub out: String,
    pub spreads: Vec<BookSpreadFile>,
}

/// Writes every spread of the book in reading order, one PNG per spread.
///
/// The document is resolved once and the fonts are parsed once; only the
/// per-page plans differ, so a whole book costs one spec resolution. File
/// names are fixed as `spread-000.png`, `spread-001.png`, … so a host can
/// rebuild the sequence from the report without guessing.
pub fn write_book(spec: &ComicSpec, gutter: u32, cover_solo: bool, assets: &mut LayoutAssets, out_dir: &Path) -> Result<BookExport, Error> {
    let comic = spec.resolve()?;
    let spreads = book_spreads(comic.pages.len(), cover_solo)?;
    let mut fonts = Fonts::from_bytes(assets.fonts.regular, assets.fonts.bold, assets.fonts.mono)?;
    std::fs::create_dir_all(out_dir)?;
    let mut files = Vec::with_capacity(spreads.len());
    for spread in &spreads {
        let file = write_book_spread(&comic, spread, gutter, &mut fonts, &mut *assets.images, out_dir)?;
        files.push(file);
    }
    Ok(BookExport { out: out_dir.display().to_string(), spreads: files })
}

fn write_book_spread(
    comic: &ComicDoc,
    spread: &BookSpread,
    gutter: u32,
    fonts: &mut Fonts,
    images: &mut dyn ImageStore,
    out_dir: &Path,
) -> Result<BookSpreadFile, Error> {
    let plan = spread_plan(comic, spread.left, spread.right, gutter)?;
    let frame = render_spread(comic, &plan, fonts, images)?;
    let path = out_dir.join(format!("spread-{:03}.png", spread.index));
    let bytes = export_png(&frame, &path)?;
    Ok(BookSpreadFile {
        index: spread.index,
        left: spread.left,
        right: spread.right,
        out: path.display().to_string(),
        width: frame.width,
        height: frame.height,
        bytes,
    })
}

fn export_png(frame: &Frame, out: &Path) -> Result<u64, Error> {
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    crate::write_png_file(out, frame.width, frame.height, &frame.pixels)?;
    Ok(std::fs::metadata(out).map(|m| m.len()).unwrap_or(0))
}
