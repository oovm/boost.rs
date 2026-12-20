//! 效果栈的中立声明合同：spec → 校验/规范化 → 执行 → 输出。
//!
//! 从零设计（上游此前没有栈的序列化合同）。形状遵循仓内既有 serde 约定：
//! 结构体使用 Rust 原生 snake_case 字段名，tagged enum `tag = "kind"` 且
//! `rename_all = "kebab-case"`。栈有序（前到后应用），空栈合法。
//!
//! 每个数值参数都是 [`Param`]：写数字是整段不变的常量，写 `{ keys }` 是按秒
//! 的关键帧轨道。编译发生在某一时刻（[`StackSpec::compile_at`]），轨道在编译
//! 前采样成常数，算子本身仍是 `(index, seed, time)` 的纯函数，所以动画不引入
//! 跨帧状态，跳帧与逐帧结果一致。
//!
//! 校验即拒绝：参数必须有限且落在算子合同域内，越界返回显式
//! [`media_types::Error::invalid_input`]，不做静默回落。钳制语义仍住在算子
//! 本身（直接 Rust 作者面逐值保持原行为）；声明面把同一参数域当作输入合同
//! 强制执行，绑定层只做宿主值到 [`StackSpec`] 的映射。轨道输入额外要求每个
//! 关键帧都落在域内，因此任意采样值也一定在域内。
//!
//! `bloom` kind 绑定线性 HDR 物理路径（[`crate::bloom_pass`] 经
//! [`crate::stack_bloom`] 的成文域转换）：参数是 HDR 语义的 `threshold` 与
//! `intensity`，缺省落在 [`crate::DEFAULT_BLOOM_THRESHOLD`] /
//! [`crate::DEFAULT_BLOOM_INTENSITY`]；没有显示域半径参数，扩散尺度由金字塔
//! 层级合同表达。

use data_model::FromData;
use geometry_types::Rgba;

use media_types::Error;

use crate::{
    display_ops::{
        Blur, Chroma, Displace, Duotone, Grain, Halftone, Kaleidoscope, MotionBlur, Outline, Pixelate, Posterize, Sharpen, Sweep, Vignette,
    },
    effect::{Effect, EffectStack},
    generative::{BeamsEffect, ParticlesEffect},
    param::Param,
    post::{DEFAULT_BLOOM_INTENSITY, DEFAULT_BLOOM_THRESHOLD},
    stack_bloom::Bloom,
};
use media_particles::{Beams, Particles};

/// 一份完整的效果栈声明。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData)]
pub struct StackSpec {
    /// 应用顺序即列表顺序；缺省与空列表都是合法的恒等栈。
    #[serde(default)]
    pub effects: Vec<EffectSpec>,
}

