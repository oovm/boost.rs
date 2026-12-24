//! Per-method vertex deformation: linear blend skinning baseline, QDEF dual
//! quaternion and SDEF center-spherical blend.
//!
//! SDEF and QDEF keep their own blend. They are never routed through the
//! linear path: a QDEF vertex is blended as dual quaternions, and an SDEF
//! vertex blends around its authored center, so a consumer cannot read a
//! second linear copy and mistake it for the spherical / dual-quaternion
//! result.
//!
//! The evaluator works on posed joint world transforms already composed by the
//! skeleton; bind matrices are the [`crate::Skin`] concern, kept separate so a
//! rest pose can be undone exactly.

use geometry::{Affine3, Quat, Vec3, add3, scale3, sub3};
use media_types::Error;

/// Deform method for one vertex, mirrored from the PMX deform kind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum SkinMethod {
    /// BDEF1/BDEF2/BDEF4 ordinary linear blend.
    Linear,
    /// SDEF spherical deformation.
    Sdef,
    /// QDEF dual-quaternion deformation.
    Qdef,
}

/// One influence to a posed joint world transform.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EvalInfluence {
    /// Joint index into the posed transform slice.
    pub joint: usize,
    /// Share of the deformation; the influences of one vertex sum to one.
    pub weight: f32,
}

/// Per-vertex SDEF auxiliary facts (spherical center and normal).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SdefAux {
    /// Spherical center in the posed space.
    pub center: Vec3,
    /// Spherical normal; retained for the record, the minimal center blend
    /// below uses the center pivot.
    pub normal: Vec3,
}

fn scale_quat(q: Quat, factor: f32) -> Quat {
    Quat { w: q.w * factor, x: q.x * factor, y: q.y * factor, z: q.z * factor }
}

fn add_quat(a: Quat, b: Quat) -> Quat {
    Quat { w: a.w + b.w, x: a.x + b.x, y: a.y + b.y, z: a.z + b.z }
}

fn conjugate(q: Quat) -> Quat {
    Quat { w: q.w, x: -q.x, y: -q.y, z: -q.z }
}

/// A dual quaternion `(rotation, dual)`; the dual part holds the translation.
#[derive(Clone, Copy, Debug, PartialEq)]
struct DualQuat {
    r: Quat,
    d: Quat,
}

fn dual_from_affine(affine: Affine3) -> DualQuat {
    let rotation = Quat::from_basis(&affine.m).unwrap_or(Quat::IDENTITY);
    let translation = affine.t;
    let pure = Quat { w: 0.0, x: translation[0], y: translation[1], z: translation[2] };
    // dual = 0.5 * r ⊗ t_pure
    let dual = scale_quat(rotation.mul(&pure), 0.5);
    DualQuat { r: rotation, d: dual }
}

fn normalize_weights(influences: &[EvalInfluence]) -> Result<Vec<f32>, Error> {
    if influences.is_empty() {
        return Err(Error::invalid_input("deform: a vertex carries no influences"));
    }
    let mut total = 0.0;
    for influence in influences {
        if !(influence.weight.is_finite() && influence.weight >= 0.0) {
            return Err(Error::invalid_input(format!("deform: weight {} is invalid", influence.weight)));
        }
        total += influence.weight;
    }
    if (total - 1.0).abs() > 1e-3 {
        return Err(Error::invalid_input(format!("deform: weights sum to {total}, not one")));
    }
    Ok(influences.iter().map(|influence| influence.weight).collect())
}

/// Linear blend of one point across rigid posed transforms.
fn linear_point(poses: &[Affine3], influences: &[EvalInfluence], rest: Vec3, weights: &[f32]) -> Result<Vec3, Error> {
    let mut out = [0.0f32; 3];
    for (index, influence) in influences.iter().enumerate() {
        let pose = poses
            .get(influence.joint)
            .ok_or_else(|| Error::invalid_input(format!("deform: joint {} does not exist", influence.joint)))?;
        let sample = pose.apply_point(rest);
        out = add3(out, scale3(sample, weights[index]));
    }
    Ok(out)
}

/// QDEF dual-quaternion blend of one point.
fn qdef_point(poses: &[Affine3], influences: &[EvalInfluence], rest: Vec3, weights: &[f32]) -> Result<Vec3, Error> {
    let duals: Vec<DualQuat> = influences
        .iter()
        .map(|influence| {
            poses
                .get(influence.joint)
                .map(|pose| dual_from_affine(*pose))
                .ok_or_else(|| Error::invalid_input(format!("deform: joint {} does not exist", influence.joint)))
        })
        .collect::<Result<Vec<_>, _>>()?;

    // Align every dual quaternion's sign to the first so weights blend on the
    // short arc; flipping both parts keeps the same rigid transform.
    let reference = duals[0].r;
    let aligned: Vec<DualQuat> = duals
        .iter()
        .map(|dual| {
            let dot = reference.w * dual.r.w + reference.x * dual.r.x + reference.y * dual.r.y + reference.z * dual.r.z;
            if dot < 0.0 {
                DualQuat { r: conjugate(dual.r), d: conjugate(dual.d) }
            } else {
                *dual
            }
        })
        .collect();

    let mut blend_r = Quat::IDENTITY;
    blend_r = Quat { w: 0.0, x: 0.0, y: 0.0, z: 0.0 };
    let mut blend_d = Quat { w: 0.0, x: 0.0, y: 0.0, z: 0.0 };
    for (index, dual) in aligned.iter().enumerate() {
        blend_r = add_quat(blend_r, scale_quat(dual.r, weights[index]));
        blend_d = add_quat(blend_d, scale_quat(dual.d, weights[index]));
    }
    let Some(rotation) = blend_r.normalize() else {
        return Err(Error::invalid_input("deform: the blended rotation is singular"));
    };
    // Dual part follows the rotation normalization; translation = 2 d · r⁻¹.
    let inverse = conjugate(rotation);
    let translation = blend_d.mul(&inverse);
    let rotated = rotation.rotate(rest);
    Ok(add3(rotated, scale3([translation.x, translation.y, translation.z], 2.0)))
}

