//! Neutral VPD records and the staged pipeline state.
//!
//! These owned types are the Boost-side companion import contract. A VPD is
//! never applied to a model by this stage: the document carries bone and
//! expression poses as standalone source data, with the stable source-index
//! mapping and the retained source file ordinal.

use data_binary_pmx::{CompanionBinding, LossReport, MotionRole, UnevaluatedSection, bind_by_name};

/// Validated VPD header: the bound model name from the first segment.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpdHeader {
    /// Bound model names, one per concatenated VPD segment in file order.
    pub model_names: Vec<String>,
}

/// One retained bone pose.
#[derive(Debug, Clone, PartialEq)]
pub struct BonePose {
    /// Original VPD bone pose ordinal.
    pub source_index: u32,
    /// Source segment ordinal this record came from.
    pub source_file: u32,
    /// Bone name (Shift-JIS, decoded lossily).
    pub name: String,
    /// Bone translation in source units.
    pub position: [f32; 3],
    /// Bone rotation quaternion (x, y, z, w).
    pub rotation: [f32; 4],
}

/// One retained expression (morph) pose.
#[derive(Debug, Clone, PartialEq)]
pub struct ExpressionPose {
    /// Original VPD expression pose ordinal.
    pub source_index: u32,
    /// Source segment ordinal this record came from.
    pub source_file: u32,
    /// Expression name (Shift-JIS, decoded lossily).
    pub name: String,
    /// Blend weight in `0..=1`.
    pub weight: f32,
}

/// Stable source-index mapping carried through save/re-open.
#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct VpdMapping {
    /// Original bone pose ordinal per document bone pose.
    pub bone_poses: Vec<u32>,
    /// Original expression pose ordinal per document expression pose.
    pub expression_poses: Vec<u32>,
}

/// Stage five: the built neutral companion document, published only on success.
#[derive(Debug, Clone, PartialEq)]
pub struct VpdDocument {
    /// Probe header carried into the document.
    pub header: VpdHeader,
    /// Bone poses in file order.
    pub bone_poses: Vec<BonePose>,
    /// Expression poses in file order.
    pub expression_poses: Vec<ExpressionPose>,
    /// Bone names reused by more than one retained pose, in first-seen order.
    pub duplicate_bone_names: Vec<String>,
    /// Stable source-index mapping.
    pub mapping: VpdMapping,
    /// Final loss report attached to the document.
    pub losses: LossReport,
    /// Whether this document is a complete import versus a soft preview.
    pub complete: bool,
}

impl VpdDocument {
    /// Bind the retained bone and expression pose names independently against
    /// the target model's bone and morph names.
    ///
    /// Bone and expression roles are matched against their own target tables; a
    /// duplicate pose name or a missing target is a conflict, and an already
    /// bound target is never overwritten. Pose values are carried through
    /// unchanged by this binding.
    #[must_use]
    pub fn bind_targets(&self, bone_names: &[String], morph_names: &[String]) -> CompanionBinding {
        let bone_sources: Vec<String> = self.bone_poses.iter().map(|pose| pose.name.clone()).collect();
        let morph_sources: Vec<String> = self.expression_poses.iter().map(|pose| pose.name.clone()).collect();
        CompanionBinding {
            bones: bind_by_name(MotionRole::Bone, &bone_sources, bone_names),
            morphs: bind_by_name(MotionRole::Morph, &morph_sources, morph_names),
        }
    }
}

/// Sections present in the VPD but not evaluated in this companion stage.
#[must_use]
pub fn unevaluated_sections() -> Vec<UnevaluatedSection> {
    vec![
        UnevaluatedSection {
            name: "pose_binding".into(),
            declared_count: 0,
            reason: "matching a retained bone pose to a model skeleton and reconciling local/coordinate frames happens in the scene stage".into(),
        },
        UnevaluatedSection {
            name: "expression_binding".into(),
            declared_count: 0,
            reason: "matching a retained expression pose to a model morph and validating its weight range happens in the scene stage".into(),
        },
    ]
}
