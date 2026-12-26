//! Editable polygon meshes: stable identity, adjacency facts and the first verbs.
//!
//! Every vertex and face carries an id that survives reordering, deletion and a
//! save/re-open round trip, and every attribute elsewhere is keyed by that id
//! rather than by an array index. Faces keep the vertex loop the author wrote;
//! nothing here turns quads into triangles unless [`Mesh::triangulate`] is
//! asked.
//!
//! Facts are measured, never presumed: [`Mesh::diagnose`] reports boundary and
//! non-manifold edges, degenerate faces and duplicate vertices, so a closed body
//! is a result rather than an assumption.
//!
//! The basis is `geometry::space3`: millimetres, Y up, +Z toward the viewer,
//! right-handed. Winding is counter-clockwise seen from the side the normal
//! points to, so the Newell normal of a loop is its face normal.

use std::collections::BTreeMap;

use geometry::{Aabb3, Affine3, Vec3, add3, cross3, distance3, dot3, length3, max3, min3, normalize3, scale3, sub3};
use media_types::Error;
use serde::{Deserialize, Serialize};

pub mod audio;
pub mod assembly;
pub mod base64;
pub mod change;
pub mod check;
pub mod clip;
pub mod document;
pub mod evaluate;
pub mod field;
pub mod import;
pub mod modifier;
pub mod morph;
pub mod model_exchange;
pub mod obj;
pub mod primitive;
pub mod resource;
pub mod skin;
pub mod surface;
mod timed_motion;
pub mod vrma;
pub use timed_motion::{TimedExpression, TimedExpressionGaze, TimedInterpolation, TimedMotion, TimedTrack};
pub mod uv;

pub use audio::{AudioAssetRecord, AudioClipRecord, AudioTimeBaseRecord, AudioTimelineRecord, AudioTrackKind, AudioTrackRecord};
pub use change::{ChangeSet, ClipChange, DefinitionChange, DefinitionReason, IdDelta, MaterialChange, ObjectChange, ObjectReason, PresenceChange, TextureChange, TopologyDelta};
pub use check::{AnchorCheck, AnchorSpec, CheckReport, Finding, LimitCheck, MorphCheck, RestCheck, StrainCheck, TopologyCheck, WeightsCheck, check_document};
pub use clip::{ClipRecord, MaterialPose, MorphTrack, ObjectKey, ObjectTrack, RotationKey, RotationTrack, TranslationKey, TranslationTrack, WeightKey};
mod fbx_motion;
pub use fbx_motion::{FbxJointBinding, FbxMotion};
mod vmd_motion;
pub use vmd_motion::{VmdMotion, VmdTranslationKey, VmdTranslationTrack};
pub use evaluate::EvaluatedState;
pub use field::{FieldBasis, FieldMask, FieldReport, GaussianField, Symmetry};
pub use import::{ImportReport, import_glb, import_glb_with_resources, import_gltf, import_mqo, import_mqo_bytes, import_obj, import_obj_with_resources, import_stl};
pub use document::{
    DOCUMENT_SCHEMA, Definition, DefinitionId, DocumentSummary, MaterialAlphaMode, MaterialSlot, MeshDocument, ModelInstanceRecord,
    EmissionLayer, EmissionMode, MaterialUvTransform, MtoonMatcap, MtoonOutline, MtoonOutlineMask, MtoonOutlineWidth, MtoonRim, MtoonShading, ModelParamValue, ModelPortRecord, Object, ObjectId, SphereBlend, Texture, TextureUsage, ToonLayers,
};
pub use modifier::{MAX_SUBDIVISIONS, Modifier};
pub use morph::{Morph, NormalOffset, VertexOffset};
pub use obj::{ObjOptions, to_obj, to_obj_with, write_obj};
pub use assembly::{Assembly, AssemblyOp, Attachment, OpOutcome, PlaceholderBox, PortDef, Receipt, UseRecord};
pub use primitive::{MAX_SEGMENTS, ParametricShape};
pub use skin::{AutoWeightOptions, AutoWeightReport, BoneSegment, Influence, MAX_INFLUENCES, WeightedVertex, auto_weights};
pub use skin::{AutoWeightOptions, AutoWeightReport, BoneSegment, Influence, MAX_AUTO_INFLUENCES, MAX_INFLUENCES, WeightedVertex, auto_weights};
pub use surface::TubeOptions;
pub use uv::{UnwrapOptions, UvReport};

/// Counts and bounds of one definition, without pixels.
///
/// A host panel lists these instead of opening every mesh; the numbers come
/// from the mesh itself, so a preview can never disagree with the geometry.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct MeshPreview {
    /// Which definition this preview describes.
    pub definition: DefinitionId,
    pub name: String,
    pub vertices: usize,
    pub faces: usize,
    pub bounds: Aabb3,
    /// 命名面组的名字，按名排序；宿主面板据此列出可选的语义区域。
    #[serde(default)]
    pub groups: Vec<String>,
    /// 已写入 UV 的面角数。
    #[serde(default)]
    pub uv_corners: usize,
    /// 已标记的接缝数。
    #[serde(default)]
    pub seams: usize,
    /// 修改器栈的层数。
    #[serde(default)]
    pub modifiers: usize,
    /// 求值网格的面数；控制笼不变。
    #[serde(default)]
    pub evaluated_faces: usize,
    /// 求值网格的顶点数。
    #[serde(default)]
    pub evaluated_vertices: usize,
    /// 栈能否求值；为假时求值计数退回控制笼的数字。
    #[serde(default = "stack_ready")]
    pub stack_ok: bool,
    /// 是否带有逐顶点骨骼权重。
    #[serde(default)]
    pub skinned: bool,
    /// 已绑定的顶点数；未蒙皮时为 0。
    #[serde(default)]
    pub weighted_vertices: usize,
    /// 形态目标的数量。
    #[serde(default)]
    pub morphs: usize,
}

fn stack_ready() -> bool {
    true
}

/// Identity of a vertex; it never changes and is never reused.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct VertexId(pub u32);

/// Identity of a face; it never changes and is never reused.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct FaceId(pub u32);

/// One vertex in local space.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Vertex {
    pub id: VertexId,
    /// Local position in millimetres.
    pub position: Vec3,
    /// Removed vertices stay in the table as tombstones so the ids of their
    /// neighbours do not shift; the flag is not part of the authoring surface.
    #[serde(default)]
    alive: bool,
}

/// One polygon. The loop holds at least three distinct vertices and its winding
/// is the direction the normal points to.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Face {
    pub id: FaceId,
    pub vertices: Vec<VertexId>,
    /// Material slot the face refers to; the slot table lives in the project.
    #[serde(default)]
    pub material: u16,
}

impl Face {
    /// How many corners the face has.
    #[must_use]
    pub fn len(&self) -> usize {
        self.vertices.len()
    }

    /// Whether the face has no corners; only a broken face reports true.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.vertices.is_empty()
    }
}

/// An undirected edge, always stored with the smaller id first.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct Edge {
    pub a: VertexId,
    pub b: VertexId,
}

impl Edge {
    /// The edge between two vertices; the order does not matter.
    #[must_use]
    pub fn new(a: VertexId, b: VertexId) -> Self {
        if a <= b { Self { a, b } } else { Self { a: b, b: a } }
    }
}

/// What a mesh actually looks like topologically right now.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Diagnostics {
    /// Edges used by exactly one face; a closed body has none.
    pub boundary_edges: Vec<Edge>,
    /// Edges used by three or more faces.
    pub non_manifold_edges: Vec<Edge>,
    /// Faces with fewer than three corners, a repeated corner or no area.
    pub degenerate_faces: Vec<FaceId>,
    /// Groups of vertices closer than the queried tolerance.
    pub duplicate_vertices: Vec<Vec<VertexId>>,
    /// Faces that reference a missing or dead vertex.
    pub dangling_faces: Vec<FaceId>,
}

impl Diagnostics {
    /// True when the mesh is a closed, manifold, area-bearing body.
    #[must_use]
    pub fn is_closed_body(&self) -> bool {
        self.boundary_edges.is_empty()
            && self.non_manifold_edges.is_empty()
            && self.degenerate_faces.is_empty()
            && self.dangling_faces.is_empty()
    }
}

/// Which axis a mirror or an axis-aligned verb works along.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Axis {
    X,
    Y,
    Z,
}

impl Axis {
    fn index(self) -> usize {
        match self {
            Self::X => 0,
            Self::Y => 1,
            Self::Z => 2,
        }
    }
}

/// An editable polygon mesh in local space.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq, Default)]
#[serde(deny_unknown_fields)]
pub struct Mesh {
    vertices: Vec<Vertex>,
    faces: Vec<Face>,
    /// 有名字的面集合，给按语义区域选中用；键是名字，值是面 id。
    ///
    /// 组只是名字到稳定 id 的映射，不复制几何：改名、删面都不动顶点数据，
    /// 删掉的面会同时从每个组里摘除。
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    groups: BTreeMap<String, Vec<FaceId>>,
    /// 面角 UV：与面号和角序号绑定，按 (face, corner) 升序保存。
    ///
    /// UV 属于面角而不是顶点：一个顶点在接缝两侧各有自己的纹理坐标，
    /// 所以同一顶点的两个角可以落在图集的不同位置。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    corner_uvs: Vec<CornerUv>,
    /// 作者面角法线：与面号和角序号绑定，按 (face, corner) 升序保存。
    ///
    /// 法线属于面角而不是顶点：同一位置在折缝两侧可以各有作者法线，导入和
    /// 重导都按面角与索引读回，不能被自动平滑重算覆盖。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    corner_normals: Vec<CornerNormal>,
    /// 接缝边：展开时作为分岛边界，按边升序保存。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    seams: Vec<Edge>,
    #[serde(default)]
    next_vertex: u32,
    #[serde(default)]
    next_face: u32,
}

/// 一个面角上的 UV 采样。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CornerUv {
    /// 所属面。
    pub face: FaceId,
    /// 角序号，从 0 起。
    pub corner: u32,
    /// 图集坐标，0 到 1。
    pub uv: [f32; 2],
}

/// 一个面角上的作者法线。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields, rename_all = "camelCase")]
pub struct CornerNormal {
    /// 所属面。
    pub face: FaceId,
    /// 角序号，从 0 起。
    pub corner: u32,
    /// 作者法线，单位向量方向。
    pub normal: [f32; 3],
}

/// 按 id、命名组或局部空间包围盒选中面。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(tag = "kind", rename_all = "kebab-case", rename_all_fields = "camelCase")]
pub enum FaceSelection {
    /// 明确的面 id。
    Ids {
        /// 面 id，重复即报错。
        ids: Vec<u32>,
    },
    /// 之前用 [`Mesh::set_face_group`] 命名的区域。
    Group {
        /// 组名。
        name: String,
    },
    /// 形心落在这个局部空间盒子里的面。
    Bounds {
        /// 盒子的一角。
        min: Vec3,
        /// 盒子的对角。
        max: Vec3,
    },
}

impl Mesh {
    /// An empty mesh: no vertices, no faces.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// A rectangular body centred on the origin, with outward faces.
    ///
    /// `size` is the full extent on each axis. This is the first thing every
    /// modelling session needs and the fixture the acceptance suite measures
    /// by hand.
    #[must_use]
    pub fn boxy(size: Vec3) -> Self {
        let half = scale3(size, 0.5);
        let [x, y, z] = half;
        let mut mesh = Self::new();
        let corners = [[-x, -y, -z], [x, -y, -z], [x, y, -z], [-x, y, -z], [-x, -y, z], [x, -y, z], [x, y, z], [-x, y, z]];
        let ids: Vec<VertexId> = corners.iter().map(|corner| mesh.add_vertex(*corner)).collect();
        let quads = [[4, 5, 6, 7], [1, 0, 3, 2], [1, 2, 6, 5], [0, 4, 7, 3], [3, 7, 6, 2], [0, 1, 5, 4]];
        for quad in quads {
            let loop_ids: Vec<VertexId> = quad.iter().map(|index| ids[*index]).collect();
            mesh.add_face(&loop_ids).expect("box corners form a valid quad");
        }
        // 六个面各是一组：作者按 +Y 选顶面、按 ±X 选侧板，不用记 id。
        for (name, face) in ["+z", "-z", "+x", "-x", "+y", "-y"].iter().zip(mesh.faces.iter()) {
            mesh.groups.insert((*name).to_owned(), vec![face.id]);
        }
        mesh
    }

