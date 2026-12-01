//! Vector export: the authoritative vector-plus-raster-plus-codec composition.
//!
//! A document is normalized by `media.vector`, then driven through exactly
//! one of two encoders over the same [`NormDoc`]: the raster path paints it
//! with `media.raster` into `media.image` storage and encodes a PNG through
//! `media.codec`, the vector path encodes SVG through the codec's `svg`
//! feature. Because both readings consume the one resolved model, the
//! OpenPaint baseline's rounded-rect stroke split cannot recur: the raster
//! tessellates the clamped radius while the SVG keeps it as `rx`.
//!
//! File IO is gated behind the `vector-export` feature, mirroring how the
//! scene, sfx and image-pipeline entries gate theirs. Bindings map host
//! values in and results out — the `format` default (PNG) is resolved here,
//! not in the binding.

use std::path::Path;

use geometry::rounded_rect_outline;
use media_image::Frame;
use media_raster::Paint;
use media_types::Error;
use media_vector::{NormDoc, NormGeometry, NormShape, ROUNDED_CORNER_SEGMENTS, VectorDoc};

/// Export format. Absorbed from the OpenPaint binding contract: an absent
/// format means PNG.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VectorFormat {
    Png,
    Svg,
}

impl VectorFormat {
    /// Resolves the host spelling. Anything unknown is an explicit
    /// `invalid_input` error instead of the binding's silent PNG fallback.
    pub fn parse(name: Option<&str>) -> Result<Self, Error> {
        match name {
            None | Some("png") => Ok(Self::Png),
            Some("svg") => Ok(Self::Svg),
            Some(other) => Err(Error::invalid_input(format!("vector export: unknown format '{other}'"))),
        }
    }

    /// The stable spelling, the same as the serde discriminant.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Png => "png",
            Self::Svg => "svg",
        }
    }
}

/// Facts about a finished vector export run.
#[derive(serde::Serialize)]
pub struct ExportedVector {
    pub out: String,
    pub format: &'static str,
    pub bytes: u64,
}

/// Paints the normalized document through `media.raster` into RGBA8 storage.
///
/// This is the raster half of the shared-representation contract: every
/// geometry decision already happened in `normalize`, so this function only
/// dispatches resolved primitives onto the `Paint` trait.
#[must_use]
pub fn render_frame(doc: &NormDoc) -> Frame {
    let mut frame = Frame::new(doc.width, doc.height);
    frame.fill(doc.background);
    for layer in &doc.layers {
        for shape in &layer.shapes {
            paint_shape(&mut frame, shape);
        }
    }
    frame
}

fn paint_shape(frame: &mut Frame, shape: &NormShape) {
    match &shape.geometry {
        NormGeometry::Outline { points, closed } => {
            let mut outline = points.clone();
            if *closed && outline.len() >= 2 {
                outline.push(outline[0]);
            }
            if outline.len() < 2 {
                return;
            }
            if let Some(color) = shape.fill {
                frame.fill_polygon(&outline, color, false);
            }
            if let Some(color) = shape.stroke {
                frame.stroke_polyline(&outline, shape.width, color, 1.0, false);
            }
        }
        NormGeometry::RoundRect { origin, size, radius } => {
            if let Some(color) = shape.fill {
                if *radius > 0.0 {
                    frame.round_rect(origin[0], origin[1], size[0], size[1], *radius, color);
                }
                else {
                    frame.rect(origin[0], origin[1], size[0], size[1], color);
                }
            }
            if let Some(color) = shape.stroke {
                // The deliberate correction: the stroked boundary is the same
                // rounded outline the SVG `rx` describes, not the sharp
                // four-edge polyline the source raster path used.
                let outline = rounded_rect_outline(*origin, *size, *radius, ROUNDED_CORNER_SEGMENTS);
                frame.stroke_polyline(&outline, shape.width, color, 1.0, false);
            }
        }
        NormGeometry::Disc { center, radius } => {
            if let Some(color) = shape.fill {
                frame.circle(center[0], center[1], *radius, color, None);
            }
            if let Some(color) = shape.stroke {
                frame.circle(center[0], center[1], *radius, color, Some(shape.width));
            }
        }
    }
}

/// Normalizes `doc` and exports it as `format` to `out`, creating the output
/// directory.
pub fn write_vector(doc: &VectorDoc, out: &Path, format: VectorFormat) -> Result<ExportedVector, Error> {
    write_normalized(&doc.normalize(), out, format)
}

/// Exports an already-normalized document. Hosts that normalize once and
/// encode both artifacts call this directly.
pub fn write_normalized(doc: &NormDoc, out: &Path, format: VectorFormat) -> Result<ExportedVector, Error> {
    if let Some(parent) = out.parent() {
        if !parent.as_os_str().is_empty() {
            std::fs::create_dir_all(parent)?;
        }
    }
    match format {
        VectorFormat::Svg => {
            media_codec::write_svg(doc, out)?;
        }
        VectorFormat::Png => {
            let frame = render_frame(doc);
            media_codec::write_png(out, frame.width, frame.height, &frame.pixels)?;
        }
    }
    let bytes = std::fs::metadata(out).map(|m| m.len()).unwrap_or(0);
    Ok(ExportedVector { out: out.display().to_string(), format: format.as_str(), bytes })
}

