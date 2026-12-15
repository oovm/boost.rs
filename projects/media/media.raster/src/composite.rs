use media_image::Frame;
pub use media_types::Error as CompositeError;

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
                let s = unit(src.pixels[i + c]);
                let d = unit(dst.pixels[i + c]);
                let blend = match mode {
                    BlendMode::Normal => s,
                    BlendMode::Multiply => s * d,
                    BlendMode::Screen => s + d - s * d,
                    BlendMode::Add => (s + d).min(1.0),
                };
                dst.pixels[i + c] = byte((s * a * (1.0 - b) + blend * a * b + d * b * (1.0 - a)) / out);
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