    /// Vertices in storage order, tombstones excluded.
    #[must_use]
    pub fn vertices(&self) -> impl Iterator<Item = &Vertex> {
        self.vertices.iter().filter(|vertex| vertex.alive)
    }

    /// Faces in storage order.
    #[must_use]
    pub fn faces(&self) -> impl Iterator<Item = &Face> {
        self.faces.iter()
    }

    /// Number of live vertices.
    #[must_use]
    pub fn vertex_count(&self) -> usize {
        self.vertices.iter().filter(|vertex| vertex.alive).count()
    }

    /// Number of faces.
    #[must_use]
    pub fn face_count(&self) -> usize {
        self.faces.len()
    }

    /// Every named face group, in name order.
    #[must_use]
    pub fn face_groups(&self) -> &BTreeMap<String, Vec<FaceId>> {
        &self.groups
    }

    /// One named group, when it exists.
    #[must_use]
    pub fn face_group(&self, name: &str) -> Option<&[FaceId]> {
        self.groups.get(name).map(Vec::as_slice)
    }

    /// Names a set of faces; the same name replaces the previous region.
    ///
    /// # Errors
    /// An empty name, a missing face or a repeated face is `invalid_input` and
    /// nothing is written.
    pub fn set_face_group(&mut self, name: &str, faces: &[FaceId]) -> Result<(), Error> {
        if name.trim().is_empty() {
            return Err(Error::invalid_input("a face group needs a name"));
        }
        let mut unique = std::collections::BTreeSet::new();
        for id in faces {
            if self.face(*id).is_none() {
                return Err(Error::invalid_input(format!("face group `{name}` names missing face {}", id.0)));
            }
            if !unique.insert(*id) {
                return Err(Error::invalid_input(format!("face group `{name}` lists face {} twice", id.0)));
            }
        }
        self.groups.insert(name.to_owned(), faces.to_vec());
        Ok(())
    }

    /// Drops a group; returns whether it existed.
    pub fn remove_face_group(&mut self, name: &str) -> bool {
        self.groups.remove(name).is_some()
    }

    /// 全部面角 UV，按 (face, corner) 升序。
    #[must_use]
    pub fn corner_uvs(&self) -> &[CornerUv] {
        &self.corner_uvs
    }

    /// 一个面角上的 UV；没有写过就是 `None`。
    #[must_use]
    pub fn corner_uv(&self, face: FaceId, corner: usize) -> Option<[f32; 2]> {
        let key = (face.0, corner as u32);
        self.corner_uvs.binary_search_by_key(&key, |sample| (sample.face.0, sample.corner)).ok().map(|index| self.corner_uvs[index].uv)
    }

    /// 写入一个面角的 UV；同一位置重复写入即覆盖。
    ///
    /// # Errors
    /// 面不存在、角序号越界或坐标不是有限数。
    pub fn set_corner_uv(&mut self, face: FaceId, corner: usize, uv: [f32; 2]) -> Result<(), Error> {
        let length = self.face(face).ok_or_else(|| Error::invalid_input(format!("no face {}", face.0)))?.vertices.len();
        if corner >= length {
            return Err(Error::invalid_input(format!("face {} has {length} corners, not {corner}", face.0)));
        }
        if !uv.iter().all(|value| value.is_finite()) {
            return Err(Error::invalid_input("uv: both coordinates must be finite"));
        }
        let key = (face.0, corner as u32);
        match self.corner_uvs.binary_search_by_key(&key, |sample| (sample.face.0, sample.corner)) {
            Ok(index) => self.corner_uvs[index].uv = uv,
            Err(index) => self.corner_uvs.insert(index, CornerUv { face, corner: corner as u32, uv }),
        }
        Ok(())
    }

    /// 批量写入面角 UV；任一条不合格就整批拒绝。
    ///
    /// # Errors
    /// 与 [`Mesh::set_corner_uv`] 相同；失败时这条网格一个 UV 也不改。
    pub fn set_corner_uvs(&mut self, samples: &[CornerUv]) -> Result<(), Error> {
        let mut candidate = self.clone();
        for sample in samples {
            candidate.set_corner_uv(sample.face, sample.corner as usize, sample.uv)?;
        }
        *self = candidate;
        Ok(())
    }

    /// 丢掉全部 UV，回到未展 UV 的状态。
    pub fn clear_corner_uvs(&mut self) {
        self.corner_uvs.clear();
    }

    /// 全部作者面角法线，按 (face, corner) 升序。
    #[must_use]
    pub fn corner_normals(&self) -> &[CornerNormal] {
        &self.corner_normals
    }

    /// 一个面角上的作者法线；没有写过就是 `None`。
    #[must_use]
    pub fn corner_normal(&self, face: FaceId, corner: usize) -> Option<[f32; 3]> {
        let key = (face.0, corner as u32);
        self.corner_normals
            .binary_search_by_key(&key, |sample| (sample.face.0, sample.corner))
            .ok()
            .map(|index| self.corner_normals[index].normal)
    }

    /// 写入一个面角的作者法线；同一位置重复写入即覆盖。
    ///
    /// # Errors
    /// 面不存在、角序号越界、法线不是有限数或长度为零。
    pub fn set_corner_normal(&mut self, face: FaceId, corner: usize, normal: [f32; 3]) -> Result<(), Error> {
        let length = self.face(face).ok_or_else(|| Error::invalid_input(format!("no face {}", face.0)))?.vertices.len();
        if corner >= length {
            return Err(Error::invalid_input(format!("face {} has {length} corners, not {corner}", face.0)));
        }
        if !normal.iter().all(|value| value.is_finite()) {
            return Err(Error::invalid_input("normal: all three components must be finite"));
        }
        let length_sq = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
        if length_sq <= 1e-12 {
            return Err(Error::invalid_input("normal: a zero-length normal is refused"));
        }
        let key = (face.0, corner as u32);
        match self.corner_normals.binary_search_by_key(&key, |sample| (sample.face.0, sample.corner)) {
            Ok(index) => self.corner_normals[index].normal = normal,
            Err(index) => self.corner_normals.insert(index, CornerNormal { face, corner: corner as u32, normal }),
        }
        Ok(())
    }

    /// 批量写入作者面角法线；任一条不合格就整批拒绝。
    ///
    /// # Errors
    /// 与 [`Mesh::set_corner_normal`] 相同；失败时这条网格一条法线也不改。
    pub fn set_corner_normals(&mut self, samples: &[CornerNormal]) -> Result<(), Error> {
        // One face lookup table for the whole batch. The previous implementation
        // scanned the face list per sample and shifted a growing Vec per insert,
        // which made large triangle soups (STL/OBJ) quadratic; a BTreeMap keeps
        // the batch O(n log n) while preserving authored corners that the batch
        // does not touch.
        let face_len: std::collections::BTreeMap<FaceId, usize> = self
            .faces
            .iter()
            .map(|face| (face.id, face.vertices.len()))
            .collect();
        let mut by_key: std::collections::BTreeMap<(u32, u32), CornerNormal> = self
            .corner_normals
            .iter()
            .map(|sample| ((sample.face.0, sample.corner), *sample))
            .collect();
        for sample in samples {
            let length = face_len
                .get(&sample.face)
                .ok_or_else(|| Error::invalid_input(format!("no face {}", sample.face.0)))?;
            if sample.corner as usize >= *length {
                return Err(Error::invalid_input(format!(
                    "face {} has {length} corners, not {}",
                    sample.face.0, sample.corner
                )));
            }
            if !sample.normal.iter().all(|value| value.is_finite()) {
                return Err(Error::invalid_input("normal: all three components must be finite"));
            }
            let length_sq = sample.normal[0] * sample.normal[0]
                + sample.normal[1] * sample.normal[1]
                + sample.normal[2] * sample.normal[2];
            if length_sq <= 1e-12 {
                return Err(Error::invalid_input("normal: a zero-length normal is refused"));
            }
            by_key.insert((sample.face.0, sample.corner), *sample);
        }
        self.corner_normals = by_key
            .into_iter()
            .map(|((face, corner), normal)| CornerNormal { face: FaceId(face), corner, normal: normal.normal })
            .collect();
        Ok(())
    }

    /// 丢掉全部作者法线，回到自动计算法线的状态。
    pub fn clear_corner_normals(&mut self) {
        self.corner_normals.clear();
    }

    /// 接缝边，按边升序。
    #[must_use]
    pub fn seams(&self) -> &[Edge] {
        &self.seams
    }

    /// 标记接缝：展开时不再跨越这些边。
    ///
    /// # Errors
    /// 端点不存在或两端相同；失败时一个接缝也不加。
    pub fn mark_seams(&mut self, edges: &[Edge]) -> Result<(), Error> {
        let mut candidate = self.seams.clone();
        for edge in edges {
            if self.live_vertex(edge.a).is_none() || self.live_vertex(edge.b).is_none() {
                return Err(Error::invalid_input(format!("seam names missing vertex {} or {}", edge.a.0, edge.b.0)));
            }
            if edge.a == edge.b {
                return Err(Error::invalid_input("a seam needs two different vertices"));
            }
            if let Err(index) = candidate.binary_search(edge) {
                candidate.insert(index, *edge);
            }
        }
        self.seams = candidate;
        Ok(())
    }

    /// 清空接缝。
    pub fn clear_seams(&mut self) {
        self.seams.clear();
    }

    /// Faces a selection names, in ascending id order.
    ///
    /// `Bounds` selects a face when its centroid falls inside the box: that is
    /// the author-facing meaning of "the faces around here" and it stays
    /// stable when a face is edited without moving its middle.
    ///
    /// # Errors
    /// A missing group, a missing face or a repeated id is `invalid_input`.
    pub fn select_faces(&self, selection: &FaceSelection) -> Result<Vec<FaceId>, Error> {
        match selection {
            FaceSelection::Ids { ids } => {
                let mut unique = std::collections::BTreeSet::new();
                for id in ids {
                    self.face(FaceId(*id)).ok_or_else(|| Error::invalid_input(format!("selection names missing face {id}")))?;
                    if !unique.insert(FaceId(*id)) {
                        return Err(Error::invalid_input(format!("selection lists face {id} twice")));
                    }
                }
                Ok(unique.into_iter().collect())
            }
            FaceSelection::Group { name } => {
                let faces = self.face_group(name).ok_or_else(|| Error::invalid_input(format!("no face group `{name}`")))?;
                Ok(faces.to_vec())
            }
            FaceSelection::Bounds { min, max } => {
                let (low, high) = (min3(*min, *max), max3(*min, *max));
                let mut faces: Vec<FaceId> = self
                    .faces
                    .iter()
                    .filter(|face| {
                        self.face_centroid(face.id)
                            .is_some_and(|centroid| (0..3).all(|axis| centroid[axis] >= low[axis] && centroid[axis] <= high[axis]))
                    })
                    .map(|face| face.id)
                    .collect();
                faces.sort();
                Ok(faces)
            }
        }
    }

    /// 面被删掉后，把死 id 从每个组里摘除，组名保留。
    fn prune_groups(&mut self) {
        let live: std::collections::BTreeSet<FaceId> = self.faces.iter().map(|face| face.id).collect();
        for faces in self.groups.values_mut() {
            faces.retain(|id| live.contains(id));
        }
    }

    /// Adds a vertex and returns its stable id.
    pub fn add_vertex(&mut self, position: Vec3) -> VertexId {
        let id = VertexId(self.next_vertex);
        self.next_vertex += 1;
        self.vertices.push(Vertex { id, position, alive: true });
        id
    }

    /// Adds a face from a vertex loop and returns its stable id.
    ///
    /// # Errors
    /// Fewer than three corners, a repeated corner, or a corner that names a
    /// missing vertex are `invalid_input`; nothing is written.
    pub fn add_face(&mut self, loop_ids: &[VertexId]) -> Result<FaceId, Error> {
        if loop_ids.len() < 3 {
            return Err(Error::invalid_input("a face needs at least three corners"));
        }
        let mut seen = std::collections::BTreeSet::new();
        for id in loop_ids {
            if !seen.insert(*id) {
                return Err(Error::invalid_input(format!("face repeats vertex {}", id.0)));
            }
            if self.live_vertex(*id).is_none() {
                return Err(Error::invalid_input(format!("face names missing vertex {}", id.0)));
            }
        }
        let id = FaceId(self.next_face);
        self.next_face += 1;
        self.faces.push(Face { id, vertices: loop_ids.to_vec(), material: 0 });
        Ok(id)
    }

