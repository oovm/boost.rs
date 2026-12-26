//! Neutral scene records and the staged pipeline state shared with I1.
//!
//! These owned types are the Boost-side import contract: the Open3D I1 stage
//! projects them onto the editable document. No PMX raw byte survives into a
//! scene record except the source path and the retained source indices.

use crate::error::PmxError;
use crate::image_format::ImageFormat;
use crate::morph::MorphRecord;
use crate::physics::{JointRecord, RigidBodyRecord, SoftBodyState};
use crate::skeleton::BoneRecord;
use crate::spec::{DeformType, FrameKind, SphereMode, TextEncoding, ToonMode};

/// Validated PMX header and global layout flags.
#[derive(Debug, Clone, PartialEq)]
pub struct PmxHeader {
    /// Declared file version (2.0 recognized; 2.1 recognized but partial).
    pub version: f32,
    /// Whether this version is only partially evaluable in this stage.
    pub version_partial: bool,
    /// Number of bytes in the globals block (8 for PMX 2.0/2.1): encoding,
    /// additional UV count and the six index sizes.
    pub globals_count: u8,
    /// Text encoding used by every string in the file.
    pub encoding: TextEncoding,
    /// Number of additional UV channels per vertex (0..=4).
    pub additional_uv_count: u8,
    /// Vertex index width in bytes.
    pub vertex_index_size: u8,
    /// Texture index width in bytes.
    pub texture_index_size: u8,
    /// Material index width in bytes.
    pub material_index_size: u8,
    /// Bone index width in bytes.
    pub bone_index_size: u8,
    /// Morph index width in bytes.
    pub morph_index_size: u8,
    /// Rigid body index width in bytes.
    pub rigid_body_index_size: u8,
}

/// Model names and comments read from the header.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct ModelInfo {
    /// Local-language model name.
    pub name_local: String,
    /// Universal-language model name.
    pub name_universal: String,
    /// Local-language comment.
    pub comment_local: String,
    /// Universal-language comment.
    pub comment_universal: String,
}

/// Skeletal binding retained as a raw record; skinning is unevaluated here.
#[derive(Debug, Clone, PartialEq)]
pub struct DeformRecord {
    /// Deform type.
    pub deform_type: DeformType,
    /// Source bone indices, `-1` where the slot is empty.
    pub bones: Vec<i64>,
    /// Blend weights aligned to the non-empty bone slots.
    pub weights: Vec<f32>,
    /// SDEF deformation center (only present for [`DeformType::Sdef`]).
    pub sdef_center: Option<[f32; 3]>,
    /// SDEF R0, kept under its original API name.
    pub sdef_normal: Option<[f32; 3]>,
    /// SDEF R1.
    pub sdef_r1: Option<[f32; 3]>,
}

/// One imported vertex, keyed by its original PMX vertex index.
#[derive(Debug, Clone, PartialEq)]
pub struct VertexRecord {
    /// Original PMX vertex index.
    pub source_index: u32,
    /// Object-space position in source units.
    pub position: [f32; 3],
    /// Vertex normal.
    pub normal: [f32; 3],
    /// Primary UV.
    pub uv: [f32; 2],
    /// Additional UV channels, in file order.
    pub additional_uv: Vec<[f32; 4]>,
    /// Retained skeletal binding (unevaluated).
    pub deform: DeformRecord,
    /// Vertex edge weight.
    pub edge_weight: f32,
}

/// One imported triangle corner.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaceCorner {
    /// Source vertex index.
    pub vertex: u32,
}

/// One imported triangle.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FaceRecord {
    /// Original PMX face index (triangle ordinal).
    pub source_index: u32,
    /// Three corners in winding order.
    pub corners: [u32; 3],
    /// Source material index this face range belongs to.
    pub material: i64,
    /// Whether two or more corners repeat, making this a degenerate triangle.
    pub degenerate: bool,
}

/// Decoded texture pixels in RGBA8 row-major order.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DecodedTexture {
    /// Pixel width.
    pub width: u32,
    /// Pixel height.
    pub height: u32,
    /// Row-major RGBA8 samples, `width * height * 4` bytes.
    pub rgba: Vec<u8>,
    /// Container-reported orientation code (1..=8); `1` when the container
    /// carries no EXIF orientation. Applying it is the consumer's decision.
    pub orientation: u8,
}

/// Pixel decode outcome for one texture slot.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextureDecodeState {
    /// Resource bytes were never resolved.
    #[default]
    Unresolved,
    /// Bytes resolved, but the container family is not decoded by the shared
    /// image stage yet.
    ResolvedUnsupported,
    /// Bytes decoded to RGBA8 pixels by the shared image stage.
    Decoded,
    /// Bytes resolved and the family is decodable, but pixel decode failed.
    DecodeFailed,
}

