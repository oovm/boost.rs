//! Canvas building blocks shared by drawing tools.
//!
//! A canvas is a size plus an ordered layer stack; a brush is a soft round stamp
//! plus a flow; [`ImageDoc`] adds the bitmap document on top: canvas size,
//! background and the image-placement rule. Tools and UI stay out — the
//! products (`OpenPaint`, `OpenPhoto`, `OpenPixel`, `OpenVoxel`) own their
//! specific document shapes and use these pieces to composite and to paint.
//!
//! ```rust
//! use geometry::Rgba;
//! use media_canvas::{Brush, BrushMode, LayerStack};
//!
//! let mut stack = LayerStack::new(64, 64);
//! let index = stack.add_layer("ink");
//! let brush = Brush::round(6.0, Rgba([255, 255, 255, 255]));
//! let frame = stack.layer_mut(index).unwrap();
//! brush.stroke(frame, &[[8.0, 32.0], [56.0, 32.0]]);
//! let composed = stack.composite(Rgba([0, 0, 0, 255]));
//! assert_eq!(composed.width, 64);
//! ```
#![warn(missing_docs)]

pub mod brush;
pub mod doc;
pub mod layer;
pub mod replay;
pub mod selection;

pub use brush::{Brush, BrushMode, validate_pressures};
pub use doc::ImageDoc;
pub use layer::{BlendMode, Layer, LayerStack};
pub use replay::{BrushModeSpec, BrushSpec, LayerBlendSpec, LayerSpec, MAX_REPLAY_LAYERS, MAX_REPLAY_STROKES, StrokeRecord, StrokeTimeline};
pub use selection::{MAX_FEATHER, MAX_MORPH, Selection, SelectionOpKind, SelectionOpSpec, SelectionShape, SelectionSpec};