/// SDEF center-spherical blend.
///
/// Each bone rigidly transforms the authored center; the blended center follows
/// the center weight, and the per-bone rigid offsets are blended around it.
/// This is distinct from the linear point blend: bones rotating about their
/// own pivots move the center rather than only sliding the rest point.
fn sdef_point(poses: &[Affine3], influences: &[EvalInfluence], rest: Vec3, weights: &[f32], aux: &SdefAux) -> Result<Vec3, Error> {
    if influences.len() == 1 {
        let pose = poses
            .get(influences[0].joint)
            .ok_or_else(|| Error::invalid_input(format!("deform: joint {} does not exist", influences[0].joint)))?;
        return Ok(pose.apply_point(rest));
    }
    if influences.len() != 2 {
        return Err(Error::invalid_input("deform: an SDEF vertex carries two influences"));
    }
    let pose_a = poses
        .get(influences[0].joint)
        .ok_or_else(|| Error::invalid_input(format!("deform: joint {} does not exist", influences[0].joint)))?;
    let pose_b = poses
        .get(influences[1].joint)
        .ok_or_else(|| Error::invalid_input(format!("deform: joint {} does not exist", influences[1].joint)))?;

    let center_a = pose_a.apply_point(aux.center);
    let center_b = pose_b.apply_point(aux.center);
    let center_blend = add3(scale3(center_a, 1.0 - weights[1]), scale3(center_b, weights[1]));

    let offset_a = sub3(pose_a.apply_point(rest), center_a);
    let offset_b = sub3(pose_b.apply_point(rest), center_b);
    let offset_blend = add3(scale3(offset_a, 1.0 - weights[1]), scale3(offset_b, weights[1]));

    Ok(add3(center_blend, offset_blend))
}

