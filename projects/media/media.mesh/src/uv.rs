//! UV 接缝、分岛与投影展开。
//!
//! 展开只做一件事：沿接缝把网格分成岛，每个岛按自己的主导方向做平面投影，
//! 再把岛打进单位方框。它不求解最小拉伸，也不迭代松弛——弯曲的岛会被压平并
//! 产生重叠，所以 [`UvReport`] 必须如实报出重叠格、朝向相反的面和越界角点，
//! 让人先补接缝或手工修正，而不是把一张折起来的图当成功。
//!
//! UV 存在面角上：接缝两侧的同一个顶点各有一份坐标，这正是接缝的意义。

use std::collections::{BTreeMap, BTreeSet};

use geometry::{Vec3, cross3, dot3, normalize3, scale3, sub3};
use media_types::Error;

use crate::{CornerUv, FaceId, Mesh, VertexId};

/// 展开参数。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct UnwrapOptions {
    /// 岛与岛之间的留白，按目标分辨率的像素计。
    pub padding: f32,
    /// 用于换算留白的分辨率；也决定重叠采样的格数。
    pub resolution: u32,
}

impl Default for UnwrapOptions {
    fn default() -> Self {
        Self { padding: 4.0, resolution: 1024 }
    }
}

/// 一次展开或一次 UV 检查的结果。
///
/// `missing` 是按面统计的：一个面只要有一个角没有 UV 就整面算缺失，
/// 因为半张面无法正确采样。
#[derive(Clone, Debug, Default, PartialEq)]
pub struct UvReport {
    /// 岛的数量。
    pub islands: usize,
    /// 面的总数。
    pub faces: usize,
    /// 缺 UV 的面。
    pub missing: Vec<FaceId>,
    /// UV 落到 [0, 1] 之外的角点数。
    pub outside: usize,
    /// 法线与所在岛主导方向相反的面；这些面在图上会翻面。
    pub flipped: Vec<FaceId>,
    /// 在 `resolution` 网格上被两个以上面同时占用的格数。
    pub overlap_cells: usize,
    /// 重叠采样用的分辨率。
    pub resolution: u32,
}

impl Mesh {
    /// 沿接缝把面分成连通岛，按每个岛的首个面 id 排序。
    #[must_use]
    pub fn uv_islands(&self) -> Vec<Vec<FaceId>> {
        let seams: BTreeSet<_> = self.seams().iter().copied().collect();
        let mut parent: BTreeMap<u32, u32> = self.faces().map(|face| (face.id.0, face.id.0)).collect();
        let mut by_edge: BTreeMap<(u32, u32), Vec<u32>> = BTreeMap::new();
        for face in self.faces() {
            let loop_ids = &face.vertices;
            for corner in 0..loop_ids.len() {
                let (a, b) = (loop_ids[corner].0, loop_ids[(corner + 1) % loop_ids.len()].0);
                let key = if a < b { (a, b) } else { (b, a) };
                by_edge.entry(key).or_default().push(face.id.0);
            }
        }
        for ((a, b), faces) in &by_edge {
            let edge = crate::Edge::new(VertexId(*a), VertexId(*b));
            if faces.len() != 2 || seams.contains(&edge) {
                continue;
            }
            let (left, right) = (root(&mut parent, faces[0]), root(&mut parent, faces[1]));
            if left != right {
                parent.insert(right, left);
            }
        }
        let mut islands: BTreeMap<u32, Vec<FaceId>> = BTreeMap::new();
        let ids: Vec<u32> = parent.keys().copied().collect();
        for id in ids {
            let owner = root(&mut parent, id);
            islands.entry(owner).or_default().push(FaceId(id));
        }
        islands.into_values().collect()
    }

    /// 检查当前 UV：缺面、越界、翻面与重叠格。
    ///
    /// # Errors
    /// 空网格没有可报告的内容；这是调用方的错误，不是「零个 UV」。
    pub fn uv_report(&self, resolution: u32) -> Result<UvReport, Error> {
        report(self, resolution.max(1))
    }

