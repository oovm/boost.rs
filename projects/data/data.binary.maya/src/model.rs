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

/// One `createNode` record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MayaNode {
    /// Zero-based file-order node index.
    pub index: i64,
    /// Node type (`transform`, `mesh`, `shadingEngine`, `file`, ...).
    pub kind: String,
    /// Node name as stored.
    pub name: String,
    /// Parent node name, if a `-parent`/`-p` flag was present.
    pub parent: Option<String>,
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
    /// Loss and unevaluated report.
    pub losses: LossReport,
}
