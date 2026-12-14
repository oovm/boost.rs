//! 两种颜色模型的统一 CSS 笔刷序列化。

use plotter_types::{Color, plot::Rgba};

/// 序列化文档场景颜色。
///
/// 不透明色使用紧凑的 `#rrggbb`；半透明色使用 `rgba(r, g, b, a)`，
/// alpha 固定三位小数以保证逐字节稳定。格式归 [`Color::to_css`] 所有，
/// 本模块把它作为唯一的 SVG 笔刷入口暴露出来。
pub fn css(color: Color) -> String {
    color.to_css()
}

/// 以与 [`css`] 相同的格式序列化绘图场景颜色。
///
/// 线性通道先钳位到 `0.0..=1.0` 再舍入到 8 位，因此同时到达两条场景路线的
/// 同一颜色会序列化成同一字符串。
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
