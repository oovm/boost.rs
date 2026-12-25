//! Linear HDR display chain (53-G3): exposure, smooth highlight compression
//! and the sRGB transfer. Shading stays linear until [`display_encode`]; the
//! pre-map readback exposes the original floating values for acceptance.

/// Multiplies linear RGB by a non-negative exposure factor.
#[must_use]
pub fn expose(color: [f32; 3], exposure: f32) -> [f32; 3] {
    let gain = exposure.max(0.0);
    [color[0] * gain, color[1] * gain, color[2] * gain]
}

/// ACES-fitted filmic curve (Narkowicz). Smooth, monotonic and compressive:
/// 0 maps to 0 and highlights approach 1 without a hard clip.
#[must_use]
pub fn tone_map(x: f32) -> f32 {
    let x = x.max(0.0);
    let numerator = x * (2.51 * x + 0.03);
    let denominator = x * (2.43 * x + 0.59) + 0.14;
    (numerator / denominator).clamp(0.0, 1.0)
}

/// Applies [`tone_map`] per channel.
#[must_use]
pub fn tone_map_rgb(color: [f32; 3]) -> [f32; 3] {
    [tone_map(color[0]), tone_map(color[1]), tone_map(color[2])]
}

/// Linear value to sRGB byte.
#[must_use]
pub fn linear_to_srgb_byte(value: f32) -> u8 {
    let value = value.clamp(0.0, 1.0);
    let encoded = if value <= 0.003_130_8 {
        value * 12.92
    }
    else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    };
    (encoded * 255.0).round().clamp(0.0, 255.0) as u8
}

/// Full display transform: expose, compress highlights, encode to 8-bit sRGB.
#[must_use]
pub fn display_encode(color: [f32; 3], exposure: f32) -> [u8; 3] {
    let linear = expose(color, exposure);
    let mapped = tone_map_rgb(linear);
    [
        linear_to_srgb_byte(mapped[0]),
        linear_to_srgb_byte(mapped[1]),
        linear_to_srgb_byte(mapped[2]),
    ]
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hdr_values_read_back_before_mapping_and_stay_separable_after() {
        let mut previous = -1.0f32;
        let mut bytes = Vec::new();
        for value in [0.5f32, 1.0, 2.0, 4.0] {
            let linear = [value; 3];
            let exposed = expose(linear, 1.0);
            assert!((exposed[0] - value).abs() <= 1e-5, "pre-map readback must keep {value}, got {}", exposed[0]);
            let mapped = tone_map(value);
            assert!(mapped > previous, "tone map must be strictly monotonic: {mapped} after {previous}");
            previous = mapped;
            let byte = display_encode(linear, 1.0);
            println!("HDR input={value} pre={} mapped={mapped:.5} byte={byte:?}", exposed[0]);
            bytes.push(byte[0]);
        }
        assert!(bytes[2] > bytes[1], "2 and 4 must stay distinguishable after mapping: {bytes:?}");
        assert!(bytes[0] < bytes[1] && bytes[1] < bytes[2] && bytes[2] < bytes[3], "monotone bytes: {bytes:?}");
    }

    #[test]
    fn exposure_scales_before_the_curve_and_zero_fits_black() {
        assert_eq!(tone_map(0.0), 0.0);
        let low = display_encode([1.0; 3], 0.25);
        let high = display_encode([1.0; 3], 2.0);
        assert!(high[0] > low[0]);
        assert!(tone_map(4.0) > tone_map(2.0));
        assert!(tone_map(64.0) <= 1.0);
    }
}