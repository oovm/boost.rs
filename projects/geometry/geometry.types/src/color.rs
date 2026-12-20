//! Color values and hex parsing.

use data_model::{FromData, ToData};

/// An RGBA color with 8-bit channels.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Rgba(pub [u8; 4]);

impl Rgba {
    /// Linear interpolation toward `other`.
    #[must_use]
    pub fn lerp(self, other: Self, t: f32) -> Self {
        let t = t.clamp(0.0, 1.0);
        let mix = |a: u8, b: u8| (a as f32 + (b as f32 - a as f32) * t).round().clamp(0.0, 255.0) as u8;
        Self([mix(self.0[0], other.0[0]), mix(self.0[1], other.0[1]), mix(self.0[2], other.0[2]), mix(self.0[3], other.0[3])])
    }

    /// Same color with a replaced alpha channel.
    #[must_use]
    pub fn with_alpha(self, alpha: f32) -> Self {
        Self([self.0[0], self.0[1], self.0[2], (alpha.clamp(0.0, 1.0) * 255.0).round() as u8])
    }
}

/// Parses `#rgb`, `#rrggbb` and `#rrggbbaa` strings.
#[must_use]
pub fn parse(input: &str) -> Option<Rgba> {
    let hex = input.strip_prefix('#')?;
    let nibble = |c: u8| -> Option<u32> {
        match c {
            b'0'..=b'9' => Some((c - b'0') as u32),
            b'a'..=b'f' => Some((c - b'a') as u32 + 10),
            b'A'..=b'F' => Some((c - b'A') as u32 + 10),
            _ => None,
        }
    };
    let byte = |i: usize, j: usize, double: bool| -> Option<u8> {
        let hi = nibble(*hex.as_bytes().get(i)?)?;
        if double {
            let lo = nibble(*hex.as_bytes().get(j)?)?;
            Some((hi * 16 + lo) as u8)
        }
        else {
            Some((hi * 17) as u8)
        }
    };
    match hex.len() {
        3 => Some(Rgba([byte(0, 0, false)?, byte(1, 1, false)?, byte(2, 2, false)?, 255])),
        6 => Some(Rgba([byte(0, 1, true)?, byte(2, 3, true)?, byte(4, 5, true)?, 255])),
        8 => Some(Rgba([byte(0, 1, true)?, byte(2, 3, true)?, byte(4, 5, true)?, byte(6, 7, true)?])),
        _ => None,
    }
}

/// Parses with a fallback when the string is absent or malformed.
#[must_use]
pub fn parse_or(input: Option<&str>, fallback: Rgba) -> Rgba {
    input.and_then(parse).unwrap_or(fallback)
}

/// sRGB 解码（IEC 61966-2-1 的电光转换）：编码值 0..=1 → 线性光。
///
/// 这是全工作区唯一的传递函数合同：任何“把存储值当光强做算术”的地方
/// 都必须先经过它，否则半透明叠色、过曝与渐变都会出现物理错误的暗脏。
#[must_use]
pub fn srgb_to_linear(channel: f64) -> f64 {
    if channel <= 0.04045 { channel / 12.92 } else { ((channel + 0.055) / 1.055).powf(2.4) }
}

/// sRGB 编码：线性光 → 编码值，`srgb_to_linear` 的解析逆。
#[must_use]
pub fn linear_to_srgb(channel: f64) -> f64 {
    if channel <= 0.0031308 { channel * 12.92 } else { 1.055 * channel.max(0.0).powf(1.0 / 2.4) - 0.055 }
}

/// A linear-light RGB color with `f64` channels.
///
/// Channels are nominally `0..=1` for display values, but HDR pipelines may
/// carry energies above 1 (e.g. pre-tonemap radiance), so only `to_u8` clamps.
#[derive(Clone, Copy, Debug, PartialEq, data_model::ToData, data_model::FromData)]
pub struct LinearRgb {
    pub r: f64,
    pub g: f64,
    pub b: f64,
}

impl LinearRgb {
    pub const BLACK: Self = Self { r: 0.0, g: 0.0, b: 0.0 };
    pub const WHITE: Self = Self { r: 1.0, g: 1.0, b: 1.0 };

    #[must_use]
    pub fn new(r: f64, g: f64, b: f64) -> Self {
        Self { r, g, b }
    }

