//! 效果栈的中立声明合同：spec → 校验/规范化 → 执行 → 输出。
//!
//! 从零设计（上游此前没有栈的序列化合同）。形状遵循仓内既有 serde 约定：
//! 结构体使用 Rust 原生 snake_case 字段名，tagged enum `tag = "kind"` 且
//! `rename_all = "kebab-case"`。栈有序（前到后应用），空栈合法。
//!
//! 校验即拒绝：参数必须有限且落在算子合同域内，越界返回显式
//! [`media_types::Error::invalid_input`]，不做静默回落。钳制语义仍住在算子
//! 本身（直接 Rust 作者面逐值保持原行为）；声明面把同一参数域当作输入合同
//! 强制执行，绑定层只做宿主值到 [`StackSpec`] 的映射。
//!
//! `bloom` kind 绑定线性 HDR 物理路径（[`crate::bloom_pass`] 经
//! [`crate::stack_bloom`] 的成文域转换）：参数是 HDR 语义的 `threshold` 与
//! `intensity`，缺省落在 [`crate::DEFAULT_BLOOM_THRESHOLD`] /
//! [`crate::DEFAULT_BLOOM_INTENSITY`]；没有显示域半径参数，扩散尺度由金字塔
//! 层级合同表达。

use geometry_types::Rgba;
use serde::{Deserialize, Serialize};

use media_types::Error;

use crate::{
    display_ops::{Blur, Chroma, Displace, Grain, Sweep},
    effect::{Effect, EffectStack},
    generative::{BeamsEffect, ParticlesEffect},
    post::{DEFAULT_BLOOM_INTENSITY, DEFAULT_BLOOM_THRESHOLD},
    stack_bloom::Bloom,
};
use media_particles::{Beams, Particles};

/// 一份完整的效果栈声明。
#[derive(Clone, Debug, Deserialize, Serialize)]
pub struct StackSpec {
    /// 应用顺序即列表顺序；缺省与空列表都是合法的恒等栈。
    #[serde(default)]
    pub effects: Vec<EffectSpec>,
}

/// 栈中的一个算子声明。
#[derive(Clone, Debug, Deserialize, Serialize)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EffectSpec {
    Blur {
        amount: f32,
    },
    /// 线性 HDR 物理泛光（成文域转换见 [`crate::contract`]），缺省即
    /// [`crate::DEFAULT_BLOOM_THRESHOLD`] / [`crate::DEFAULT_BLOOM_INTENSITY`]。
    Bloom {
        #[serde(default)]
        threshold: Option<f64>,
        #[serde(default)]
        intensity: Option<f64>,
    },
    Chroma {
        amount: f32,
    },
    Displace {
        amount: f32,
        frequency: f32,
        speed: f32,
    },
    Sweep {
        angle: f32,
        speed: f32,
        width: f32,
        color: String,
        strength: f32,
    },
    Grain {
        strength: f32,
        density: f32,
    },
    Particles {
        count: u32,
        seed: u32,
        color: String,
        size: f32,
        speed: f32,
        drift: f32,
        twinkle: f32,
    },
    Beams {
        count: u32,
        seed: u32,
        color: String,
        #[serde(default)]
        origin: Option<[f32; 2]>,
        #[serde(default)]
        strength: Option<f32>,
        #[serde(default)]
        sway: Option<f32>,
    },
}

impl StackSpec {
    /// 解析并校验一份栈 JSON。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        serde_json::from_str(json).map_err(|e| Error::invalid_input(format!("stack json: {e}")))
    }

    /// 校验并规范化为可执行栈。
    pub fn compile(&self) -> Result<EffectStack, Error> {
        let mut stack = EffectStack::new();
        for spec in &self.effects {
            stack = stack.push_boxed(spec.to_effect()?);
        }
        Ok(stack)
    }
}

