//! Neutral PMD records and the staged pipeline state.
//!
//! These owned types are the Boost-side import contract. Vertex, face,
//! texture, mapping and loss types are reused from the PMX companion so both
//! legacy containers project onto the same neutral scene vocabulary. No PMD
//! raw byte survives into a scene record except the source path and the
//! retained source indices.

use data_binary_pmx::{
    DeformRecord, FaceRecord, LossReport, SphereMode, SourceMapping, TextureRecord, UnevaluatedSection,
    VertexRecord,
};

/// Validated PMD header and global identity strings.
#[derive(Debug, Clone, PartialEq)]
pub struct PmdHeader {
    /// Declared file version (PMD 1.0 recognized).
    pub version: f32,
    /// Local-language model name (Shift-JIS, decoded lossily).
    pub model_name: String,
    /// Model comment (Shift-JIS, decoded lossily).
    pub comment: String,
}

/// Retained material source values.
#[derive(Debug, Clone, PartialEq)]
pub struct PmdMaterialRecord {
    /// Original PMD material index.
    pub source_index: u32,
    /// Diffuse color, RGBA.
    pub diffuse: [f32; 4],
    /// Specular color.
    pub specular: [f32; 3],
    /// Specular strength.
    pub specular_power: f32,
    /// Ambient color.
    pub ambient: [f32; 3],
    /// Main texture table index, `-1` when absent.
    pub main_texture: i64,
    /// Sphere texture table index, `-1` when absent.
    pub sphere_texture: i64,
    /// Sphere blend mode.
    pub sphere_mode: SphereMode,
    /// Shared toon table index, `-1` when absent.
    pub shared_toon: i64,
    /// Whether the edge outline flag is set.
    pub edge_flag: bool,
    /// Whether the membrane (additive transparent) flag is set.
    pub membrane_flag: bool,
    /// Number of face indices in this material's range.
    pub face_count: i32,
}

/// One retained bone record; skeleton hierarchy and binding are unevaluated.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PmdBoneRecord {
    /// Original PMD bone index.
    pub source_index: u32,
    /// Bone name (Shift-JIS, decoded lossily).
    pub name: String,
    /// Parent bone index, `-1` when root.
    pub parent: i16,
    /// Child bone index, `-1` when none.
    pub child: i16,
    /// Bone type byte retained verbatim.
    pub bone_type: u8,
    /// IK target bone index, `-1` when not an IK bone.
    pub ik_target: i16,
}

/// Stage one: the source signature and header were recognized.
#[derive(Debug, Clone, PartialEq)]
pub struct PmdProbe {
    /// Validated header.
    pub header: PmdHeader,
}

/// Stage five: the built neutral document, published only on full success.
#[derive(Debug, Clone, PartialEq)]
pub struct PmdDocument {
    /// Probe header carried into the document.
    pub header: PmdHeader,
    /// Imported vertices in document order.
    pub vertices: Vec<VertexRecord>,
    /// Imported triangles in document order.
    pub faces: Vec<FaceRecord>,
    /// Imported materials in document order.
    pub materials: Vec<PmdMaterialRecord>,
    /// Resolved texture references built from material paths.
    pub textures: Vec<TextureRecord>,
    /// Retained bone names and static indices; hierarchy is unevaluated.
    pub bones: Vec<PmdBoneRecord>,
    /// Stable source-index mapping.
    pub mapping: SourceMapping,
    /// Final loss report attached to the document.
    pub losses: LossReport,
    /// Whether this document is a complete import versus a soft preview.
    pub complete: bool,
}

/// Fixed source-coordinate facts for the PMD container.
///
/// PMD (MMD) stores positions in millimetres on a right-handed, Y-up basis
/// with +Z toward the viewer. The data layer keeps source coordinates and
/// source corner winding verbatim: it applies no unit rescale, axis permutation
/// or handedness flip. These constants are the source record the downstream
/// scene stage consults before projecting onto the neutral document.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct PmdSourceCoordinate {
    /// Source length unit (`"mm"`).
    pub unit: &'static str,
    /// Source basis handedness (`"right"`).
    pub handedness: &'static str,
    /// Up axis code (`"Y"`).
    pub up_axis: &'static str,
    /// Front axis code (`"Z"`).
    pub front_axis: &'static str,
}

impl PmdSourceCoordinate {
    /// The fixed PMD source coordinate descriptor.
    #[must_use]
    pub const fn descriptor() -> Self {
        Self { unit: "mm", handedness: "right", up_axis: "Y", front_axis: "Z" }
    }

    /// Millimetres-per-source-unit conversion to the scene millimetre space:
    /// PMD is already millimetres, so the factor is `1.0`; no hidden rescale.
    #[must_use]
    pub fn unit_factor_to_mm(self) -> f32 {
        1.0
    }
}

/// Vertex deformation retained as a raw BDEF2 record; skinning unevaluated.
#[must_use]
pub fn pmd_deform(bone1: i16, bone2: i16, weight: u8) -> DeformRecord {
    let weight = (weight as f32 / 100.0).clamp(0.0, 1.0);
    DeformRecord {
        deform_type: data_binary_pmx::DeformType::Bdef2,
        bones: [bone1 as i64, bone2 as i64].into(),
        weights: [weight].into(),
        sdef_center: None,
        sdef_normal: None,
        sdef_r1: None,
    }
}

/// Sections present in the PMD but not evaluated in this static stage.
#[must_use]
pub fn unevaluated_sections(bone_count: i16) -> Vec<UnevaluatedSection> {
    vec![
        UnevaluatedSection {
            name: "skeleton".into(),
            declared_count: bone_count.max(0) as i64,
            reason: "bone hierarchy, axes and skinning evaluation are evaluated in the skeleton stage".into(),
        },
        UnevaluatedSection {
            name: "morph".into(),
            declared_count: 0,
            reason: "vertex, bone, UV and material morphs are not evaluated in this static stage".into(),
        },
        UnevaluatedSection {
            name: "rigid_body".into(),
            declared_count: 0,
            reason: "rigid bodies, joints and physics are not evaluated in this static stage".into(),
        },
    ]
}
