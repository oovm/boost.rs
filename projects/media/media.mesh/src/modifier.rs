//! 非破坏性的修改器栈：控制笼保持原样，求值网格按顺序生成。
//!
//! 修改器存在定义上，顺序就是求值顺序。控制笼是作者直接编辑的那份网格；
//! 求值网格只用于预览、测量与导出，改它不会回写控制笼——只有 `apply` 才把
//! 已求值的结果烘进控制笼。
//!
//! 有一处必须说清楚的限制：除倒角外，求值会生成新的顶点 id，所以排在后面的
//! 倒角只能引用它当前实际拿到的网格 id。宿主在加修改器时就会按当下的求值结果
//! 校验，而不是等到导出才发现引用已失效。

use std::collections::{BTreeMap, BTreeSet};

use geometry::{Vec3, add3, scale3};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{Axis, Edge, Face, Mesh, VertexId};

/// 一个按顺序求值的修改器。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase", deny_unknown_fields)]
pub enum Modifier {
    /// 对指定边做单段倒角；圆角仍未实现。
    Bevel {
        /// 边的两个端点，按顶点 id。
        edges: Vec<[u32; 2]>,
        /// 每个面从被选边内缩的距离，毫米。
        width: f32,
        /// 只接受 1：多段圆角未实现。
        #[serde(default = "one_segment")]
        segments: u32,
    },
    /// 沿某个轴做镜像。
    Mirror {
        /// 镜像轴。
        axis: Axis,
        /// 落在这对距离内的重合点会被焊接，毫米。
        #[serde(default)]
        tolerance: f32,
    },
    /// Catmull-Clark 细分。
    Subdivide {
        /// 细分层数，最多 3 层。
        #[serde(default = "one_level")]
        levels: u32,
    },
}

fn one_segment() -> u32 {
    1
}

fn one_level() -> u32 {
    1
}

impl Modifier {
    /// 这个修改器在栈里显示的名字。
    #[must_use]
    pub fn kind(&self) -> &'static str {
        match self {
            Self::Bevel { .. } => "bevel",
            Self::Mirror { .. } => "mirror",
            Self::Subdivide { .. } => "subdivide",
        }
    }
}

/// 最多允许的细分层数；再多只是把内存换成更圆的外观。
pub const MAX_SUBDIVISIONS: u32 = 3;

impl Mesh {
    /// 依次求值一条修改器栈，返回求值网格；控制笼本身不变。
    ///
    /// # Errors
    /// 任一修改器的参数非法、引用了当前阶段不存在的边，或细分超过
    /// [`MAX_SUBDIVISIONS`] 层。
    pub fn evaluate(&self, modifiers: &[Modifier]) -> Result<Self, Error> {
        let mut current = self.clone();
        for (index, modifier) in modifiers.iter().enumerate() {
            current = match modifier {
                Modifier::Bevel { edges, width, segments } => {
                    let edges: Vec<Edge> = edges.iter().map(|[a, b]| Edge::new(VertexId(*a), VertexId(*b))).collect();
                    current
                        .bevel_edges(&edges, *width, *segments)
                        .map_err(|error| error.with_context("modifier", format!("{index}:{}", modifier.kind())))?
                }
                Modifier::Mirror { axis, tolerance } => mirror_join(&current, *axis, *tolerance)
                    .map_err(|error| error.with_context("modifier", format!("{index}:{}", modifier.kind())))?,
                Modifier::Subdivide { levels } => {
                    if *levels > MAX_SUBDIVISIONS {
                        return Err(Error::invalid_input(format!(
                            "subdivide: {levels} levels is more than the {MAX_SUBDIVISIONS} this build allows"
                        )));
                    }
                    let mut mesh = current;
                    for _ in 0..*levels {
                        mesh = catmull_clark(&mesh)?;
                    }
                    mesh
                }
            };
        }
        Ok(current)
    }
}