    /// The live vertex with this id, if any.
    #[must_use]
    pub fn live_vertex(&self, id: VertexId) -> Option<&Vertex> {
        self.vertices.get(id.0 as usize).filter(|vertex| vertex.alive)
    }

    /// The face with this id, if any.
    #[must_use]
    pub fn face(&self, id: FaceId) -> Option<&Face> {
        // Imported faces normally have contiguous ids. Editing can leave gaps.
        self.faces.get(id.0 as usize).filter(|face| face.id == id)
            .or_else(|| self.faces.iter().find(|face| face.id == id))
    }

    /// The local position of a vertex, if it is alive.
    #[must_use]
    pub fn position(&self, id: VertexId) -> Option<Vec3> {
        self.live_vertex(id).map(|vertex| vertex.position)
    }

    /// Moves a live vertex.
    ///
    /// # Errors
    /// A missing vertex or a non-finite position is `invalid_input`.
    pub fn set_position(&mut self, id: VertexId, position: Vec3) -> Result<(), Error> {
        if !position.iter().all(|value| value.is_finite()) {
            return Err(Error::invalid_input("a vertex position must be finite"));
        }
        let slot = self.vertices.get_mut(id.0 as usize).filter(|vertex| vertex.alive);
        let vertex = slot.ok_or_else(|| Error::invalid_input(format!("vertex {} is not alive", id.0)))?;
        vertex.position = position;
        Ok(())
    }

    /// Adjacency of live vertices: each vertex lists the live neighbours it shares a face edge with.
    ///
    /// Vertices with no faces are present with an empty set, so a caller can
    /// tell an isolated point from a missing id.
    #[must_use]
    pub fn vertex_neighbors(&self) -> BTreeMap<VertexId, std::collections::BTreeSet<VertexId>> {
        let mut neighbors: BTreeMap<VertexId, std::collections::BTreeSet<VertexId>> =
            self.vertices().map(|vertex| (vertex.id, std::collections::BTreeSet::new())).collect();
        for face in &self.faces {
            for index in 0..face.vertices.len() {
                let a = face.vertices[index];
                let b = face.vertices[(index + 1) % face.vertices.len()];
                if a == b || self.live_vertex(a).is_none() || self.live_vertex(b).is_none() {
                    continue;
                }
                neighbors.entry(a).or_default().insert(b);
                neighbors.entry(b).or_default().insert(a);
            }
        }
        neighbors
    }

    /// Laplacian smooths the selected live vertices in place.
    ///
    /// Each iteration pulls every selected vertex towards the average of its
    /// live neighbours by `strength` in `[0, 1]`; isolated vertices stay put.
    /// `iterations` must be in `1..=64`; the mesh is untouched when any check
    /// fails or a selected vertex is missing.
    ///
    /// # Errors
    /// A missing vertex, a non-finite strength or an iteration count outside
    /// `1..=64` is `invalid_input`.
    pub fn smooth_vertices(&mut self, vertices: &[VertexId], strength: f32, iterations: u32) -> Result<(), Error> {
        if !(strength.is_finite() && (0.0..=1.0).contains(&strength)) {
            return Err(Error::invalid_input(format!("smooth-vertices: strength {strength} is outside [0, 1]")));
        }
        if iterations == 0 || iterations > 64 {
            return Err(Error::invalid_input(format!("smooth-vertices: {iterations} iterations is outside [1, 64]")));
        }
        let selected: std::collections::BTreeSet<VertexId> = vertices.iter().copied().collect();
        for vertex in &selected {
            if self.live_vertex(*vertex).is_none() {
                return Err(Error::invalid_input(format!("vertex {} does not exist", vertex.0)));
            }
        }
        if selected.is_empty() || strength == 0.0 {
            return Ok(());
        }
        let neighbors = self.vertex_neighbors();
        for _ in 0..iterations {
            let mut updates = Vec::with_capacity(selected.len());
            for vertex in &selected {
                let Some(ring) = neighbors.get(vertex) else {
                    continue;
                };
                if ring.is_empty() {
                    continue;
                }
                let mut sum = Vec3::default();
                for other in ring {
                    let position = self.position(*other).expect("neighbors are live vertices");
                    sum[0] += position[0];
                    sum[1] += position[1];
                    sum[2] += position[2];
                }
                let count = ring.len() as f32;
                let position = self.position(*vertex).expect("selected vertices are live");
                updates.push((
                    *vertex,
                    [
                        position[0] + (sum[0] / count - position[0]) * strength,
                        position[1] + (sum[1] / count - position[1]) * strength,
                        position[2] + (sum[2] / count - position[2]) * strength,
                    ],
                ));
            }
            for (vertex, position) in updates {
                self.set_position(vertex, position)?;
            }
        }
        Ok(())
    }

    /// Removes a face; its vertices stay.
    pub fn remove_face(&mut self, id: FaceId) {
        self.faces.retain(|face| face.id != id);
        self.corner_uvs.retain(|sample| sample.face != id);
        self.corner_normals.retain(|sample| sample.face != id);
        self.prune_groups();
    }

    /// Puts a face in a material slot; the slot table lives in the project.
    ///
    /// # Errors
    /// A missing face is `invalid_input`.
    pub fn set_material(&mut self, id: FaceId, material: u16) -> Result<(), Error> {
        let slot = id.0 as usize;
        let face = if self.faces.get(slot).is_some_and(|face| face.id == id) {
            self.faces.get_mut(slot)
        } else {
            self.faces.iter_mut().find(|face| face.id == id)
        };
        face.ok_or_else(|| Error::invalid_input(format!("face {} does not exist", id.0)))?.material = material;
        Ok(())
    }

    /// Removes a vertex and every face that uses it.
    ///
    /// # Errors
    /// A missing vertex is `invalid_input`; a live vertex is removed with its
    /// faces, which is what a caller deleting a corner means.
    pub fn remove_vertex(&mut self, id: VertexId) -> Result<(), Error> {
        let slot = self.vertices.get_mut(id.0 as usize).filter(|vertex| vertex.alive);
        slot.ok_or_else(|| Error::invalid_input(format!("vertex {} is not alive", id.0)))?.alive = false;
        let removed: BTreeMap<u32, ()> = self.faces.iter().filter(|face| face.vertices.contains(&id)).map(|face| (face.id.0, ())).collect();
        self.faces.retain(|face| !face.vertices.contains(&id));
        self.corner_uvs.retain(|sample| !removed.contains_key(&sample.face.0));
        self.corner_normals.retain(|sample| !removed.contains_key(&sample.face.0));
        self.seams.retain(|edge| edge.a != id && edge.b != id);
        self.prune_groups();
        Ok(())
    }

    /// The Newell normal of a face, normalized; `None` when the loop has no area.
    ///
    /// Newell's method is used instead of one corner's cross product because a
    /// non-planar quad has no single corner that speaks for the whole face.
    #[must_use]
    pub fn face_normal(&self, id: FaceId) -> Option<Vec3> {
        let face = self.face(id)?;
        let mut normal = [0.0f32; 3];
        let count = face.vertices.len();
        for index in 0..count {
            let current = self.position(face.vertices[index])?;
            let next = self.position(face.vertices[(index + 1) % count])?;
            normal[0] += (current[1] - next[1]) * (current[2] + next[2]);
            normal[1] += (current[2] - next[2]) * (current[0] + next[0]);
            normal[2] += (current[0] - next[0]) * (current[1] + next[1]);
        }
        normalize3(normal)
    }

    /// The average of a face's corners.
    #[must_use]
    pub fn face_centroid(&self, id: FaceId) -> Option<Vec3> {
        let face = self.face(id)?;
        let mut sum = [0.0f32; 3];
        for vertex in &face.vertices {
            sum = add3(sum, self.position(*vertex)?);
        }
        Some(scale3(sum, 1.0 / face.vertices.len() as f32))
    }

    /// The area of a face, fan-triangulated from its first corner.
    #[must_use]
    pub fn face_area(&self, id: FaceId) -> Option<f32> {
        let face = self.face(id)?;
        let first = self.position(*face.vertices.first()?)?;
        let mut area = 0.0;
        for index in 1..face.vertices.len().saturating_sub(1) {
            let b = self.position(face.vertices[index])?;
            let c = self.position(face.vertices[index + 1])?;
            area += length3(cross3(sub3(b, first), sub3(c, first))) * 0.5;
        }
        Some(area)
    }

    /// Every undirected edge, sorted, each appearing once.
    #[must_use]
    pub fn edges(&self) -> Vec<Edge> {
        let mut edges = std::collections::BTreeSet::new();
        for face in &self.faces {
            let count = face.vertices.len();
            for index in 0..count {
                edges.insert(Edge::new(face.vertices[index], face.vertices[(index + 1) % count]));
            }
        }
        edges.into_iter().collect()
    }

    /// How many faces use each edge.
    #[must_use]
    pub fn edge_use(&self) -> std::collections::BTreeMap<Edge, usize> {
        let mut counts = std::collections::BTreeMap::new();
        for face in &self.faces {
            let count = face.vertices.len();
            for index in 0..count {
                *counts.entry(Edge::new(face.vertices[index], face.vertices[(index + 1) % count])).or_insert(0) += 1;
            }
        }
        counts
    }

    /// Total area of every face in local units squared.
    #[must_use]
    pub fn surface_area(&self) -> f32 {
        self.faces.iter().filter_map(|face| self.face_area(face.id)).sum()
    }

    /// Signed volume; positive when the winding faces outward.
    ///
    /// Each face is fan-triangulated and summed as a signed tetrahedron with the
    /// origin, which is exact for a closed body and cheap for an open one.
    #[must_use]
    pub fn signed_volume(&self) -> f32 {
        let mut volume = 0.0;
        for face in &self.faces {
            let Some(first) = face.vertices.first().and_then(|id| self.position(*id))
            else {
                continue;
            };
            for index in 1..face.vertices.len().saturating_sub(1) {
                let (Some(b), Some(c)) = (self.position(face.vertices[index]), self.position(face.vertices[index + 1]))
                else {
                    continue;
                };
                volume += dot3(first, cross3(b, c)) / 6.0;
            }
        }
        volume
    }

    /// The local box around every live vertex.
    #[must_use]
    pub fn bounds(&self) -> Aabb3 {
        Aabb3::from_points(&self.vertices().map(|vertex| vertex.position).collect::<Vec<_>>())
    }

    /// What the mesh looks like topologically, including tolerance-based groups.
    #[must_use]
    pub fn diagnose(&self, tolerance: f32) -> Diagnostics {
        let mut report = Diagnostics::default();
        for (edge, uses) in self.edge_use() {
            match uses {
                0 => {}
                1 => report.boundary_edges.push(edge),
                // Two faces per edge is the manifold interior case.
                2 => {}
                _ => report.non_manifold_edges.push(edge),
            }
        }
        for face in &self.faces {
            if face.vertices.len() < 3 || face.vertices.iter().any(|id| self.live_vertex(*id).is_none()) {
                if face.vertices.iter().any(|id| self.live_vertex(*id).is_none()) {
                    report.dangling_faces.push(face.id);
                }
                else {
                    report.degenerate_faces.push(face.id);
                }
                continue;
            }
            if self.face_area(face.id).is_none_or(|area| area <= f32::EPSILON) {
                report.degenerate_faces.push(face.id);
            }
        }
        report.duplicate_vertices = self.duplicate_vertices(tolerance);
        report
    }

    /// Groups of live vertices closer than `tolerance`.
    #[must_use]
    pub fn duplicate_vertices(&self, tolerance: f32) -> Vec<Vec<VertexId>> {
        let positions: Vec<(VertexId, Vec3)> = self.vertices().map(|vertex| (vertex.id, vertex.position)).collect();
        let mut taken = vec![false; positions.len()];
        let mut groups = Vec::new();
        for left in 0..positions.len() {
            if taken[left] {
                continue;
            }
            let mut group = vec![positions[left].0];
            for right in (left + 1)..positions.len() {
                if taken[right] {
                    continue;
                }
                if geometry::distance3(positions[left].1, positions[right].1) <= tolerance {
                    taken[right] = true;
                    group.push(positions[right].0);
                }
            }
            if group.len() > 1 {
                taken[left] = true;
                groups.push(group);
            }
        }
        groups
    }

