use media_image::Frame;
pub use media_types::Error as CompositeError;
use std::sync::OnceLock;

/// 合成所在的颜色空间。
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum CompositeSpace {
    /// 存储值直接参与算术（历史行为，逐字节不变）。
    #[default]
    Stored,
    /// sRGB 解码到线性光、混合、再编码回去。半透明叠色、加色过曝与
    /// 渐变在物理上正确——存储空间混合会让中灰塌陷、加色提前饱和。
    LinearSrgb,
}

/// Blend function applied where the source and backdrop cover the same pixel.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum BlendMode {
    /// Source color.
    #[default]
    Normal,
    /// Product of the source and backdrop colors.
    Multiply,
    /// Complement of the product of the complementary colors.
    Screen,
    /// Clamped sum of the colors.
    Add,
}

/// Frame-aligned coverage, read from the matte's alpha channel only.
#[derive(Clone, Copy)]
pub enum AlphaMatte<'a> {
    /// Fully opaque matte pixels retain the source.
    Direct(&'a Frame),
    /// Fully transparent matte pixels retain the source.
    Inverted(&'a Frame),
}

/// Composites straight RGBA8 frames in their stored color space using source-over.
/// The optional matte and opacity scale source coverage, and the destination clip
/// limits writes. Blending affects only coverage shared by both inputs.
///
/// # Errors
/// Rejects different frame dimensions, invalid pixel storage or non-finite opacity
/// before writing any pixels. Finite opacity is clamped to the unit interval.
pub fn composite_over(dst: &mut Frame, src: &Frame, opacity: f32, mode: BlendMode, matte: Option<AlphaMatte<'_>>) -> Result<(), CompositeError> {
    composite_over_in(dst, src, opacity, mode, matte, CompositeSpace::Stored)
}

/// sRGB 解码表：每字节一次查表，避免逐像素 powf。
fn decode_table() -> &'static [f32; 256] {
    static TABLE: OnceLock<[f32; 256]> = OnceLock::new();
    TABLE.get_or_init(|| std::array::from_fn(|i| geometry::srgb_to_linear(i as f64 / 255.0) as f32))
}

