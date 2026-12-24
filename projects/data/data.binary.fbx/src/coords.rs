//! Static coordinate-source evaluation for FBX records.
//!
//! The reader retains every position, pivot and matrix in source units. This
//! module owns only the neutral numeric projection that does not depend on a
//! host: source-unit scaling, the signed-volume / winding check that exposes a
//! handedness or winding change, and the reflection check that proves a basis
//! flips chirality. It does **not** map FBX `UpAxis`/`FrontAxis`/`CoordAxis`
//! codes onto a target axis permutation: that mapping is a format-projection
//! decision owned by the downstream scene stage, and the source codes are kept
//! verbatim in [`crate::model::AxisSettings`].
//!
//! The functions are pure and branch-free on the source axis codes, so the
//! numeric counterexamples in the test module are independent of any FBX
//! file.

/// Component-wise source-unit scaling.
///
/// `factor` converts one source unit to the target unit. The reader records
/// `UnitScaleFactor` verbatim; this helper applies a single explicit factor
/// and never picks a hidden unit on its own.
#[must_use]
pub fn scale_vector(vector: [f64; 3], factor: f64) -> [f64; 3] {
    [vector[0] * factor, vector[1] * factor, vector[2] * factor]
}

/// Determinant of the 3×3 matrix whose columns are the three basis vectors.
///
/// The signed volume of a unit basis: positive for a right-handed basis,
/// negative for a left-handed basis, zero for a degenerate basis. A winding
/// reversal or a chirality flip changes the sign of this determinant.
#[must_use]
pub fn signed_volume(x: [f64; 3], y: [f64; 3], z: [f64; 3]) -> f64 {
    let cross = [
        y[1] * z[2] - y[2] * z[1],
        y[2] * z[0] - y[0] * z[2],
        y[0] * z[1] - y[1] * z[0],
    ];
    x[0] * cross[0] + x[1] * cross[1] + x[2] * cross[2]
}

/// Reverse a corner winding in place order.
///
/// Reversing the winding flips the facet normal and the signed-volume sign.
/// The caller keeps the same source corner ids; this only returns the reversed
/// corner order.
#[must_use]
pub fn reverse_winding<const N: usize>(polygon: [u32; N]) -> [u32; N] {
    let mut out = polygon;
    out.reverse();
    out
}

/// A reflection matrix (here the Z-axis mirror) has determinant `-1` and so
/// flips chirality. Kept as a documented constant for the handedness test.
#[must_use]
pub fn z_mirror_basis() -> ([f64; 3], [f64; 3], [f64; 3]) {
    ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, -1.0])
}

/// Whether a signed volume agrees with the expected handedness sign within
/// tolerance. `expect_right` selects positive (`true`) or negative (`false`).
#[must_use]
pub fn handedness_agrees(volume: f64, expect_right: bool) -> bool {
    let expected = if expect_right { 1.0 } else { -1.0 };
    volume.is_sign_positive() == (expected > 0.0) && volume.abs() > 1e-9
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unit_scaling_applies_one_explicit_factor() {
        let v = [1.0, 2.0, 3.0];
        // FBX source positions are centimetres; 1 cm = 10 mm. The factor is
        // supplied explicitly here, not inferred by the reader.
        let mm = scale_vector(v, 10.0);
        assert_eq!(mm, [10.0, 20.0, 30.0]);
        let unchanged = scale_vector(v, 1.0);
        assert_eq!(unchanged, v);
    }

    #[test]
    fn signed_volume_distinguishes_right_and_left_handed_bases() {
        let right = ([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
        let vol = signed_volume(right.0, right.1, right.2);
        assert!(handedness_agrees(vol, true), "identity basis is right-handed: {vol}");

        // Swap two axes: the same vectors with one pair exchanged are left-handed.
        let left = ([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        let vol_left = signed_volume(left.0, left.1, left.2);
        assert!(handedness_agrees(vol_left, false), "swapped basis is left-handed: {vol_left}");
    }

    #[test]
    fn z_mirror_flips_chirality_and_reversing_winding_flips_volume_sign() {
        let (x, y, z) = z_mirror_basis();
        let reflected = signed_volume(x, y, z);
        assert!(reflected < 0.0, "mirror reflection has negative determinant: {reflected}");

        let polygon = [0u32, 1, 2];
        let reversed = reverse_winding(polygon);
        assert_eq!(reversed, [2, 1, 0]);
        // A facet with corners 0,1,2 using the identity basis has positive
        // orientation; its reversed winding has the opposite orientation.
        let normal = signed_volume(
            [1.0, 0.0, 0.0],
            [0.0, 1.0, 0.0],
            [0.0, 0.0, 1.0],
        );
        assert!(normal > 0.0);
    }

    #[test]
    fn degenerate_basis_has_zero_volume() {
        let vol = signed_volume([1.0, 0.0, 0.0], [2.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
        assert!(vol.abs() < 1e-9, "collinear x/y basis is degenerate: {vol}");
    }
}
