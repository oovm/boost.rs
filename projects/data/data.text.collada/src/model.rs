//! Public data model for a parsed COLLADA (`.dae`) document.
//!
//! Matrices are row-major `[f64; 16]` arrays (`m[r * 4 + c]`) with translation in
//! `m[3]`, `m[7]`, `m[11]` and affine bottom row `[0, 0, 0, 1]`. Applying a row-major
//! matrix to a column vector `(x, y, z)` computes `M * (x, y, z, 1)^T`, and matrix
//! product `mul(a, b)` applies `b` before `a`.

use std::collections::BTreeMap;

/// Row-major 4x4 matrix with translation in elements 3, 7 and 11.
pub type Mat4Row = [f64; 16];

/// Up-axis declared in `<asset><up_axis>` (defaults to `Y_UP`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UpAxis {
    /// `X_UP` (source +X maps to Open3D/world up).
    XUp,
    /// `Y_UP` (default COLLADA axis).
    YUp,
    /// `Z_UP` (source +Z maps to world up).
    ZUp,
}

/// A parsed COLLADA document covering mesh geometry, skins, morph controllers,
/// materials, images and the visual scene node hierarchy.
#[derive(Clone, Debug, PartialEq)]
pub struct ColladaDocument {
    /// Root `COLLADA` element `version` attribute.
    pub version: String,
    /// `<asset><unit meter="...">` scale in metres (defaults to `1.0`).
    pub unit_meter: f64,
    /// `<asset><up_axis>` axis convention (defaults to `Y_UP`).
    pub up_axis: UpAxis,
    /// Mesh `<geometry>` elements in document order.
    pub geometries: Vec<Geometry>,
    /// `<library_images>` images keyed by id in document order.
    pub images: Vec<ImageResource>,
    /// Resolved `<library_materials>` materials. Duplicate `id` entries resolve
    /// to the first entry whose `instance_effect` points to a declared effect.
    pub materials: Vec<Material>,
    /// `<library_controllers>` entries in document order.
    pub controllers: Vec<Controller>,
    /// Flattened `<visual_scene>` node list in pre-order (`parent` indexes this vec).
    pub nodes: Vec<SceneNode>,
    /// Indices in `nodes` of top-level `<visual_scene>` nodes.
    pub scene_roots: Vec<usize>,
    /// Number of `<library_animations><animation>` elements (not evaluated here).
    pub animations_count: usize,
    /// Non-fatal source anomalies (duplicate ids, skipped non-mesh primitives, etc.).
    pub warnings: Vec<String>,
}

impl ColladaDocument {
    /// Finds a material by its exact `id`.
    #[must_use]
    pub fn material(&self, id: &str) -> Option<&Material> {
        self.materials.iter().find(|m| m.id == id)
    }

    /// Finds a geometry by its exact `id`.
    #[must_use]
    pub fn geometry(&self, id: &str) -> Option<&Geometry> {
        self.geometries.iter().find(|g| g.id == id)
    }

    /// Finds a controller by its exact `id`.
    #[must_use]
    pub fn controller(&self, id: &str) -> Option<&Controller> {
        self.controllers.iter().find(|c| c.id == id)
    }

    /// Finds an image resource by its exact `id`.
    #[must_use]
    pub fn image(&self, id: &str) -> Option<&ImageResource> {
        self.images.iter().find(|i| i.id == id)
    }
}

/// One `<image>` entry from `<library_images>`.
#[derive(Clone, Debug, PartialEq)]
pub struct ImageResource {
    /// `id` attribute.
    pub id: String,
    /// Child `<init_from>` URI text (external relative path or `file:` URI).
    pub init_from: String,
}

/// One mesh `<geometry>` element.
#[derive(Clone, Debug, PartialEq)]
pub struct Geometry {
    /// `id` attribute (or synthesized unique key when absent).
    pub id: String,
    /// Optional `name` attribute.
    pub name: Option<String>,
    /// Mesh `POSITION` source positions in source coordinates and units.
    pub positions: Vec<[f64; 3]>,
    /// Parsed polygon faces across all supported primitive blocks.
    pub polygons: Vec<Polygon>,
}

/// One polygon face with per-corner attributes.
#[derive(Clone, Debug, PartialEq)]
pub struct Polygon {
    /// Primitive `material` attribute (material symbol resolved by `instance_material`).
    pub material_symbol: Option<String>,
    /// Face corners in authored winding order.
    pub corners: Vec<Corner>,
}

/// One face corner referencing geometry position index and optional per-corner streams.
#[derive(Clone, Debug, PartialEq)]
pub struct Corner {
    /// Index into [`Geometry::positions`].
    pub position: usize,
    /// Resolved source-space normal, when a `NORMAL` input is bound.
    pub normal: Option<[f64; 3]>,
    /// Resolved source-space UVs keyed by `set` index (`0` is default).
    pub uv_sets: BTreeMap<usize, [f64; 2]>,
}