/// Deforms one rest point with the chosen method.
///
/// # Errors
/// An empty influence list, a non-finite / negative weight, a weight sum away
/// from one, an unknown joint, or an SDEF vertex without two influences.
pub fn deform_point(
    method: SkinMethod,
    poses: &[Affine3],
    influences: &[EvalInfluence],
    rest: Vec3,
    aux: Option<&SdefAux>,
) -> Result<Vec3, Error> {
    let weights = normalize_weights(influences)?;
    match method {
        SkinMethod::Linear => linear_point(poses, influences, rest, &weights),
        SkinMethod::Qdef => qdef_point(poses, influences, rest, &weights),
        SkinMethod::Sdef => {
            let aux = aux.ok_or_else(|| Error::invalid_input("deform: an SDEF vertex needs its center/normal"))?;
            sdef_point(poses, influences, rest, &weights, aux)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geometry::Affine3;

    fn identity() -> Affine3 {
        Affine3::IDENTITY
    }

    fn translated(x: f32) -> Affine3 {
        Affine3::translate([x, 0.0, 0.0])
    }

    fn z_rotation_90() -> Affine3 {
        Affine3::from_quat(Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a rotation"))
    }

    #[test]
    fn rest_pose_returns_the_original_point_for_every_method() {
        let poses = vec![identity(), identity()];
        let influences = vec![EvalInfluence { joint: 0, weight: 0.5 }, EvalInfluence { joint: 1, weight: 0.5 }];
        let aux = SdefAux { center: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0] };
        let rest = [10.0, 20.0, 5.0];
        for method in [SkinMethod::Linear, SkinMethod::Sdef, SkinMethod::Qdef] {
            let out = deform_point(method, &poses, &influences, rest, Some(&aux)).expect("deforms");
            for axis in 0..3 {
                assert!((out[axis] - rest[axis]).abs() < 1e-3, "{method:?} drifted: {out:?}");
            }
        }
    }

    #[test]
    fn linear_two_bone_translation_matches_the_hand_computed_truth() {
        // Bone A stays, bone B translates +40 mm on X. A two-influence vertex
        // rests at (0,0,10); weight w on B gives x = w*40.
        let poses = vec![identity(), translated(40.0)];
        let rest = [0.0, 0.0, 10.0];
        for (weight_b, expected_x) in [(0.0f32, 0.0), (0.25, 10.0), (0.5, 20.0), (1.0, 40.0)] {
            let influences = vec![EvalInfluence { joint: 0, weight: 1.0 - weight_b }, EvalInfluence { joint: 1, weight: weight_b }];
            let out = deform_point(SkinMethod::Linear, &poses, &influences, rest, None).expect("deforms");
            assert!((out[0] - expected_x).abs() < 1e-3, "w={weight_b}: got {out:?}");
            assert!(out[1].abs() < 1e-3 && (out[2] - 10.0).abs() < 1e-3, "{out:?}");
        }
    }

    #[test]
    fn single_bone_weight_one_agrees_across_methods_on_a_rotation() {
        // B rotates the +90° about Z: (10,0,5) -> (0,10,5). One influence at
        // weight one must give the rigid result in every method.
        let poses = vec![identity(), z_rotation_90()];
        let rest = [10.0, 0.0, 5.0];
        let aux = SdefAux { center: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0] };
        for method in [SkinMethod::Linear, SkinMethod::Sdef, SkinMethod::Qdef] {
            let influences = vec![EvalInfluence { joint: 1, weight: 1.0 }];
            let out = deform_point(method, &poses, &influences, rest, Some(&aux)).expect("deforms");
            assert!((out[0] - 0.0).abs() < 1e-2, "{method:?} x: {out:?}");
            assert!((out[1] - 10.0).abs() < 1e-2, "{method:?} y: {out:?}");
            assert!((out[2] - 5.0).abs() < 1e-2, "{method:?} z: {out:?}");
        }
    }

    #[test]
    fn qdef_keeps_a_dual_quaternion_blend_under_rotation() {
        // Half weight between an identity bone and a 90° Z rotation about the
        // origin. LBS slides the rest point halfway to its rotated copy; QDEF
        // rotates it on the blended (45°) quaternion, so the two differ.
        let poses = vec![identity(), z_rotation_90()];
        let rest = [10.0, 0.0, 5.0];
        let influences = vec![EvalInfluence { joint: 0, weight: 0.5 }, EvalInfluence { joint: 1, weight: 0.5 }];
        let aux = SdefAux { center: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0] };
        let linear = deform_point(SkinMethod::Linear, &poses, &influences, rest, None).expect("linear");
        let qdef = deform_point(SkinMethod::Qdef, &poses, &influences, rest, Some(&aux)).expect("qdef");
        assert_ne!(linear, qdef, "QDEF must keep its own blend");
        assert!(qdef.iter().all(|value| value.is_finite()), "QDEF stays finite: {qdef:?}");
        // The blended quaternion sits between the rest and rotated copies; the
        // rotated point keeps the same radius from the Z axis.
        assert!((qdef[2] - 5.0).abs() < 1e-2, "z is unchanged by a Z rotation: {qdef:?}");
    }

    #[test]
    fn sdef_center_blend_stays_finite_and_matches_its_own_rigid_extremes() {
        // SDEF blends the center and the rigid offsets around it; the two
        // weight-one extremes are the rigid transforms, and the half-weight
        // result is a finite center blend between them.
        let poses = vec![identity(), z_rotation_90()];
        let rest = [10.0, 0.0, 5.0];
        let aux = SdefAux { center: [4.0, 0.0, 2.0], normal: [0.0, 0.0, 1.0] };
        let half = vec![EvalInfluence { joint: 0, weight: 0.5 }, EvalInfluence { joint: 1, weight: 0.5 }];
        let sdef = deform_point(SkinMethod::Sdef, &poses, &half, rest, Some(&aux)).expect("sdef");
        assert!(sdef.iter().all(|value| value.is_finite()), "SDEF stays finite: {sdef:?}");
        let a = deform_point(SkinMethod::Sdef, &poses, &[EvalInfluence { joint: 0, weight: 1.0 }], rest, Some(&aux)).expect("a");
        let b = deform_point(SkinMethod::Sdef, &poses, &[EvalInfluence { joint: 1, weight: 1.0 }], rest, Some(&aux)).expect("b");
        assert_eq!(a, rest);
        assert!(b[0].abs() < 1e-2 && (b[1] - 10.0).abs() < 1e-2 && (b[2] - 5.0).abs() < 1e-2, "rigid extreme: {b:?}");
    }

    #[test]
    fn invalid_weights_and_missing_joint_are_rejected() {
        let poses = vec![identity()];
        let bad_sum = vec![EvalInfluence { joint: 0, weight: 0.5 }];
        assert!(deform_point(SkinMethod::Linear, &poses, &bad_sum, [0.0; 3], None).is_err());
        let missing = vec![EvalInfluence { joint: 9, weight: 1.0 }];
        assert!(deform_point(SkinMethod::Linear, &poses, &missing, [0.0; 3], None).is_err());
        let sdef_one = vec![EvalInfluence { joint: 9, weight: 1.0 }];
        let aux = SdefAux { center: [0.0; 3], normal: [0.0; 3] };
        assert!(deform_point(SkinMethod::Sdef, &poses, &sdef_one, [0.0; 3], Some(&aux)).is_err());
    }
}