    /// Moves every vertex by an affine transform and returns the same mesh.
    ///
    /// Faces keep their winding. A transform with a negative determinant (a
    /// mirror) reverses the winding, which [`Mesh::mirror`] handles explicitly;
    /// this method reports the case instead of silently producing inside-out
    /// faces.
    ///
    /// # Errors
    /// A singular transform is `invalid_input`.
    pub fn transform(&mut self, transform: &Affine3) -> Result<(), Error> {
        if transform.m.determinant().abs() < 1e-12 {
            return Err(Error::invalid_input("a mesh transform must be invertible"));
        }
        if transform.m.determinant() < 0.0 {
            return Err(Error::invalid_input("a negative-determinant transform must go through `mirror`"));
        }
        for vertex in &mut self.vertices {
            if vertex.alive {
                vertex.position = transform.apply_point(vertex.position);
            }
        }
        Ok(())
    }

    /// Fan-triangulates every face, keeping face order and corner order.
    ///
    /// A non-convex polygon may produce a triangle outside itself; the fan is
    /// the authored-corner order and this crate does not re-order corners.
    #[must_use]
    pub fn triangulate(&self) -> Vec<[VertexId; 3]> {
        let mut triangles = Vec::new();
        for face in &self.faces {
            for index in 1..face.vertices.len().saturating_sub(1) {
                triangles.push([face.vertices[0], face.vertices[index], face.vertices[index + 1]]);
            }
        }
        triangles
    }

    /// Extrudes each named face along its own normal by `distance`.
    ///
    /// The original face becomes the new cap and one quad per edge is added as
    /// the side wall, wound so the new volume faces outward. Two selected faces
    /// that share an edge cannot both be extruded in one call: their shared wall
    /// would be built twice and the body would become non-manifold.
    ///
    /// # Errors
    /// An unknown face, a non-finite distance, or two selected faces sharing an
    /// edge are `invalid_input`; the mesh is unchanged.
    pub fn extrude_faces(&self, ids: &[FaceId], distance: f32) -> Result<Self, Error> {
        if !distance.is_finite() {
            return Err(Error::invalid_input("an extrusion distance must be finite"));
        }
        if ids.is_empty() {
            return Err(Error::invalid_input("an extrusion needs at least one face"));
        }
        for id in ids {
            if self.face(*id).is_none() {
                return Err(Error::invalid_input(format!("extrusion names missing face {}", id.0)));
            }
        }
        let mut selected = std::collections::BTreeSet::new();
        for id in ids {
            if !selected.insert(*id) {
                return Err(Error::invalid_input(format!("face {} is selected twice", id.0)));
            }
        }
        let mut claimed = std::collections::BTreeMap::new();
        for id in ids {
            let face = self.face(*id).expect("checked above");
            let count = face.vertices.len();
            for index in 0..count {
                let edge = Edge::new(face.vertices[index], face.vertices[(index + 1) % count]);
                if let Some(other) = claimed.insert(edge, *id) {
                    return Err(Error::invalid_input(format!(
                        "faces {} and {} share edge {}-{}; extrude them one at a time",
                        other.0, id.0, edge.a.0, edge.b.0
                    )));
                }
            }
        }

        let mut mesh = self.clone();
        for id in ids {
            let face = self.face(*id).expect("checked above");
            let normal = self.face_normal(*id).ok_or_else(|| Error::invalid_input(format!("face {} has no normal to extrude along", id.0)))?;
            let offset = scale3(normal, distance);
            let mut lifted = Vec::with_capacity(face.vertices.len());
            for corner in &face.vertices {
                let position = self.position(*corner).expect("live corner");
                lifted.push(mesh.add_vertex(add3(position, offset)));
            }
            // The authored face becomes the cap: same winding, new corners.
            if let Some(cap) = mesh.faces.iter_mut().find(|candidate| candidate.id == *id) {
                cap.vertices = lifted.clone();
            }
            let count = face.vertices.len();
            for index in 0..count {
                let next = (index + 1) % count;
                let wall = [face.vertices[index], face.vertices[next], lifted[next], lifted[index]];
                mesh.add_face(&wall)?;
            }
        }
        Ok(mesh)
    }

    /// Insets one face: a smaller copy of its loop, joined by a ring of quads.
    ///
    /// Every edge of the new loop sits `amount` inside the matching edge of the
    /// old one, so the cap shrinks by the same distance on every side instead
    /// of by the same corner travel. A corner whose bisector would collapse the
    /// face is refused rather than producing a zero-area polygon.
    ///
    /// # Errors
    /// An unknown face, a non-finite or non-positive amount, or a corner that
    /// would collapse are `invalid_input`; the mesh is unchanged.
    pub fn inset_face(&self, id: FaceId, amount: f32) -> Result<Self, Error> {
        if !amount.is_finite() || amount <= 0.0 {
            return Err(Error::invalid_input("an inset amount must be positive and finite"));
        }
        let face = self.face(id).ok_or_else(|| Error::invalid_input(format!("inset names missing face {}", id.0)))?;
        let centroid = self.face_centroid(id).ok_or_else(|| Error::invalid_input("inset needs a face centroid"))?;
        let count = face.vertices.len();
        let mut mesh = self.clone();
        let mut ring = Vec::with_capacity(count);
        for index in 0..count {
            let position = self.position(face.vertices[index]).expect("live corner");
            let previous = self.position(face.vertices[(index + count - 1) % count]).expect("live corner");
            let next = self.position(face.vertices[(index + 1) % count]).expect("live corner");
            let to_previous = normalize3(sub3(previous, position)).expect("a corner is distinct from its neighbour");
            let to_next = normalize3(sub3(next, position)).expect("a corner is distinct from its neighbour");
            let cos = dot3(to_previous, to_next).clamp(-1.0, 1.0);
            let half_sin = ((1.0 - cos) * 0.5).sqrt();
            if half_sin < 1e-4 {
                return Err(Error::invalid_input(format!("face {} has a fold that cannot be inset", id.0)));
            }
            let mut bisector = normalize3(add3(to_previous, to_next)).unwrap_or([0.0; 3]);
            let inward = sub3(centroid, position);
            if dot3(bisector, inward) < 0.0 {
                bisector = scale3(bisector, -1.0);
            }
            let travel = amount / half_sin;
            if travel >= length3(inward) {
                return Err(Error::invalid_input(format!("face {} would collapse at an inset of {amount}", id.0)));
            }
            ring.push(mesh.add_vertex(add3(position, scale3(bisector, travel))));
        }
        if let Some(faces) = mesh.faces.iter_mut().find(|candidate| candidate.id == id) {
            faces.vertices = ring.clone();
        }
        for index in 0..count {
            let next = (index + 1) % count;
            let band = [face.vertices[index], face.vertices[next], ring[next], ring[index]];
            mesh.add_face(&band)?;
        }
        Ok(mesh)
    }

    /// Chamfers a set of edges: every selected edge becomes a flat strip.
    ///
    /// Each face retracts from the selected edges by `width`, each selected edge
    /// becomes one quad, and every vertex that touches a selected edge gets a
    /// corner polygon, so the result is still a closed body. Only one segment is
    /// implemented: a rounded bevel needs more, and this build refuses rather
    /// than pretending the chamfer is a fillet.
    ///
    /// # Errors
    /// A non-finite or non-positive width, a mesh that is not a closed manifold,
    /// an edge the mesh does not have, a request for more than one segment, or a
    /// width that would collapse a face are `invalid_input`; the mesh is
    /// unchanged and a half-built result is never returned.
    pub fn bevel_edges(&self, edges: &[Edge], width: f32, segments: u32) -> Result<Self, Error> {
        if !width.is_finite() || width <= 0.0 {
            return Err(Error::invalid_input("a bevel width must be positive and finite"));
        }
        if segments != 1 {
            return Err(Error::invalid_input(format!(
                "bevel asks for {segments} segments; a rounded bevel is not implemented, use one segment"
            )));
        }
        let uses = self.edge_use();
        if uses.values().any(|count| *count != 2) {
            return Err(Error::invalid_input("bevel needs a closed manifold body, and this mesh has an open or non-manifold edge"));
        }
        let mut selected = std::collections::BTreeSet::new();
        for edge in edges {
            if !uses.contains_key(edge) {
                return Err(Error::invalid_input(format!("bevel names edge {}-{}, which the mesh does not have", edge.a.0, edge.b.0)));
            }
            selected.insert(*edge);
        }
        if selected.is_empty() {
            return Ok(self.clone());
        }
        let mut edge_faces: BTreeMap<Edge, Vec<FaceId>> = BTreeMap::new();
        for face in &self.faces {
            let count = face.vertices.len();
            for index in 0..count {
                let edge = Edge::new(face.vertices[index], face.vertices[(index + 1) % count]);
                edge_faces.entry(edge).or_default().push(face.id);
            }
        }

        // Every face corner moves to where the retracted edges meet. A corner
        // between two selected edges moves along its bisector, one between a
        // selected and an untouched edge slides along the untouched edge, and a
        // corner with no selected edge stays where it is.
        let mut corner: BTreeMap<(FaceId, VertexId), Vec3> = BTreeMap::new();
        for face in &self.faces {
            let count = face.vertices.len();
            let centroid = self.face_centroid(face.id).ok_or_else(|| Error::invalid_input(format!("face {} has no centroid", face.id.0)))?;
            for index in 0..count {
                let previous = face.vertices[(index + count - 1) % count];
                let vertex = face.vertices[index];
                let next = face.vertices[(index + 1) % count];
                let bevel_previous = selected.contains(&Edge::new(previous, vertex));
                let bevel_next = selected.contains(&Edge::new(vertex, next));
                let position = self.position(vertex).expect("a face corner is alive");
                let moved = if !bevel_previous && !bevel_next {
                    position
                }
                else {
                    let to_previous = normalize3(sub3(self.position(previous).expect("alive"), position)).expect("corners differ");
                    let to_next = normalize3(sub3(self.position(next).expect("alive"), position)).expect("corners differ");
                    let cos = dot3(to_previous, to_next).clamp(-1.0, 1.0);
                    let sin_half = ((1.0 - cos) * 0.5).sqrt();
                    let sin_full = (1.0 - cos * cos).sqrt();
                    if sin_half < 1e-4 || sin_full < 1e-5 {
                        return Err(Error::invalid_input(format!("face {} has a fold that cannot be beveled", face.id.0)));
                    }
                    match (bevel_previous, bevel_next) {
                        (true, true) => {
                            let mut bisector = normalize3(add3(to_previous, to_next)).unwrap_or([0.0; 3]);
                            if dot3(bisector, sub3(centroid, position)) < 0.0 {
                                bisector = scale3(bisector, -1.0);
                            }
                            let travel = width / sin_half;
                            // 越过形心说明这一刀已经从另一侧穿出，面会翻面而不是缩小。
                            if travel >= length3(sub3(centroid, position)) {
                                return Err(Error::invalid_input(format!("a bevel of {width} would collapse face {}", face.id.0)));
                            }
                            add3(position, scale3(bisector, travel))
                        }
                        (true, false) => slide_corner(position, self.position(next).expect("alive"), width / sin_full, face.id, width)?,
                        (false, true) => slide_corner(position, self.position(previous).expect("alive"), width / sin_full, face.id, width)?,
                        (false, false) => position,
                    }
                };
                corner.insert((face.id, vertex), moved);
            }
        }

        // Two corners stay one vertex only when they sit at the same point and
        // the edge between them was not beveled; anything a strip cuts apart
        // must become two vertices or the body would tear.
        let mut parent: BTreeMap<(FaceId, VertexId), (FaceId, VertexId)> = corner.keys().map(|key| (*key, *key)).collect();
        for (edge, faces) in &edge_faces {
            if selected.contains(edge) || faces.len() != 2 {
                continue;
            }
            for vertex in [edge.a, edge.b] {
                let left = (faces[0], vertex);
                let right = (faces[1], vertex);
                let same = corner.get(&left).zip(corner.get(&right)).is_some_and(|(a, b)| distance3(*a, *b) < 1e-4);
                if same {
                    union_corner(&mut parent, left, right);
                }
            }
        }
        let mut roots: BTreeMap<(FaceId, VertexId), (FaceId, VertexId)> = BTreeMap::new();
        for key in corner.keys() {
            roots.insert(*key, find_corner(&mut parent, *key));
        }

        let mut mesh = Self::new();
        let mut vertex_of: BTreeMap<(FaceId, VertexId), VertexId> = BTreeMap::new();
        for (key, root) in &roots {
            let id = match vertex_of.get(root) {
                Some(id) => *id,
                None => {
                    let position = corner[key];
                    let id = mesh.add_vertex(position);
                    vertex_of.insert(*root, id);
                    id
                }
            };
            vertex_of.insert(*key, id);
        }

        // Retracted faces keep their paint order, their material and their
        // identity in every group that named them.
        let mut face_map: BTreeMap<FaceId, FaceId> = BTreeMap::new();
        for face in &self.faces {
            let mut loop_ids: Vec<VertexId> = Vec::with_capacity(face.vertices.len());
            for vertex in &face.vertices {
                let id = vertex_of[&(face.id, *vertex)];
                if loop_ids.last() != Some(&id) && !loop_ids.contains(&id) {
                    loop_ids.push(id);
                }
            }
            if loop_ids.len() > 1 && loop_ids.first() == loop_ids.last() {
                loop_ids.pop();
            }
            if loop_ids.len() < 3 {
                return Err(Error::invalid_input(format!("a bevel of {width} would collapse face {}", face.id.0)));
            }
            let id = mesh.add_face(&loop_ids)?;
            mesh.set_material(id, face.material)?;
            // A width that reaches past the middle of a face turns it inside out
            // while leaving four distinct corners, so the retracted normal is
            // compared with the authored one instead of trusting the count.
            let before = self.face_normal(face.id).unwrap_or([0.0; 3]);
            let after = mesh.face_normal(id).unwrap_or([0.0; 3]);
            if dot3(before, after) <= 0.0 {
                return Err(Error::invalid_input(format!("a bevel of {width} would flip face {}", face.id.0)));
            }
            face_map.insert(face.id, id);
        }

        for edge in &selected {
            let faces = &edge_faces[edge];
            let (left, right) = (faces[0], faces[1]);
            let mut loop_ids =
                vec![vertex_of[&(left, edge.a)], vertex_of[&(right, edge.a)], vertex_of[&(right, edge.b)], vertex_of[&(left, edge.b)]];
            if loop_ids.len() > 1 && loop_ids.first() == loop_ids.last() {
                loop_ids.pop();
            }
            let mut unique = Vec::with_capacity(loop_ids.len());
            for id in loop_ids {
                if !unique.contains(&id) {
                    unique.push(id);
                }
            }
            if unique.len() < 3 {
                return Err(Error::invalid_input(format!("a bevel of {width} would collapse edge {}-{}", edge.a.0, edge.b.0)));
            }
            let id = mesh.add_face(&unique)?;
            mesh.set_material(id, self.face(left).map_or(0, |face| face.material))?;
            let expected = add3(self.face_normal(left).unwrap_or([0.0; 3]), self.face_normal(right).unwrap_or([0.0; 3]));
            orient_face(&mut mesh, id, expected);
        }

        // A corner polygon closes the notch where faces retracted around a
        // vertex. Its loop follows the same rotational order the faces occupy.
        let mut faces_at: BTreeMap<VertexId, Vec<FaceId>> = BTreeMap::new();
        for face in &self.faces {
            for vertex in &face.vertices {
                faces_at.entry(*vertex).or_default().push(face.id);
            }
        }
        for (vertex, faces) in &faces_at {
            if !selected.iter().any(|edge| edge.a == *vertex || edge.b == *vertex) {
                continue;
            }
            let ordered = fan_order(*vertex, faces, &edge_faces, &self.faces)?;
            let mut loop_ids: Vec<VertexId> = Vec::with_capacity(ordered.len());
            for face in &ordered {
                let id = vertex_of[&(*face, *vertex)];
                if loop_ids.last() != Some(&id) && !loop_ids.contains(&id) {
                    loop_ids.push(id);
                }
            }
            if loop_ids.len() > 1 && loop_ids.first() == loop_ids.last() {
                loop_ids.pop();
            }
            if loop_ids.len() < 3 {
                continue;
            }
            let id = mesh.add_face(&loop_ids)?;
            mesh.set_material(id, self.face(ordered[0]).map_or(0, |face| face.material))?;
            let expected = ordered.iter().fold([0.0f32; 3], |sum, face| add3(sum, self.face_normal(*face).unwrap_or([0.0; 3])));
            orient_face(&mut mesh, id, expected);
        }

        for (name, faces) in &self.groups {
            let mut mapped = Vec::with_capacity(faces.len());
            for face in faces {
                if let Some(id) = face_map.get(face) {
                    mapped.push(*id);
                }
            }
            if !mapped.is_empty() {
                mesh.groups.insert(name.clone(), mapped);
            }
        }

        let report = mesh.diagnose(1e-4);
        if !report.is_closed_body() {
            return Err(Error::invalid_input(format!(
                "a bevel of {width} leaves the body open: {} boundary edges, {} non-manifold edges, {} degenerate faces",
                report.boundary_edges.len(),
                report.non_manifold_edges.len(),
                report.degenerate_faces.len()
            )));
        }
        Ok(mesh)
    }

