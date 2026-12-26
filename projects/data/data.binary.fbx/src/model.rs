//! Neutral scene records and the staged pipeline state shared with the Open3D import stage.
//!
//! These owned types are the Boost-side import contract: the Open3D stage projects
//! them onto the editable document. No FBX raw byte survives into a scene record
//! except the source path, retained embedded bytes and the retained source indices.

use crate::error::FbxError;

/// Which container the probe recognized.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FormatKind {
    /// Binary FBX 7.x (`Kaydara FBX Binary` magic).
    Binary,
    /// Text FBX ASCII 7.x.
    Ascii,
}

/// Detected signature and version.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// Recognized container.
    pub kind: FormatKind,
    /// Declared file version number (binary: `7000`, `7100`, ...; ASCII: parsed major*1000 + minor*100).
    pub version: u32,
    /// Whether this version is only partially evaluable in this stage.
    pub version_partial: bool,
    /// Human-readable header note kept for diagnostics.
    pub header_note: String,
}

/// Global axis and unit settings read from `GlobalSettings`.
///
/// Coefficients and source axis codes are recorded verbatim; this stage never
/// reorders axes, flips handedness or applies a second conversion.
#[derive(Debug, Clone, PartialEq)]
pub struct AxisSettings {
    /// `UnitScaleFactor` (FBX source units are centimeters; the factor scales to the scene unit).
    pub unit_scale_factor: f64,
    /// `UpAxis` source code (1 = Y, 2 = Z), if present.
    pub up_axis: Option<i64>,
    /// `UpAxisSign` source code, if present.
    pub up_axis_sign: Option<i64>,
    /// `FrontAxis` source code (0 = X, 1 = Y, 2 = Z), if present.
    pub front_axis: Option<i64>,
    /// `FrontAxisSign` source code, if present.
    pub front_axis_sign: Option<i64>,
    /// `CoordAxis` source code, if present.
    pub coord_axis: Option<i64>,
    /// Provenance note: which node and property supplied each coefficient.
    pub source_note: String,
}

impl Default for AxisSettings {
    fn default() -> Self {
        Self {
            unit_scale_factor: 1.0,
            up_axis: None,
            up_axis_sign: None,
            front_axis: None,
            front_axis_sign: None,
            coord_axis: None,
            source_note: "GlobalSettings.Properties70".to_string(),
        }
    }
}

/// The object class a transform node came from.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ModelClass {
    /// A plain transform node (`Model`).
    #[default]
    Model,
    /// An authored transform or attachment marker without geometry.
    Null,
    /// A limb bone (`LimbNode`).
    LimbNode,
    /// A bone (`Bone`).
    Bone,
}

impl ModelClass {
    /// Parse the source FBX object class name.
    #[must_use]
    pub fn from_name(name: &str) -> Self {
        match name {
            "Null" => Self::Null,
            "LimbNode" => Self::LimbNode,
            "Bone" => Self::Bone,
            _ => Self::Model,
        }
    }

    /// The source FBX class name.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Null => "Null",
            Self::Model => "Model",
            Self::LimbNode => "LimbNode",
            Self::Bone => "Bone",
        }
    }
}

/// One model (transform node) record.
///
/// Bones in FBX are transform nodes (`LimbNode`/`Bone`); they are retained
/// here with the same transform vocabulary as a plain `Model`. The pivot,
/// pre-rotation and geometric-space offsets are kept in source units; this
/// stage never recomposes the local or world transform.
#[derive(Debug, Clone, PartialEq)]
pub struct ModelRecord {
    /// Source FBX object id.
    pub source_id: i64,
    /// Object name as stored.
    pub name: String,
    /// Source object class.
    pub class: ModelClass,
    /// Parent model object id, `-1` when the model is a root.
    pub parent_model: i64,
    /// `Lcl Translation` in source units, if present.
    pub translation: Option<[f64; 3]>,
    /// `Lcl Rotation` in source degrees, if present.
    pub rotation: Option<[f64; 3]>,
    /// `Lcl Scaling`, if present.
    pub scaling: Option<[f64; 3]>,
    /// `PreRotation` in source degrees, if present.
    pub pre_rotation: Option<[f64; 3]>,
    /// Inverse post-rotation in source degrees, when present.
    pub post_rotation: Option<[f64; 3]>,
    /// Native rotation order code (zero is XYZ).
    pub rotation_order: Option<i64>,
    /// Whether rotation order and pre/post rotations are enabled.
    pub rotation_active: Option<bool>,
    /// FBX transform inheritance code (1 is ordinary parent multiplication).
    pub inherit_type: Option<i64>,
    /// `RotationOffset`, if present.
    pub rotation_offset: Option<[f64; 3]>,
    /// `RotationPivot`, if present.
    pub rotation_pivot: Option<[f64; 3]>,
    /// `ScalingOffset`, if present.
    pub scaling_offset: Option<[f64; 3]>,
    /// `ScalingPivot`, if present.
    pub scaling_pivot: Option<[f64; 3]>,
    /// `GeometricTranslation` (pivot in geometry space), if present.
    pub geometric_translation: Option<[f64; 3]>,
    /// `GeometricRotation`, if present.
    pub geometric_rotation: Option<[f64; 3]>,
    /// `GeometricScaling`, if present.
    pub geometric_scaling: Option<[f64; 3]>,
}

