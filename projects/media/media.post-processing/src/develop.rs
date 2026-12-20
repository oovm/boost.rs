//! 显影配方：exposure、brightness、contrast、saturation、temperature 与 blur。
//!
//! 输入与输出都是 [`InputDomain::DisplayRgba8`]（见 [`crate::contract`]）：配方
//! 按既有作者面在 8 位显示字节上工作，不冒充线性物理运算。配方是数值而不是
//! 滑杆历史，同一配方作用于同一帧必得同一像素——develop 步骤可复现、可测。
//!
//! 工作空间由 [`Adjustments::space`] 选择，缺省是既有的显示空间：
//! - `display`：直接在显示字节的 `0..=1` 值上算，与历史结果逐像素一致；
//! - `linear`：先把 sRGB 解码到线性光，按物理量做曝光乘法、绕中灰的对比、
//!   线性亮度饱和与暖色偏移，最后编码回 sRGB。它不改变导出格式，只改变
//!   运算所在的颜色空间，所以同一组参数在两档下结果不同是可预期的。
//!
//! 顺序即语义，固定不变：任一 tone 参数非零先跑 tone，`blur > 0` 再进模糊。
//! 模糊走 [`crate::display_box_blur`] 的唯一实现（单次横纵两趟），半径系数 0.03
//! 是该算子合同的一部分。

use media_image::Frame;
use data_model::{FromData, ToData};

use crate::{
    contract::{InputDomain, relative_radius},
    display_blur::display_box_blur,
};

/// 显影模糊的短边系数（相对半径合同，见 [`crate::contract`]）。
pub const DEVELOP_BLUR_COEFFICIENT: f32 = 0.03;

/// 配方做色调运算时所在的空间。
#[derive(Clone, Copy, Debug, Default, data_model::ToData, data_model::FromData, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum DevelopSpace {
    /// 显示空间：直接算在 8 位显示字节上，是历史行为。
    #[default]
    Display,
    /// 线性光：解码到线性后按物理量运算，再编码回显示空间。
    Linear,
}

impl DevelopSpace {
    fn is_display(&self) -> bool {
        *self == Self::Display
    }
}

/// sRGB 显示值解码到线性光。
fn decode(channel: f32) -> f32 {
    if channel <= 0.040_45 { channel / 12.92 } else { ((channel + 0.055) / 1.055).powf(2.4) }
}

/// 线性光编码回 sRGB 显示值。
fn encode(channel: f32) -> f32 {
    if channel <= 0.003_130_8 { channel * 12.92 } else { 1.055 * channel.powf(1.0 / 2.4) - 0.055 }
}

/// 一次确定性的显影配方。
///
/// 六个数值项缺省为零，等价于 [`Adjustments::default`]：稀疏配方与逐项写全的
/// 配方必须解出同一结果，未知字段仍然拒绝。
#[derive(Clone, Copy, Debug, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct Adjustments {
    /// 曝光档数（`2^stops`），-4..4。`0` 保持原帧。
    #[serde(default)]
    pub exposure: f32,
    /// 加性提升，-1..1，在曝光与对比之后应用。
    #[serde(default)]
    pub brightness: f32,
    /// -1 压向中灰，1 使距离加倍。
    #[serde(default)]
    pub contrast: f32,
    /// -1 到灰，+1 增强。
    #[serde(default)]
    pub saturation: f32,
    /// -1 冷蓝，+1 暖琥珀。
    #[serde(default)]
    pub temperature: f32,
    /// 0..1 相对盒模糊半径（短边 ×0.03）。
    #[serde(default)]
    pub blur: f32,
    /// 色调运算所在的空间；缺省显示空间，既有文档与结果不变。
    #[serde(default, skip_serializing_if = "DevelopSpace::is_display")]
    pub space: DevelopSpace,
}

impl Default for Adjustments {
    fn default() -> Self {
        Self { exposure: 0.0, brightness: 0.0, contrast: 0.0, saturation: 0.0, temperature: 0.0, blur: 0.0, space: DevelopSpace::Display }
    }
}