/// A texture reference and its resolved availability.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct TextureRecord {
    /// Original PMX texture index.
    pub source_index: u32,
    /// Path exactly as stored in the PMX.
    pub stored_path: String,
    /// Normalized package-relative URI used for resolution.
    pub normalized_uri: String,
    /// Detected image container.
    pub format: ImageFormat,
    /// Whether the resource bytes were resolved.
    pub resolved: bool,
    /// Decode outcome for this slot.
    pub decode_state: TextureDecodeState,
    /// Decoded RGBA8 pixels, when the shared decoders produced them.
    pub pixels: Option<DecodedTexture>,
}

/// Drawing-flag bit 0: render both faces (no backface culling).
pub const MATERIAL_FLAG_DOUBLE_SIDE: u8 = 1 << 0;
/// Drawing-flag bit 1: cast a ground shadow.
pub const MATERIAL_FLAG_GROUND_SHADOW: u8 = 1 << 1;
/// Drawing-flag bit 2: cast onto the self shadow map.
pub const MATERIAL_FLAG_SELF_SHADOW_MAP: u8 = 1 << 2;
/// Drawing-flag bit 3: receive self shadow.
pub const MATERIAL_FLAG_SELF_SHADOW: u8 = 1 << 3;
/// Drawing-flag bit 4: draw the outline edge.
pub const MATERIAL_FLAG_DRAW_EDGE: u8 = 1 << 4;
/// Drawing-flag bit 5 (2.1): vertex color is enabled.
pub const MATERIAL_FLAG_VERTEX_COLOR: u8 = 1 << 5;
/// Drawing-flag bit 6 (2.1): draw points.
pub const MATERIAL_FLAG_DRAW_POINT: u8 = 1 << 6;
/// Drawing-flag bit 7 (2.1): draw lines.
pub const MATERIAL_FLAG_DRAW_LINE: u8 = 1 << 7;

/// Retained material source values.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialRecord {
    /// Original PMX material index.
    pub source_index: u32,
    /// Local-language material name.
    pub name_local: String,
    /// Universal-language material name.
    pub name_universal: String,
    /// Diffuse color, RGBA.
    pub diffuse: [f32; 4],
    /// Specular color.
    pub specular: [f32; 3],
    /// Specular strength.
    pub specular_power: f32,
    /// Ambient color.
    pub ambient: [f32; 3],
    /// Raw drawing-flag byte, retained as stored.
    pub flags: u8,
    /// Derived from [`MATERIAL_FLAG_DOUBLE_SIDE`]; true when the source flag
    /// is set, never inferred from absence.
    pub double_sided: bool,
    /// Outline color, RGBA.
    pub edge_color: [f32; 4],
    /// Outline width.
    pub edge_size: f32,
    /// Main texture index, `-1` when absent.
    pub main_texture: i64,
    /// Sphere texture index, `-1` when absent.
    pub sphere_texture: i64,
    /// Sphere blend mode.
    pub sphere_mode: SphereMode,
    /// Toon reference mode.
    pub toon_mode: ToonMode,
    /// Independent toon texture index, `-1` when shared or absent.
    pub toon_texture: i64,
    /// Shared toon table index when [`ToonMode::Shared`], otherwise `-1`.
    pub shared_toon: i64,
    /// Material memo string stored in the PMX.
    pub comment: String,
    /// Number of face indices in this material's range.
    pub face_count: i32,
}

/// One entry in a display frame: a reference to a bone or a morph.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct FrameEntry {
    /// Which table the entry references.
    pub kind: FrameKind,
    /// Source index into that table; `-1` is retained but invalid by itself.
    pub index: i64,
}

/// A retained PMX display frame (表示枠).
#[derive(Debug, Clone, PartialEq)]
pub struct DisplayFrameRecord {
    /// Original PMX display frame index.
    pub source_index: u32,
    /// Local-language display name.
    pub name_local: String,
    /// Universal-language display name.
    pub name_universal: String,
    /// Special-frame flag byte retained from the PMX.
    pub special: u8,
    /// Frame entries in file order.
    pub entries: Vec<FrameEntry>,
}

/// A section present in the PMX but not evaluated in this static stage.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnevaluatedSection {
    /// Section name (`bone`, `morph`, `rigid_body`, `physics_joint`, `display_frame`).
    pub name: String,
    /// Declared record count from the PMX header order.
    pub declared_count: i64,
    /// Why the section is unevaluated in this stage.
    pub reason: String,
}

/// Stage one: the source signature and header were recognized.
#[derive(Debug, Clone, PartialEq)]
pub struct Probe {
    /// Validated header.
    pub header: PmxHeader,
    /// Model names and comments.
    pub info: ModelInfo,
}