/// One skin cluster (`Cluster`) binding bone weights onto a geometry.
///
/// The cluster connects one bone (`bone_id`) to one geometry (`geometry_id`).
/// `weights` pairs a source geometry vertex index with its cluster weight. The
/// bind-local and bind-link matrices are retained verbatim; the bind pose is
/// evaluated in the skeleton stage, not here.
#[derive(Debug, Clone, PartialEq)]
pub struct ClusterRecord {
    /// Source FBX object id.
    pub source_id: i64,
    /// Object name as stored.
    pub name: String,
    /// Connected bone model object id, `-1` when unbound.
    pub bone_id: i64,
    /// Connected geometry object id, `-1` when unbound.
    pub geometry_id: i64,
    /// `(source vertex index, cluster weight)` pairs in source order.
    pub weights: Vec<(i32, f64)>,
    /// `Transform` (bind local matrix, 16 column-major entries), if present.
    pub transform: Option<[f64; 16]>,
    /// `TransformLink` (bind link matrix), if present.
    pub transform_link: Option<[f64; 16]>,
    /// Explicit cluster link mode, if the producer wrote one.
    pub link_mode: Option<String>,
    /// Additive associate-model basis, when present.
    pub has_associate_model: bool,
}

/// One skin deformer (`Skin`) grouping its clusters onto a geometry.
#[derive(Debug, Clone, PartialEq)]
pub struct SkinRecord {
    /// Source FBX object id.
    pub source_id: i64,
    /// Object name as stored.
    pub name: String,
    /// Connected geometry object id, `-1` when unbound.
    pub geometry_id: i64,
    /// Connected cluster object ids in source order.
    pub cluster_ids: Vec<i64>,
    /// Native skinning mode (e.g. Linear, DualQuaternion or Blend).
    pub skinning_type: Option<String>,
    /// Whether an explicit, complete blend table uses only the linear branch.
    pub blend_linear_only: bool,
}

/// One retained animation curve track.
///
/// FBX animation nests `AnimationStack → AnimationLayer → AnimationCurveNode
/// → AnimationCurve`. A curve node targets one model property; this record
/// flattens one scalar channel's times and values in source order. Interpolation
/// curves and tangent attributes are retained in a later animation stage.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationTrackRecord {
    /// Source `AnimationStack` object id.
    pub stack_id: i64,
    /// Stack (`Take`) name, if present.
    pub stack_name: String,
    /// Layer name, if present.
    pub layer_name: String,
    /// Target model object id, `-1` when unbound.
    pub node_id: i64,
    /// Target property label (e.g. `Lcl Translation`, component node), if present.
    pub property: String,
    /// Source component label, e.g. `d|X`; absent for legacy nested records.
    pub component: Option<String>,
    /// Curve sample times in source seconds.
    pub times: Vec<f64>,
    /// Curve sample values in source units.
    pub values: Vec<f64>,
    /// Source-declared curve interpolation code when present: `0` = constant
    /// hold, `1` = linear. Cubic (`2`) and tangent attributes are retained as a
    /// fact but not interpolated by this stage.
    pub interpolation: Option<i64>,
    /// Native FBX per-run key flags (constant, linear or cubic and tangent mode).
    pub key_flags: Vec<i32>,
    /// Number of keys sharing each native key-attribute record.
    pub key_flag_runs: Vec<i32>,
    /// Four native tangent attributes per key-attribute run.
    pub key_attr_data: Vec<f64>,
    /// Default for an empty curve, from the curve node component when available.
    pub default_value: Option<f64>,
}

/// One stack's source time range and layer policy.
#[derive(Debug, Clone, PartialEq)]
pub struct AnimationStackRecord {
    /// Source stack object identifier.
    pub source_id: i64,
    /// Name as authored.
    pub name: String,
    /// Authored start/end in seconds, when present.
    pub interval: Option<[f64; 2]>,
    /// Whether one full-weight base layer can be played without layer blending.
    pub single_base_layer: bool,
}

