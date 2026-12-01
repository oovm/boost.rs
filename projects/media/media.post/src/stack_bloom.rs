//! 效果栈的 bloom：显示域输入，线性 HDR 物理执行，成文的 EOTF 对转换边界。
//!
//! 这是栈 `bloom` kind 的唯一正式实现，合同成文于 [`crate::contract`]
//! 「栈 bloom 的域转换合同」：当前帧先经 sRGB EOTF 解码到线性光，再乘以
//! [`BLOOM_HDR_HEADROOM`] 上转换为可超过显示白的 HDR 能量，执行
//! [`crate::bloom_pass`]（阈值提取 + 多尺度金字塔 + 线性加回、无早截断），
//! 最后按逆序（除以同一 headroom、施加 sRGB OETF）回写显示字节。
//! 转换对是 EOTF 的互逆，不是 tone mapping；输出边界的单次 tone mapping
//! 合同不受影响。alpha 字节原样直通，回写的唯一截断是最终字节量化。

use geometry_types::LinearRgb;
use media_image::{Frame, Framebuffer};

use crate::{
    contract::InputDomain,
    effect::{Effect, EffectContext},
    post::{DEFAULT_BLOOM_INTENSITY, DEFAULT_BLOOM_THRESHOLD, bloom_pass},
};

/// 显示白（线性 1.0）上转换到的 HDR 能量。
///
/// 2.0 使默认阈值 [`DEFAULT_BLOOM_THRESHOLD`]（1.15）落在显示线性亮度
/// 0.575（sRGB 字节约 200）之上：只有真高光参与泛光，阈值语义与
/// [`crate::bloom_pass`] 的 HDR 合同一致。
pub const BLOOM_HDR_HEADROOM: f64 = 2.0;

/// sRGB 编码值 → 线性光（IEC 61966-2-1 EOTF）。
fn srgb_eotf(encoded: f64) -> f64 {
    if encoded <= 0.04045 { encoded / 12.92 } else { ((encoded + 0.055) / 1.055).powf(2.4) }
}

/// 线性光 → sRGB 编码值（上式的严格逆，即 OETF）。
fn srgb_oetf(linear: f64) -> f64 {
    if linear <= 0.003_130_8 { linear * 12.92 } else { 1.055 * linear.powf(1.0 / 2.4) - 0.055 }
}

/// 显示字节 → 线性 HDR 上转换（EOTF 后乘 headroom）。
fn up_convert(byte: u8) -> f64 {
    srgb_eotf(f64::from(byte) / 255.0) * BLOOM_HDR_HEADROOM
}

/// 线性 HDR → 显示字节回写（除 headroom 后 OETF，唯一截断在字节量化）。
fn down_convert(linear: f64) -> u8 {
    let encoded = srgb_oetf(linear / BLOOM_HDR_HEADROOM).clamp(0.0, 1.0);
    (encoded * 255.0).round() as u8
}

/// 阈值亮部、多尺度金字塔、线性加回——物理 bloom 经显式 EOTF 对进出效果栈。
///
/// 没有半径参数：扩散尺度完全由金字塔层级合同表达，与
/// [`crate::bloom_pass`] 一致。
pub struct Bloom {
    /// 线性 HDR 亮度阈值；作者面默认 [`DEFAULT_BLOOM_THRESHOLD`]。
    pub threshold: f64,
    /// 加回强度；作者面默认 [`DEFAULT_BLOOM_INTENSITY`]。
    pub intensity: f64,
}

impl Bloom {
    #[must_use]
    pub fn new(threshold: f64, intensity: f64) -> Self {
        Self { threshold, intensity }
    }

    /// 物理路径的默认参数（与 CPU/UCF 双路径同源）。
    #[must_use]
    pub fn with_defaults() -> Self {
        Self::new(DEFAULT_BLOOM_THRESHOLD, DEFAULT_BLOOM_INTENSITY)
    }
}

impl Effect for Bloom {
    fn name(&self) -> &'static str {
        "bloom"
    }

    fn input_domain(&self) -> InputDomain {
        InputDomain::DisplayRgba8
    }

    fn apply(&self, frame: &mut Frame, _ctx: &EffectContext) {
        let width = frame.width;
        let height = frame.height;
        if width == 0 || height == 0 {
            return;
        }
        let mut fb = Framebuffer::new(width, height);
        for index in 0..width as usize * height as usize {
            let i = index * 4;
            fb.pixels[index] = LinearRgb::new(up_convert(frame.pixels[i]), up_convert(frame.pixels[i + 1]), up_convert(frame.pixels[i + 2]));
        }
        bloom_pass(&mut fb, self.threshold, self.intensity);
        for index in 0..width as usize * height as usize {
            let i = index * 4;
            let px = fb.pixels[index];
            frame.pixels[i] = down_convert(px.r);
            frame.pixels[i + 1] = down_convert(px.g);
            frame.pixels[i + 2] = down_convert(px.b);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 转换对是严格互逆：无 bloom 能量时栈 bloom 是字节恒等。
    ///
    /// 这是保留在 Boost 的最小内部不变量：`up_convert`/`down_convert` 是私有
    /// 数值合同，公开函数无法观察逐字节互逆。公开后果（零强度恒等）已由
    /// OpenVFX 的对应回归覆盖。
    #[test]
    fn the_eotf_pair_round_trips_every_byte_exactly() {
        for byte in 0..=255u8 {
            assert_eq!(down_convert(up_convert(byte)), byte, "byte {byte}");
        }
    }
}

