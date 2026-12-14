//! Canonical CSS paint serialization for both Plotter color models.

use plotter_types::{Color, plot::Rgba};

/// Serialize a scene color.
///
/// Opaque colors use the compact `#rrggbb` form. Translucent colors use
/// `rgba(r, g, b, a)` with a fixed three-decimal alpha so output stays
/// byte-stable. The format is owned by [`Color::to_css`] in `plotter-types`;
/// the kernel exposes it as the single SVG paint entry point.
pub fn css(color: Color) -> String {
    color.to_css()
}

/// Serialize a plot color in the same format as [`css`].
///
/// Linear channels are clamped to `0.0..=1.0` and rounded to 8-bit, so a
/// color that reaches both scene families serializes identically.
pub fn css_rgba(color: Rgba) -> String {
    let channel = |value: f32| (value.clamp(0.0, 1.0) * 255.0).round() as u8;
    Color::rgba(channel(color.r), channel(color.g), channel(color.b), channel(color.a)).to_css()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn opaque_colors_use_the_hex_form() {
        assert_eq!(css(Color::rgb(220, 232, 255)), "#dce8ff");
        assert_eq!(css_rgba(Rgba { r: 0.0, g: 0.0, b: 0.0, a: 1.0 }), "#000000");
        assert_eq!(css_rgba(Rgba { r: 1.0, g: 1.0, b: 1.0, a: 1.0 }), "#ffffff");
    }

    #[test]
    fn translucent_colors_use_the_rgba_form() {
        assert_eq!(css(Color::rgba(255, 0, 0, 128)), "rgba(255, 0, 0, 0.502)");
        assert_eq!(css_rgba(Rgba { r: 1.0, g: 0.0, b: 0.0, a: 128.0 / 255.0 }), "rgba(255, 0, 0, 0.502)");
    }

    #[test]
    fn out_of_range_channels_are_clamped() {
        assert_eq!(css_rgba(Rgba { r: 2.0, g: -1.0, b: 0.5, a: 4.0 }), css(Color::rgb(255, 0, 128)));
    }
}