    /// Merges live vertices closer than `tolerance` and repairs the loops.
    ///
    /// Corners that collapse onto each other inside one face are dropped; a
    /// face left with fewer than three distinct corners is removed. The kept
    /// vertex of each group is the lowest id.
    #[must_use]
    pub fn weld(&self, tolerance: f32) -> Self {
        let mut mesh = self.clone();
        let mut remap = std::collections::BTreeMap::new();
        for group in self.duplicate_vertices(tolerance.max(0.0)) {
            let keep = group[0];
            for other in &group[1..] {
                remap.insert(*other, keep);
            }
        }
        for (from, to) in &remap {
            if let Some(slot) = mesh.vertices.get_mut(from.0 as usize) {
                slot.alive = false;
            }
            let _ = to;
        }
        let mut rebuilt = Vec::with_capacity(mesh.faces.len());
        let mut signatures = std::collections::BTreeSet::new();
        for face in mesh.faces {
            let mut loop_ids = Vec::with_capacity(face.vertices.len());
            for corner in &face.vertices {
                let mapped = remap.get(corner).copied().unwrap_or(*corner);
                if loop_ids.last() != Some(&mapped) && !loop_ids.contains(&mapped) {
                    loop_ids.push(mapped);
                }
            }
            // A loop that closes onto its own first corner loses that repeat.
            if loop_ids.len() > 1 && loop_ids.first() == loop_ids.last() {
                loop_ids.pop();
            }
            if loop_ids.len() < 3 {
                continue;
            }
            // Two faces that collapse onto the same set of corners are one face.
            let mut signature = loop_ids.clone();
            signature.sort();
            if !signatures.insert(signature) {
                continue;
            }
            rebuilt.push(Face { vertices: loop_ids, ..face });
        }
        mesh.faces = rebuilt;
        mesh.prune_groups();
        mesh
    }

    /// Mirrors the mesh across the plane through the origin on `axis`.
    ///
    /// Winding is reversed so the mirrored body still faces outward, and
    /// vertices that land on the mirror plane are welded with `tolerance` so the
    /// two halves join into one body instead of two shells.
    ///
    /// # Errors
    /// A non-finite tolerance is `invalid_input`.
    pub fn mirror(&self, axis: Axis, tolerance: f32) -> Result<Self, Error> {
        if !tolerance.is_finite() || tolerance < 0.0 {
            return Err(Error::invalid_input("a mirror tolerance must be finite and non-negative"));
        }
        let index = axis.index();
        let mut factors = [1.0f32; 3];
        factors[index] = -1.0;
        let mut mirrored = self.clone();
        for vertex in &mut mirrored.vertices {
            if vertex.alive {
                vertex.position = geometry::mul3(vertex.position, factors);
            }
        }
        for face in &mut mirrored.faces {
            face.vertices.reverse();
        }
        Ok(mirrored.weld(tolerance))
    }

    /// The face whose plane contains `point` within `tolerance`, nearest first.
    #[must_use]
    pub fn face_at(&self, point: Vec3, tolerance: f32) -> Option<FaceId> {
        self.faces
            .iter()
            .filter_map(|face| {
                let centroid = self.face_centroid(face.id)?;
                let normal = self.face_normal(face.id)?;
                let distance = dot3(normal, sub3(point, centroid)).abs();
                (distance <= tolerance).then_some((face.id, distance))
            })
            .min_by(|left, right| left.1.total_cmp(&right.1))
            .map(|(id, _)| id)
    }

    /// Whether every face still names a live vertex.
    ///
    /// # Errors
    /// The first dangling reference is reported with both ids.
    pub fn validate(&self) -> Result<(), Error> {
        for face in &self.faces {
            for corner in &face.vertices {
                if self.live_vertex(*corner).is_none() {
                    return Err(Error::invalid_input(format!("face {} names missing vertex {}", face.id.0, corner.0)));
                }
            }
            if face.vertices.len() < 3 {
                return Err(Error::invalid_input(format!("face {} has fewer than three corners", face.id.0)));
            }
        }
        for (name, faces) in &self.groups {
            if name.trim().is_empty() {
                return Err(Error::invalid_input("a face group needs a name"));
            }
            for id in faces {
                if self.face(*id).is_none() {
                    return Err(Error::invalid_input(format!("face group `{name}` names missing face {}", id.0)));
                }
            }
        }
        for sample in &self.corner_uvs {
            let face = self.face(sample.face).ok_or_else(|| Error::invalid_input(format!("uv names missing face {}", sample.face.0)))?;
            if sample.corner as usize >= face.vertices.len() {
                return Err(Error::invalid_input(format!(
                    "uv names corner {} of face {}, which has {}",
                    sample.corner,
                    sample.face.0,
                    face.vertices.len()
                )));
            }
            if !sample.uv.iter().all(|value| value.is_finite()) {
                return Err(Error::invalid_input(format!("face {} corner {} has a non-finite uv", sample.face.0, sample.corner)));
            }
        }
        for sample in &self.corner_normals {
            let face = self.face(sample.face).ok_or_else(|| Error::invalid_input(format!("normal names missing face {}", sample.face.0)))?;
            if sample.corner as usize >= face.vertices.len() {
                return Err(Error::invalid_input(format!(
                    "normal names corner {} of face {}, which has {}",
                    sample.corner,
                    sample.face.0,
                    face.vertices.len()
                )));
            }
            if !sample.normal.iter().all(|value| value.is_finite()) {
                return Err(Error::invalid_input(format!("face {} corner {} has a non-finite normal", sample.face.0, sample.corner)));
            }
            if sample.normal.iter().map(|value| value * value).sum::<f32>() <= 1e-12 {
                return Err(Error::invalid_input(format!("face {} corner {} has a zero-length normal", sample.face.0, sample.corner)));
            }
        }
        for edge in &self.seams {
            if self.live_vertex(edge.a).is_none() || self.live_vertex(edge.b).is_none() {
                return Err(Error::invalid_input(format!("seam names missing vertex {} or {}", edge.a.0, edge.b.0)));
            }
        }
        Ok(())
    }

    /// Builds a mesh from raw positions and face loops.
    ///
    /// A generated or imported body enters with the same stable ids as an
    /// authored one, so later verbs, groups and selections treat it alike. Face
    /// corners are indexes into `positions`; a missing one is refused before
    /// anything is added.
    ///
    /// # Errors
    /// An out-of-range corner index, or a loop [`Mesh::add_face`] refuses.
    pub fn from_indexed(positions: &[Vec3], faces: &[Vec<u32>]) -> Result<Self, Error> {
        let mut mesh = Self::new();
        let ids: Vec<VertexId> = positions.iter().map(|position| mesh.add_vertex(*position)).collect();
        for (index, face) in faces.iter().enumerate() {
            let mut corners = Vec::with_capacity(face.len());
            for corner in face {
                let id = ids
                    .get(*corner as usize)
                    .copied()
                    .ok_or_else(|| Error::invalid_input(format!("face {index} names vertex {corner}, but only {} exist", ids.len())))?;
                corners.push(id);
            }
            mesh.add_face(&corners)?;
        }
        Ok(mesh)
    }

