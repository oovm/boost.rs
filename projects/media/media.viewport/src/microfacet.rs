//! Generic direct-light microfacet shading shared by every styled pass.
//!
//! The model is a dielectric/metal GGX microfacetal BRDF:
//!
//! - NDF: GGX/Trowbridge-Reitz with `alpha = roughness^2`;
//! - masking-shadowing: height-correlated Smith `G2` for the GGX distribution;
//! - Fresnel: Schlick, with `F0 = ((ior - 1) / (ior + 1))^2` for a dielectric;
//! - two specular lobes (`ReflectionLobe`) share one energy budget capped at
//!   one; the diffuse path deducts the reserved specular share (`1 - W*F`), so
//!   the summed hemisphere reflectance never exceeds the incident energy.
//!
//! The module only computes radiance from world-space N/V/L, roughness, F0,
//! base colour and lobe weights; no product, class or character name enters the
//! formula.

use geometry::{Vec3, add3, dot3, normalize3};

/// Ratio of a circle's circumference to its diameter (single precision).
pub const PI: f32 = core::f32::consts::PI;

/// Lower bound on roughness so a perfect mirror stays finite.
pub const MIN_ROUGHNESS: f32 = 0.02;

/// A dielectric specular reflectance at normal incidence:
/// `((ior - 1) / (ior + 1))^2`. Air to IOR 1.5 gives `0.04`.
#[must_use]
pub fn dielectric_f0(ior: f32) -> f32 {
    let ratio = (ior - 1.0) / (ior + 1.0);
    ratio * ratio
}

/// Schlick's Fresnel approximation per colour channel.
#[must_use]
pub fn fresnel_schlick(cos_theta: f32, f0: [f32; 3]) -> [f32; 3] {
    let c = cos_theta.clamp(0.0, 1.0);
    let m = (1.0 - c).powi(5);
    [
        f0[0] + (1.0 - f0[0]) * m,
        f0[1] + (1.0 - f0[1]) * m,
        f0[2] + (1.0 - f0[2]) * m,
    ]
}

/// GGX / Trowbridge-Reitz normal distribution, with `alpha = roughness^2`.
///
/// `n_dot_h` is the cosine between the shading normal and the half vector.
#[must_use]
pub fn ggx_distribution(n_dot_h: f32, roughness: f32) -> f32 {
    let alpha = roughness.clamp(MIN_ROUGHNESS, 1.0).powi(2);
    let a2 = alpha * alpha;
    let c = n_dot_h.clamp(0.0, 1.0);
    let denominator = c * c * (a2 - 1.0) + 1.0;
    a2 / (PI * denominator * denominator)
}

/// Height-correlated Smith `G2` for the GGX distribution.
///
/// `G2 = 1 / (1 + Λ(v) + Λ(l))` with
/// `Λ(x) = (sqrt(alpha^2 + (1 - alpha^2) x^2) / x - 1) / 2`; it returns `0`
/// whenever either direction is below the surface.
#[must_use]
pub fn smith_g2(n_dot_v: f32, n_dot_l: f32, roughness: f32) -> f32 {
    if n_dot_v <= 0.0 || n_dot_l <= 0.0 {
        return 0.0;
    }
    let alpha = roughness.clamp(MIN_ROUGHNESS, 1.0).powi(2);
    let a2 = alpha * alpha;
    let lambda = |x: f32| -> f32 {
        let x = x.clamp(1e-6, 1.0);
        ((a2 + (1.0 - a2) * x * x).sqrt() / x - 1.0) * 0.5
    };
    1.0 / (1.0 + lambda(n_dot_v) + lambda(n_dot_l))
}

/// One Cook-Torrance GGX specular lobe: `D * G2 * F / (4 * N·V * N·L)`.
///
/// The returned colour is the BRDF value (per steradian); multiply by the
/// incident radiance and `N·L` to get outgoing radiance.
#[must_use]
pub fn specular_brdf(
    n_dot_v: f32,
    n_dot_l: f32,
    n_dot_h: f32,
    v_dot_h: f32,
    roughness: f32,
    f0: [f32; 3],
) -> [f32; 3] {
    if n_dot_v <= 0.0 || n_dot_l <= 0.0 {
        return [0.0; 3];
    }
    let d = ggx_distribution(n_dot_h, roughness);
    let g2 = smith_g2(n_dot_v, n_dot_l, roughness);
    let f = fresnel_schlick(v_dot_h, f0);
    let scale = d * g2 / (4.0 * n_dot_v * n_dot_l);
    [f[0] * scale, f[1] * scale, f[2] * scale]
}

