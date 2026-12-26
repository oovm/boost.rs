//! Neutral VMD records and the staged pipeline state.
//!
//! These owned types are the Boost-side companion import contract. A VMD is
//! never applied to a model by this stage: the document carries bone,
//! expression and camera tracks as standalone source data, with the stable
//! source-index mapping and the retained interpolation curves.

use data_binary_pmx::{CompanionBinding, LossReport, MotionRole, UnevaluatedSection, bind_by_name};

/// Validated VMD header: version tag and bound model name.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmdHeader {
    /// Version tag as stored (`0001` or `0002`).
    pub version_tag: String,
    /// Bound model name (Shift-JIS, decoded lossily).
    pub model_name: String,
}

/// One bone motion keyframe.
#[derive(Debug, Clone, PartialEq)]
pub struct BoneKeyframe {
    /// Original VMD bone keyframe ordinal.
    pub source_index: u32,
    /// Bone name (Shift-JIS, decoded lossily).
    pub name: String,
    /// Source frame number.
    pub frame: i32,
    /// Bone translation in source units.
    pub position: [f32; 3],
    /// Bone rotation quaternion (x, y, z, w).
    pub rotation: [f32; 4],
    /// Retained 64-byte interpolation curve block, verbatim.
    pub interpolation: [u8; 64],
}

/// One expression (morph) keyframe.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpressionKeyframe {
    /// Original VMD expression keyframe ordinal.
    pub source_index: u32,
    /// Expression name (Shift-JIS, decoded lossily).
    pub name: String,
    /// Source frame number.
    pub frame: i32,
    /// Blend weight in `0..=1`.
    pub weight: f32,
}

/// One camera motion keyframe.
#[derive(Debug, Clone, PartialEq)]
pub struct CameraKeyframe {
    /// Original VMD camera keyframe ordinal.
    pub source_index: u32,
    /// Source frame number.
    pub frame: i32,
    /// Camera target translation in source units.
    pub position: [f32; 3],
    /// Camera rotation Euler angles in source units.
    pub rotation: [f32; 3],
    /// Camera distance.
    pub distance: f32,
    /// Field of view in degrees.
    pub fov: f32,
    /// `true` for perspective projection, `false` for orthographic.
    pub perspective: bool,
    /// Retained 24-byte interpolation curve block, verbatim.
    pub interpolation: [u8; 24],
}

/// Stable source-index mapping carried through save/re-open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VmdMapping {
    /// Original bone keyframe ordinal per document bone keyframe.
    pub bone_keyframes: Vec<u32>,
    /// Original expression keyframe ordinal per document expression keyframe.
    pub expression_keyframes: Vec<u32>,
    /// Original camera keyframe ordinal per document camera keyframe.
    pub camera_keyframes: Vec<u32>,
}

/// Stage five: the built neutral companion document, published only on success.
#[derive(Debug, Clone, PartialEq)]
pub struct VmdDocument {
    /// Probe header carried into the document.
    pub header: VmdHeader,
    /// Bone motion tracks in file order.
    pub bone_keyframes: Vec<BoneKeyframe>,
    /// Expression motion tracks in file order.
    pub expression_keyframes: Vec<ExpressionKeyframe>,
    /// Camera motion tracks in file order.
    pub camera_keyframes: Vec<CameraKeyframe>,
    /// Bone names with a conflicting pair of keys at the same frame.
    pub duplicate_bone_names: Vec<String>,
    /// Expression names with a conflicting pair of keys at the same frame.
    pub duplicate_expression_names: Vec<String>,
    /// Stable source-index mapping.
    pub mapping: VmdMapping,
    /// Final loss report attached to the document.
    pub losses: LossReport,
    /// Whether this document is a complete import versus a soft preview.
    pub complete: bool,
    /// Bytes after the camera block that this stage does not evaluate.
    pub trailing_bytes: u64,
}

impl VmdDocument {
    /// Bind the retained bone and expression track names independently against
    /// the target model's bone and morph names.
    ///
    /// The bone and morph roles are matched against their own target tables; a
    /// duplicate source name or a missing target is a conflict, and an already
    /// bound target is never overwritten. The original frame numbers and
    /// interpolation curves are carried through unchanged by this binding.
    #[must_use]
    pub fn bind_targets(&self, bone_names: &[String], morph_names: &[String]) -> CompanionBinding {
        fn names<'a>(keys: impl Iterator<Item = &'a String>, duplicates: &[String]) -> Vec<String> {
            let mut seen = std::collections::BTreeSet::new();
            let mut conflicts = std::collections::BTreeSet::new();
            keys.filter(|name| seen.insert(*name) || (duplicates.contains(*name) && conflicts.insert(*name)))
                .cloned().collect()
        }
        let bone_sources = names(self.bone_keyframes.iter().map(|key| &key.name), &self.duplicate_bone_names);
        let morph_sources = names(self.expression_keyframes.iter().map(|key| &key.name), &self.duplicate_expression_names);
        CompanionBinding {
            bones: bind_by_name(MotionRole::Bone, &bone_sources, bone_names),
            morphs: bind_by_name(MotionRole::Morph, &morph_sources, morph_names),
        }
    }
}

/// Sections present in the VMD but not evaluated in this companion stage.
#[must_use]
pub fn unevaluated_sections(trailing_bytes: u64) -> Vec<UnevaluatedSection> {
    vec![
        UnevaluatedSection {
            name: "physics".into(),
            declared_count: 0,
            reason: "rigid body, joint and impulse motion is evaluated in the physics stage".into(),
        },
        UnevaluatedSection {
            name: "camera_host".into(),
            declared_count: 0,
            reason: "camera host object, up vector and lens projection differences are reconciled in the scene stage".into(),
        },
        UnevaluatedSection {
            name: "companion_extra".into(),
            declared_count: trailing_bytes as i64,
            reason: "light, self-shadow, IK on/off and other later VMD blocks are retained as source data and are not evaluated here".into(),
        },
    ]
}