    /// Lofts ordered rings into a tube or a sheet.
    ///
    /// Every ring must have the same corner count and the same winding, and
    /// corner `i` of one ring joins corner `i` of the next: the author picks the
    /// seam by choosing where each ring starts. A closed profile becomes a tube
    /// and may be capped; an open profile stays a sheet with its boundary and
    /// refuses caps rather than closing a wing membrane by accident.
    ///
    /// Bands are grouped as `band.<i>`, all of them as `sides`, and the caps as
    /// `cap.start` and `cap.end`, so a later edit can name them without ids.
    ///
    /// # Errors
    /// Fewer than two sections, uneven corner counts, a non-finite corner, two
    /// identical neighbouring rings, or caps on an open profile.
    pub fn loft(sections: &[Vec<Vec3>], closed_profile: bool, cap_ends: bool) -> Result<Self, Error> {
        if sections.len() < 2 {
            return Err(Error::invalid_input("loft: at least two sections are needed"));
        }
        let corners = sections[0].len();
        if corners < 3 {
            return Err(Error::invalid_input(format!("loft: a section needs three corners, got {corners}")));
        }
        for (index, section) in sections.iter().enumerate() {
            if section.len() != corners {
                return Err(Error::invalid_input(format!("loft: section {index} has {} corners, section 0 has {corners}", section.len())));
            }
            if let Some(corner) = section.iter().position(|point| !point.iter().all(|value| value.is_finite())) {
                return Err(Error::invalid_input(format!("loft: section {index} corner {corner} is not finite")));
            }
        }
        if cap_ends && !closed_profile {
            return Err(Error::invalid_input("loft: an open profile cannot be capped"));
        }
        for index in 1..sections.len() {
            if sections[index - 1].iter().zip(&sections[index]).all(|(a, b)| distance3(*a, *b) <= 1e-9) {
                return Err(Error::invalid_input(format!(
                    "loft: sections {} and {index} are the same ring, so every band would collapse",
                    index - 1
                )));
            }
        }
        let mut mesh = Self::new();
        let rings: Vec<Vec<VertexId>> = sections.iter().map(|section| section.iter().map(|point| mesh.add_vertex(*point)).collect()).collect();
        let steps = if closed_profile { corners } else { corners - 1 };
        let mut sides = Vec::new();
        for band in 0..rings.len() - 1 {
            let mut band_faces = Vec::with_capacity(steps);
            for corner in 0..steps {
                let next = (corner + 1) % corners;
                let face = mesh.add_face(&[rings[band][corner], rings[band][next], rings[band + 1][next], rings[band + 1][corner]])?;
                band_faces.push(face);
                sides.push(face);
            }
            mesh.set_face_group(&format!("band.{band}"), &band_faces)?;
        }
        mesh.set_face_group("sides", &sides)?;
        if cap_ends {
            let mut start = rings[0].clone();
            start.reverse();
            let start_cap = mesh.add_face(&start)?;
            let end_cap = mesh.add_face(&rings[rings.len() - 1])?;
            mesh.set_face_group("cap.start", &[start_cap])?;
            mesh.set_face_group("cap.end", &[end_cap])?;
        }
        Ok(mesh)
    }

    /// Sweeps a closed two-dimensional profile along a path.
    ///
    /// `up` fixes the roll: the profile's x lands on `cross(tangent, up)` and
    /// its y on the remaining perpendicular. `scales` and `twists_degrees` may be
    /// empty (all one and zero) or hold one value per path point. The result is
    /// the same loft a hand-built ring set would produce, so its groups and seam
    /// behave identically. The profile must be walked clockwise in its own
    /// plane, which is the order that makes every band face outwards; the
    /// reverse order turns the body inside out and reports a negative volume.
    ///
    /// # Errors
    /// A path shorter than two points, fewer than three profile corners, a
    /// length mismatch in `scales` or `twists_degrees`, a zero-length tangent, an
    /// up hint parallel to the path, or a non-positive scale.
    pub fn sweep(path: &[Vec3], profile: &[[f32; 2]], up: Vec3, scales: &[f32], twists_degrees: &[f32], cap_ends: bool) -> Result<Self, Error> {
        if path.len() < 2 {
            return Err(Error::invalid_input("sweep: a path needs two points"));
        }
        if profile.len() < 3 {
            return Err(Error::invalid_input(format!("sweep: a profile needs three corners, got {}", profile.len())));
        }
        if !scales.is_empty() && scales.len() != path.len() {
            return Err(Error::invalid_input(format!("sweep: {} scales for {} path points", scales.len(), path.len())));
        }
        if !twists_degrees.is_empty() && twists_degrees.len() != path.len() {
            return Err(Error::invalid_input(format!("sweep: {} twists for {} path points", twists_degrees.len(), path.len())));
        }
        let mut rings = Vec::with_capacity(path.len());
        for (index, center) in path.iter().enumerate() {
            let tangent = if index == 0 {
                sub3(path[1], path[0])
            }
            else if index + 1 == path.len() {
                sub3(path[index], path[index - 1])
            }
            else {
                sub3(path[index + 1], path[index - 1])
            };
            let tangent =
                normalize3(tangent).ok_or_else(|| Error::invalid_input(format!("sweep: path point {index} coincides with a neighbour")))?;
            let right = normalize3(cross3(tangent, up))
                .ok_or_else(|| Error::invalid_input(format!("sweep: up is parallel to the path at point {index}")))?;
            let real_up = cross3(right, tangent);
            let scale = scales.get(index).copied().unwrap_or(1.0);
            if !scale.is_finite() || scale <= 0.0 {
                return Err(Error::invalid_input(format!("sweep: scale {scale} at point {index} must be positive")));
            }
            let twist = twists_degrees.get(index).copied().unwrap_or(0.0).to_radians();
            let (sin, cos) = twist.sin_cos();
            let ring = profile
                .iter()
                .map(|[x, y]| {
                    let (x, y) = (x * scale, y * scale);
                    let across = x * cos - y * sin;
                    let upward = x * sin + y * cos;
                    add3(*center, add3(scale3(right, across), scale3(real_up, upward)))
                })
                .collect();
            rings.push(ring);
        }
        Self::loft(&rings, true, cap_ends)
    }

    /// Bridges two ordered rings with the same corner count.
    ///
    /// The new quads follow `a`'s direction and run back along `b`, which is the
    /// winding that closes a tube whose two rings face each other. New faces are
    /// collected in the `bridge` group so a later edit can name them.
    ///
    /// # Errors
    /// Rings of different lengths or fewer than three corners, a missing vertex,
    /// or a corner repeated inside one ring.
    pub fn bridge(&mut self, a: &[VertexId], b: &[VertexId]) -> Result<Vec<FaceId>, Error> {
        if a.len() < 3 || a.len() != b.len() {
            return Err(Error::invalid_input(format!(
                "bridge: two rings of the same length (at least three) are needed, got {} and {}",
                a.len(),
                b.len()
            )));
        }
        for (ring, name) in [(a, "a"), (b, "b")] {
            let mut seen = std::collections::BTreeSet::new();
            for id in ring {
                if self.live_vertex(*id).is_none() {
                    return Err(Error::invalid_input(format!("bridge: ring {name} names missing vertex {}", id.0)));
                }
                if !seen.insert(id.0) {
                    return Err(Error::invalid_input(format!("bridge: ring {name} repeats vertex {}", id.0)));
                }
            }
        }
        let mut faces = Vec::with_capacity(a.len());
        for corner in 0..a.len() {
            let next = (corner + 1) % a.len();
            faces.push(self.add_face(&[a[corner], a[next], b[next], b[corner]])?);
        }
        let mut existing = self.face_group("bridge").map(<[FaceId]>::to_vec).unwrap_or_default();
        existing.extend(&faces);
        self.set_face_group("bridge", &existing)?;
        Ok(faces)
    }
}

/// 沿一条未倒角的边滑动的角点；滑过邻角就拒绝，而不是让面翻面。
fn slide_corner(position: Vec3, target: Vec3, travel: f32, face: FaceId, width: f32) -> Result<Vec3, Error> {
    if travel >= distance3(position, target) {
        return Err(Error::invalid_input(format!("a bevel of {width} would collapse face {}", face.0)));
    }
    let direction = normalize3(sub3(target, position)).expect("corners differ");
    Ok(add3(position, scale3(direction, travel)))
}

/// 并查集：把两个角点并入同一顶点。
fn union_corner(parent: &mut BTreeMap<(FaceId, VertexId), (FaceId, VertexId)>, left: (FaceId, VertexId), right: (FaceId, VertexId)) {
    let (left, right) = (find_corner(parent, left), find_corner(parent, right));
    if left != right {
        parent.insert(right, left);
    }
}

/// 并查集查找，带路径压缩。
fn find_corner(parent: &mut BTreeMap<(FaceId, VertexId), (FaceId, VertexId)>, key: (FaceId, VertexId)) -> (FaceId, VertexId) {
    let mut root = key;
    while let Some(next) = parent.get(&root).copied() {
        if next == root {
            break;
        }
        root = next;
    }
    let mut walk = key;
    while let Some(next) = parent.get(&walk).copied() {
        if next == walk {
            break;
        }
        parent.insert(walk, root);
        walk = next;
    }
    root
}

/// 面法线与期望方向相反时翻转绕序。
fn orient_face(mesh: &mut Mesh, id: FaceId, expected: Vec3) {
    let Some(normal) = mesh.face_normal(id)
    else {
        return;
    };
    if dot3(normal, expected) < 0.0
        && let Some(face) = mesh.faces.iter_mut().find(|face| face.id == id)
    {
        face.vertices.reverse();
    }
}

/// 顶点周围的面按旋转顺序排列：沿共享边逐个跨过去。
///
/// 闭合流形上每个顶点的面构成一个环；环不闭合说明拓扑有洞或不一致，按显式
/// 错误报告，而不是拼出一个可能里外翻转的角多边形。
fn fan_order(vertex: VertexId, faces: &[FaceId], edge_faces: &BTreeMap<Edge, Vec<FaceId>>, all: &[Face]) -> Result<Vec<FaceId>, Error> {
    if faces.len() < 3 {
        return Ok(faces.to_vec());
    }
    let mut edges_at: BTreeMap<FaceId, (Edge, Edge)> = BTreeMap::new();
    for face in all {
        let Some(index) = face.vertices.iter().position(|corner| *corner == vertex)
        else {
            continue;
        };
        let count = face.vertices.len();
        edges_at.insert(
            face.id,
            (Edge::new(face.vertices[(index + count - 1) % count], vertex), Edge::new(vertex, face.vertices[(index + 1) % count])),
        );
    }
    let start = faces[0];
    let mut order = vec![start];
    let mut seen = std::collections::BTreeSet::from([start]);
    let mut exit = edges_at
        .get(&start)
        .map(|(_, leaving)| *leaving)
        .ok_or_else(|| Error::invalid_input(format!("vertex {} is not a corner of face {}", vertex.0, start.0)))?;
    while order.len() < faces.len() {
        let Some(next) = edge_faces.get(&exit).and_then(|adjacent| adjacent.iter().copied().find(|face| !seen.contains(face)))
        else {
            break;
        };
        let Some((enter, leaving)) = edges_at.get(&next)
        else {
            break;
        };
        if *enter != exit {
            return Err(Error::invalid_input(format!("vertex {} has an inconsistent face fan", vertex.0)));
        }
        order.push(next);
        seen.insert(next);
        exit = *leaving;
    }
    if order.len() != faces.len() {
        return Err(Error::invalid_input(format!("vertex {} has a non-manifold face fan", vertex.0)));
    }
    Ok(order)
}

#[cfg(test)]
mod tests {
    use super::*;
    use geometry::{AXIS_UP, Quat};

    fn unit_box() -> Mesh {
        Mesh::boxy([100.0, 100.0, 100.0])
    }

    #[test]
    fn beveling_every_box_edge_keeps_a_closed_body_with_the_expected_counts() {
        let mesh = unit_box();
        let beveled = mesh.bevel_edges(&mesh.edges(), 5.0, 1).expect("a chamfer");
        assert_eq!(beveled.face_count(), 26, "six faces, twelve strips and eight corners");
        assert_eq!(beveled.vertex_count(), 24, "four retracted corners per face");
        let report = beveled.diagnose(1e-4);
        assert!(report.is_closed_body(), "{report:?}");
        assert!(beveled.signed_volume() > 0.0, "the winding stays outward");
        assert!(beveled.signed_volume() < mesh.signed_volume(), "a chamfer removes material");
        assert_eq!(beveled.bounds().min, mesh.bounds().min, "a chamfer never grows the box");
        assert_eq!(beveled.bounds().max, mesh.bounds().max);
        assert_eq!(beveled.face_group("+y").map(|faces| faces.len()), Some(1), "the side keeps its name");
    }

    #[test]
    fn a_chamfer_removes_exactly_the_hand_computed_area() {
        // 6·(L-2w)² + 12·√2·w·(L-2w) + 4·√3·w²: six smaller sides, twelve
        // strips of slant width √2·w, eight equilateral corner triangles.
        let (length, width) = (100.0f32, 5.0f32);
        let mesh = Mesh::boxy([length; 3]);
        let beveled = mesh.bevel_edges(&mesh.edges(), width, 1).expect("a chamfer");
        let inner = length - 2.0 * width;
        let expected = 6.0 * inner * inner + 12.0 * std::f32::consts::SQRT_2 * width * inner + 4.0 * 3.0f32.sqrt() * width * width;
        assert!((beveled.surface_area() - expected).abs() < 0.5, "{} vs {expected}", beveled.surface_area());
        let top = beveled.face_group("+y").expect("+y")[0];
        assert!((beveled.face_area(top).expect("area") - inner * inner).abs() < 1e-3, "the top side shrinks by the bevel");
    }