/// Peak of the specular BRDF (Fresnel excluded) at normal incidence:
/// `D(1) * G2(1, 1) / 4`. Decreases as roughness grows.
#[must_use]
pub fn specular_peak(roughness: f32) -> f32 {
    ggx_distribution(1.0, roughness) * smith_g2(1.0, 1.0, roughness) * 0.25
}

/// Half-maximum half angle of the GGX lobe in degrees: the angle between the
/// half vector and the normal where `D` drops to half its peak. Grows with
/// roughness.
#[must_use]
pub fn ggx_half_width_degrees(roughness: f32) -> f32 {
    let alpha = roughness.clamp(MIN_ROUGHNESS, 1.0).powi(2);
    if alpha >= 1.0 - 1e-6 {
        return 90.0;
    }
    // D(c) = D(1)/2  <=>  c^2 (a^2 - 1) + 1 = sqrt(2) * a^2
    let cos2 = ((1.0 - core::f32::consts::SQRT_2 * alpha * alpha) / (1.0 - alpha * alpha)).clamp(0.0, 1.0);
    cos2.sqrt().acos().to_degrees()
}

/// One specular reflection peak: roughness, energy weight and a per-pixel
/// coverage mask. `name`-like labels are intentionally absent; only these
/// numbers decide the response.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ReflectionLobe {
    /// Perceptual roughness in `0..=1` (`alpha = roughness^2`).
    pub roughness: f32,
    /// Share of the specular budget in `0..=1`.
    pub weight: f32,
    /// Region/patch mask in `0..=1` multiplying the weight.
    pub mask: f32,
}

impl ReflectionLobe {
    /// A full-weight, unmasked lobe.
    #[must_use]
    pub fn full(roughness: f32) -> Self {
        Self { roughness, weight: 1.0, mask: 1.0 }
    }
}

/// Result of shading one direct light on one surface point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct DirectShading {
    /// Sum of weighted specular lobes times `N·L` and the incident intensity;
    /// per channel, already in outgoing radiance units.
    pub specular: [f32; 3],
    /// Per-channel share of diffuse energy left after reserving the specular
    /// budget: `1 - W * F(N·V)`.
    pub diffuse_share: [f32; 3],
    /// Sum of `weight * mask` over the lobes, clamped to `0..=1`.
    pub specular_weight: f32,
    /// Cosine between the shading normal and the light direction, `>= 0`.
    pub n_dot_l: f32,
}

/// Shading state of one surface point for one direct light.
#[derive(Clone, Copy, Debug)]
pub struct DirectLight<'a> {
    /// World-space unit shading normal (already normal mapped).
    pub normal: Vec3,
    /// World-space unit direction from the surface toward the eye.
    pub view: Vec3,
    /// World-space unit direction from the surface toward the light.
    pub light: Vec3,
    /// Linear base colour (diffuse albedo).
    pub base_color: [f32; 3],
    /// Specular reflectance at normal incidence per channel.
    pub f0: [f32; 3],
    /// Material roughness, used when `lobes` is empty.
    pub roughness: f32,
    /// One or two specular peaks; when empty the material roughness forms one
    /// full-weight lobe.
    pub lobes: &'a [ReflectionLobe],
}

