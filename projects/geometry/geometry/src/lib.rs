//! Geometry facade.
//!
//! This crate only re-exports: value types live in `geometry.types` and motion
//! curves in `geometry.motion`.
#![warn(missing_docs)]

pub use geometry_motion as motion;
pub use geometry_types as types;

pub use geometry_motion::{CameraKey, CameraPose, Ease, apply, camera_at, fade};
pub use geometry_types::{
    AXIS_FORWARD, AXIS_RIGHT, AXIS_UP, Aabb3, Affine2, Affine3, Camera, LinearRgb, MILLIMETRES_PER_METRE, Mat3, Plane, Quat, Ray3, Rect, Rgba, Size,
    Vec2, Vec3, add3, centroid, cross3, distance, distance3, dot3, length3, lerp, lerp3, linear_to_srgb, max3, min3, morph_polyline, mul3, normalize3,
    parse, parse_or, point_in_polygon, resample_polyline, rounded_rect_outline, scale3, smooth_polyline, srgb_to_linear, sub3,
};
