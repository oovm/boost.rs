//! Retained PMX skeleton records and their static validation.
//!
//! A PMX bone keeps its parent, local axis, rotation/translation inheritance,
//! additional rotation/translation, IK target/iteration/angle limit and display
//! frame association. This stage stores those records and validates that every
//! referenced bone exists and that the parent graph has no cycle.
//!
//! Identity note: recognizing a skeleton here does not create a wardrobe, a face
//! controller, or a dressable root. Those are separate authored relations; a
//! parsed bone is only a source record, not an interchangeable body slot.
//!
//! The actual rest basis, pose composition and two-bone IK solve live in the
//! neutral `media.skeletal-animation` crate; this module classifies and checks
//! the PMX record before any such mapping.

use crate::error::{PmxError, PmxErrorCode};
use crate::resolve::find_cycle;

/// How a bone inherits transform from its reference bone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Inheritance {
    /// Reference bone this bone inherits from.
    pub parent: u32,
    /// Rotation share, 0..=1.
    pub rotation_factor: f32,
    /// Translation share, 0..=1.
    pub translation_factor: f32,
}

/// Additional rotation/translation driven by another bone.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct AdditionalTransform {
    /// Reference bone driving the additional transform.
    pub target: u32,
    /// Whether additional rotation applies.
    pub rotation: bool,
    /// Whether additional translation applies.
    pub translation: bool,
    /// Blend share, 0..=1.
    pub factor: f32,
}

/// An IK chain attached to a bone.
#[derive(Debug, Clone, PartialEq)]
pub struct IkTarget {
    /// Bone the chain reaches for.
    pub target_bone: u32,
    /// Maximum solver iterations retained from the PMX.
    pub iterations: u32,
    /// Per-step angle limit in radians; zero means no limit.
    pub angle_limit: f32,
    /// Chain bones driving toward the target.
    pub chain: Vec<u32>,
}

/// One retained PMX bone record.
#[derive(Debug, Clone, PartialEq)]
pub struct BoneRecord {
    /// Original PMX bone index.
    pub source_index: u32,
    /// Local display name.
    pub name: String,
    /// Parent bone; a root has none.
    pub parent: Option<u32>,
    /// Rest position in skeleton space.
    pub position: [f32; 3],
    /// Local bone axis, when the PMX records one.
    pub local_axis: Option<[f32; 3]>,
    /// Rotation/translation inheritance.
    pub inheritance: Option<Inheritance>,
    /// Additional rotation/translation.
    pub additional: Option<AdditionalTransform>,
    /// Attached IK chain.
    pub ik: Option<IkTarget>,
    /// Associated display frame.
    pub display_frame: Option<u32>,
}

impl BoneRecord {
    /// Every bone index this record references, for range validation.
    fn references(&self) -> impl Iterator<Item = u32> + '_ {
        let mut out: Vec<u32> = Vec::new();
        if let Some(parent) = self.parent {
            out.push(parent);
        }
        if let Some(inherit) = self.inheritance {
            out.push(inherit.parent);
        }
        if let Some(additional) = self.additional {
            out.push(additional.target);
        }
        if let Some(ik) = &self.ik {
            out.push(ik.target_bone);
            out.extend(ik.chain.iter().copied());
        }
        out.into_iter()
    }
}

/// Validate the skeleton table: references stay in range, factors are finite,
/// and the parent graph is acyclic.
///
/// # Errors
/// A missing referenced bone, a non-finite factor, a factor outside `[0, 1]`,
/// a zero-length IK chain target, or a parent cycle.
pub fn validate_skeleton(bones: &[BoneRecord]) -> Result<(), PmxError> {
    let count = bones.len();
    for bone in bones {
        for reference in bone.references() {
            if reference as usize >= count {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "bone references a bone outside the skeleton table")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64)
                    .with_context("reference", reference.to_string()));
            }
        }
        if let Some(inherit) = bone.inheritance {
            for factor in [inherit.rotation_factor, inherit.translation_factor] {
                if !(factor.is_finite() && (0.0..=1.0).contains(&factor)) {
                    return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "inheritance factor is not in [0, 1]")
                        .at_segment("bone")
                        .at_index(bone.source_index as i64));
                }
            }
        }
        if let Some(additional) = bone.additional {
            if !(additional.factor.is_finite() && (0.0..=1.0).contains(&additional.factor)) {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "additional transform factor is not in [0, 1]")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64));
            }
        }
        if let Some(ik) = &bone.ik {
            if ik.target_bone as usize >= count {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "IK target bone is outside the skeleton table")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64));
            }
            if !ik.angle_limit.is_finite() {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "IK angle limit is not finite")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64));
            }
        }
    }

    let nodes: Vec<String> = (0..count).map(|index| index.to_string()).collect();
    let edges: Vec<(usize, usize)> = bones
        .iter()
        .filter_map(|bone| bone.parent.map(|parent| (bone.source_index as usize, parent as usize)))
        .collect();
    find_cycle(&nodes, &edges).map_err(|cycle| {
        PmxError::fatal(PmxErrorCode::ReferenceCycle, format!("bone parent graph contains a cycle at {cycle:?}"))
            .at_segment("bone")
    })
}