    /// 沿接缝展开，把每个岛投进单位方框并写回面角 UV。
    ///
    /// 返回的报表与 [`Mesh::uv_report`] 同义，但重叠是这次展开实际产生的，
    /// 调用方应当先看它再决定是否采用。
    ///
    /// # Errors
    /// 空网格、留白为负、或某个岛没有任何可用的法线。
    pub fn unwrap(&mut self, options: &UnwrapOptions) -> Result<UvReport, Error> {
        if self.face_count() == 0 {
            return Err(Error::invalid_input("unwrap: the mesh has no faces"));
        }
        if !(options.padding.is_finite() && options.padding >= 0.0) {
            return Err(Error::invalid_input(format!("unwrap: padding {} must be zero or more", options.padding)));
        }
        let resolution = options.resolution.max(1);
        let gap = (options.padding / resolution as f32).min(0.2);
        let islands = self.uv_islands();
        let mut planned = Vec::with_capacity(islands.len());
        for island in &islands {
            let normal = island_normal(self, island)
                .ok_or_else(|| Error::invalid_input(format!("unwrap: island at face {} has no usable normal", island[0].0)))?;
            let tangent = island_tangent(self, island, normal)
                .ok_or_else(|| Error::invalid_input(format!("unwrap: island at face {} has no tangent", island[0].0)))?;
            let bitangent = cross3(normal, tangent);
            let mut min = [f32::INFINITY; 2];
            let mut max = [f32::NEG_INFINITY; 2];
            let mut corners = Vec::new();
            for face in island {
                let face = self.face(*face).ok_or_else(|| Error::invalid_input("unwrap: island names a missing face"))?;
                for (index, vertex) in face.vertices.iter().enumerate() {
                    let position =
                        self.position(*vertex).ok_or_else(|| Error::invalid_input(format!("unwrap: missing vertex {}", vertex.0)))?;
                    let uv = [dot3(position, tangent), dot3(position, bitangent)];
                    min = [min[0].min(uv[0]), min[1].min(uv[1])];
                    max = [max[0].max(uv[0]), max[1].max(uv[1])];
                    corners.push((face.id, index, uv));
                }
            }
            planned.push(Planned { corners, min, size: [max[0] - min[0], max[1] - min[1]] });
        }
        // 高的岛先放，结果与面的存储顺序无关。
        planned.sort_by(|left, right| right.size[1].total_cmp(&left.size[1]).then(left.min[0].total_cmp(&right.min[0])));
        let area: f32 = planned.iter().map(|island| (island.size[0] + gap) * (island.size[1] + gap)).sum();
        let shelf_width = area.sqrt().max(1e-6) * 1.05;
        let mut cursor = [0.0f32, 0.0];
        let mut shelf_height = 0.0f32;
        let mut used = [0.0f32, 0.0];
        let mut placed = Vec::with_capacity(planned.len());
        for island in planned {
            if cursor[0] > 0.0 && cursor[0] + island.size[0] > shelf_width {
                cursor = [0.0, cursor[1] + shelf_height + gap];
                shelf_height = 0.0;
            }
            placed.push((cursor, island.min, island.size, island.corners));
            used[0] = used[0].max(cursor[0] + island.size[0]);
            used[1] = used[1].max(cursor[1] + island.size[1]);
            cursor[0] += island.size[0] + gap;
            shelf_height = shelf_height.max(island.size[1]);
        }
        let extent = used[0].max(used[1]).max(1e-6);
        let scale = 1.0 / extent;
        self.clear_corner_uvs();
        for (offset, min, _, corners) in placed {
            for (face, corner, uv) in corners {
                let placed_uv = [(offset[0] + uv[0] - min[0]) * scale, (offset[1] + uv[1] - min[1]) * scale];
                self.set_corner_uv(face, corner, placed_uv)?;
            }
        }
        report(self, resolution)
    }
}

/// 一个岛在打包前算好的投影结果。
struct Planned {
    corners: Vec<(FaceId, usize, [f32; 2])>,
    min: [f32; 2],
    size: [f32; 2],
}

/// 并查集找根，带路径压缩。
fn root(parent: &mut BTreeMap<u32, u32>, id: u32) -> u32 {
    let mut current = id;
    while let Some(next) = parent.get(&current).copied().filter(|next| *next != current) {
        current = next;
    }
    let mut walk = id;
    while let Some(next) = parent.get(&walk).copied().filter(|next| *next != current) {
        parent.insert(walk, current);
        walk = next;
    }
    current
}