/// A normal layer with its mapping/reference policy and retained indices.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerNormal {
    /// `MappingInformationType` policy string.
    pub mapping: String,
    /// `ReferenceInformationType` policy string.
    pub reference: String,
    /// Per-corner normals in source order.
    pub normals: Vec<[f64; 3]>,
    /// Per-corner normal indices, empty when the layer references by order.
    pub indices: Vec<i32>,
}

/// A UV layer with its mapping/reference policy and retained indices.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerUv {
    /// `MappingInformationType` policy string.
    pub mapping: String,
    /// `ReferenceInformationType` policy string.
    pub reference: String,
    /// Per-corner UV pairs in source order.
    pub uv: Vec<[f64; 2]>,
    /// Per-corner UV indices, empty when the layer references by order.
    pub indices: Vec<i32>,
}

/// A material assignment layer.
#[derive(Debug, Clone, PartialEq)]
pub struct LayerMaterial {
    /// `MappingInformationType` policy string.
    pub mapping: String,
    /// Per-polygon material indices, `-1` when unset.
    pub materials: Vec<i32>,
}

/// One mesh (geometry) record.
#[derive(Debug, Clone, PartialEq)]
pub struct MeshRecord {
    /// Source FBX object id.
    pub source_id: i64,
    /// Object name as stored.
    pub name: String,
    /// Object-space vertices in source units.
    pub vertices: Vec<[f64; 3]>,
    /// Polygon corner vertex indices, each sub-vector in source winding order.
    pub polygons: Vec<Vec<u32>>,
    /// Normal layer, if present.
    pub normals: Option<LayerNormal>,
    /// UV layer, if present.
    pub uvs: Option<LayerUv>,
    /// Material assignment layer, if present.
    pub materials: Option<LayerMaterial>,
}

/// One material record.
#[derive(Debug, Clone, PartialEq)]
pub struct MaterialRecord {
    /// Source FBX object id.
    pub source_id: i64,
    /// Object name as stored.
    pub name: String,
    /// `Diffuse` color.
    pub diffuse: Option<[f64; 3]>,
    /// `Ambient` color.
    pub ambient: Option<[f64; 3]>,
    /// `Specular` color.
    pub specular: Option<[f64; 3]>,
    /// `Shininess` / `ShininessExponent`.
    pub shininess: Option<f64>,
    /// `Opacity`.
    pub opacity: Option<f64>,
    /// `TransparentColor`.
    pub transparent: Option<[f64; 3]>,
    /// `DoubleSided` flag.
    pub double_sided: Option<bool>,
    /// Connected texture object ids.
    pub texture_ids: Vec<i64>,
}

/// Where a texture's pixels live.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TextureSource {
    /// Pixels are embedded in the FBX (`EmbeddedContent` / Video `Content`).
    Embedded(Vec<u8>),
    /// External file referenced by a stored path.
    External {
        /// Path exactly as stored in the FBX.
        stored_path: String,
        /// Normalized package-relative URI used for resolution.
        normalized_uri: String,
    },
    /// The reference could not be resolved against the supplied resolver.
    Missing,
}

/// One texture (or connected video) record.
#[derive(Debug, Clone, PartialEq)]
pub struct TextureRecord {
    /// Source FBX object id.
    pub source_id: i64,
    /// Object name as stored.
    pub name: String,
    /// Pixel source.
    pub source: TextureSource,
    /// Connected video object id, `-1` when none.
    pub video_id: i64,
    /// Container hint from the file extension or embedded magic, `unknown` otherwise.
    pub format_hint: String,
}

/// One raw connection edge.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ConnectionRecord {
    /// Link type (`OO` object-to-object, `OP` object-to-property).
    pub link_type: String,
    /// Source object id.
    pub source: i64,
    /// Destination object id.
    pub destination: i64,
    /// Connected property name, empty when none.
    pub property: String,
}

/// A section this static stage does not evaluate.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct UnevaluatedSection {
    /// Section name (`skeleton`, `skin`, `animation`, `deformer`, `constraint`, `physics`, `camera`, `light`, `color_layer`, `tangent`).
    pub name: String,
    /// Declared record count observed in the source, `-1` when not countable.
    pub declared_count: i64,
    /// Why the section is deferred and which later stage owns it.
    pub reason: String,
}

/// One loss or unevaluated report entry.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LossEntry {
    /// Stable failure code wire id.
    pub code: String,
    /// Human-readable detail.
    pub message: String,
    /// Source segment, if any.
    pub segment: Option<String>,
    /// Resource URI, if any.
    pub resource_uri: Option<String>,
    /// Whether the entry is a soft warning.
    pub soft: bool,
}