impl Adjustments {
    /// 配方消费的输入域，恒为显示 RGBA8。
    #[must_use]
    pub fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    /// 按固定顺序就地应用配方。
    pub fn apply(&self, frame: &mut Frame) {
        if self.exposure != 0.0 || self.brightness != 0.0 || self.contrast != 0.0 || self.saturation != 0.0 || self.temperature != 0.0 {
            match self.space {
                DevelopSpace::Display => tone(frame, self),
                DevelopSpace::Linear => tone_linear(frame, self),
            }
        }
        if self.blur > 0.0 {
            let radius = relative_radius(self.blur.clamp(0.0, 1.0), frame, DEVELOP_BLUR_COEFFICIENT);
            if radius > 0 {
                display_box_blur(frame, radius, 1);
            }
        }
    }
}

fn tone(frame: &mut Frame, recipe: &Adjustments) {
    let exposure = 2f32.powf(recipe.exposure.clamp(-4.0, 4.0));
    let brightness = recipe.brightness.clamp(-1.0, 1.0) * 0.5;
    let contrast = 1.0 + recipe.contrast.clamp(-1.0, 1.0);
    let saturation = 1.0 + recipe.saturation.clamp(-1.0, 1.0);
    let warm = recipe.temperature.clamp(-1.0, 1.0);
    for index in (0..frame.pixels.len()).step_by(4) {
        let mut rgb = [frame.pixels[index] as f32 / 255.0, frame.pixels[index + 1] as f32 / 255.0, frame.pixels[index + 2] as f32 / 255.0];
        for channel in &mut rgb {
            *channel = ((*channel * exposure - 0.5) * contrast + 0.5 + brightness).clamp(0.0, 1.0);
        }
        let luma = rgb[0] * 0.299 + rgb[1] * 0.587 + rgb[2] * 0.114;
        for channel in &mut rgb {
            *channel = (luma + (*channel - luma) * saturation).clamp(0.0, 1.0);
        }
        // Temperature moves red and blue in opposite directions.
        rgb[0] = (rgb[0] + warm * 0.06).clamp(0.0, 1.0);
        rgb[2] = (rgb[2] - warm * 0.06).clamp(0.0, 1.0);
        for k in 0..3 {
            frame.pixels[index + k] = (rgb[k] * 255.0).round() as u8;
        }
    }
}

/// 线性光中灰：对比绕它展开，所以中灰本身在 `contrast` 下不动。
const LINEAR_PIVOT: f32 = 0.18;