/// 把这条栈烘进控制笼，直到并包含 `index`；返回烘好的网格与剩下的修改器。
///
/// 剩下的修改器可能引用了烘之前的 id，所以由调用方重新校验。
pub(crate) fn bake(mesh: &Mesh, modifiers: &[Modifier], index: usize) -> Result<(Mesh, Vec<Modifier>), Error> {
    let baked = mesh.evaluate(&modifiers[..=index])?;
    let rest = modifiers[index + 1..].to_vec();
    Ok((baked, rest))
}

/// 镜像并合并：反射一份，连同原网格一起焊在镜像平面上。
///
/// 这是修改器该有的语义——把半边模型补成整件；网格自带的 `mirror` 动词只是
/// 把同一份几何反射过去，不复制。
fn mirror_join(mesh: &Mesh, axis: Axis, tolerance: f32) -> Result<Mesh, Error> {
    let reflected = mesh.mirror(axis, tolerance)?;
    let mut output = mesh.clone();
    let mut map: BTreeMap<u32, VertexId> = BTreeMap::new();
    for vertex in reflected.vertices() {
        map.insert(vertex.id.0, output.add_vertex(vertex.position));
    }
    for face in reflected.faces() {
        let loop_ids: Vec<VertexId> = face
            .vertices
            .iter()
            .map(|vertex| map.get(&vertex.0).copied().ok_or_else(|| Error::invalid_input("mirror: a face names a missing vertex")))
            .collect::<Result<_, _>>()?;
        let id = output.add_face(&loop_ids)?;
        output.set_material(id, face.material)?;
    }
    Ok(output.weld(tolerance))
}

/// 一层 Catmull-Clark：每个 n 边形变成 n 个四边形。
fn catmull_clark(mesh: &Mesh) -> Result<Mesh, Error> {
    let faces: Vec<&Face> = mesh.faces().collect();
    if faces.is_empty() {
        return Err(Error::invalid_input("subdivide: the mesh has no faces"));
    }
    let mut face_points: BTreeMap<u32, Vec3> = BTreeMap::new();
    for face in &faces {
        let mut sum = [0.0f32; 3];
        for vertex in &face.vertices {
            sum = add3(sum, mesh.position(*vertex).ok_or_else(|| Error::invalid_input("subdivide: a face names a missing vertex"))?);
        }
        face_points.insert(face.id.0, scale3(sum, 1.0 / face.vertices.len() as f32));
    }
    let mut edge_owners: BTreeMap<Edge, Vec<u32>> = BTreeMap::new();
    for face in &faces {
        for corner in 0..face.vertices.len() {
            let edge = Edge::new(face.vertices[corner], face.vertices[(corner + 1) % face.vertices.len()]);
            edge_owners.entry(edge).or_default().push(face.id.0);
        }
    }
    let mut edge_points: BTreeMap<Edge, Vec3> = BTreeMap::new();
    for (edge, owners) in &edge_owners {
        let a = mesh.position(edge.a).ok_or_else(|| Error::invalid_input("subdivide: a seam names a missing vertex"))?;
        let b = mesh.position(edge.b).ok_or_else(|| Error::invalid_input("subdivide: a seam names a missing vertex"))?;
        let mid = scale3(add3(a, b), 0.5);
        let point = match owners.as_slice() {
            [first, second] => {
                let inner = add3(face_points[first], face_points[second]);
                scale3(add3(add3(a, b), inner), 0.25)
            }
            _ => mid,
        };
        edge_points.insert(*edge, point);
    }
    let mut vertex_faces: BTreeMap<u32, BTreeSet<u32>> = BTreeMap::new();
    let mut vertex_edges: BTreeMap<u32, Vec<Edge>> = BTreeMap::new();
    for face in &faces {
        for vertex in &face.vertices {
            vertex_faces.entry(vertex.0).or_default().insert(face.id.0);
        }
    }
    for edge in edge_owners.keys() {
        vertex_edges.entry(edge.a.0).or_default().push(*edge);
        vertex_edges.entry(edge.b.0).or_default().push(*edge);
    }
    let mut output = Mesh::new();
    let mut vertex_points: BTreeMap<u32, VertexId> = BTreeMap::new();
    for vertex in mesh.vertices() {
        let edges = vertex_edges.get(&vertex.id.0).cloned().unwrap_or_default();
        let boundary: Vec<Edge> = edges.iter().copied().filter(|edge| edge_owners.get(edge).is_some_and(|owners| owners.len() == 1)).collect();
        let position = if !boundary.is_empty() {
            let first = midpoint(mesh, boundary[0])?;
            if boundary.len() >= 2 {
                let second = midpoint(mesh, boundary[1])?;
                scale3(add3(add3(first, scale3(vertex.position, 6.0)), second), 1.0 / 8.0)
            }
            else {
                scale3(add3(vertex.position, first), 0.5)
            }
        }
        else if edges.len() >= 3 {
            let count = edges.len() as f32;
            let mut faces_sum = [0.0f32; 3];
            for face in vertex_faces.get(&vertex.id.0).into_iter().flatten() {
                faces_sum = add3(faces_sum, face_points[face]);
            }
            let faces_count = vertex_faces.get(&vertex.id.0).map_or(1, BTreeSet::len) as f32;
            let mut edges_sum = [0.0f32; 3];
            for edge in &edges {
                edges_sum = add3(edges_sum, midpoint(mesh, *edge)?);
            }
            let averaged_faces = scale3(faces_sum, 1.0 / faces_count);
            let averaged_edges = scale3(edges_sum, 1.0 / count);
            scale3(add3(add3(averaged_faces, scale3(averaged_edges, 2.0)), scale3(vertex.position, count - 3.0)), 1.0 / count)
        }
        else {
            vertex.position
        };
        vertex_points.insert(vertex.id.0, output.add_vertex(position));
    }
    let mut edge_ids: BTreeMap<Edge, VertexId> = BTreeMap::new();
    for (edge, point) in &edge_points {
        edge_ids.insert(*edge, output.add_vertex(*point));
    }
    let mut face_ids: BTreeMap<u32, VertexId> = BTreeMap::new();
    for (face, point) in &face_points {
        face_ids.insert(*face, output.add_vertex(*point));
    }
    for face in &faces {
        let count = face.vertices.len();
        for corner in 0..count {
            let current = face.vertices[corner];
            let next = face.vertices[(corner + 1) % count];
            let previous = face.vertices[(corner + count - 1) % count];
            let quad =
                [vertex_points[&current.0], edge_ids[&Edge::new(current, next)], face_ids[&face.id.0], edge_ids[&Edge::new(previous, current)]];
            let id = output.add_face(&quad)?;
            output.set_material(id, face.material)?;
        }
    }
    Ok(output)
}

