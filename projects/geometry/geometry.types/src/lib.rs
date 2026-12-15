//! Geometry value types shared by every media crate.
//!
//! Nothing here rasterizes, allocates frames or talks to a device: this crate
//! owns the meaning of points, colors, transforms and cameras so that scene
//! data, raster backends and downstream products agree on the same math.
#![warn(missing_docs)]

pub mod color;
pub mod geom;
pub mod path;
pub mod transform;

pub use color::{LinearRgb, Rgba, linear_to_srgb, parse, parse_or, srgb_to_linear};
pub use geom::{Rect, Size, Vec2, distance, lerp};
pub use path::{centroid, morph_polyline, point_in_polygon, resample_polyline, rounded_rect_outline, smooth_polyline};
pub use transform::{Affine2, Camera};
