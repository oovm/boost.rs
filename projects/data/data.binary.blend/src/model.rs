//! Neutral records for the `.blend` block directory and field-level extraction.
//!
//! The reader parses the `DNA1` SDNA directory (names, type names, type
//! lengths, struct field layouts) generically, then extracts fields whose
//! names match the declared mesh / material / texture / object structs. Vertex
//! and face arrays are trailing variable data sized by the declared counts.
//! Other Blender versions and struct shapes remain listed as unevaluated.

use data_binary_asset::{AxisFrame, LossReport, SourceMapping};

/// Header endianness as recorded in the `.blend` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    /// Little-endian (`v`).
    Little,
    /// Big-endian (`V`).
    Big,
}

impl Endian {
    /// Header byte code.
    #[must_use]
    pub fn code(self) -> char {
        match self {
            Self::Little => 'v',
            Self::Big => 'V',
        }
    }
}

/// Detected signature and version header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// Pointer-size code: `1` = 32-bit, `2` = 64-bit.
    pub psize: u8,
    /// Recorded endianness.
    pub endian: Endian,
    /// Three-byte ASCII version (for example `280`).
    pub version: String,
    /// Whether this version is only partially evaluable in this stage.
    pub version_partial: bool,
    /// Human-readable header note.
    pub header_note: String,
}

/// One indexed BHead block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRecord {
    /// Zero-based block directory index.
    pub index: usize,
    /// Four-character block code (for example `ME`, `MA`, `OB`).
    pub code: String,
    /// Declared block data length in bytes.
    pub len: u32,
    /// SDNA struct number recorded by the block.
    pub sdna_nr: i32,
    /// Element count recorded by the block.
    pub count: i32,
    /// Old pointer address recorded by the block (for pointer dereference).
    pub address: u64,
    /// Byte offset of the block data in the source snapshot.
    pub data_offset: u64,
}

/// One extracted mesh record.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendMeshRecord {
    /// Zero-based source block index.
    pub source_index: i64,
    /// Mesh name as stored, empty when the block has no name field.
    pub name: String,
    /// Vertex positions, grouped in source order.
    pub vertices: Vec<[f32; 3]>,
    /// Faces, each a list of vertex indices in source winding order.
    pub faces: Vec<Vec<i64>>,
    /// Material block indices referenced by this mesh.
    pub material_refs: Vec<i64>,
    /// Material slot per polygon.
    pub slots: Vec<usize>,
    /// Primary UV layer indexed by polygon and corner.
    pub uvs: Vec<Vec<[f32; 2]>>,
}

/// One extracted material record.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendMaterialRecord {
    /// Zero-based source block index.
    pub source_index: i64,
    /// Material name as stored.
    pub name: String,
    /// Diffuse RGB factors, when the color fields were present.
    pub color: Option<[f32; 3]>,
    /// Texture block indices referenced by this material.
    pub texture_refs: Vec<i64>,
}

/// One extracted texture / image record.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendTextureRecord {
    /// Zero-based source block index.
    pub source_index: i64,
    /// Texture name as stored.
    pub name: String,
    /// Relative image path as stored, normalized to a package URI when valid.
    pub path: String,
    /// Image bytes retained from a packed image.
    pub packed: Option<Vec<u8>>,
}

/// One extracted object record.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendObjectRecord {
    /// Zero-based source block index.
    pub source_index: i64,
    /// Object name as stored.
    pub name: String,
    /// Location, when the field was present.
    pub loc: Option<[f32; 3]>,
    /// Rotation, when the field was present.
    pub rot: Option<[f32; 3]>,
    /// Scale, when the field was present.
    pub scale: Option<[f32; 3]>,
    /// Parent object block index, when a parent pointer resolved.
    pub parent_ref: Option<i64>,
    /// Mesh block index, when a data pointer resolved.
    pub mesh_ref: Option<i64>,
    /// Saved world matrix in column order, when serialized.
    pub world: Option<[f32; 16]>,
    /// Local parent inverse matrix in column order.
    pub parent_inverse: Option<[f32; 16]>,
    /// Rotation mode (Blender Euler order, quaternion, or axis-angle).
    pub rotmode: i16,
    /// Stored quaternion (w, x, y, z) or axis and angle (x, y, z, a).
    pub alternate_rotation: [f32; 4],
    /// Object-level material overrides by local index (-1 means no override).
    pub materials: Vec<i64>,
    /// Whether the object is globally disabled for rendering.
    pub hidden: bool,
}

/// The assembled blend document, published only on a successful walk.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendDocument {
    /// Header probe.
    pub probe: Probe,
    /// Indexed blocks in directory order.
    pub blocks: Vec<BlockRecord>,
    /// Whether the `DNA1` SDNA block was present.
    pub dna_present: bool,
    /// Extracted meshes in source block order.
    pub meshes: Vec<BlendMeshRecord>,
    /// Extracted materials in source block order.
    pub materials: Vec<BlendMaterialRecord>,
    /// Extracted textures/images in source block order.
    pub textures: Vec<BlendTextureRecord>,
    /// Extracted objects in source block order.
    pub objects: Vec<BlendObjectRecord>,
    /// Stable source-index mapping by block-code class.
    pub mapping: SourceMapping,
    /// Axis/unit provenance.
    pub axis: AxisFrame,
    /// Metres per Blender unit from the first scene, defaulting to 1.
    pub unit_scale: f32,
    /// Loss and unevaluated report.
    pub losses: LossReport,
}

/// Block-code class used for mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BlockClass {
    /// Mesh (`ME`).
    Mesh,
    /// Material (`MA`).
    Material,
    /// Texture or image (`TE`, `IM`).
    Texture,
    /// Object (`OB`).
    Object,
    /// Scene (`SC`).
    Scene,
    /// Any other retained block code.
    Other,
}

/// Classify a four-character block code.
#[must_use]
pub fn classify(code: &str) -> BlockClass {
    match code {
        "ME" => BlockClass::Mesh,
        "MA" => BlockClass::Material,
        "TE" | "IM" => BlockClass::Texture,
        "OB" => BlockClass::Object,
        "SC" => BlockClass::Scene,
        _ => BlockClass::Other,
    }
}