/// 合成空间显式版：`Stored` 与 [`composite_over`] 逐字节一致，
/// `LinearSrgb` 在线性光下做 source-over 与混合再编码回存储值。
///
/// # Errors
/// 同 [`composite_over`]。
pub fn composite_over_in(dst: &mut Frame, src: &Frame, opacity: f32, mode: BlendMode, matte: Option<AlphaMatte<'_>>, space: CompositeSpace) -> Result<(), CompositeError> {
    let validate = |frame: &Frame| {
        (frame.width, frame.height) == (src.width, src.height)
            && (frame.width as usize).checked_mul(frame.height as usize).and_then(|n| n.checked_mul(4)) == Some(frame.pixels.len())
    };
    let (mask, inverted) = match matte {
        Some(AlphaMatte::Direct(frame)) => (Some(frame), false),
        Some(AlphaMatte::Inverted(frame)) => (Some(frame), true),
        None => (None, false),
    };
    if !opacity.is_finite() || !validate(dst) || !validate(src) || mask.is_some_and(|frame| !validate(frame)) {
        return Err(CompositeError::invalid_input("composite requires matching valid RGBA8 frames and finite opacity"));
    }
    let opacity = opacity.clamp(0.0, 1.0);
    let [x0, y0, x1, y1] = dst.clip().unwrap_or([0, 0, dst.width, dst.height]);
    let unit = |v: u8| f32::from(v) / 255.0;
    let byte = |v: f32| (v * 255.0).round() as u8;
    let linear = space == CompositeSpace::LinearSrgb;
    let decode = decode_table();
    let encode = |v: f32| (geometry::linear_to_srgb(f64::from(v.clamp(0.0, 1.0))) * 255.0).round() as u8;
    for y in y0..y1.min(dst.height) {
        for x in x0..x1.min(dst.width) {
            let i = (y as usize * dst.width as usize + x as usize) * 4;
            let coverage = mask.map_or(1.0, |frame| unit(if inverted { 255 - frame.pixels[i + 3] } else { frame.pixels[i + 3] }));
            let a = unit(src.pixels[i + 3]) * opacity * coverage;
            if a == 0.0 {
                continue;
            }
            let b = unit(dst.pixels[i + 3]);
            let out = a + b * (1.0 - a);
            for c in 0..3 {
                let (s, d) = if linear {
                    (decode[usize::from(src.pixels[i + c])], decode[usize::from(dst.pixels[i + c])])
                }
                else {
                    (unit(src.pixels[i + c]), unit(dst.pixels[i + c]))
                };
                let blend = match mode {
                    BlendMode::Normal => s,
                    BlendMode::Multiply => s * d,
                    BlendMode::Screen => s + d - s * d,
                    BlendMode::Add => (s + d).min(1.0),
                };
                let mixed = (s * a * (1.0 - b) + blend * a * b + d * b * (1.0 - a)) / out;
                dst.pixels[i + c] = if linear { encode(mixed) } else { byte(mixed) };
            }
            dst.pixels[i + 3] = byte(out);
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn matte_scales_coverage_without_changing_straight_color() {
        let mut src = Frame::new(3, 1);
        src.pixels = [200, 50, 10, 255].repeat(3);
        let mut mask = Frame::new(3, 1);
        mask.pixels = vec![255, 255, 255, 0, 0, 0, 0, 128, 0, 0, 0, 255];
        let mut dst = Frame::new(3, 1);
        dst.set_clip([0.0, 0.0, 2.0, 1.0]);
        composite_over(&mut dst, &src, 0.5, BlendMode::Multiply, Some(AlphaMatte::Direct(&mask))).unwrap();
        assert_eq!(dst.pixels, [0, 0, 0, 0, 200, 50, 10, 64, 0, 0, 0, 0]);
        dst.clear_clip();
        composite_over(&mut dst, &src, 1.0, BlendMode::Normal, Some(AlphaMatte::Inverted(&mask))).unwrap();
        assert_eq!(dst.pixels, [200, 50, 10, 255, 200, 50, 10, 159, 0, 0, 0, 0]);
    }

    #[test]
    fn linear_space_blends_light_not_codes() {
        // 半透明白压黑：线性光下 0.5 亮度编码回 sRGB ≈ 188；
        // 存储空间直接平均只得 128 的暗灰——正是“叠色发脏”的根源。
        let mut src = Frame::new(1, 1);
        src.pixels = vec![255, 255, 255, 128];
        let mut stored = Frame::new(1, 1);
        stored.pixels = vec![0, 0, 0, 255];
        let mut linear = Frame::new(1, 1);
        linear.pixels = vec![0, 0, 0, 255];
        composite_over_in(&mut stored, &src, 1.0, BlendMode::Normal, None, CompositeSpace::Stored).unwrap();
        composite_over_in(&mut linear, &src, 1.0, BlendMode::Normal, None, CompositeSpace::LinearSrgb).unwrap();
        assert_eq!(stored.pixels[..3], [128, 128, 128]);
        assert!(linear.pixels[0] > 185 && linear.pixels[0] < 191, "linear mix landed on {}", linear.pixels[0]);
        assert_eq!(linear.pixels[3], stored.pixels[3], "alpha compositing itself is space independent");
        assert_eq!(linear.pixels[3], 255, "opaque backdrop stays opaque");
    }

    #[test]
    fn linear_space_is_byte_exact_for_opaque_and_additive_highlights() {
        // 不透明源：往返传递函数必须逐字节回到源值。
        let mut src = Frame::new(2, 1);
        src.pixels = vec![10, 128, 250, 255, 255, 255, 255, 255];
        let mut dst = Frame::new(2, 1);
        dst.pixels = vec![0, 0, 0, 255, 0, 0, 0, 255];
        composite_over_in(&mut dst, &src, 1.0, BlendMode::Normal, None, CompositeSpace::LinearSrgb).unwrap();
        assert_eq!(dst.pixels, src.pixels, "opaque linear composite round-trips exactly");
        // 加色高光：两盏 0.5 亮度灯在线性域相加到饱和，存储域只是抬码值。
        let mut dst = Frame::new(1, 1);
        dst.pixels = vec![188, 188, 188, 255]; // ≈0.5 线性
        let mut src = Frame::new(1, 1);
        src.pixels = vec![188, 188, 188, 255];
        composite_over_in(&mut dst, &src, 1.0, BlendMode::Add, None, CompositeSpace::LinearSrgb).unwrap();
        assert_eq!(dst.pixels[..3], [255, 255, 255], "two half-brightness lights sum to white in linear light");
    }

    #[test]
    fn stored_mode_stays_byte_identical_to_the_legacy_path() {
        let mut src = Frame::new(1, 1);
        src.pixels = vec![200, 40, 90, 160];
        let mut a = Frame::new(1, 1);
        a.pixels = vec![30, 210, 70, 200];
        let mut b = Frame::new(1, 1);
        b.pixels = vec![30, 210, 70, 200];
        composite_over(&mut a, &src, 0.7, BlendMode::Screen, None).unwrap();
        composite_over_in(&mut b, &src, 0.7, BlendMode::Screen, None, CompositeSpace::Stored).unwrap();
        assert_eq!(a.pixels, b.pixels);
    }

    #[test]
    fn blend_only_applies_to_shared_coverage() {
        let mut src = Frame::new(1, 1);
        src.pixels = vec![255, 0, 0, 128];
        let mut dst = Frame::new(1, 1);
        dst.pixels = vec![0, 0, 255, 128];
        composite_over(&mut dst, &src, 1.0, BlendMode::Multiply, None).unwrap();
        assert_eq!(dst.pixels, [85, 0, 85, 192]);
        let invalid = Frame::new(2, 1);
        assert!(composite_over(&mut dst, &src, 1.0, BlendMode::Normal, Some(AlphaMatte::Direct(&invalid))).is_err());
        assert_eq!(dst.pixels, [85, 0, 85, 192]);
    }
}