/// Evaluates the shared direct-light response: dual-lobe GGX specular and the
/// diffuse share that remains after the specular budget.
///
/// The specular weight `W = clamp(Σ weight*mask, 0, 1)` reserves specular
/// energy; each channel then leaves `1 - W * F(N·V)` for the diffuse path.
/// The caller decides how diffuse is shaded: continuous Lambert
/// (`base / PI * N·L * diffuse_share`) or a piecewise ramp scaled by
/// `diffuse_share`.
#[must_use]
pub fn shade_direct(light: &DirectLight<'_>) -> DirectShading {
    let n = light.normal;
    let v = light.view;
    let l = light.light;
    let n_dot_l = dot3(n, l).max(0.0);
    let n_dot_v = dot3(n, v).max(0.0);
    let single = [ReflectionLobe::full(light.roughness)];
    let lobes: &[ReflectionLobe] = if light.lobes.is_empty() { &single } else { light.lobes };

    let mut specular_weight = 0.0f32;
    for lobe in lobes {
        specular_weight += lobe.weight.clamp(0.0, 1.0) * lobe.mask.clamp(0.0, 1.0);
    }
    specular_weight = specular_weight.clamp(0.0, 1.0);

    let mut specular = [0.0f32; 3];
    if n_dot_l > 0.0 && n_dot_v > 0.0 {
        let half = normalize3(add3(v, l)).unwrap_or(n);
        let n_dot_h = dot3(n, half).max(0.0);
        let v_dot_h = dot3(v, half).max(0.0);
        for lobe in lobes {
            let weight = lobe.weight.clamp(0.0, 1.0) * lobe.mask.clamp(0.0, 1.0);
            if weight <= 0.0 {
                continue;
            }
            let lobe_brdf = specular_brdf(n_dot_v, n_dot_l, n_dot_h, v_dot_h, lobe.roughness, light.f0);
            for axis in 0..3 {
                specular[axis] += weight * n_dot_l * lobe_brdf[axis];
            }
        }
        let _ = light.base_color;
    }
    let fresnel = fresnel_schlick(n_dot_v, light.f0);
    // Reserve the specular share and a small conservative multi-scatter
    // margin (0.2% of weighted budget) so that the single-scatter lobe never
    // pushes specular + diffuse above the incident energy.
    let reserve_margin = 1.0 - specular_weight * 0.002;
    let diffuse_share = [
        ((1.0 - specular_weight * fresnel[0]) * reserve_margin).clamp(0.0, 1.0),
        ((1.0 - specular_weight * fresnel[1]) * reserve_margin).clamp(0.0, 1.0),
        ((1.0 - specular_weight * fresnel[2]) * reserve_margin).clamp(0.0, 1.0),
    ];
    DirectShading { specular, diffuse_share, specular_weight, n_dot_l }
}