/// 栈中的一个算子声明。数值参数都可以写成常量或关键帧轨道。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData)]
#[serde(tag = "kind", rename_all = "kebab-case")]
pub enum EffectSpec {
    Blur {
        amount: Param,
    },
    /// 线性 HDR 物理泛光（成文域转换见 [`crate::contract`]），缺省即
    /// [`crate::DEFAULT_BLOOM_THRESHOLD`] / [`crate::DEFAULT_BLOOM_INTENSITY`]。
    Bloom {
        #[serde(default)]
        threshold: Option<Param>,
        #[serde(default)]
        intensity: Option<Param>,
    },
    Chroma {
        amount: Param,
    },
    /// 定向模糊：沿 `angle` 度把像素抹开 `amount` 个短边比例。
    MotionBlur {
        amount: Param,
        angle: Param,
    },
    Displace {
        amount: Param,
        frequency: Param,
        speed: Param,
    },
    Sweep {
        angle: Param,
        speed: Param,
        width: Param,
        color: String,
        strength: Param,
    },
    Grain {
        strength: Param,
        density: Param,
    },
    /// 色阶量化：每个通道只剩 `levels` 个等距台阶（2..=64）。
    Posterize {
        levels: Param,
    },
    /// 双色调：按显示亮度在 `shadow` 与 `highlight` 两种颜色之间铺色，
    /// `mix` 是与原件的混合比例（0..=1）。
    Duotone {
        shadow: String,
        highlight: String,
        mix: Param,
    },
    /// 马赛克：块边长按短边比例给出（0..=0.5），每块取块内平均色。
    Pixelate {
        size: Param,
    },
    /// 描边：按亮度梯度把边缘混成 `color`，`amount` 与 `threshold` 都是 0..=1。
    Outline {
        amount: Param,
        threshold: Param,
        color: String,
    },
    /// 锐化：把原图与一次盒模糊的差按 `amount`（0..=1）加回去，
    /// `radius` 是低频半径（短边比例 0..=0.05）。
    Sharpen {
        amount: Param,
        radius: Param,
    },
    /// 半调网点：`size` 是单元格边长（短边比例 0.005..=0.05），`angle` 是
    /// 网格角度，`ink` 与 `paper` 分别是网点与底色。
    Halftone {
        size: Param,
        angle: Param,
        ink: String,
        paper: String,
    },
    /// 万花筒：`count` 个扇区（2..=16）镜像折叠，`angle` 旋转整个折叠。
    Kaleidoscope {
        count: u32,
        angle: Param,
    },
    /// 暗角：`radius` 之外开始混向 `color`，`softness` 是过渡宽度，两者都是 0..=1。
    Vignette {
        radius: Param,
        softness: Param,
        color: String,
    },
    Particles {
        count: u32,
        seed: u32,
        color: String,
        size: Param,
        speed: Param,
        drift: Param,
        twinkle: Param,
    },
    Beams {
        count: u32,
        seed: u32,
        color: String,
        #[serde(default)]
        origin: Option<[Param; 2]>,
        #[serde(default)]
        strength: Option<Param>,
        #[serde(default)]
        sway: Option<Param>,
    },
}

impl StackSpec {
    /// 解析并校验一份栈 JSON。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let value = data_text_json::data::parse_data(json).map_err(|e| Error::invalid_input(format!("stack json: {e}")))?;
        Self::from_data(&value).map_err(|e| Error::invalid_input(format!("stack json: {e}")))
    }

    /// 在 `seconds` 时刻编译：每个参数轨道先采样成常数，再校验参数域。
    ///
    /// 同一份声明在不同时刻编译出的栈只差参数值，算子顺序与缺省值都不变。
    pub fn compile_at(&self, seconds: f32) -> Result<EffectStack, Error> {
        let mut stack = EffectStack::new();
        for spec in &self.effects {
            stack = stack.push_boxed(spec.to_effect(seconds)?);
        }
        Ok(stack)
    }

    /// 编译静态栈；带轨道时等价于 [`StackSpec::compile_at`] 的 `0.0` 时刻。
    pub fn compile(&self) -> Result<EffectStack, Error> {
        self.compile_at(0.0)
    }
}

