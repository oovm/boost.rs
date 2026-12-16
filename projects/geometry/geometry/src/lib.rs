//! Geometry facade.
//!
//! This crate only re-exports: value types live in `geometry.types` and motion
//! curves in `geometry.motion`.
#![warn(missing_docs)]

pub use geometry_motion as motion;
pub use geometry_types as types;

pub use geometry_motion::{CameraKey, CameraPose, Ease, apply, camera_at, fade};
pub use geometry_types::{
    Affine2, Affine3, Camera, LinearRgb, Mat3, Plane, Quat, Ray3, Rect, Rgba, Size, Vec2, Vec3, Aabb3, centroid, distance, linear_to_srgb, lerp,
    morph_polyline, parse, parse_or, point_in_polygon, resample_polyline, rounded_rect_outline, smooth_polyline, srgb_to_linear,
};
