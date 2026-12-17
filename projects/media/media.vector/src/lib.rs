//! Vector drawing: a document is a size plus layers of paths and shapes.
//!
//! The semantics were absorbed from the OpenPaint core (Apache-2.0,
//! © OpenPaint Authors) with the values preserved. Two corrections are
//! deliberate and contract-level:
//! - a malformed hex colour is an explicit [`media_types::Error::invalid_input`]
//!   instead of the binding layer's silent drop of the paint;
//! - both export paths are driven by one [`norm::NormDoc`], so the rounded-rect
//!   stroke, closure handling, transparency, layer order and hidden layers can
//!   no longer disagree between the raster preview and the SVG artifact.
//!
//! Ownership boundaries:
//! - this crate owns the document model ([`doc`]), the host input contract
//!   ([`input`]) and the normalized drawing representation ([`norm`]);
//! - path math (`smooth_polyline`, `rounded_rect_outline`) lives in
//!   `geometry.types`, the shared geometric truth both encoders read;
//! - painting pixels lives in `media.raster` and is driven from `NormDoc` by
//!   the `media.render` `vector-export` entry; nothing here touches pixels;
//! - SVG encoding lives here in [`svg`](mod@svg) because it presents the same
//!   `NormDoc` the raster lowering paints; no codec crate owns it.
//!
//! ```rust
//! use geometry::Rgba;
//! use media_vector::{NormGeometry, Shape, VectorDoc};
//!
//! let mut doc = VectorDoc::new(128, 96, Rgba([12, 16, 30, 255]));
//! doc.add_layer("ink");
//! doc.add_shape(0, Shape::circle([64.0, 48.0], 20.0).filled(Rgba([255, 200, 120, 255])));
//! let norm = doc.normalize();
//! let NormGeometry::Disc { center, radius } = norm.layers[0].shapes[0].geometry
//! else {
//!     panic!("a circle normalizes to a disc");
//! };
//! assert_eq!((center, radius), ([64.0, 48.0], 20.0));
//! ```
#![warn(missing_docs)]

pub mod doc;
pub mod input;
pub mod norm;
pub mod svg;

pub use doc::{Shape, VectorDoc, VectorLayer};
pub use svg::{to_svg_string, write_svg};
// The value types that appear in the public surface, re-exported so encoders
// and hosts can name a paint without importing `geometry` themselves.
pub use geometry::{Rgba, Vec2};
pub use input::{DEFAULT_BACKGROUND, DEFAULT_LAYER_NAME, DEFAULT_STROKE_WIDTH, LayerSpec, ShapeSpec, VectorSpec};
pub use norm::{MIN_LAYER_OPACITY, NormDoc, NormGeometry, NormLayer, NormShape, ROUNDED_CORNER_SEGMENTS, SMOOTH_SEGMENTS, normalize};

impl VectorDoc {
    /// Resolves the document into the shared normalized representation both
    /// the SVG encoder and the raster lowering consume.
    #[must_use]
    pub fn normalize(&self) -> NormDoc {
        norm::normalize(self)
    }
}

