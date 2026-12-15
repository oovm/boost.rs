//! The isometric preview plan.
//!
//! A fixed `2:1` isometric projection: one unit right-down, one unit
//! left-down, one unit up. Faces are ordered back to front by mean depth,
//! so painting them in plan order needs no z-buffer. This module owns the
//! projection, the fit into the frame, the depth sort and the shading call;
//! it never touches pixels — `media.render`'s `voxel-export` entry paints
//! the plan through `media.raster`.
//!
//! The sort is a stable sort over the deterministic face list, so the same
//! grid always produces the same plan, polygon for polygon.

use geometry::Rgba;

use crate::{
    mesh::{Face, VoxelGrid, faces},
    shade::Shading,
};

/// One quad in frame coordinates, ready to paint.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PreviewPolygon {
    pub points: [[f32; 2]; 4],
    pub color: Rgba,
}

/// The whole preview: a background plus polygons in draw order.
#[derive(Clone, Debug, PartialEq)]
pub struct VoxelPreview {
    pub width: u32,
    pub height: u32,
    pub background: Rgba,
    pub polygons: Vec<PreviewPolygon>,
}

/// The fixed 2:1 isometric projection of a world corner.
#[must_use]
pub fn project(corner: [f32; 3]) -> [f32; 2] {
    [(corner[0] - corner[2]) * 0.5, (corner[0] + corner[2]) * 0.25 - corner[1] * 0.5]
}

/// The projected depth of a face: the mean of `(x + z - y)` over its four
/// corners. Lower draws first (back to front).
#[must_use]
pub fn depth(face: &Face) -> f32 {
    face.corners.iter().map(|c| c[0] + c[2] - c[1]).sum::<f32>() / 4.0
}

/// 一个面的预览颜色：自发光面保持原色，其余按阴影预设调光。
///
/// 两条路径都把 alpha 强制为 255，与预览「不透明图像」的既有合同一致。
#[must_use]
pub fn paint_face(face: &Face, shading: Shading) -> Rgba {
    let color = if face.emit { face.color } else { shading.paint(face.direction, face.color) };
    Rgba([color.0[0], color.0[1], color.0[2], 255])
}

/// Builds the draw-ordered preview plan for `grid`.
///
/// The projected bounds are fitted into the frame with a `0.9` margin on
/// both axes, keeping the smaller scale, and centred; a degenerate span is
/// clamped to `0.001` exactly as the source did. An empty grid yields a
/// background-only plan.
#[must_use]
pub fn preview(grid: &VoxelGrid, width: u32, height: u32, background: Rgba, shading: Shading) -> VoxelPreview {
    let quads = faces(grid);
    if quads.is_empty() {
        return VoxelPreview { width, height, background, polygons: Vec::new() };
    }

    let mut min = [f32::MAX; 2];
    let mut max = [f32::MIN; 2];
    let mut projected: Vec<(f32, [[f32; 2]; 4], Rgba)> = Vec::with_capacity(quads.len());
    for face in &quads {
        let mut points = [[0.0f32; 2]; 4];
        let face_depth = depth(face);
        for (slot, corner) in face.corners.iter().enumerate() {
            let point = project(*corner);
            points[slot] = point;
            min[0] = min[0].min(point[0]);
            min[1] = min[1].min(point[1]);
            max[0] = max[0].max(point[0]);
            max[1] = max[1].max(point[1]);
        }
        projected.push((face_depth, points, paint_face(face, shading)));
    }

    let span_x = (max[0] - min[0]).max(0.001);
    let span_y = (max[1] - min[1]).max(0.001);
    let scale = ((width as f32 * 0.9) / span_x).min((height as f32 * 0.9) / span_y);
    let offset_x = (width as f32 - span_x * scale) * 0.5 - min[0] * scale;
    let offset_y = (height as f32 - span_y * scale) * 0.5 - min[1] * scale;

    projected.sort_by(|a, b| a.0.partial_cmp(&b.0).unwrap_or(std::cmp::Ordering::Equal));
    let polygons = projected
        .into_iter()
        .map(|(_, points, color)| PreviewPolygon {
            points: points.map(|point| [point[0] * scale + offset_x, point[1] * scale + offset_y]),
            color,
        })
        .collect();
    VoxelPreview { width, height, background, polygons }
}