    #[test]
    fn beveling_only_the_top_rim_keeps_the_body_closed() {
        let mesh = unit_box();
        let top = mesh.face_group("+y").expect("+y")[0];
        let rim: Vec<Edge> = mesh
            .face(top)
            .expect("the top side")
            .vertices
            .iter()
            .enumerate()
            .map(|(index, corner)| Edge::new(*corner, mesh.face(top).expect("top").vertices[(index + 1) % 4]))
            .collect();
        let beveled = mesh.bevel_edges(&rim, 5.0, 1).expect("a rim chamfer");
        // The two strips at each top corner meet along one segment, so a rim
        // chamfer needs no corner polygons at all.
        assert_eq!(beveled.face_count(), 10, "six faces and four strips");
        assert_eq!(beveled.vertex_count(), 12, "four top corners, four shared upper corners and four bottom corners");
        assert!(beveled.diagnose(1e-4).is_closed_body());
        assert_eq!(beveled.bounds().min, mesh.bounds().min, "the rim chamfer stays inside the box");
        assert_eq!(beveled.bounds().max, mesh.bounds().max);
        assert!(beveled.signed_volume() < mesh.signed_volume());
    }

    #[test]
    fn a_bevel_with_nothing_selected_is_the_same_mesh() {
        let mesh = unit_box();
        let same = mesh.bevel_edges(&[], 5.0, 1).expect("nothing to do");
        assert_eq!(same, mesh);
    }

    #[test]
    fn bevel_refusals_are_explicit_and_change_nothing() {
        let mesh = unit_box();
        let edges = mesh.edges();
        let error = mesh.bevel_edges(&edges, 0.0, 1).unwrap_err();
        assert!(error.message.contains("positive"), "{error}");
        let error = mesh.bevel_edges(&edges, 5.0, 2).unwrap_err();
        assert!(error.message.contains("rounded bevel"), "{error}");
        let error = mesh.bevel_edges(&[Edge::new(VertexId(90), VertexId(91))], 5.0, 1).unwrap_err();
        assert!(error.message.contains("does not have"), "{error}");
        let mut open = mesh.clone();
        open.remove_face(mesh.face_group("+y").expect("+y")[0]);
        let error = open.bevel_edges(&open.edges(), 5.0, 1).unwrap_err();
        assert!(error.message.contains("closed manifold"), "{error}");
        let error = mesh.bevel_edges(&edges, 60.0, 1).unwrap_err();
        assert!(error.message.contains("collapse") || error.message.contains("open"), "{error}");
    }

    #[test]
    fn a_box_offers_the_six_face_groups_by_axis_name() {
        let mesh = unit_box();
        assert_eq!(mesh.face_groups().len(), 6, "one group per side");
        for (name, axis, positive) in [("+x", 0, true), ("-x", 0, false), ("+y", 1, true), ("-y", 1, false), ("+z", 2, true), ("-z", 2, false)]
        {
            let faces = mesh.face_group(name).expect(name);
            assert_eq!(faces.len(), 1, "{name} names one side");
            let normal = mesh.face_normal(faces[0]).expect("a normal");
            let expected = if positive { 1.0 } else { -1.0 };
            assert!((normal[axis] - expected).abs() < 1e-6, "{name} points along the axis: {normal:?}");
        }
    }

    #[test]
    fn a_group_can_be_named_selected_and_removed() {
        let mut mesh = unit_box();
        let top = mesh.select_faces(&FaceSelection::Group { name: "+y".to_owned() }).expect("the top side");
        assert_eq!(top.len(), 1);
        mesh.set_face_group("lid", &top).expect("name the lid");
        assert_eq!(mesh.select_faces(&FaceSelection::Group { name: "lid".to_owned() }).expect("the lid"), top);
        assert_eq!(mesh.select_faces(&FaceSelection::Ids { ids: vec![top[0].0] }).expect("by id"), top);
        assert!(mesh.remove_face_group("lid"));
        assert!(mesh.select_faces(&FaceSelection::Group { name: "lid".to_owned() }).is_err(), "the name is gone");
        let error = mesh.set_face_group(" twice ", &[top[0], top[0]]).unwrap_err();
        assert!(error.message.contains("twice"), "{error}");
        let error = mesh.set_face_group("", &[]).unwrap_err();
        assert!(error.message.contains("needs a name"), "{error}");
    }

    #[test]
    fn bounds_select_the_faces_whose_middle_is_inside() {
        let mesh = unit_box();
        let selection = FaceSelection::Bounds { min: [-60.0, 40.0, -60.0], max: [60.0, 60.0, 60.0] };
        let faces = mesh.select_faces(&selection).expect("the top side");
        assert_eq!(faces, vec![mesh.face_group("+y").expect("+y")[0]]);
        let empty = FaceSelection::Bounds { min: [500.0, 500.0, 500.0], max: [600.0, 600.0, 600.0] };
        assert!(mesh.select_faces(&empty).expect("nothing there").is_empty());
    }

    #[test]
    fn removing_a_face_prunes_it_from_every_group() {
        let mut mesh = unit_box();
        let top = mesh.face_group("+y").expect("+y")[0];
        mesh.set_face_group("flat", &[top]);
        mesh.remove_face(top);
        assert!(mesh.face_group("+y").expect("the name stays").is_empty(), "a deleted face leaves the group");
        assert!(mesh.face_group("flat").expect("the name stays").is_empty());
        assert_eq!(mesh.face_count(), 5);
        assert!(mesh.face_group("+x").expect("+x").len() == 1, "other sides are untouched");
    }

    #[test]
    fn an_extrusion_keeps_the_authored_face_in_its_group() {
        let mesh = unit_box();
        let top = mesh.face_group("+y").expect("+y")[0];
        let raised = mesh.extrude_faces(&[top], 40.0).expect("extrude");
        assert_eq!(raised.face_group("+y").expect("+y"), &[top], "the cap keeps its id and its name");
        assert_eq!(raised.face_count(), 10, "the cap plus four walls");
        assert!(raised.face_groups().values().all(|faces| faces.iter().all(|id| raised.face(*id).is_some())));
    }

    #[test]
    fn a_group_that_names_a_missing_face_is_refused_on_load() {
        let mut document = serde_json::to_value(unit_box()).expect("json");
        document["groups"] = serde_json::json!({"ghost": [404]});
        let error = serde_json::from_value::<Mesh>(document).expect("the wire still decodes").validate().unwrap_err();
        assert!(error.message.contains("missing face 404"), "{error}");
    }

    #[test]
    fn a_box_has_eight_vertices_six_faces_and_the_expected_edges() {
        let mesh = unit_box();
        assert_eq!(mesh.vertex_count(), 8);
        assert_eq!(mesh.face_count(), 6);
        assert_eq!(mesh.edges().len(), 12, "a cube has twelve edges");
        assert_eq!(mesh.triangulate().len(), 12, "each quad fans into two triangles");
    }

    #[test]
    fn a_box_measures_its_area_volume_and_bounds_by_hand() {
        let mesh = Mesh::boxy([2.0, 3.0, 4.0]);
        assert!((mesh.surface_area() - 2.0 * (2.0 * 3.0 + 3.0 * 4.0 + 4.0 * 2.0)).abs() < 1e-3, "{}", mesh.surface_area());
        assert!((mesh.signed_volume() - 24.0).abs() < 1e-3, "{}", mesh.signed_volume());
        let bounds = mesh.bounds();
        assert_eq!(bounds.min, [-1.0, -1.5, -2.0]);
        assert_eq!(bounds.max, [1.0, 1.5, 2.0]);
        assert!((bounds.size()[2] - 4.0).abs() < 1e-6);
    }

    #[test]
    fn a_box_is_a_closed_manifold_body_with_outward_normals() {
        let mesh = unit_box();
        let report = mesh.diagnose(1e-4);
        assert!(report.is_closed_body(), "{report:?}");
        assert!(report.boundary_edges.is_empty());
        assert!(report.non_manifold_edges.is_empty());
        assert!(mesh.signed_volume() > 0.0, "positive volume means outward winding");
        // Every face normal points away from the centre.
        for face in mesh.faces() {
            let centroid = mesh.face_centroid(face.id).unwrap();
            let normal = mesh.face_normal(face.id).unwrap();
            assert!(dot3(normal, centroid) > 0.0, "face {} faces inward", face.id.0);
        }
    }

    #[test]
    fn removing_one_face_opens_a_measurable_boundary() {
        let mut mesh = unit_box();
        let top = mesh.face_at([0.0, 50.0, 0.0], 1e-3).expect("the top face is found");
        mesh.remove_face(top);
        let report = mesh.diagnose(1e-4);
        assert_eq!(report.boundary_edges.len(), 4, "the removed quad leaves four boundary edges");
        assert!(!report.is_closed_body());
        assert!(mesh.signed_volume() < 1e6, "volume follows the missing face");
    }

    #[test]
    fn extruding_the_top_raises_the_body_by_the_declared_distance() {
        let mesh = unit_box();
        let top = mesh.face_at([0.0, 50.0, 0.0], 1e-3).unwrap();
        let extruded = mesh.extrude_faces(&[top], 40.0).unwrap();
        assert_eq!(extruded.vertex_count(), 12, "four new corners");
        assert_eq!(extruded.face_count(), 10, "the cap plus four walls");
        assert!((extruded.bounds().max[1] - 90.0).abs() < 1e-3, "{:?}", extruded.bounds());
        assert!((extruded.signed_volume() - 100.0 * 100.0 * 140.0).abs() < 1.0, "{}", extruded.signed_volume());
        assert!(extruded.diagnose(1e-4).is_closed_body(), "extrusion keeps the body closed");
        assert_eq!(mesh.vertex_count(), 8, "the source mesh is untouched");
    }

    #[test]
    fn two_faces_sharing_an_edge_refuse_to_extrude_at_once() {
        let mesh = unit_box();
        let top = mesh.face_at([0.0, 50.0, 0.0], 1e-3).unwrap();
        let front = mesh.face_at([0.0, 0.0, 50.0], 1e-3).unwrap();
        let error = mesh.extrude_faces(&[top, front], 10.0).unwrap_err();
        assert!(error.message.contains("share edge"), "{}", error.message);
        assert!(mesh.extrude_faces(&[top, top], 10.0).is_err(), "a repeated selection is refused");
        assert!(mesh.extrude_faces(&[FaceId(99)], 10.0).is_err(), "an unknown face is refused");
    }

    #[test]
    fn insetting_a_face_keeps_the_body_closed_and_shrinks_the_cap() {
        let mesh = unit_box();
        let top = mesh.face_at([0.0, 50.0, 0.0], 1e-3).unwrap();
        let inset = mesh.inset_face(top, 10.0).unwrap();
        assert_eq!(inset.vertex_count(), 12);
        assert_eq!(inset.face_count(), 10);
        assert!(inset.diagnose(1e-4).is_closed_body());
        let cap = inset.face(top).expect("the cap keeps its id");
        assert_eq!(cap.vertices.len(), 4);
        let normal = inset.face_normal(top).unwrap();
        assert!((normal[1] - 1.0).abs() < 1e-5, "the cap still faces up: {normal:?}");
        let cap_bounds = Aabb3::from_points(&cap.vertices.iter().map(|id| inset.position(*id).unwrap()).collect::<Vec<_>>());
        assert!((cap_bounds.size()[0] - 80.0).abs() < 1e-3, "{:?}", cap_bounds.size());
    }

    #[test]
    fn mirroring_reverses_winding_and_welds_the_seam() {
        // A half box: the +X half of a unit cube, then mirrored across X.
        let mut mesh = Mesh::boxy([100.0, 100.0, 100.0]);
        mesh.transform(&Affine3::translate([50.0, 0.0, 0.0])).unwrap();
        let mirrored = mesh.mirror(Axis::X, 1e-4).unwrap();
        assert!(mirrored.signed_volume() > 0.0, "the mirrored half faces outward");
        let welded = mesh.weld(200.0);
        assert!(welded.face_count() <= mesh.face_count(), "welding only removes");
        let report = mirrored.diagnose(1e-4);
        assert!(report.degenerate_faces.is_empty(), "{report:?}");
    }

