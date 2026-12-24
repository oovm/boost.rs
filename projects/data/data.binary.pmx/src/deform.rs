//! Typed skinning contract: which PMX deform kind this stage can evaluate, and
//! which kinds are retained verbatim without being degraded to linear skinning.
//!
//! The PMX weight record carries five deform kinds: BDEF1/BDEF2/BDEF4 are
//! ordinary linear blend; SDEF (spherical) and QDEF (dual quaternion) have
//! their own deformation. This stage never substitutes a linear blend for an
//! SDEF or QDEF vertex: those records are kept with their raw center/normal or
//! four weights and reported as unevaluated, so a consumer cannot read a
//! degraded result and mistake it for a complete skin.
//!
//! The actual rigid-matrix LBS evaluator, bind matrices and two-bone IK live in
//! the neutral `media.skeletal-animation` crate; this module only classifies
//! the PMX record and provides a translation-space blend the synthetic fixtures
//! use to verify the blend weights by hand.

use crate::spec::DeformType;

/// Whether the deform can be evaluated by this stage's linear skinning path.
///
/// Only BDEF1/BDEF2/BDEF4 are linear. SDEF and QDEF are explicitly excluded:
/// returning `false` here is a contract, not a TODO shortcut.
#[must_use]
pub fn skin_evaluable(kind: DeformType) -> bool {
    matches!(kind, DeformType::Bdef1 | DeformType::Bdef2 | DeformType::Bdef4)
}

/// Human-readable reason a deform is retained but not evaluated in this stage.
///
/// Returns `None` for an evaluable kind; otherwise the reason states plainly
/// that a linear blend was *not* substituted.
#[must_use]
pub fn skin_unevaluated_reason(kind: DeformType) -> Option<&'static str> {
    match kind {
        DeformType::Bdef1 | DeformType::Bdef2 | DeformType::Bdef4 => None,
        DeformType::Sdef => Some("SDEF spherical deformation retained as source data; no linear blend is substituted"),
        DeformType::Qdef => Some("QDEF dual-quaternion deformation retained as source data; no linear blend is substituted"),
    }
}

/// One blended position in translation space for a two-bone linear blend.
///
/// `rest` is the bind pose point. `after_a` and `after_b` are the point after
/// bone A and bone B move, expressed as the translation added to the rest
/// point in the same space. `weight_b` is bone B's share; bone A takes the
/// complement. This is the BDEF2 rule in translation space, used by the
/// synthetic fixture to compare rest, half-way and end positions by hand.
///
/// # Panics
/// `weight_b` outside `[0, 1]` is a caller error; the evaluator does not
/// silently renormalize an invalid record.
#[must_use]
pub fn blend_point(rest: [f32; 3], after_a: [f32; 3], after_b: [f32; 3], weight_b: f32) -> [f32; 3] {
    assert!((0.0..=1.0).contains(&weight_b), "bone B weight must be in [0, 1]");
    let weight_a = 1.0 - weight_b;
    [0, 1, 2].map(|axis| rest[axis] + weight_a * after_a[axis] + weight_b * after_b[axis])
}

/// Number of blend weights the deform kind declares, before any renormalization.
///
/// BDEF1 carries none; BDEF2 and BDEF4 carry one and four; SDEF carries one
/// center weight; QDEF carries four.
#[must_use]
pub fn declared_weight_count(kind: DeformType) -> usize {
    match kind {
        DeformType::Bdef1 => 0,
        DeformType::Bdef2 | DeformType::Sdef => 1,
        DeformType::Bdef4 | DeformType::Qdef => 4,
    }
}

/// Four-bone linear blend in translation space (BDEF4).
///
/// `rest` is the bind pose point. `after` carries the point after each of the
/// four bones moves, expressed as the translation added to the rest point in
/// the same space. `weights` are the four bone shares aligned to `after`; the
/// helper sums `rest + sum(weight_i * after_i)`. SDEF and QDEF are excluded:
/// they keep their own spherical / dual-quaternion deformation and are never
/// routed through this linear path.
///
/// # Panics
/// A non-finite rest point or any weight is a caller error; the evaluator does
/// not silently renormalize an invalid record.
#[must_use]
pub fn blend_point_four(rest: [f32; 3], after: [[f32; 3]; 4], weights: [f32; 4]) -> [f32; 3] {
    assert!(rest.iter().all(|value| value.is_finite()), "rest point must be finite");
    assert!(weights.iter().all(|weight| weight.is_finite()), "blend weights must be finite");
    [0, 1, 2].map(|axis| {
        let mut out = rest[axis];
        for i in 0..4 {
            out += weights[i] * after[i][axis];
        }
        out
    })
}
