//! Retained PMX skeleton records and their static validation.
//!
//! A PMX bone keeps its parent, deformation layer, tail reference, rotation /
//! translation inheritance, additional (inherit) rotation/translation, fixed
//! axis, local coordinate frame, external parent and the attached IK chain with
//! its target, iteration limit, per-step angle limit and per-link angle limits.
//!
//! Identity note: recognizing a skeleton here does not create a wardrobe, a
//! face controller, or a dressable root. Those are separate authored relations;
//! a parsed bone is only a source record, not an interchangeable body slot.
//!
//! The actual rest basis, pose composition and two-bone IK solve live in the
//! neutral `media.skeletal-animation` crate; this module classifies and checks
//! the PMX record before any such mapping.

use crate::error::{PmxError, PmxErrorCode};
use crate::resolve::find_cycle;
use crate::spec::{BONE_FLAG1_INHERIT_ROTATION, BONE_FLAG1_INHERIT_TRANSLATION};

/// Whether a bone tail points at another bone or is a local position offset.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum BoneTail {
    /// Tail is a bone index; `-1` is not a valid indexed tail.
    Indexed(i64),
    /// Tail is an offset in skeleton space.
    Offset([f32; 3]),
}

/// Inheritance (付与) reference: the bone inherits rotation and/or translation
/// from another bone, with one shared influence factor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct InheritRef {
    /// Reference bone this bone inherits from.
    pub parent: i64,
    /// Rotation/translation share, 0..=1.
    pub factor: f32,
}

/// One link in a bone's IK chain.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct IkLink {
    /// Chain bone index.
    pub bone: i64,
    /// Whether this link carries an angle limit.
    pub has_limit: bool,
    /// Lower angle limit per axis, radians (only when `has_limit`).
    pub limit_min: [f32; 3],
    /// Upper angle limit per axis, radians (only when `has_limit`).
    pub limit_max: [f32; 3],
}

/// An IK chain attached to a bone.
#[derive(Debug, Clone, PartialEq)]
pub struct IkRecord {
    /// Target bone the chain reaches for.
    pub target: i64,
    /// Maximum solver iterations retained from the PMX.
    pub iterations: i32,
    /// Per-step angle limit in radians; zero means no limit.
    pub angle_limit: f32,
    /// Chain bones driving toward the target.
    pub links: Vec<IkLink>,
}

/// One retained PMX bone record, in PMX source order.
#[derive(Debug, Clone, PartialEq)]
pub struct BoneRecord {
    /// Original PMX bone index.
    pub source_index: u32,
    /// Local-language display name.
    pub name_local: String,
    /// Universal-language display name.
    pub name_universal: String,
    /// Rest position in skeleton space.
    pub position: [f32; 3],
    /// Parent bone index; `-1` for a root.
    pub parent: i64,
    /// Deformation hierarchy (physical evaluation) order.
    pub layer: i32,
    /// Raw two-byte flag word, retained as stored.
    pub flags: [u8; 2],
    /// Tail reference.
    pub tail: BoneTail,
    /// Rotation/translation inheritance, when either inherit flag is set.
    pub inherit: Option<InheritRef>,
    /// Fixed axis direction, when the fixed-axis flag is set.
    pub fixed_axis: Option<[f32; 3]>,
    /// Local coordinate X and Z vectors, when the local-coordinate flag is set.
    pub local_coord: Option<([f32; 3], [f32; 3])>,
    /// External parent deform bone index, when the flag is set.
    pub external_parent: Option<i64>,
    /// Attached IK chain, when the IK flag is set.
    pub ik: Option<IkRecord>,
}

impl BoneRecord {
    /// Whether this bone carries the rotation-inherit flag.
    #[must_use]
    pub fn inherits_rotation(&self) -> bool {
        (self.flags[1] & BONE_FLAG1_INHERIT_ROTATION) != 0
    }

    /// Whether this bone carries the translation-inherit flag.
    #[must_use]
    pub fn inherits_translation(&self) -> bool {
        (self.flags[1] & BONE_FLAG1_INHERIT_TRANSLATION) != 0
    }

    /// Every bone index this record references, for range validation.
    fn references(&self) -> impl Iterator<Item = i64> + '_ {
        let mut out: Vec<i64> = Vec::new();
        if self.parent != -1 {
            out.push(self.parent);
        }
        if let Some(inherit) = self.inherit {
            out.push(inherit.parent);
        }
        if let Some(external) = self.external_parent {
            out.push(external);
        }
        if let Some(ik) = &self.ik {
            out.push(ik.target);
            out.extend(ik.links.iter().map(|link| link.bone));
        }
        out.into_iter()
    }
}

/// Validate the skeleton table: references stay in range, factors are finite,
/// and the parent graph is acyclic.
///
/// # Errors
/// A missing referenced bone, a non-finite factor, a factor outside `[0, 1]`,
/// or a parent cycle.
pub fn validate_skeleton(bones: &[BoneRecord]) -> Result<(), PmxError> {
    let count = bones.len();
    for bone in bones {
        for reference in bone.references() {
            if reference < 0 || reference as usize >= count {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "bone references a bone outside the skeleton table")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64)
                    .with_context("reference", reference.to_string()));
            }
        }
        if let Some(inherit) = bone.inherit {
            if !(inherit.factor.is_finite() && (0.0..=1.0).contains(&inherit.factor)) {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "inheritance factor is not in [0, 1]")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64));
            }
        }
        if let Some(ik) = &bone.ik {
            if ik.target < 0 || ik.target as usize >= count {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "IK target bone is outside the skeleton table")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64));
            }
            if !ik.angle_limit.is_finite() {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "IK angle limit is not finite")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64));
            }
            if ik.iterations < 0 {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "IK iteration count is negative")
                    .at_segment("bone")
                    .at_index(bone.source_index as i64));
            }
        }
    }

    let nodes: Vec<String> = (0..count).map(|index| index.to_string()).collect();
    let edges: Vec<(usize, usize)> = bones
        .iter()
        .filter_map(|bone| (bone.parent >= 0).then_some((bone.source_index as usize, bone.parent as usize)))
        .collect();
    find_cycle(&nodes, &edges).map_err(|cycle| {
        PmxError::fatal(PmxErrorCode::ReferenceCycle, format!("bone parent graph contains a cycle at {cycle:?}"))
            .at_segment("bone")
    })
}