/// Stage two: everything the import references before any scene is built.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DependencyManifest {
    /// Texture package-relative URIs in PMX order.
    pub textures: Vec<String>,
    /// Declared vertex count.
    pub vertex_count: i64,
    /// Declared triangle count.
    pub face_count: i64,
    /// Declared material count.
    pub material_count: i64,
    /// Sections present but unevaluated in this stage.
    pub unevaluated: Vec<UnevaluatedSection>,
}

/// One resolved resource slot in the import plan.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResource {
    /// Normalized package-relative URI.
    pub uri: String,
    /// Detected format.
    pub format: ImageFormat,
    /// Whether bytes are available to the resolver.
    pub resolved: bool,
    /// Whether the shared image decoders can decode this container now.
    pub decodable: bool,
    /// Pixel decode outcome for this slot.
    pub decode_state: TextureDecodeState,
    /// Decoded RGBA8 pixels, when the shared decoders produced them.
    pub pixels: Option<DecodedTexture>,
}

/// Stage three: dependencies resolved against the resource resolver.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportPlan {
    /// Validated header carried from the probe.
    pub header: PmxHeader,
    /// Model names and comments carried from the probe.
    pub info: ModelInfo,
    /// The dependency manifest this plan was built from.
    pub manifest: DependencyManifest,
    /// Resolved texture slots in PMX order.
    pub resources: Vec<ResolvedResource>,
    /// Diagnostics collected while resolving (missing, ambiguous, unsupported).
    pub diagnostics: Vec<PmxError>,
}

/// A shortfall or unevaluated item reported to the author.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossEntry {
    /// Diagnostic code.
    pub code: String,
    /// Human-readable description.
    pub message: String,
    /// Attached segment, if any.
    pub segment: Option<String>,
    /// Attached resource URI, if any.
    pub resource_uri: Option<String>,
    /// Whether this is a fatal loss or a soft shortfall.
    pub soft: bool,
}

/// Stage four: what will be carried, lost or left unevaluated.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LossReport {
    /// Recoverable shortfalls and missing optional resources.
    pub soft_entries: Vec<LossEntry>,
    /// Fatal losses that block a complete document in strict mode.
    pub fatal_entries: Vec<LossEntry>,
    /// Sections retained as source data but not evaluated.
    pub unevaluated: Vec<UnevaluatedSection>,
    /// Texture containers the shared decoders cannot decode yet.
    pub undecodable_formats: Vec<String>,
}

/// Build mode for the final stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuildMode {
    /// Reject any soft shortfall: a produced document must be complete.
    Strict,
    /// Allow a read-only preview that records its missing pieces.
    #[default]
    SoftPreview,
}

/// Stable source-index mapping carried through save/re-open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceMapping {
    /// Original PMX vertex index per document vertex, in document order.
    pub vertices: Vec<u32>,
    /// Original PMX material index per document material.
    pub materials: Vec<u32>,
    /// Original PMX face index per document face.
    pub faces: Vec<u32>,
    /// Original PMX texture index per document texture.
    pub textures: Vec<u32>,
}

/// Stage five: the built neutral document, published only on full success.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedDocument {
    /// Probe header carried into the document.
    pub header: PmxHeader,
    /// Model names and comments.
    pub info: ModelInfo,
    /// Imported vertices in document order.
    pub vertices: Vec<VertexRecord>,
    /// Imported triangles in document order.
    pub faces: Vec<FaceRecord>,
    /// Imported materials in document order.
    pub materials: Vec<MaterialRecord>,
    /// Imported texture references.
    pub textures: Vec<TextureRecord>,
    /// Retained skeleton records in source order.
    pub bones: Vec<BoneRecord>,
    /// Retained morph records in source order.
    pub morphs: Vec<MorphRecord>,
    /// Retained display frames in source order.
    pub display_frames: Vec<DisplayFrameRecord>,
    /// Retained rigid bodies in source order.
    pub rigid_bodies: Vec<RigidBodyRecord>,
    /// Retained joints in source order.
    pub joints: Vec<JointRecord>,
    /// Declared PMX 2.1 soft-body record count. The body is not decoded or
    /// simulated in this stage; [`ImportedDocument::soft_body_state`] says how it
    /// was handled.
    pub soft_body_count: i32,
    /// Whether the soft-body table was absent or retained but left unevaluated.
    pub soft_body_state: SoftBodyState,
    /// Stable source-index mapping.
    pub mapping: SourceMapping,
    /// Final loss report attached to the document.
    pub losses: LossReport,
    /// Whether this document is a complete import versus a soft preview.
    pub complete: bool,
}