/// 线性光的色调运算：解码 → 物理量运算 → 编码。
///
/// 曝光是乘法（一倍曝光就是光照翻倍），对比绕线性中灰展开，饱和度用线性
/// 亮度权重，暖色按通道比例缩放。参数范围与显示空间共用同一组钳制，所以
/// 滑杆两端的行为一致。
fn tone_linear(frame: &mut Frame, recipe: &Adjustments) {
    let exposure = 2f32.powf(recipe.exposure.clamp(-4.0, 4.0));
    // 线性里加性提亮按中灰的比例算，避免显示空间的 0.5 在线性里过冲。
    let brightness = recipe.brightness.clamp(-1.0, 1.0) * LINEAR_PIVOT * 0.28;
    let contrast = 1.0 + recipe.contrast.clamp(-1.0, 1.0);
    let saturation = 1.0 + recipe.saturation.clamp(-1.0, 1.0);
    let warm = recipe.temperature.clamp(-1.0, 1.0);
    for index in (0..frame.pixels.len()).step_by(4) {
        let mut rgb = [
            decode(frame.pixels[index] as f32 / 255.0),
            decode(frame.pixels[index + 1] as f32 / 255.0),
            decode(frame.pixels[index + 2] as f32 / 255.0),
        ];
        for channel in &mut rgb {
            *channel = (*channel * exposure - LINEAR_PIVOT) * contrast + LINEAR_PIVOT + brightness;
        }
        let luma = rgb[0] * 0.2126 + rgb[1] * 0.7152 + rgb[2] * 0.0722;
        for channel in &mut rgb {
            *channel = luma + (*channel - luma) * saturation;
        }
        rgb[0] = (rgb[0] * (1.0 + warm * 0.1)).max(0.0);
        rgb[2] = (rgb[2] * (1.0 - warm * 0.1)).max(0.0);
        for k in 0..3 {
            frame.pixels[index + k] = (encode(rgb[k].clamp(0.0, 1.0)) * 255.0).round() as u8;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn grey(value: u8) -> Frame {
        let mut frame = Frame::new(1, 1);
        frame.pixels.copy_from_slice(&[value, value, value, 255]);
        frame
    }

    #[test]
    fn the_default_space_is_display_and_stays_out_of_the_json() {
        let recipe = Adjustments { exposure: 1.0, ..Adjustments::default() };
        assert_eq!(recipe.space, DevelopSpace::Display);
        let json = data_text_json::data::to_json_string(&recipe.to_data()).unwrap();
        assert!(!json.contains("space"), "缺省空间不落字段：{json}");
        let parsed = Adjustments::from_data(&data_text_json::data::parse_data(&json).unwrap()).unwrap();
        assert_eq!(parsed.space, DevelopSpace::Display);
        let linear = Adjustments::from_data(
            &data_text_json::data::parse_data(
                r#"{"exposure":0,"brightness":0,"contrast":0,"saturation":0,"temperature":0,"blur":0,"space":"linear"}"#,
            )
            .unwrap(),
        )
        .unwrap();
        assert_eq!(linear.space, DevelopSpace::Linear);
        assert!(
            data_text_json::data::parse_data(r#"{"space":"srgb"}"#).and_then(|value| Adjustments::from_data(&value)).is_err(),
            "未知空间拼写"
        );
    }

    #[test]
    fn a_sparse_recipe_parses_to_the_same_values_as_the_full_one() {
        let sparse = Adjustments::from_data(&data_text_json::data::parse_data(r#"{"exposure":-1}"#).unwrap()).unwrap();
        let full = Adjustments::from_data(
            &data_text_json::data::parse_data(r#"{"exposure":-1,"brightness":0,"contrast":0,"saturation":0,"temperature":0,"blur":0}"#)
                .unwrap(),
        )
        .unwrap();
        assert_eq!(
            Adjustments::from_data(&data_text_json::data::parse_data("{}").unwrap()).unwrap().exposure,
            0.0,
            "空配方就是全零"
        );
        let mut a = grey(128);
        let mut b = grey(128);
        sparse.apply(&mut a);
        full.apply(&mut b);
        assert_eq!(a.pixels, b.pixels, "稀疏配方与写全配方像素一致");
        assert!(
            data_text_json::data::parse_data(r#"{"exposure":-1,"gamma":1}"#).and_then(|value| Adjustments::from_data(&value)).is_err(),
            "未知字段仍然拒绝"
        );
    }

    #[test]
    fn linear_exposure_doubles_the_light_and_differs_from_display() {
        let mut linear = grey(128);
        Adjustments { exposure: 1.0, space: DevelopSpace::Linear, ..Adjustments::default() }.apply(&mut linear);
        let mut display = grey(128);
        Adjustments { exposure: 1.0, space: DevelopSpace::Display, ..Adjustments::default() }.apply(&mut display);
        // 128 的线性值是 0.2159，翻倍后编码回显示空间是 176。
        assert_eq!(linear.pixels[0], 176, "线性曝光让光照翻倍");
        assert_ne!(linear.pixels[0], display.pixels[0], "两档不是同一套算术");
    }

    #[test]
    fn linear_contrast_pivots_around_mid_grey() {
        // 0.18 线性对应显示值 118：对比绕它展开时它自己不动。
        let mut pivot = grey(118);
        Adjustments { contrast: 1.0, space: DevelopSpace::Linear, ..Adjustments::default() }.apply(&mut pivot);
        assert!(pivot.pixels[0].abs_diff(118) <= 1, "中灰在对比下保持原位：{}", pivot.pixels[0]);
        let mut bright = grey(188);
        Adjustments { contrast: 1.0, space: DevelopSpace::Linear, ..Adjustments::default() }.apply(&mut bright);
        assert!(bright.pixels[0] > 200, "比中灰亮的像素被推亮：{}", bright.pixels[0]);
    }

    #[test]
    fn a_neutral_recipe_touches_nothing_in_either_space() {
        for space in [DevelopSpace::Display, DevelopSpace::Linear] {
            let mut frame = Frame::new(2, 1);
            frame.pixels.copy_from_slice(&[10, 20, 30, 255, 200, 150, 40, 128]);
            let before = frame.pixels.clone();
            Adjustments { space, ..Adjustments::default() }.apply(&mut frame);
            assert_eq!(frame.pixels, before, "{space:?} 的空配方逐字节不变");
        }
    }
}
