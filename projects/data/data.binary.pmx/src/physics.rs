//! Retained PMX physics records: rigid bodies, joints and soft bodies.
//!
//! A rigid body keeps its shape, size, mass, collision group and mask, follow
//! mode and rest pose, together with the retained move/rotation attenuation,
//! repulsion and friction coefficients. A joint keeps its two rigid attachments,
//! translation and rotation limits and spring coefficients.
//!
//! Physics simulation is not evaluated here: retained rigid bodies and joints
//! are reported as source data, and a soft body (PMX 2.1) is kept separately
//! and marked unevaluated. No record is labelled dynamically passing.

use crate::error::{PmxError, PmxErrorCode};
use crate::spec::{JointType, RigidFollowMode, RigidShape};

/// One retained rigid body.
#[derive(Debug, Clone, PartialEq)]
pub struct RigidBodyRecord {
    /// Original PMX rigid body index.
    pub source_index: u32,
    /// Local-language display name.
    pub name_local: String,
    /// Universal-language display name.
    pub name_universal: String,
    /// Bone this body follows, when bound to one; `-1` means none.
    pub bone: i64,
    /// Collision group index.
    pub collision_group: u8,
    /// Bit mask of groups this body does not collide with.
    pub collision_mask: u16,
    /// Collision shape.
    pub shape: RigidShape,
    /// Shape size: sphere radius, box half-extents, capsule radius and length.
    pub size: [f32; 3],
    /// Rest position in skeleton space.
    pub position: [f32; 3],
    /// Rest rotation in Euler radians.
    pub rotation: [f32; 3],
    /// Mass in kilograms; zero means a static body.
    pub mass: f32,
    /// Translation (move) attenuation.
    pub move_attenuation: f32,
    /// Rotation damping.
    pub rotation_damping: f32,
    /// Repulsion (bounciness).
    pub repulsion: f32,
    /// Friction coefficient.
    pub friction: f32,
    /// Follow mode.
    pub follow: RigidFollowMode,
}

/// Joint limits in translation and rotation, low and high per axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct JointLimits {
    /// Translation lower bounds, source units.
    pub translate_low: [f32; 3],
    /// Translation upper bounds, source units.
    pub translate_high: [f32; 3],
    /// Rotation lower bounds, radians.
    pub rotate_low: [f32; 3],
    /// Rotation upper bounds, radians.
    pub rotate_high: [f32; 3],
}

/// Spring coefficients per axis.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring {
    /// Translation spring coefficients.
    pub translate: [f32; 3],
    /// Rotation spring coefficients.
    pub rotate: [f32; 3],
}

/// One retained joint between two rigid bodies.
#[derive(Debug, Clone, PartialEq)]
pub struct JointRecord {
    /// Original PMX joint index.
    pub source_index: u32,
    /// Local-language display name.
    pub name_local: String,
    /// Universal-language display name.
    pub name_universal: String,
    /// Constraint type.
    pub joint_type: JointType,
    /// First attached rigid body.
    pub rigid_a: i64,
    /// Second attached rigid body.
    pub rigid_b: i64,
    /// Joint position in skeleton space.
    pub position: [f32; 3],
    /// Joint rotation in Euler radians.
    pub rotation: [f32; 3],
    /// Linear and angular limits.
    pub limits: JointLimits,
    /// Spring coefficients.
    pub spring: Spring,
}

/// Whether a soft body (PMX 2.1) is present and how it was handled.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SoftBodyState {
    /// The file carries no soft body table.
    NotPresent,
    /// A soft body was retained as source data but is not simulated.
    RetainedUnevaluated,
}

/// Validate the physics table: referenced rigid bodies and bones stay in range,
/// mass and limits are finite and ordered.
///
/// # Errors
/// A missing rigid body, a negative or non-finite mass, a missing bound bone,
/// or an inverted limit.
pub fn validate_physics(
    rigids: &[RigidBodyRecord],
    joints: &[JointRecord],
    bone_count: usize,
) -> Result<(), PmxError> {
    for rigid in rigids {
        if rigid.bone != -1 && rigid.bone as usize >= bone_count {
            return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "rigid body follows a bone outside the skeleton table")
                .at_segment("rigid_body")
                .at_index(rigid.source_index as i64));
        }
        if !(rigid.mass.is_finite() && rigid.mass >= 0.0) {
            return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "rigid body mass is negative or not finite")
                .at_segment("rigid_body")
                .at_index(rigid.source_index as i64));
        }
        if !rigid.size.iter().all(|value| value.is_finite()) {
            return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "rigid body size is not finite")
                .at_segment("rigid_body")
                .at_index(rigid.source_index as i64));
        }
    }
    for joint in joints {
        for reference in [joint.rigid_a, joint.rigid_b] {
            if reference < 0 || reference as usize >= rigids.len() {
                return Err(PmxError::fatal(PmxErrorCode::IndexOutOfRange, "joint references a rigid body outside the rigid table")
                    .at_segment("joint")
                    .at_index(joint.source_index as i64)
                    .with_context("rigid", reference.to_string()));
            }
        }
        for axis in 0..3 {
            if !(joint.limits.translate_low[axis].is_finite() && joint.limits.translate_high[axis].is_finite()) {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "joint translation limit is not finite")
                    .at_segment("joint")
                    .at_index(joint.source_index as i64));
            }
            if joint.limits.translate_low[axis] > joint.limits.translate_high[axis] {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "joint translation limit is inverted")
                    .at_segment("joint")
                    .at_index(joint.source_index as i64));
            }
            if !(joint.limits.rotate_low[axis].is_finite() && joint.limits.rotate_high[axis].is_finite()) {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "joint rotation limit is not finite")
                    .at_segment("joint")
                    .at_index(joint.source_index as i64));
            }
            if joint.limits.rotate_low[axis] > joint.limits.rotate_high[axis] {
                return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "joint rotation limit is inverted")
                    .at_segment("joint")
                    .at_index(joint.source_index as i64));
            }
        }
    }
    Ok(())
}