/// One `<material>` resolved through `<instance_effect url="#...">`.
#[derive(Clone, Debug, PartialEq)]
pub struct Material {
    /// Material `id`.
    pub id: String,
    /// Display name (`name` attribute or `id` fallback).
    pub name: String,
    /// Shading model tag under `profile_COMMON` (`lambert`, `phong`, `blinn`, `constant`...).
    pub shading_model: String,
    /// `<diffuse><color>` raw values (sRGB-encoded floats in typical exporters).
    pub diffuse_color: Option<[f64; 4]>,
    /// Image `id` bound to `<diffuse><texture>` via sampler2D → surface chain.
    pub diffuse_image: Option<String>,
    /// `texcoord` attribute on `<diffuse><texture>` (matches `bind_vertex_input` semantic).
    pub diffuse_texcoord: Option<String>,
    /// `<specular><color>` raw values.
    pub specular_color: Option<[f64; 4]>,
    /// `<shininess><float>` value.
    pub shininess: Option<f64>,
    /// `<emission><color>` raw values.
    pub emission_color: Option<[f64; 4]>,
    /// Computed opacity factor in `0..=1` (1.0 is fully opaque).
    pub opacity: f64,
    /// Whether an extra technique declared double-sided rendering.
    pub double_sided: bool,
}

/// One `<bind_material>` material binding on an instance node.
#[derive(Clone, Debug, PartialEq)]
pub struct MaterialBinding {
    /// `symbol` matched against polygon `material_symbol`.
    pub symbol: String,
    /// `target` material id (`#` stripped).
    pub target: String,
    /// `<bind_vertex_input>` mappings from `semantic` to mesh UV `input_set`.
    pub vertex_inputs: Vec<BindVertexInput>,
}

/// `<instance_material><bind_vertex_input>` entry.
#[derive(Clone, Debug, PartialEq)]
pub struct BindVertexInput {
    /// Effect texture coordinate label (`semantic` attribute).
    pub semantic: String,
    /// Mesh UV set index (`input_set` attribute, default 0).
    pub input_set: usize,
}

/// An instantiated resource on a `<node>`.
#[derive(Clone, Debug, PartialEq)]
pub enum NodeInstance {
    /// `<instance_geometry url="...">`.
    Geometry {
        /// Referenced `<geometry>` id (`#` stripped).
        url: String,
        /// Material bindings for this instance.
        materials: Vec<MaterialBinding>,
    },
    /// `<instance_controller url="...">`.
    Controller {
        /// Referenced `<controller>` id (`#` stripped).
        url: String,
        /// Material bindings for this instance.
        materials: Vec<MaterialBinding>,
        /// `<skeleton>` target ids (`#` stripped).
        skeletons: Vec<String>,
    },
}

/// A flattened `<visual_scene>` node (`<instance_node>` subtrees expanded in place).
#[derive(Clone, Debug, PartialEq)]
pub struct SceneNode {
    /// Optional `id` attribute.
    pub id: Option<String>,
    /// Optional `sid` attribute (used by `<skin>` `JOINT` arrays).
    pub sid: Option<String>,
    /// Optional `name` attribute.
    pub name: Option<String>,
    /// Whether `type="JOINT"`.
    pub is_joint: bool,
    /// Parent index in [`ColladaDocument::nodes`], or `None` for scene roots.
    pub parent: Option<usize>,
    /// Accumulated local matrix from ordered child transform elements.
    pub local: Mat4Row,
    /// Instanced geometries or controllers attached to this node.
    pub instances: Vec<NodeInstance>,
}

/// One `<controller>` element (skin or morph).
#[derive(Clone, Debug, PartialEq)]
pub struct Controller {
    /// Controller `id`.
    pub id: String,
    /// Skin or morph body.
    pub kind: ControllerKind,
}

/// Body of a `<controller>`.
#[derive(Clone, Debug, PartialEq)]
pub enum ControllerKind {
    /// `<skin>` skinning deformer.
    Skin(SkinController),
    /// `<morph>` blend-shape deformer.
    Morph(MorphController),
}

/// Parsed `<skin>` deformer. Vertex weights are lossless (all positive and zero
/// influences are filtered for non-positive weights, not truncated to four).
#[derive(Clone, Debug, PartialEq)]
pub struct SkinController {
    /// `source` id (`#` stripped): a `<geometry>` id or another `<controller>` id.
    pub source: String,
    /// `<bind_shape_matrix>` row-major matrix (identity when absent).
    pub bind_shape_matrix: Mat4Row,
    /// `JOINT` identifiers in order (COLLADA `sid` values).
    pub joints: Vec<String>,
    /// Per-joint `INV_BIND_MATRIX` matrices in row-major layout.
    pub inverse_bind_matrices: Vec<Mat4Row>,
    /// Per-vertex list of `(joint_index_into_joints, weight)` pairs (positive weights only).
    pub vertex_weights: Vec<Vec<(usize, f64)>>,
}

/// Parsed `<morph>` deformer.
#[derive(Clone, Debug, PartialEq)]
pub struct MorphController {
    /// `source` base `<geometry>` id (`#` stripped).
    pub source: String,
    /// `method` attribute (`NORMALIZED` default, or `RELATIVE`).
    pub method: String,
    /// Morph targets in declaration order with authored default weights.
    pub targets: Vec<MorphTarget>,
}

/// One target entry of a `<morph>` deformer.
#[derive(Clone, Debug, PartialEq)]
pub struct MorphTarget {
    /// Target `<geometry>` id (`#` stripped from `MORPH_TARGET` `IDREF`).
    pub geometry: String,
    /// Default morph weight from `MORPH_WEIGHT` (or `1.0` when unspecified).
    pub weight: f64,
}
