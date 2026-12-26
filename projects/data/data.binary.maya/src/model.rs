//! Neutral records for a Maya ASCII scene.

use data_binary_asset::{AxisFrame, LossReport, SourceMapping};

/// Which Maya carrier was detected.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MayaKind {
    /// Maya ASCII (`.ma`).
    Ascii,
    /// Maya binary (`.mb`), recognized but not evaluable in this stage.
    Binary,
}

/// One extracted mesh record carried by a Maya `mesh`/transform node.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaMeshRecord {
    /// Vertex positions in source order.
    pub vertices: Vec<[f32; 3]>,
    /// Faces, each a list of vertex indices in source winding order.
    pub faces: Vec<Vec<i64>>,
    /// Primary UVs by face and source corner.
    pub uvs: Vec<Vec<[f32; 2]>>,
}

/// One extracted node transform.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaTransform {
    /// Translation.
    pub translation: Option<[f32; 3]>,
    /// Rotation.
    pub rotation: Option<[f32; 3]>,
    /// Scale.
    pub scale: Option<[f32; 3]>,
}

/// One `createNode` record.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct MayaNode {
    /// Zero-based file-order node index.
    pub index: i64,
    /// Node type (`transform`, `mesh`, `shadingEngine`, `file`, ...).
    pub kind: String,
    /// Node name as stored.
    pub name: String,
    /// Parent node name, if a `-parent`/`-p` flag was present.
    pub parent: Option<String>,
    /// Mesh geometry when this node carries vertex/face attributes.
    pub mesh: Option<MayaMeshRecord>,
    /// Transform when this node carries translate/rotate/scale attributes.
    pub transform: Option<MayaTransform>,
    /// Material node indices referenced through a shading connection.
    pub material_refs: Vec<i64>,
    /// Maya intermediate shape; retained as a possible authoring cage.
    pub intermediate: bool,
    /// Whether the node is authored visible.
    pub visible: Option<bool>,
}

/// One file-texture reference.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayaTexture {
    /// Zero-based file-order index.
    pub index: i64,
    /// Path exactly as stored.
    pub stored_path: String,
    /// Normalized package-relative URI.
    pub normalized_uri: String,
}

/// One `connectAttr` edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayaConnection {
    /// Source `node.attribute`.
    pub source: String,
    /// Destination `node.attribute`.
    pub destination: String,
}

/// The assembled Maya scene, published only on a successful ASCII parse.
#[derive(Debug, Clone, PartialEq)]
pub struct MayaDocument {
    /// Detected carrier.
    pub kind: MayaKind,
    /// Declared Maya version/year from the header.
    pub version: String,
    /// `createNode` records in file order.
    pub nodes: Vec<MayaNode>,
    /// File-texture references.
    pub textures: Vec<MayaTexture>,
    /// Attribute connections.
    pub connections: Vec<MayaConnection>,
    /// Stable source-index mapping.
    pub mapping: SourceMapping,
    /// Axis/unit provenance.
    pub axis: AxisFrame,
    /// Millimetres per authored unit.
    pub millimetres: f32,
    /// Whether z is the source up direction.
    pub z_up: bool,
    /// Loss and unevaluated report.
    pub losses: LossReport,
}