impl EffectSpec {
    /// 校验参数域并构造算子。
    pub fn to_effect(&self) -> Result<Box<dyn Effect>, Error> {
        match self {
            Self::Blur { amount } => {
                let amount = in_range("blur", "amount", *amount, 0.0, 1.0)?;
                Ok(Box::new(Blur::new(amount)))
            }
            Self::Bloom { threshold, intensity } => {
                // HDR 能量域：阈值与强度都是线性语义，0..=4 覆盖上转换后
                // 显示白（2.0）的两倍；超过可达能量的阈值只是不发光，但
                // 视为可疑输入仍拒绝。缺省用物理路径的默认常数。
                let threshold = match threshold {
                    Some(value) => in_range_f64("bloom", "threshold", *value, 0.0, 4.0)?,
                    None => DEFAULT_BLOOM_THRESHOLD,
                };
                let intensity = match intensity {
                    Some(value) => in_range_f64("bloom", "intensity", *value, 0.0, 4.0)?,
                    None => DEFAULT_BLOOM_INTENSITY,
                };
                Ok(Box::new(Bloom::new(threshold, intensity)))
            }
            Self::Chroma { amount } => {
                let amount = in_range("chroma", "amount", *amount, 0.0, 0.1)?;
                Ok(Box::new(Chroma::new(amount)))
            }
            Self::Displace { amount, frequency, speed } => {
                let amount = in_range("displace", "amount", *amount, 0.0, 0.05)?;
                let frequency = finite("displace", "frequency", *frequency)?;
                let speed = finite("displace", "speed", *speed)?;
                Ok(Box::new(Displace::new(amount, frequency, speed)))
            }
            Self::Sweep { angle, speed, width, color, strength } => {
                let angle = finite("sweep", "angle", *angle)?;
                let speed = finite("sweep", "speed", *speed)?;
                let width = in_range("sweep", "width", *width, 0.005, 1.0)?;
                let color = parse_color("sweep", color)?;
                let strength = in_range("sweep", "strength", *strength, 0.0, 4.0)?;
                Ok(Box::new(Sweep::new(angle, speed, width, color, strength)))
            }
            Self::Grain { strength, density } => {
                let strength = in_range("grain", "strength", *strength, 0.0, 1.0)?;
                let density = in_range("grain", "density", *density, 0.0, f32::INFINITY)?;
                Ok(Box::new(Grain::new(strength, density)))
            }
            Self::Particles { count, seed, color, size, speed, drift, twinkle } => {
                let color = parse_color("particles", color)?;
                let size = in_range("particles", "size", *size, 0.0005, 0.05)?;
                let speed = finite("particles", "speed", *speed)?;
                let drift = finite("particles", "drift", *drift)?;
                let twinkle = in_range("particles", "twinkle", *twinkle, 0.0, 1.0)?;
                Ok(Box::new(ParticlesEffect(Particles { count: *count, seed: *seed, color, size, speed, drift, twinkle })))
            }
            Self::Beams { count, seed, color, origin, strength, sway } => {
                let color = parse_color("beams", color)?;
                let origin = match origin {
                    Some([x, y]) => [in_range("beams", "origin.x", *x, 0.0, 1.0)?, in_range("beams", "origin.y", *y, 0.0, 1.0)?],
                    None => [0.5, 0.28],
                };
                let strength = match strength {
                    Some(v) => finite("beams", "strength", *v)?,
                    None => 0.35,
                };
                let sway = match sway {
                    Some(v) => finite("beams", "sway", *v)?,
                    None => 6.0,
                };
                Ok(Box::new(BeamsEffect(Beams { count: *count, seed: *seed, color, origin, strength, sway })))
            }
        }
    }
}

/// 有限且落在 `min..=max` 内；NaN 与无穷一律拒绝。
fn in_range(op: &str, param: &str, value: f32, min: f32, max: f32) -> Result<f32, Error> {
    if value.is_finite() && value >= min && value <= max {
        Ok(value)
    }
    else {
        Err(Error::invalid_input(format!("{op}.{param} must be within {min}..={max}, got {value}")))
    }
}

/// f64 参数的同一合同（线性 HDR 算子用 f64 通道）。
fn in_range_f64(op: &str, param: &str, value: f64, min: f64, max: f64) -> Result<f64, Error> {
    if value.is_finite() && value >= min && value <= max {
        Ok(value)
    }
    else {
        Err(Error::invalid_input(format!("{op}.{param} must be within {min}..={max}, got {value}")))
    }
}

/// 只要求有限。
fn finite(op: &str, param: &str, value: f32) -> Result<f32, Error> {
    if value.is_finite() { Ok(value) } else { Err(Error::invalid_input(format!("{op}.{param} must be finite, got {value}"))) }
}

/// `#rgb`、`#rrggbb`、`#rrggbbaa`。
fn parse_color(op: &str, input: &str) -> Result<Rgba, Error> {
    geometry_types::parse(input).ok_or_else(|| Error::invalid_input(format!("{op}.color: not a hex color: {input}")))
}