/// 岛的面积加权法线；面法线互相抵消时退回到首个有面积的面。
fn island_normal(mesh: &Mesh, island: &[FaceId]) -> Option<Vec3> {
    let mut sum = [0.0f32; 3];
    for face in island {
        if let (Some(normal), Some(area)) = (mesh.face_normal(*face), mesh.face_area(*face)) {
            sum = [sum[0] + normal[0] * area, sum[1] + normal[1] * area, sum[2] + normal[2] * area];
        }
    }
    normalize3(sum).or_else(|| island.iter().find_map(|face| mesh.face_normal(*face)))
}

/// 岛内最长的一条边投到法线平面，作为投影的 u 轴。
fn island_tangent(mesh: &Mesh, island: &[FaceId], normal: Vec3) -> Option<Vec3> {
    let mut best: Option<(f32, Vec3)> = None;
    for face in island {
        let Some(face) = mesh.face(*face)
        else {
            continue;
        };
        for corner in 0..face.vertices.len() {
            let (Some(a), Some(b)) = (mesh.position(face.vertices[corner]), mesh.position(face.vertices[(corner + 1) % face.vertices.len()]))
            else {
                continue;
            };
            let along = sub3(b, a);
            let projected = sub3(along, scale3(normal, dot3(along, normal)));
            let length = dot3(projected, projected);
            if length > best.map_or(0.0, |(best, _)| best) {
                best = Some((length, projected));
            }
        }
    }
    best.and_then(|(_, tangent)| normalize3(tangent))
}

/// 统计一次 UV 状态里的缺面、越界、翻面与重叠格。
fn report(mesh: &Mesh, resolution: u32) -> Result<UvReport, Error> {
    let islands = mesh.uv_islands();
    let normals: BTreeMap<u32, Vec3> = islands
        .iter()
        .flat_map(|island| {
            let normal = island_normal(mesh, island);
            island.iter().map(move |face| (face.0, normal))
        })
        .filter_map(|(face, normal)| normal.map(|normal| (face, normal)))
        .collect();
    let mut missing = Vec::new();
    let mut outside = 0usize;
    let mut flipped = Vec::new();
    for face in mesh.faces() {
        let complete = (0..face.vertices.len()).all(|corner| mesh.corner_uv(face.id, corner).is_some());
        if !complete {
            missing.push(face.id);
            continue;
        }
        for corner in 0..face.vertices.len() {
            let uv = mesh.corner_uv(face.id, corner).expect("checked just above");
            if !(0.0..=1.0).contains(&uv[0]) || !(0.0..=1.0).contains(&uv[1]) {
                outside += 1;
            }
        }
        if let (Some(normal), Some(master)) = (mesh.face_normal(face.id), normals.get(&face.id.0)) {
            if dot3(normal, *master) < -1e-4 {
                flipped.push(face.id);
            }
        }
    }
    Ok(UvReport {
        islands: islands.len(),
        faces: mesh.face_count(),
        missing,
        outside,
        flipped,
        overlap_cells: overlap(mesh, resolution),
        resolution,
    })
}

/// 按字典序网格采样 UV 三角形，统计被两个以上面占用的格。
fn overlap(mesh: &Mesh, resolution: u32) -> usize {
    let mut cells: BTreeMap<(u32, u32), BTreeSet<u32>> = BTreeMap::new();
    let scale = resolution as f32;
    for face in mesh.faces() {
        let uvs: Vec<[f32; 2]> = (0..face.vertices.len()).filter_map(|corner| mesh.corner_uv(face.id, corner)).collect();
        if uvs.len() != face.vertices.len() || uvs.len() < 3 {
            continue;
        }
        for index in 1..uvs.len() - 1 {
            let triangle = [uvs[0], uvs[index], uvs[index + 1]];
            let min_x = triangle.iter().map(|uv| uv[0]).fold(f32::INFINITY, f32::min).max(0.0);
            let max_x = triangle.iter().map(|uv| uv[0]).fold(f32::NEG_INFINITY, f32::max).min(1.0);
            let min_y = triangle.iter().map(|uv| uv[1]).fold(f32::INFINITY, f32::min).max(0.0);
            let max_y = triangle.iter().map(|uv| uv[1]).fold(f32::NEG_INFINITY, f32::max).min(1.0);
            if !(min_x <= max_x && min_y <= max_y) {
                continue;
            }
            let first_x = (min_x * scale).floor() as u32;
            let last_x = ((max_x * scale).ceil() as u32).min(resolution.saturating_sub(1));
            let first_y = (min_y * scale).floor() as u32;
            let last_y = ((max_y * scale).ceil() as u32).min(resolution.saturating_sub(1));
            for y in first_y..=last_y {
                for x in first_x..=last_x {
                    let centre = [(x as f32 + 0.5) / scale, (y as f32 + 0.5) / scale];
                    if inside(triangle, centre) {
                        cells.entry((x, y)).or_default().insert(face.id.0);
                    }
                }
            }
        }
    }
    cells.values().filter(|owners| owners.len() > 1).count()
}