impl EffectSpec {
    /// 校验参数域并在 `seconds` 时刻构造算子。
    pub fn to_effect(&self, seconds: f32) -> Result<Box<dyn Effect>, Error> {
        match self {
            Self::Blur { amount } => {
                let amount = param_in_range("blur", "amount", amount, 0.0, 1.0, seconds)?;
                Ok(Box::new(Blur::new(amount)))
            }
            Self::Bloom { threshold, intensity } => {
                // HDR 能量域：阈值与强度都是线性语义，0..=4 覆盖上转换后
                // 显示白（2.0）的两倍；超过可达能量的阈值只是不发光，但
                // 视为可疑输入仍拒绝。缺省用物理路径的默认常数。
                let threshold = match threshold {
                    Some(value) => param_in_range_energy("bloom", "threshold", value, seconds)?,
                    None => DEFAULT_BLOOM_THRESHOLD,
                };
                let intensity = match intensity {
                    Some(value) => param_in_range_energy("bloom", "intensity", value, seconds)?,
                    None => DEFAULT_BLOOM_INTENSITY,
                };
                Ok(Box::new(Bloom::new(threshold, intensity)))
            }
            Self::Chroma { amount } => {
                let amount = param_in_range("chroma", "amount", amount, 0.0, 0.1, seconds)?;
                Ok(Box::new(Chroma::new(amount)))
            }
            Self::MotionBlur { amount, angle } => {
                let amount = param_in_range("motion-blur", "amount", amount, 0.0, 1.0, seconds)?;
                let angle = param_finite("motion-blur", "angle", angle, seconds)?;
                Ok(Box::new(MotionBlur::new(amount, angle)))
            }
            Self::Displace { amount, frequency, speed } => {
                let amount = param_in_range("displace", "amount", amount, 0.0, 0.05, seconds)?;
                let frequency = param_finite("displace", "frequency", frequency, seconds)?;
                let speed = param_finite("displace", "speed", speed, seconds)?;
                Ok(Box::new(Displace::new(amount, frequency, speed)))
            }
            Self::Sweep { angle, speed, width, color, strength } => {
                let angle = param_finite("sweep", "angle", angle, seconds)?;
                let speed = param_finite("sweep", "speed", speed, seconds)?;
                let width = param_in_range("sweep", "width", width, 0.005, 1.0, seconds)?;
                let color = parse_color("sweep", color)?;
                let strength = param_in_range("sweep", "strength", strength, 0.0, 4.0, seconds)?;
                Ok(Box::new(Sweep::new(angle, speed, width, color, strength)))
            }
            Self::Grain { strength, density } => {
                let strength = param_in_range("grain", "strength", strength, 0.0, 1.0, seconds)?;
                let density = param_in_range("grain", "density", density, 0.0, f32::INFINITY, seconds)?;
                Ok(Box::new(Grain::new(strength, density)))
            }
            Self::Posterize { levels } => {
                let levels = param_in_range("posterize", "levels", levels, 2.0, 64.0, seconds)?;
                Ok(Box::new(Posterize::new(levels)))
            }
            Self::Duotone { shadow, highlight, mix } => {
                let shadow = parse_color("duotone", shadow)?;
                let highlight = parse_color("duotone", highlight)?;
                let mix = param_in_range("duotone", "mix", mix, 0.0, 1.0, seconds)?;
                Ok(Box::new(Duotone::new(shadow, highlight, mix)))
            }
            Self::Pixelate { size } => {
                let size = param_in_range("pixelate", "size", size, 0.0, 0.5, seconds)?;
                Ok(Box::new(Pixelate::new(size)))
            }
            Self::Outline { amount, threshold, color } => {
                let amount = param_in_range("outline", "amount", amount, 0.0, 1.0, seconds)?;
                let threshold = param_in_range("outline", "threshold", threshold, 0.0, 1.0, seconds)?;
                let color = parse_color("outline", color)?;
                Ok(Box::new(Outline::new(amount, threshold, color)))
            }
            Self::Sharpen { amount, radius } => {
                let amount = param_in_range("sharpen", "amount", amount, 0.0, 1.0, seconds)?;
                let radius = param_in_range("sharpen", "radius", radius, 0.0, 0.05, seconds)?;
                Ok(Box::new(Sharpen::new(amount, radius)))
            }
            Self::Halftone { size, angle, ink, paper } => {
                let size = param_in_range("halftone", "size", size, 0.005, 0.05, seconds)?;
                let angle = param_finite("halftone", "angle", angle, seconds)?;
                let ink = parse_color("halftone", ink)?;
                let paper = parse_color("halftone", paper)?;
                Ok(Box::new(Halftone::new(size, angle, ink, paper)))
            }
            Self::Kaleidoscope { count, angle } => {
                let count = *count;
                if !(2..=16).contains(&count) {
                    return Err(Error::invalid_input(format!("kaleidoscope count {count} outside 2..=16")));
                }
                let angle = param_finite("kaleidoscope", "angle", angle, seconds)?;
                Ok(Box::new(Kaleidoscope::new(count, angle)))
            }
            Self::Vignette { radius, softness, color } => {
                let radius = param_in_range("vignette", "radius", radius, 0.0, 1.0, seconds)?;
                let softness = param_in_range("vignette", "softness", softness, 0.0, 1.0, seconds)?;
                let color = parse_color("vignette", color)?;
                Ok(Box::new(Vignette::new(radius, softness, color)))
            }
            Self::Particles { count, seed, color, size, speed, drift, twinkle } => {
                let color = parse_color("particles", color)?;
                let size = param_in_range("particles", "size", size, 0.0005, 0.05, seconds)?;
                let speed = param_finite("particles", "speed", speed, seconds)?;
                let drift = param_finite("particles", "drift", drift, seconds)?;
                let twinkle = param_in_range("particles", "twinkle", twinkle, 0.0, 1.0, seconds)?;
                Ok(Box::new(ParticlesEffect(Particles { count: *count, seed: *seed, color, size, speed, drift, twinkle })))
            }
            Self::Beams { count, seed, color, origin, strength, sway } => {
                let color = parse_color("beams", color)?;
                let origin = match origin {
                    Some([x, y]) => {
                        [param_in_range("beams", "origin.x", x, 0.0, 1.0, seconds)?, param_in_range("beams", "origin.y", y, 0.0, 1.0, seconds)?]
                    }
                    None => [0.5, 0.28],
                };
                let strength = match strength {
                    Some(value) => param_finite("beams", "strength", value, seconds)?,
                    None => 0.35,
                };
                let sway = match sway {
                    Some(value) => param_finite("beams", "sway", value, seconds)?,
                    None => 6.0,
                };
                Ok(Box::new(BeamsEffect(Beams { count: *count, seed: *seed, color, origin, strength, sway })))
            }
        }
    }
}