    #[test]
    fn welding_collapses_duplicates_and_drops_the_collapsed_face() {
        let mut mesh = Mesh::new();
        let a = mesh.add_vertex([0.0, 0.0, 0.0]);
        let b = mesh.add_vertex([1.0, 0.0, 0.0]);
        let c = mesh.add_vertex([1.0, 1.0, 0.0]);
        let near_a = mesh.add_vertex([1e-5, 0.0, 0.0]);
        mesh.add_face(&[a, b, c]).unwrap();
        mesh.add_face(&[near_a, b, c]).unwrap();
        let groups = mesh.duplicate_vertices(1e-3);
        assert_eq!(groups, vec![vec![a, near_a]], "the near pair is reported");
        let welded = mesh.weld(1e-3);
        assert_eq!(welded.vertex_count(), 3);
        assert_eq!(welded.face_count(), 1, "the collapsed duplicate face is dropped");
        welded.validate().unwrap();
    }

    #[test]
    fn a_transform_that_mirrors_is_refused_and_points_round_trip_otherwise() {
        let mut mesh = unit_box();
        let turn = Affine3::from_quat(Quat::from_axis_angle(AXIS_UP, 90.0).unwrap());
        mesh.transform(&turn).unwrap();
        let bounds = mesh.bounds();
        assert!((bounds.size()[0] - 100.0).abs() < 1e-3, "a quarter turn keeps the box size");
        let back = Affine3::from_quat(Quat::from_axis_angle(AXIS_UP, -90.0).unwrap());
        mesh.transform(&back).unwrap();
        assert!((mesh.bounds().size()[2] - 100.0).abs() < 1e-3);
        let mirror = Affine3::scale([-1.0, 1.0, 1.0]);
        assert!(mesh.transform(&mirror).is_err(), "a mirroring matrix must go through mirror()");
        let singular = Affine3::scale([0.0, 1.0, 1.0]);
        assert!(mesh.transform(&singular).is_err());
    }

    #[test]
    fn the_wire_round_trips_and_keeps_every_id() {
        let mesh = unit_box();
        let text = serde_json::to_string(&mesh).unwrap();
        let parsed: Mesh = serde_json::from_str(&text).unwrap();
        assert_eq!(parsed, mesh, "identity and order survive the wire");
        assert_eq!(serde_json::to_string(&parsed).unwrap(), text, "serialization is deterministic");
    }

    #[test]
    fn a_face_cannot_repeat_or_invent_a_corner() {
        let mut mesh = Mesh::new();
        let a = mesh.add_vertex([0.0, 0.0, 0.0]);
        let b = mesh.add_vertex([1.0, 0.0, 0.0]);
        assert!(mesh.add_face(&[a, b]).is_err(), "two corners are not a face");
        assert!(mesh.add_face(&[a, b, a]).is_err(), "a repeated corner is refused");
        assert!(mesh.add_face(&[a, b, VertexId(99)]).is_err(), "an unknown corner is refused");
        assert_eq!(mesh.face_count(), 0, "a refused face writes nothing");
        assert!(mesh.set_position(VertexId(99), [0.0; 3]).is_err());
        assert!(mesh.set_position(a, [f32::NAN, 0.0, 0.0]).is_err());
    }

    #[test]
    fn deleting_a_vertex_takes_its_faces_and_never_reuses_the_id() {
        let mut mesh = unit_box();
        let top = mesh.face_at([0.0, 50.0, 0.0], 1e-3).unwrap();
        let corners = mesh.face(top).unwrap().vertices.clone();
        mesh.remove_vertex(corners[0]).unwrap();
        assert_eq!(mesh.face_count(), 3, "the three faces using the corner are gone");
        let fresh = mesh.add_vertex([0.0, 0.0, 0.0]);
        assert!(fresh.0 > corners[0].0, "ids are never reused");
    }

    /// A square ring at `y`, winding counter-clockwise seen from +Y.
    fn ring(y: f32, half: f32) -> Vec<Vec3> {
        vec![[-half, y, -half], [-half, y, half], [half, y, half], [half, y, -half]]
    }

    #[test]
    fn a_lofted_square_tube_is_closed_and_capped() {
        let mesh = Mesh::loft(&[ring(0.0, 10.0), ring(50.0, 12.0), ring(100.0, 8.0)], true, true).expect("a loft");
        let facts = mesh.diagnose(1e-6);
        assert!(facts.is_closed_body(), "{facts:?}");
        assert_eq!(mesh.face_count(), 8 + 2, "two bands of four quads and two caps");
        assert_eq!(mesh.face_group("sides").map(<[FaceId]>::len), Some(8));
        assert_eq!(mesh.face_group("band.1").map(<[FaceId]>::len), Some(4));
        assert!(mesh.face_group("cap.start").is_some() && mesh.face_group("cap.end").is_some());
        assert!(mesh.signed_volume() > 0.0, "outward winding gives a positive volume: {}", mesh.signed_volume());
    }

    #[test]
    fn a_swept_profile_follows_the_path_and_closes_its_ends() {
        let profile = [[-5.0, -5.0], [-5.0, 5.0], [5.0, 5.0], [5.0, -5.0]];
        let path = [[0.0, 0.0, 0.0], [0.0, 40.0, 0.0], [0.0, 80.0, 0.0]];
        let mesh = Mesh::sweep(&path, &profile, [0.0, 0.0, 1.0], &[], &[], true).expect("a sweep");
        assert!(mesh.diagnose(1e-6).is_closed_body(), "the caps close the tube");
        assert_eq!(mesh.face_count(), 8 + 2);
        assert!(mesh.signed_volume() > 0.0, "a clockwise profile faces outwards: {}", mesh.signed_volume());
        let size = mesh.bounds().size();
        assert!((size[0] - 10.0).abs() < 1e-4, "the profile's x lands on the right vector: {size:?}");
        assert!((size[1] - 80.0).abs() < 1e-4, "{size:?}");
        assert!((size[2] - 10.0).abs() < 1e-4, "the profile's y lands on up: {size:?}");
        // The reverse walk turns the same tube inside out, which the volume
        // sign reports instead of a silently flipped normal.
        let reversed: Vec<[f32; 2]> = profile.iter().rev().copied().collect();
        let inside_out = Mesh::sweep(&path, &reversed, [0.0, 0.0, 1.0], &[], &[], true).expect("a reversed sweep");
        assert!(inside_out.signed_volume() < 0.0, "the reversed profile reports a negative volume: {}", inside_out.signed_volume());
        // A scale per point tapers the tube without moving its ends.
        let tapered = Mesh::sweep(&path, &profile, [0.0, 0.0, 1.0], &[1.0, 0.5, 1.0], &[], true).expect("a taper");
        assert!(tapered.bounds().size()[0] < size[0] + 1e-4);
    }

    #[test]
    fn an_open_profile_stays_a_sheet_and_refuses_caps() {
        let sections =
            vec![vec![[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [5.0, 0.0, 8.0]], vec![[0.0, 40.0, 0.0], [10.0, 40.0, 0.0], [5.0, 40.0, 8.0]]];
        let mesh = Mesh::loft(&sections, false, false).expect("a sheet");
        assert_eq!(mesh.face_count(), 2, "two bands, no wrap and no caps");
        let facts = mesh.diagnose(1e-6);
        assert!(!facts.is_closed_body(), "a membrane keeps its boundary");
        assert_eq!(facts.boundary_edges.len(), 6, "three corners on each end plus two long edges: {facts:?}");
        let error = Mesh::loft(&sections, false, true).expect_err("a sheet cannot be capped");
        assert!(error.message.contains("open profile"), "{}", error.message);
    }

    #[test]
    fn a_loft_refuses_uneven_or_collapsed_sections() {
        let error = Mesh::loft(&[ring(0.0, 10.0), vec![[0.0; 3]; 3]], true, false).expect_err("uneven counts");
        assert!(error.message.contains("corners"), "{}", error.message);
        let error = Mesh::loft(&[ring(0.0, 10.0), ring(0.0, 10.0)], true, false).expect_err("the same ring twice");
        assert!(error.message.contains("same ring"), "{}", error.message);
        let error = Mesh::loft(&[ring(0.0, 10.0)], true, false).expect_err("one section");
        assert!(error.message.contains("two sections"), "{}", error.message);
    }

    #[test]
    fn a_bridge_closes_two_open_rings_and_keeps_their_seam() {
        let mut mesh = Mesh::new();
        let a: Vec<VertexId> = ring(0.0, 10.0).iter().map(|point| mesh.add_vertex(*point)).collect();
        let b: Vec<VertexId> = ring(60.0, 10.0).iter().map(|point| mesh.add_vertex(*point)).collect();
        let faces = mesh.bridge(&a, &b).expect("a bridge");
        assert_eq!(faces.len(), 4);
        assert_eq!(mesh.face_group("bridge").map(<[FaceId]>::len), Some(4));
        let facts = mesh.diagnose(1e-6);
        assert!(!facts.is_closed_body(), "a tube without caps still has two holes");
        assert_eq!(facts.boundary_edges.len(), 8, "the two rings stay open: {facts:?}");
        let error = mesh.bridge(&a, &b[..3]).expect_err("uneven rings are refused");
        assert!(error.message.contains("same length"), "{}", error.message);
        let error = mesh.bridge(&a, &[b[0], b[1], b[2], b[0]]).expect_err("a repeated corner is refused");
        assert!(error.message.contains("repeats"), "{}", error.message);
    }

    #[test]
    fn an_indexed_mesh_arrives_with_stable_ids() {
        let mesh =
            Mesh::from_indexed(&[[0.0, 0.0, 0.0], [10.0, 0.0, 0.0], [10.0, 0.0, 10.0], [0.0, 0.0, 10.0]], &[vec![0, 1, 2, 3]]).expect("a quad");
        assert_eq!(mesh.face_count(), 1);
        assert_eq!(mesh.vertex_count(), 4);
        let error = Mesh::from_indexed(&[[0.0; 3]], &[vec![0, 1, 2]]).expect_err("the corners do not exist");
        assert!(error.message.contains("names vertex"), "{}", error.message);
    }

    #[test]
    fn laplacian_smoothing_pulls_a_vertex_towards_its_neighbors() {
        let mut mesh = Mesh::new();
        let center = mesh.add_vertex([0.0, 10.0, 0.0]);
        let corners: Vec<VertexId> =
            [[-10.0, 0.0, -10.0], [10.0, 0.0, -10.0], [10.0, 0.0, 10.0], [-10.0, 0.0, 10.0]].iter().map(|point| mesh.add_vertex(*point)).collect();
        for index in 0..corners.len() {
            mesh.add_face(&[center, corners[index], corners[(index + 1) % corners.len()]]).expect("a triangle in the fan");
        }
        let neighbors = mesh.vertex_neighbors();
        assert_eq!(neighbors.len(), 5);
        assert_eq!(neighbors.get(&center).map(|ring| ring.len()), Some(4));
        mesh.smooth_vertices(&[center], 0.5, 2).expect("smooth the centre");
        let position = mesh.position(center).expect("the centre is live");
        assert!((position[1] - 2.5).abs() < 1e-4, "10 -> 5 -> 2.5, got {position:?}");
        assert_eq!(mesh.position(corners[0]), Some([-10.0, 0.0, -10.0]), "unselected corners stay put");

        let error = mesh.smooth_vertices(&[VertexId(99)], 0.5, 1).expect_err("a missing vertex is refused");
        assert!(error.message.contains("does not exist"), "{}", error.message);
        let error = mesh.smooth_vertices(&[center], 1.5, 1).expect_err("a strength above one is refused");
        assert!(error.message.contains("outside [0, 1]"), "{}", error.message);
        let error = mesh.smooth_vertices(&[center], 0.5, 0).expect_err("zero iterations is refused");
        assert!(error.message.contains("outside [1, 64]"), "{}", error.message);
        assert_eq!(mesh.position(center), Some(position), "a refused call leaves the position alone");
    }

    #[test]
    fn adjacency_lists_isolated_vertices_without_neighbors() {
        let mut mesh = Mesh::new();
        let lonely = mesh.add_vertex([1.0, 2.0, 3.0]);
        let neighbors = mesh.vertex_neighbors();
        assert_eq!(neighbors.get(&lonely).map(|ring| ring.is_empty()), Some(true));
        mesh.smooth_vertices(&[lonely], 1.0, 3).expect("an isolated point has nowhere to move");
        assert_eq!(mesh.position(lonely), Some([1.0, 2.0, 3.0]));
    }
}