/// Stable original-id → published record mapping.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct SourceMapping {
    /// Source object ids in published model order.
    pub models: Vec<i64>,
    /// Source object ids in published mesh order.
    pub meshes: Vec<i64>,
    /// Source object ids in published material order.
    pub materials: Vec<i64>,
    /// Source object ids in published texture order.
    pub textures: Vec<i64>,
    /// Source object ids in published cluster order.
    pub clusters: Vec<i64>,
    /// Source object ids in published skin order.
    pub skins: Vec<i64>,
    /// Source object ids in published animation-track order.
    pub animation_tracks: Vec<i64>,
}

/// Stage-2 dependency manifest: declared counts and deferred sections.
#[derive(Debug, Clone, PartialEq, Default)]
pub struct DependencyManifest {
    /// Normalized texture URIs declared by the source.
    pub textures: Vec<String>,
    /// Declared model count.
    pub model_count: i64,
    /// Declared mesh count.
    pub mesh_count: i64,
    /// Declared material count.
    pub material_count: i64,
    /// Declared texture count.
    pub texture_count: i64,
    /// Declared video count.
    pub video_count: i64,
    /// Declared skin count.
    pub skin_count: i64,
    /// Declared cluster count.
    pub cluster_count: i64,
    /// Declared animation stack count.
    pub stack_count: i64,
    /// Sections deferred to later stages.
    pub unevaluated: Vec<UnevaluatedSection>,
}

/// One resolved texture resource.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ResolvedResource {
    /// Normalized URI.
    pub uri: String,
    /// Detected image container hint.
    pub format: String,
    /// Whether the resource bytes were resolved.
    pub resolved: bool,
    /// Whether the shared image stage can decode the container.
    pub decodable: bool,
}

/// Stage-3 import plan.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportPlan {
    /// Probe result.
    pub probe: Probe,
    /// Dependency manifest.
    pub manifest: DependencyManifest,
    /// Resolved resources in manifest order.
    pub resources: Vec<ResolvedResource>,
    /// Recoverable and fatal diagnostics collected before the document is built.
    pub diagnostics: Vec<FbxError>,
}

/// Stage-4 loss report.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct LossReport {
    /// Soft recoverable entries.
    pub soft_entries: Vec<LossEntry>,
    /// Fatal entries.
    pub fatal_entries: Vec<LossEntry>,
    /// Sections deferred to later stages.
    pub unevaluated: Vec<UnevaluatedSection>,
    /// Resolved containers the shared image stage cannot decode yet.
    pub undecodable_formats: Vec<String>,
}

/// Import mode: strict rejects any diagnostic; soft allows soft warnings.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum BuildMode {
    /// Accept a document only when no diagnostic is present.
    Strict,
    /// Allow soft recoverable shortfalls into a read-only preview.
    #[default]
    Soft,
}

/// The assembled neutral document, published only on full success.
#[derive(Debug, Clone, PartialEq)]
pub struct ImportedDocument {
    /// Blend shape channels with their mesh and sparse target deltas.
    pub shape_channels: Vec<crate::ShapeChannel>,
    /// Probe result.
    pub probe: Probe,
    /// Global axis and unit settings.
    pub axis: AxisSettings,
    /// Transform nodes.
    pub models: Vec<ModelRecord>,
    /// Source model matrices authored in a BindPose record.
    pub bind_pose: std::collections::BTreeMap<i64, [f64; 16]>,
    /// Meshes.
    pub meshes: Vec<MeshRecord>,
    /// Materials.
    pub materials: Vec<MaterialRecord>,
    /// Textures and videos.
    pub textures: Vec<TextureRecord>,
    /// Skin clusters (`Cluster`) binding weights to geometries.
    pub clusters: Vec<ClusterRecord>,
    /// Skin deformers (`Skin`) grouping clusters.
    pub skins: Vec<SkinRecord>,
    /// Retained animation curve tracks.
    pub animation_tracks: Vec<AnimationTrackRecord>,
    /// Authored stack ranges and layer policy.
    pub animation_stacks: Vec<AnimationStackRecord>,
    /// Source frame rate, when recognized.
    pub frames_per_second: Option<f64>,
    /// Raw connection edges retained for downstream wiring.
    pub connections: Vec<ConnectionRecord>,
    /// Stable source-id mapping.
    pub mapping: SourceMapping,
    /// Loss and unevaluated report.
    pub losses: LossReport,
    /// Whether the document has no outstanding soft or fatal entries.
    pub complete: bool,
}
