//! Sparkle 几何库（无游戏语义）。
//!
//! 2D：[`Vec2`] / [`Rect`] 定义在 `sparkle-types`（含固有向量运算）；本包 提供形状、变换与相交。
//! 3D：[`Vec3`] / [`Mat4`] / [`Quat`] / [`Trs`] / [`Aabb3`] / [`Ray3`] 供渲染与体素局部坐标共用。

#![forbid(missing_docs)]
mod aabb3;
mod circle;
mod collide;
mod line;
mod mat4;
mod periodic;
mod polygon;
mod quat;
mod ray3;
mod sweep3;
mod transform;
mod trs;
mod vec3;

pub use aabb3::Aabb3;
pub use circle::Circle;
pub use collide::{ClosestPoint, aabb_aabb, circle_aabb, circle_circle, point_in_aabb, point_in_circle, ray_circle, segment_segment};
pub use line::{LineSegment, Ray};
pub use mat4::Mat4;
pub use periodic::{PeriodSize, PeriodicAxes, floor_mod, normalize_position, periodic_distance, shortest_delta, shortest_delta_1d};
pub use polygon::Polygon;
pub use quat::Quat;
pub use ray3::{Ray3, VoxelHit, ray_aabb, ray_voxel, ray_voxel_dda};
pub use sparkle_types::{Rect, Vec2};
pub use sweep3::{SweepHit, aabb_sweep, aabb_sweep_resolve};
pub use transform::Transform2;
pub use trs::Trs;
pub use vec3::Vec3;