/// 参数在 `seconds` 时刻的数值，且落在 `min..=max` 内。
///
/// 常量只查一次；轨道逐帧检查全部关键帧，关键帧都在区间内时插值也不会越界。
fn param_in_range(op: &str, param: &str, value: &Param, min: f32, max: f32, seconds: f32) -> Result<f32, Error> {
    value.check_keys(|sample| {
        in_range(op, param, sample, min, max)?;
        Ok(())
    })?;
    value.sample(seconds)
}

/// 只要求有限的参数，关键帧与采样值都查。
fn param_finite(op: &str, param: &str, value: &Param, seconds: f32) -> Result<f32, Error> {
    value.check_keys(|sample| {
        finite(op, param, sample)?;
        Ok(())
    })?;
    value.sample(seconds)
}

/// 线性 HDR 能量参数：声明面用 f32 轨道，算子侧仍是 f64。
fn param_in_range_energy(op: &str, param: &str, value: &Param, seconds: f32) -> Result<f64, Error> {
    value.check_keys(|sample| {
        in_range_f64(op, param, f64::from(sample), 0.0, 4.0)?;
        Ok(())
    })?;
    Ok(f64::from(value.sample(seconds)?))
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::param::ParamKey;
    use geometry_motion::Ease;

    fn from_json<T: data_model::FromData>(json: &str) -> Result<T, data_model::DataError> {
        let value = data_text_json::data::parse_data(json).map_err(|error| data_model::DataError::new(error.to_string()))?;
        T::from_data(&value)
    }

    #[test]
    fn a_constant_stack_compiles_the_same_at_every_moment() {
        let spec = StackSpec::from_json(r#"{"effects":[{"kind":"blur","amount":0.25}]}"#).unwrap();
        assert_eq!(spec.compile().unwrap().names(), vec!["blur"]);
        assert_eq!(spec.compile_at(7.5).unwrap().names(), vec!["blur"]);
    }

    #[test]
    fn a_keyed_parameter_is_sampled_before_compiling() {
        let spec =
            StackSpec::from_json(r#"{"effects":[{"kind":"blur","amount":{"keys":[{"at":0,"value":0},{"at":2,"value":0.5}]}}]}"#).unwrap();
        assert_eq!(spec.compile_at(0.0).unwrap().names(), vec!["blur"]);
        assert_eq!(spec.compile_at(2.0).unwrap().names(), vec!["blur"]);
        assert_eq!(spec.compile_at(99.0).unwrap().names(), vec!["blur"], "末帧之后保持末值");
    }

    #[test]
    fn an_out_of_domain_key_is_rejected_even_when_the_sampled_value_is_legal() {
        let spec = StackSpec {
            effects: vec![EffectSpec::Blur {
                amount: Param::keys(vec![
                    ParamKey { at: 0.0, value: 0.1, ease: Ease::Linear },
                    ParamKey { at: 1.0, value: 3.0, ease: Ease::Linear },
                ]),
            }],
        };
        let error = spec.compile_at(0.0).err().unwrap();
        assert!(error.message.contains("blur.amount"), "{error}");
        assert!(error.message.contains("key 1"), "{error}");
    }

    #[test]
    fn a_keyed_bloom_parameter_stays_in_the_energy_domain() {
        let spec =
            StackSpec { effects: vec![EffectSpec::Bloom { threshold: Some(Param::constant(1.25)), intensity: Some(Param::constant(0.4)) }] };
        assert_eq!(spec.compile().unwrap().names(), vec!["bloom"]);
        let over = StackSpec { effects: vec![EffectSpec::Bloom { threshold: None, intensity: Some(Param::constant(9.0)) }] };
        assert!(over.compile().err().unwrap().message.contains("bloom.intensity"));
    }

    #[test]
    fn the_wire_keeps_bare_numbers_and_accepts_tracks() {
        let bare: StackSpec = from_json(r#"{"effects":[{"kind":"chroma","amount":0.02}]}"#).unwrap();
        assert!(bare.compile().is_ok());
        let keyed: StackSpec = from_json(
            r##"{"effects":[{"kind":"beams","count":3,"seed":2,"color":"#ffffff","origin":[{"keys":[{"at":0,"value":0.2}]},0.5]}]}"##,
        )
        .unwrap();
        assert!(keyed.compile().is_ok());
        let echoed = data_text_json::data::to_json_string(&data_model::ToData::to_data(&bare)).unwrap();
        assert!(echoed.contains("\"amount\":0.02"), "{echoed}");
    }

    #[test]
    fn a_motion_blur_declaration_compiles_and_checks_its_range() {
        let spec: StackSpec = from_json(r#"{"effects":[{"kind":"motion-blur","amount":0.5,"angle":30.0}]}"#).unwrap();
        let stack = spec.compile().unwrap();
        assert_eq!(stack.names(), ["motion-blur"]);

        let keyed: StackSpec = from_json(
            r#"{"effects":[{"kind":"motion-blur","amount":{"keys":[{"at":0,"value":0.1},{"at":1,"value":0.9}]},"angle":90.0}]}"#,
        )
        .unwrap();
        assert!(keyed.compile_at(0.5).is_ok(), "轨道中段也能编译");

        let over: StackSpec = from_json(r#"{"effects":[{"kind":"motion-blur","amount":1.5,"angle":0.0}]}"#).unwrap();
        assert!(over.compile().err().expect("越界被拒").message.contains("motion-blur"));
    }

    #[test]
    fn a_stylize_declaration_compiles_and_checks_its_range() {
        let spec: StackSpec = from_json(
            r##"{"effects":[{"kind":"posterize","levels":4},{"kind":"duotone","shadow":"#101020","highlight":"#f0c878","mix":0.8}]}"##,
        )
        .unwrap();
        assert_eq!(spec.compile().unwrap().names(), ["posterize", "duotone"]);
        let keyed: StackSpec =
            from_json(r#"{"effects":[{"kind":"posterize","levels":{"keys":[{"at":0,"value":2},{"at":1,"value":16}]}}]}"#).unwrap();
        assert!(keyed.compile_at(0.5).is_ok(), "轨道中段也能编译");
        for bad in [
            r#"{"effects":[{"kind":"posterize","levels":1}]}"#,
            r#"{"effects":[{"kind":"posterize","levels":65}]}"#,
            r##"{"effects":[{"kind":"duotone","shadow":"#101020","highlight":"#f0c878","mix":1.5}]}"##,
            r##"{"effects":[{"kind":"duotone","shadow":"not-a-color","highlight":"#f0c878","mix":0.5}]}"##,
        ] {
            let spec: StackSpec = from_json(bad).unwrap_or_else(|error| panic!("{bad}: {error}"));
            assert!(spec.compile().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_pixelate_and_outline_declaration_compiles_and_checks_its_range() {
        let spec: StackSpec = from_json(
            r##"{"effects":[{"kind":"pixelate","size":0.05},{"kind":"outline","amount":0.8,"threshold":0.2,"color":"#ff2200"}]}"##,
        )
        .unwrap();
        assert_eq!(spec.compile().unwrap().names(), ["pixelate", "outline"]);
        let keyed: StackSpec =
            from_json(r#"{"effects":[{"kind":"pixelate","size":{"keys":[{"at":0,"value":0.0},{"at":1,"value":0.2}]}}]}"#).unwrap();
        assert!(keyed.compile_at(0.5).is_ok(), "轨道中段也能编译");
        for bad in [
            r#"{"effects":[{"kind":"pixelate","size":0.9}]}"#,
            r##"{"effects":[{"kind":"outline","amount":1.2,"threshold":0.1,"color":"#ffffff"}]}"##,
            r##"{"effects":[{"kind":"outline","amount":0.5,"threshold":1.5,"color":"#ffffff"}]}"##,
            r##"{"effects":[{"kind":"outline","amount":0.5,"threshold":0.1,"color":"not-a-color"}]}"##,
        ] {
            let spec: StackSpec = from_json(bad).unwrap_or_else(|error| panic!("{bad}: {error}"));
            assert!(spec.compile().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_sharpen_declaration_compiles_and_checks_its_range() {
        let spec: StackSpec = from_json(r#"{"effects":[{"kind":"sharpen","amount":0.6,"radius":0.02}]}"#).unwrap();
        assert_eq!(spec.compile().unwrap().names(), ["sharpen"]);
        let keyed: StackSpec = from_json(
            r#"{"effects":[{"kind":"sharpen","amount":{"keys":[{"at":0,"value":0.0},{"at":1,"value":1.0}]},"radius":0.01}]}"#,
        )
        .unwrap();
        assert!(keyed.compile_at(0.5).is_ok(), "轨道中段也能编译");
        for bad in
            [r#"{"effects":[{"kind":"sharpen","amount":1.5,"radius":0.01}]}"#, r#"{"effects":[{"kind":"sharpen","amount":0.5,"radius":0.5}]}"#]
        {
            let spec: StackSpec = from_json(bad).unwrap_or_else(|error| panic!("{bad}: {error}"));
            assert!(spec.compile().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_halftone_declaration_compiles_and_checks_its_range() {
        let spec: StackSpec =
            from_json(r##"{"effects":[{"kind":"halftone","size":0.02,"angle":45.0,"ink":"#112233","paper":"#ffffff"}]}"##).unwrap();
        assert_eq!(spec.compile().unwrap().names(), ["halftone"]);
        let keyed: StackSpec = from_json(
            r##"{"effects":[{"kind":"halftone","size":{"keys":[{"at":0,"value":0.01},{"at":1,"value":0.05}]},"angle":0.0,"ink":"#000000","paper":"#ffffff"}]}"##,
        )
        .unwrap();
        assert!(keyed.compile_at(0.5).is_ok(), "轨道中段也能编译");
        for bad in [
            r##"{"effects":[{"kind":"halftone","size":0.2,"angle":0.0,"ink":"#000000","paper":"#ffffff"}]}"##,
            r##"{"effects":[{"kind":"halftone","size":0.02,"angle":0.0,"ink":"nope","paper":"#ffffff"}]}"##,
            r##"{"effects":[{"kind":"halftone","size":0.02,"angle":0.0,"ink":"#000000","paper":"nope"}]}"##,
        ] {
            let spec: StackSpec = from_json(bad).unwrap_or_else(|error| panic!("{bad}: {error}"));
            assert!(spec.compile().is_err(), "{bad}");
        }
    }

    #[test]
    fn a_kaleidoscope_declaration_compiles_and_checks_its_range() {
        let spec: StackSpec = from_json(r#"{"effects":[{"kind":"kaleidoscope","count":6,"angle":30.0}]}"#).unwrap();
        assert_eq!(spec.compile().unwrap().names(), ["kaleidoscope"]);
        let keyed: StackSpec = from_json(
            r#"{"effects":[{"kind":"kaleidoscope","count":4,"angle":{"keys":[{"at":0,"value":0.0},{"at":1,"value":90.0}]}}]}"#,
        )
        .unwrap();
        assert!(keyed.compile_at(0.5).is_ok(), "轨道中段也能编译");
        for bad in [
            r#"{"effects":[{"kind":"kaleidoscope","count":1,"angle":0.0}]}"#,
            r#"{"effects":[{"kind":"kaleidoscope","count":20,"angle":0.0}]}"#,
        ] {
            let spec: StackSpec = from_json(bad).unwrap_or_else(|error| panic!("{bad}: {error}"));
            assert!(spec.compile().is_err(), "{bad}");
        }
    }
}