    /// 从 sRGB 存储字节解码到线性光（传递函数合同的正门）。
    #[must_use]
    pub fn from_srgb_u8([r, g, b]: [u8; 3]) -> Self {
        Self { r: srgb_to_linear(f64::from(r) / 255.0), g: srgb_to_linear(f64::from(g) / 255.0), b: srgb_to_linear(f64::from(b) / 255.0) }
    }

    /// 线性光编码回 sRGB 存储字节：先钳位再走编码曲线。
    #[must_use]
    pub fn to_srgb_u8(self) -> [u8; 3] {
        let encode = |channel: f64| (linear_to_srgb(channel.clamp(0.0, 1.0)) * 255.0).round().clamp(0.0, 255.0) as u8;
        [encode(self.r), encode(self.g), encode(self.b)]
    }

    #[must_use]
    pub fn scale(self, s: f64) -> Self {
        Self { r: self.r * s, g: self.g * s, b: self.b * s }
    }

    #[must_use]
    pub fn add(self, other: Self) -> Self {
        Self { r: self.r + other.r, g: self.g + other.g, b: self.b + other.b }
    }

    #[must_use]
    pub fn clamp01(self) -> Self {
        Self { r: self.r.clamp(0.0, 1.0), g: self.g.clamp(0.0, 1.0), b: self.b.clamp(0.0, 1.0) }
    }

    /// Encodes to 8-bit RGB after clamping to the display range.
    #[must_use]
    pub fn to_u8(self) -> [u8; 3] {
        let c = self.clamp01();
        [(c.r * 255.0).round() as u8, (c.g * 255.0).round() as u8, (c.b * 255.0).round() as u8]
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn linear_rgb_serde_round_trip_keeps_fields() {
        let value = LinearRgb::new(0.25, 1.5, 0.5);
        let json = data_text_json::data::to_json_string(&value.to_data()).expect("serialize");
        assert_eq!(json, r#"{"r":0.25,"g":1.5,"b":0.5}"#);
        let back = LinearRgb::from_data(&data_text_json::data::parse_data(&json).expect("deserialize json")).expect("deserialize");
        assert_eq!(back, value);
    }

    #[test]
    fn linear_rgb_to_u8_clamps_before_encoding() {
        assert_eq!(LinearRgb::new(-0.5, 2.0, 0.5).to_u8(), [0, 255, 128]);
        assert_eq!(LinearRgb::BLACK.to_u8(), [0, 0, 0]);
        assert_eq!(LinearRgb::WHITE.to_u8(), [255, 255, 255]);
    }

    #[test]
    fn srgb_transfer_function_matches_the_published_curve() {
        // 端点与拐点：0x80 的线性值约 0.2158，0x0C 落在线段区。
        assert_eq!(srgb_to_linear(0.0), 0.0);
        assert_eq!(srgb_to_linear(1.0), 1.0);
        assert!((srgb_to_linear(128.0 / 255.0) - 0.21586).abs() < 1e-4);
        assert!((srgb_to_linear(10.0 / 255.0) - 10.0 / 255.0 / 12.92).abs() < 1e-9);
        // 逐字节往返：所有 256 级编码值经解码再编码必须回到原值。
        for byte in 0..=255_u8 {
            let decoded = srgb_to_linear(f64::from(byte) / 255.0);
            let encoded = (linear_to_srgb(decoded) * 255.0).round() as u8;
            assert_eq!(encoded, byte, "round trip broke at {byte}");
        }
        // 单调：线性域严格递增。
        let mut previous = -1.0;
        for byte in 0..=255_u8 {
            let decoded = srgb_to_linear(f64::from(byte) / 255.0);
            assert!(decoded > previous || byte == 0);
            previous = decoded;
        }
    }

    #[test]
    fn linear_rgb_srgb_bytes_round_trip_and_clamp() {
        for byte in [0_u8, 1, 127, 128, 255] {
            let decoded = LinearRgb::from_srgb_u8([byte, byte, byte]);
            assert_eq!(decoded.to_srgb_u8(), [byte, byte, byte]);
        }
        // 超范围（HDR）先钳位再编码，不产生回绕。
        assert_eq!(LinearRgb::new(-0.4, 1.8, 0.5).to_srgb_u8(), [0, 255, 188]);
    }
}