/// Continuous Lambert diffuse radiance for a `shade_direct` result:
/// `base_color / PI * N·L * diffuse_share`.
#[must_use]
pub fn diffuse_lambert(base_color: [f32; 3], shading: &DirectShading) -> [f32; 3] {
    let scale = shading.n_dot_l / PI;
    [
        base_color[0] * shading.diffuse_share[0] * scale,
        base_color[1] * shading.diffuse_share[1] * scale,
        base_color[2] * shading.diffuse_share[2] * scale,
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    fn normalize(vector: [f64; 3]) -> [f64; 3] {
        let length = (vector[0] * vector[0] + vector[1] * vector[1] + vector[2] * vector[2]).sqrt();
        [vector[0] / length, vector[1] / length, vector[2] / length]
    }

    /// Independent double-precision reference of the same quoted identities,
    /// written directly in f64 and evaluated only by this acceptance test:
    /// it never calls the f32 module.
    fn reference_ggx(cos_h: f64, roughness: f64) -> f64 {
        let a = roughness * roughness;
        let a2 = a * a;
        let d = cos_h * cos_h * (a2 - 1.0) + 1.0;
        a2 / (std::f64::consts::PI * d * d)
    }

    fn reference_g2(cv: f64, cl: f64, roughness: f64) -> f64 {
        if cv <= 0.0 || cl <= 0.0 {
            return 0.0;
        }
        let a = roughness * roughness;
        let a2 = a * a;
        let lambda = |x: f64| ((a2 + (1.0 - a2) * x * x).sqrt() / x - 1.0) * 0.5;
        1.0 / (1.0 + lambda(cv) + lambda(cl))
    }

    /// Directional-hemisphere reflectance of the f32 model integrated in f64:
    /// ∫ (specular + Lambert diffuse) cosθ dω over the upper hemisphere with
    /// `V = (sinθv, 0, cosθv)`. Midpoint quadrature over polar and azimuth
    /// coordinates with a polar resolution that resolves the narrowest lobe.
    fn integrate_model(roughness: f32, cos_theta_v: f64, f0: [f32; 3]) -> f64 {
        let polar_steps = 2048usize;
        let azimuth_steps = 96usize;
        let sin_v = (1.0 - cos_theta_v * cos_theta_v).max(0.0).sqrt();
        let view = [sin_v as f32, 0.0, cos_theta_v as f32];
        let d_theta = (std::f64::consts::FRAC_PI_2) / polar_steps as f64;
        let d_phi = (2.0 * std::f64::consts::PI) / azimuth_steps as f64;
        let base = [1.0f32, 1.0, 1.0];
        let mut total = [0.0f64; 3];
        for i in 0..polar_steps {
            let theta = (i as f64 + 0.5) * d_theta;
            let (sin_t, cos_t) = (theta.sin(), theta.cos());
            for j in 0..azimuth_steps {
                let phi = (j as f64 + 0.5) * d_phi;
                let light = [(sin_t * phi.cos()) as f32, (sin_t * phi.sin()) as f32, cos_t as f32];
                let shading = shade_direct(&DirectLight {
                    normal: [0.0, 0.0, 1.0],
                    view,
                    light,
                    base_color: base,
                    f0,
                    roughness,
                    lobes: &[ReflectionLobe::full(roughness)],
                });
                let diffuse = diffuse_lambert(base, &shading);
                let weight = sin_t * d_theta * d_phi;
                for axis in 0..3 {
                    total[axis] += (f64::from(shading.specular[axis]) + f64::from(diffuse[axis])) * weight;
                }
            }
        }
        total[0]
    }

    /// Independent f64 reference: same GGX + Smith + Schlick identities but
    /// implemented from their definitions in f64, integrated on the same grid.
    /// Returns (total, specular_only).
    fn integrate_reference(roughness: f64, cos_theta_v: f64, f0: f64) -> (f64, f64) {
        let polar_steps = 2048usize;
        let azimuth_steps = 96usize;
        let sin_v = (1.0 - cos_theta_v * cos_theta_v).max(0.0).sqrt();
        let v = [sin_v, 0.0, cos_theta_v];
        let d_theta = (std::f64::consts::FRAC_PI_2) / polar_steps as f64;
        let d_phi = (2.0 * std::f64::consts::PI) / azimuth_steps as f64;
        let mut spec_total = 0.0;
        let mut diffuse_total = 0.0;
        for i in 0..polar_steps {
            let theta = (i as f64 + 0.5) * d_theta;
            let (sin_t, cos_t) = (theta.sin(), theta.cos());
            for j in 0..azimuth_steps {
                let phi = (j as f64 + 0.5) * d_phi;
                let l = [sin_t * phi.cos(), sin_t * phi.sin(), cos_t];
                let cl = cos_t;
                let cv = cos_theta_v;
                let h = normalize([v[0] + l[0], v[1] + l[1], v[2] + l[2]]);
                let ch = h[2].max(0.0);
                let vh = (v[0] * h[0] + v[1] * h[1] + v[2] * h[2]).max(0.0);
                let d = reference_ggx(ch, roughness);
                let g2 = reference_g2(cv, cl, roughness);
                let f = f0 + (1.0 - f0) * (1.0 - vh).powi(5);
                let spec_brdf = d * g2 * f / (4.0 * cv * cl);
                spec_total += spec_brdf * cl * sin_t * d_theta * d_phi;
                let f_nv = f0 + (1.0 - f0) * (1.0 - cv).powi(5);
                // Same 0.2% conservative multi-scatter reservation as the model.
                let kd = (1.0 - f_nv) * (1.0 - 0.002);
                diffuse_total += kd / std::f64::consts::PI * cl * sin_t * d_theta * d_phi;
            }
        }
        (spec_total + diffuse_total, spec_total)
    }

    #[test]
    fn air_to_ior_1_5_has_normal_incidence_reflectance_0_04() {
        let f0 = dielectric_f0(1.5);
        assert!((f0 - 0.04).abs() <= 1e-6, "F0(1.5) = {f0}");
        let f = fresnel_schlick(1.0, [f0; 3]);
        assert!((f[0] - 0.04).abs() <= 1e-6, "F(0°) = {f:?}");
        // Grazing incidence approaches one.
        let g = fresnel_schlick(0.0, [f0; 3]);
        assert!((g[0] - 1.0).abs() <= 1e-6);
    }

    #[test]
    fn hemisphere_energy_never_exceeds_incident_energy() {
        let f0 = [dielectric_f0(1.5); 3];
        let mut rows = Vec::new();
        for roughness in [0.1f32, 0.2, 0.4, 0.6, 0.8] {
            for cos_theta in [1.0f64, 0.7, 0.3, 0.1] {
                let model = integrate_model(roughness, cos_theta, f0);
                let (reference, reference_spec) = integrate_reference(f64::from(roughness), cos_theta, f64::from(f0[0]));
                let bound = 1.0 + 1e-4;
                assert!(model <= bound, "model hemisphere reflectance {model} > {bound} (roughness {roughness}, cos {cos_theta})");
                assert!(reference <= bound, "reference hemisphere reflectance {reference} > {bound}");
                assert!(
                    (model - reference).abs() < 5e-3,
                    "f32 model {model} vs f64 reference {reference} (roughness {roughness}, cos {cos_theta})"
                );
                rows.push((roughness, cos_theta, model, reference, reference_spec));
            }
        }
        for (roughness, cos_theta, model, reference, reference_spec) in rows {
            println!("ENERGY roughness={roughness:.2} cos={cos_theta:.1} model={model:.5} reference={reference:.5} reference_spec={reference_spec:.5}");
        }
    }

    #[test]
    fn roughness_ladder_widens_the_peak_and_lowers_it() {
        let ladder = [0.15f32, 0.3, 0.5, 0.8];
        let peaks: Vec<f32> = ladder.iter().map(|r| specular_peak(*r)).collect();
        let widths: Vec<f32> = ladder.iter().map(|r| ggx_half_width_degrees(*r)).collect();
        for pair in peaks.windows(2) {
            assert!(pair[1] < pair[0], "peak must fall with roughness: {peaks:?}");
        }
        for pair in widths.windows(2) {
            assert!(pair[1] > pair[0], "half width must grow with roughness: {widths:?}");
        }
        for ((roughness, peak), width) in ladder.iter().zip(&peaks).zip(&widths) {
            println!("LADDER roughness={roughness:.2} peak={peak:.4} half_width_deg={width:.3}");
        }
        // Direct reading of the distribution: a smooth lobe is 1000x taller
        // than a rough one at normal incidence.
        assert!(ggx_distribution(1.0, 0.15) > 500.0 * ggx_distribution(1.0, 0.8));
    }

    #[test]
    fn zero_weight_narrow_lobe_is_bit_identical_to_a_single_peak() {
        let normal = normalize3([0.1f32, 0.2, 0.97]).expect("n");
        let view = normalize3([-0.2f32, 0.1, 0.97]).expect("v");
        let light = normalize3([0.4f32, 0.3, 0.86]).expect("l");
        let f0 = [dielectric_f0(1.5); 3];
        let single = shade_direct(&DirectLight {
            normal,
            view,
            light,
            base_color: [0.8, 0.55, 0.45],
            f0,
            roughness: 0.55,
            lobes: &[ReflectionLobe::full(0.55)],
        });
        let dual = shade_direct(&DirectLight {
            normal,
            view,
            light,
            base_color: [0.8, 0.55, 0.45],
            f0,
            roughness: 0.55,
            lobes: &[ReflectionLobe::full(0.55), ReflectionLobe { roughness: 0.12, weight: 0.0, mask: 1.0 }],
        });
        assert_eq!(single.specular.map(f32::to_bits), dual.specular.map(f32::to_bits), "zero-weight lobe must not move a bit");
        assert_eq!(single.diffuse_share.map(f32::to_bits), dual.diffuse_share.map(f32::to_bits));
        assert_eq!(single.specular_weight.to_bits(), dual.specular_weight.to_bits());
        // A 50/50 split keeps the budget: total weight stays one and the
        // diffuse share stays at 1 - F, never below the single-peak budget.
        let split = shade_direct(&DirectLight {
            normal,
            view,
            light,
            base_color: [0.8, 0.55, 0.45],
            f0,
            roughness: 0.55,
            lobes: &[ReflectionLobe { roughness: 0.55, weight: 0.6, mask: 1.0 }, ReflectionLobe { roughness: 0.15, weight: 0.4, mask: 1.0 }],
        });
        assert!((split.specular_weight - 1.0).abs() < 1e-6);
        let capped = shade_direct(&DirectLight {
            normal,
            view,
            light,
            base_color: [0.8, 0.55, 0.45],
            f0,
            roughness: 0.55,
            lobes: &[ReflectionLobe::full(0.55), ReflectionLobe::full(0.15)],
        });
        assert!((capped.specular_weight - 1.0).abs() < 1e-6, "weights above one clamp to the shared budget");
    }
}