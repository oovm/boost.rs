//! Accompaniment input binding: VMD motion, VPD pose and PMD legacy posture.
//!
//! An accompanying motion/pose binds its source names to the model's bone or
//! morph names. Binding is by name only; a duplicate name in the source and a
//! name missing from the target are both reported as conflicts. The binding
//! never silently overwrites a target slot: a conflict leaves that source
//! unbound instead of picking a later match.
//!
//! The frame rate and the original interpolation curve structure are carried
//! through unchanged; this stage does not resample or re-tween the curve.

/// What a motion source name refers to.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MotionRole {
    /// A model bone.
    Bone,
    /// A model morph.
    Morph,
    /// A camera track.
    Camera,
}

/// One reported binding conflict.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingConflict {
    /// Stable machine code: `motion.duplicate-name` or `motion.missing-target`.
    pub code: &'static str,
    /// Which role the unbound source was for.
    pub role: MotionRole,
    /// The source name from the accompanying file.
    pub source_name: String,
    /// The target name that did not resolve, when the conflict is a missing target.
    pub target_name: Option<String>,
    /// Human-readable explanation.
    pub message: String,
}

/// The result of matching one source list against one target list.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BindingReport {
    /// Source index matched to its target index, in source order.
    pub matched: Vec<(usize, usize)>,
    /// Conflicts the caller must resolve before applying the motion.
    pub conflicts: Vec<BindingConflict>,
}

/// Combined target binding for one companion document: bone tracks and morph
/// (expression) tracks matched independently against the target model's bone
/// and morph names. The two roles do not share a target table, and a conflict
/// in one role never overwrites the other.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompanionBinding {
    /// Bone track binding against target bone names.
    pub bones: BindingReport,
    /// Morph / expression track binding against target morph names.
    pub morphs: BindingReport,
}

/// Match source names to target names by exact string equality.
///
/// A name that appears twice in `source_names` is a duplicate conflict; a
/// source name with no target match is a missing-target conflict. A matched
/// target index is reported once and is never reassigned to a later source.
pub fn bind_by_name(role: MotionRole, source_names: &[String], target_names: &[String]) -> BindingReport {
    let mut matched: Vec<(usize, usize)> = Vec::new();
    let mut conflicts: Vec<BindingConflict> = Vec::new();
    let mut taken_targets: std::collections::BTreeSet<usize> = std::collections::BTreeSet::new();
    let mut seen_source: std::collections::BTreeSet<&str> = std::collections::BTreeSet::new();

    for (source_index, source_name) in source_names.iter().enumerate() {
        if !seen_source.insert(source_name.as_str()) {
            conflicts.push(BindingConflict {
                code: "motion.duplicate-name",
                role,
                source_name: source_name.clone(),
                target_name: None,
                message: format!("source name `{source_name}` appears more than once; it is not bound twice"),
            });
            continue;
        }
        let Some(target_index) = target_names.iter().position(|target| target == source_name) else {
            conflicts.push(BindingConflict {
                code: "motion.missing-target",
                role,
                source_name: source_name.clone(),
                target_name: Some(source_name.clone()),
                message: format!("motion references `{source_name}`, which the target model does not provide"),
            });
            continue;
        };
        if taken_targets.insert(target_index) {
            matched.push((source_index, target_index));
        } else {
            conflicts.push(BindingConflict {
                code: "motion.missing-target",
                role,
                source_name: source_name.clone(),
                target_name: Some(target_names[target_index].clone()),
                message: format!("`{source_name}` maps to an already bound target; it is not overwritten"),
            });
        }
    }

    BindingReport { matched, conflicts }
}

/// Retained accompaniment header: the declared frame rate and curve counts.
///
/// The frame rate is preserved as read; the motion is not resampled to a
/// different timebase.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MotionHeader {
    /// Declared frames per second of the source file.
    pub frames_per_second: f32,
    /// Number of bone motion tracks retained.
    pub bone_tracks: u32,
    /// Number of morph expression tracks retained.
    pub morph_tracks: u32,
    /// Number of camera tracks retained.
    pub camera_tracks: u32,
}