fn midpoint(mesh: &Mesh, edge: Edge) -> Result<Vec3, Error> {
    let a = mesh.position(edge.a).ok_or_else(|| Error::invalid_input("subdivide: a seam names a missing vertex"))?;
    let b = mesh.position(edge.b).ok_or_else(|| Error::invalid_input("subdivide: a seam names a missing vertex"))?;
    Ok(scale3(add3(a, b), 0.5))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn one_subdivision_turns_each_quad_into_four() {
        let mesh = Mesh::boxy([10.0, 10.0, 10.0]);
        let evaluated = mesh.evaluate(&[Modifier::Subdivide { levels: 1 }]).expect("a subdivision");
        assert_eq!(evaluated.face_count(), 24, "six quads become twenty-four");
        assert_eq!(evaluated.vertex_count(), 26, "eight corners, twelve edge points, six face points");
        assert!(evaluated.diagnose(1e-6).is_closed_body(), "subdivision keeps a closed box closed");
        assert!(evaluated.signed_volume() > 0.0, "the winding survives: {}", evaluated.signed_volume());
        assert!(evaluated.signed_volume() < mesh.signed_volume(), "Catmull-Clark shrinks a box");
        assert_eq!(mesh.face_count(), 6, "the cage is untouched");
    }

    #[test]
    fn a_boundary_sheet_keeps_its_edge() {
        let mut mesh = Mesh::new();
        let ids: Vec<VertexId> =
            [[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 10.0, 0.0], [0.0, 10.0, 0.0]].iter().map(|point| mesh.add_vertex(*point)).collect();
        mesh.add_face(&ids).expect("a quad");
        let evaluated = mesh.evaluate(&[Modifier::Subdivide { levels: 1 }]).expect("a subdivision");
        assert_eq!(evaluated.face_count(), 4);
        assert_eq!(evaluated.bounds().min, [0.0, 0.0, 0.0], "a boundary corner does not move off the sheet");
        assert_eq!(evaluated.bounds().max, [10.0, 10.0, 0.0]);
        let facts = evaluated.diagnose(1e-6);
        assert_eq!(facts.boundary_edges.len(), 8, "the outline is still a boundary: {facts:?}");
    }

    #[test]
    fn a_stack_applies_in_order_and_each_step_is_checked() {
        let mesh = Mesh::boxy([10.0, 10.0, 10.0]);
        let rim = group_edges(&mesh, "+y");
        assert_eq!(rim.len(), 4, "the top rim has four edges");
        let bevel = Modifier::Bevel { edges: rim.iter().map(|edge| [edge.a.0, edge.b.0]).collect(), width: 1.0, segments: 1 };
        let bevelled = mesh.evaluate(&[bevel.clone()]).expect("a rim chamfer");
        assert_eq!(bevelled.face_count(), 10, "six faces and four strips");
        let error = mesh.evaluate(&[Modifier::Bevel { edges: vec![[0, 1]], width: 1.0, segments: 1 }]).expect_err("edge 0-1 need not exist");
        assert!(error.message.contains("edge"), "{}", error.message);
        assert!(error.context().iter().any(|(key, _)| *key == "modifier"), "{:?}", error.context());
        let mut offset = Mesh::boxy([10.0, 10.0, 10.0]);
        offset.transform(&geometry::Affine3::translate([20.0, 0.0, 0.0])).expect("a move");
        let mirror = Modifier::Mirror { axis: Axis::X, tolerance: 0.0 };
        let joined = offset.evaluate(&[mirror]).expect("a mirror");
        assert_eq!(joined.face_count(), 12, "mirroring a box beside the plane adds a copy");
        assert_eq!(joined.vertex_count(), 16);
        let error = offset.evaluate(&[Modifier::Subdivide { levels: 9 }]).expect_err("nine levels is too many");
        assert!(error.message.contains("levels"), "{}", error.message);
    }

    #[test]
    fn the_cage_survives_every_modifier_and_the_order_is_the_stack_order() {
        let mut mesh = Mesh::boxy([10.0, 10.0, 10.0]);
        mesh.transform(&geometry::Affine3::translate([20.0, 0.0, 0.0])).expect("a move");
        let subdivide = Modifier::Subdivide { levels: 1 };
        let mirror = Modifier::Mirror { axis: Axis::X, tolerance: 0.0 };
        let sub_then_mirror = mesh.evaluate(&[subdivide.clone(), mirror.clone()]).expect("a stack");
        let mirror_then_sub = mesh.evaluate(&[mirror, subdivide]).expect("a stack");
        assert_eq!(sub_then_mirror.face_count(), 48, "24 quads and their mirror");
        assert_eq!(mirror_then_sub.face_count(), 48, "12 faces subdivided into four each");
        assert_eq!(mesh.face_count(), 6, "the cage is untouched");
        assert_eq!(mesh.vertex_count(), 8);
        assert_eq!(mesh.evaluate(&[]).expect("an empty stack"), mesh, "no modifiers is the cage itself");
    }

    /// 一组面的边界边，和宿主解析 `edgesOf` 用的是同一个定义。
    fn group_edges(mesh: &Mesh, group: &str) -> Vec<Edge> {
        let mut counts: BTreeMap<Edge, usize> = BTreeMap::new();
        for id in mesh.face_group(group).expect("the group exists") {
            let face = mesh.face(*id).expect("a live face");
            for corner in 0..face.vertices.len() {
                let edge = Edge::new(face.vertices[corner], face.vertices[(corner + 1) % face.vertices.len()]);
                *counts.entry(edge).or_default() += 1;
            }
        }
        counts.into_iter().filter(|(_, count)| *count == 1).map(|(edge, _)| edge).collect()
    }
}