/// 点是否在 UV 三角形内（含边界）。
fn inside(triangle: [[f32; 2]; 3], point: [f32; 2]) -> bool {
    let sign = |a: [f32; 2], b: [f32; 2], c: [f32; 2]| (a[0] - c[0]) * (b[1] - c[1]) - (b[0] - c[0]) * (a[1] - c[1]);
    let a = sign(point, triangle[0], triangle[1]);
    let b = sign(point, triangle[1], triangle[2]);
    let c = sign(point, triangle[2], triangle[0]);
    let has_negative = a < 0.0 || b < 0.0 || c < 0.0;
    let has_positive = a > 0.0 || b > 0.0 || c > 0.0;
    !(has_negative && has_positive)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Edge;

    fn plane() -> Mesh {
        // 两个并排的四边形，共一条内部边。
        let mut mesh = Mesh::new();
        let points = [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [20.0, 0.0, 0.0], [20.0, 10.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]];
        let ids: Vec<VertexId> = points.iter().map(|point| mesh.add_vertex(*point)).collect();
        mesh.add_face(&[ids[0], ids[1], ids[4], ids[5]]).unwrap();
        mesh.add_face(&[ids[1], ids[2], ids[3], ids[4]]).unwrap();
        mesh
    }

    #[test]
    fn a_plane_unwraps_as_one_island_inside_the_unit_square() {
        let mut mesh = plane();
        let report = mesh.unwrap(&UnwrapOptions::default()).expect("a plane unwraps");
        assert_eq!(report.islands, 1);
        assert_eq!(report.faces, 2);
        assert!(report.missing.is_empty(), "{report:?}");
        assert!(report.flipped.is_empty(), "{report:?}");
        assert_eq!(report.outside, 0, "every corner lands in the unit square");
        assert_eq!(report.overlap_cells, 0, "a flat island cannot overlap itself");
        // The two faces keep their proportions: 20 x 10 becomes 1 x 0.5.
        let uv00 = mesh.corner_uv(FaceId(0), 0).expect("a uv");
        let uv20 = mesh.corner_uv(FaceId(1), 1).expect("a uv");
        assert!((uv00[0] - 0.0).abs() < 1e-5 && (uv00[1] - 0.0).abs() < 1e-5, "{uv00:?}");
        assert!((uv20[0] - 1.0).abs() < 1e-5, "the far corner fills the square: {uv20:?}");
        let uv10 = mesh.corner_uv(FaceId(0), 1).expect("a uv");
        assert!((uv10[0] - 0.5).abs() < 1e-5, "the middle vertex sits halfway: {uv10:?}");
    }

    #[test]
    fn a_closed_box_without_seams_reports_its_overlap_instead_of_hiding_it() {
        let mut mesh = Mesh::boxy([10.0, 10.0, 10.0]);
        let options = UnwrapOptions { resolution: 128, ..UnwrapOptions::default() };
        let report = mesh.unwrap(&options).expect("a box still unwraps");
        assert_eq!(report.islands, 1, "nothing cuts a closed box into islands");
        assert!(report.overlap_cells > 0, "six faces pressed onto one plane must overlap: {report:?}");
        // Cutting every edge gives six independent quads and no fold.
        let edges = mesh.edges();
        mesh.mark_seams(&edges).expect("seams on every edge");
        let report = mesh.unwrap(&options).expect("a cut box unwraps");
        assert_eq!(report.islands, 6, "each face is its own island");
        assert_eq!(report.overlap_cells, 0, "separate islands are packed apart: {report:?}");
        assert!(report.flipped.is_empty());
    }

    #[test]
    fn a_seam_inside_a_plane_splits_it_into_two_islands() {
        let mut mesh = plane();
        mesh.mark_seams(&[Edge::new(VertexId(1), VertexId(4))]).expect("the shared edge");
        let report = mesh.unwrap(&UnwrapOptions::default()).expect("a cut plane unwraps");
        assert_eq!(report.islands, 2);
        assert!(mesh.corner_uv(FaceId(0), 0).is_some());
        // The same vertex now carries two different UVs, one per side.
        let left = mesh.corner_uv(FaceId(0), 1).expect("left side");
        let right = mesh.corner_uv(FaceId(1), 0).expect("right side");
        assert!(left != right, "a seam lets one vertex hold two coordinates: {left:?} {right:?}");
    }

    #[test]
    fn uv_writes_and_seams_are_validated() {
        let mut mesh = plane();
        let error = mesh.set_corner_uv(FaceId(9), 0, [0.0, 0.0]).expect_err("no such face");
        assert!(error.message.contains("no face"), "{}", error.message);
        let error = mesh.set_corner_uv(FaceId(0), 9, [0.0, 0.0]).expect_err("no such corner");
        assert!(error.message.contains("corners"), "{}", error.message);
        let error = mesh.set_corner_uv(FaceId(0), 0, [f32::NAN, 0.0]).expect_err("not finite");
        assert!(error.message.contains("finite"), "{}", error.message);
        let error = mesh.mark_seams(&[Edge::new(VertexId(1), VertexId(1))]).expect_err("a loop edge");
        assert!(error.message.contains("different"), "{}", error.message);
        let error = mesh.mark_seams(&[Edge::new(VertexId(1), VertexId(99))]).expect_err("a missing vertex");
        assert!(error.message.contains("missing vertex"), "{}", error.message);
        mesh.set_corner_uv(FaceId(0), 0, [0.25, 0.5]).expect("a uv");
        assert_eq!(mesh.corner_uv(FaceId(0), 0), Some([0.25, 0.5]));
        mesh.validate().expect("the mesh stays valid");
    }

    #[test]
    fn deleting_a_face_or_vertex_drops_its_uv_and_seams() {
        let mut mesh = plane();
        mesh.unwrap(&UnwrapOptions::default()).expect("unwrap");
        mesh.mark_seams(&[Edge::new(VertexId(1), VertexId(4))]).expect("a seam");
        mesh.remove_face(FaceId(1));
        assert!(mesh.corner_uvs().iter().all(|sample| sample.face == FaceId(0)), "the removed face took its uvs");
        mesh.remove_vertex(VertexId(1));
        assert!(mesh.corner_uvs().is_empty(), "the remaining face used the vertex, so its uvs went too");
        assert!(mesh.seams().is_empty(), "a seam cannot outlive a vertex");
        mesh.validate().expect("no stale uv survives");
    }

    #[test]
    fn a_report_before_unwrap_names_every_face_as_missing() {
        let mesh = plane();
        let report = mesh.uv_report(64).expect("a report");
        assert_eq!(report.missing.len(), 2);
        assert_eq!(report.islands, 1);
        assert_eq!(report.outside, 0);
    }

    #[test]
    fn uvs_and_seams_survive_a_wire_round_trip() {
        let mut mesh = plane();
        mesh.unwrap(&UnwrapOptions::default()).expect("unwrap");
        mesh.mark_seams(&[Edge::new(VertexId(1), VertexId(4))]).expect("a seam");
        let text = data_text_json::data::to_json_string(&data_model::ToData::to_data(&mesh)).expect("serialize");
        let value = data_text_json::data::parse_data(&text).expect("parse");
        let parsed = <Mesh as data_model::FromData>::from_data(&value).expect("decode");
        assert_eq!(parsed, mesh, "uvs and seams are part of the mesh, not a side table");
        let again = data_text_json::data::to_json_string(&data_model::ToData::to_data(&parsed)).unwrap();
        assert_eq!(again, text);
    }
}
