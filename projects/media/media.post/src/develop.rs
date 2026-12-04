//! 显影配方：exposure、brightness、contrast、saturation、temperature 与 blur。
//!
//! 输入域是 [`InputDomain::DisplayRgba8`]（见 [`crate::contract`]）：配方按既有
//! 作者面在 8 位显示字节上工作，不冒充线性物理运算。配方是数值而不是滑杆历史，
//! 同一配方作用于同一帧必得同一像素——develop 步骤可复现、可测。
//!
//! 顺序即语义，固定不变：任一 tone 参数非零先跑 tone，`blur > 0` 再进模糊。
//! 模糊走 [`crate::display_box_blur`] 的唯一实现（单次横纵两趟），半径系数 0.03
//! 是该算子合同的一部分。

use media_image::Frame;

use crate::{
    contract::{InputDomain, relative_radius},
    display_blur::display_box_blur,
};

/// 显影模糊的短边系数（相对半径合同，见 [`crate::contract`]）。
pub const DEVELOP_BLUR_COEFFICIENT: f32 = 0.03;

/// 一次确定性的显影配方。
#[derive(Clone, Copy, Debug, serde::Serialize, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Adjustments {
    /// 曝光档数（`2^stops`），-4..4。`0` 保持原帧。
    pub exposure: f32,
    /// 加性提升，-1..1，在曝光与对比之后应用。
    pub brightness: f32,
    /// -1 压向中灰，1 使距离加倍。
    pub contrast: f32,
    /// -1 到灰，+1 增强。
    pub saturation: f32,
    /// -1 冷蓝，+1 暖琥珀。
    pub temperature: f32,
    /// 0..1 相对盒模糊半径（短边 ×0.03）。
    pub blur: f32,
}

impl Default for Adjustments {
    fn default() -> Self {
        Self { exposure: 0.0, brightness: 0.0, contrast: 0.0, saturation: 0.0, temperature: 0.0, blur: 0.0 }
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
            tone(frame, self);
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

