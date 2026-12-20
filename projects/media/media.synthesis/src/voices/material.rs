//! 材质拟音：接触声按材质换分音比例、余响长度与噪声亮度。
//!
//! 只有显式声明了 `material` 的 `impact` / `tick` 走这里，未声明的仍走家族
//! 原波形，所以旧工程与黄金样本逐字节不变。分音比刻意取非整数（金属 2.76、
//! 玻璃 3.51），整数倍会听成同一个音高的谐波，而不是另一种材料。

use std::f32::consts::TAU;

use media_digital_signal_processing::{Biquad, Rng, env_ad, glide};

use crate::spec::{Material, SfxSpec};

/// 一种材质的接触参数。
struct Profile {
    /// 三个共振分音对基频的比值。
    partials: [f32; 3],
    /// 三个分音的相对电平。
    gains: [f32; 3],
    /// 分音余响占事件时长的比例。
    ring: f32,
    /// 噪声低通截止（赫兹），再按亮度整体缩放。
    cutoff: f32,
    /// 噪声衰减（秒）。
    noise: f32,
    /// 噪声相对电平。
    breath: f32,
}

/// 材质参数表；`neutral` 不在这里，直接回落到家族原波形。
fn profile(material: Material) -> Option<Profile> {
    Some(match material {
        Material::Neutral => return None,
        Material::Wood => {
            Profile { partials: [1.0, 2.32, 4.25], gains: [1.0, 0.35, 0.12], ring: 0.18, cutoff: 2_400.0, noise: 0.03, breath: 0.5 }
        }
        Material::Metal => {
            Profile { partials: [1.0, 2.76, 5.40], gains: [1.0, 0.6, 0.35], ring: 0.9, cutoff: 7_200.0, noise: 0.02, breath: 0.35 }
        }
        Material::Glass => {
            Profile { partials: [1.0, 3.51, 7.13], gains: [0.8, 0.5, 0.3], ring: 0.5, cutoff: 9_500.0, noise: 0.012, breath: 0.45 }
        }
        Material::Stone => {
            Profile { partials: [1.0, 1.58, 2.44], gains: [1.0, 0.22, 0.08], ring: 0.12, cutoff: 1_400.0, noise: 0.025, breath: 0.4 }
        }
        Material::Cloth => Profile { partials: [1.0, 1.0, 1.0], gains: [0.0, 0.0, 0.0], ring: 0.06, cutoff: 900.0, noise: 0.12, breath: 1.0 },
        Material::Water => Profile { partials: [1.0, 2.1, 3.7], gains: [0.5, 0.25, 0.1], ring: 0.1, cutoff: 5_200.0, noise: 0.16, breath: 1.2 },
        Material::Paper => {
            Profile { partials: [1.0, 3.0, 6.0], gains: [0.3, 0.15, 0.05], ring: 0.02, cutoff: 11_000.0, noise: 0.05, breath: 0.9 }
        }
    })
}

/// 接触声：低频体加三个材质分音，再叠一段按材质变亮变干的噪声。
///
/// `base` 是体与分音的起始频率（已含 `pitch`），`scale` 把事件时长换算成接触
/// 时长（`tick` 用短版）。`neutral` 返回 `None`，调用方继续走家族原波形。
pub(crate) fn contact(spec: &SfxSpec, sample_rate: f32, frames: usize, material: Material, base: f32, scale: f32) -> Option<Vec<f32>> {
    let profile = profile(material)?;
    let duration = spec.duration.max(0.01);
    let mut rng = Rng::new(spec.seed);
    let ring = (duration * profile.ring * scale).max(0.003);
    let mut low = Biquad::low_pass((profile.cutoff * (0.4 + spec.brightness)).max(200.0), 0.8, sample_rate);
    let mut phases = [0.0_f32; 3];
    let mut phase = 0.0_f32;
    let mut out = Vec::with_capacity(frames);
    for i in 0..frames {
        let t = i as f32 / sample_rate;
        let mut partial = 0.0;
        for (slot, ratio) in profile.partials.iter().enumerate() {
            phases[slot] = (phases[slot] + TAU * base * ratio / sample_rate) % TAU;
            partial += phases[slot].sin() * profile.gains[slot] * env_ad(t, 0.001, ring);
        }
        let frequency = glide(t, duration, base, base * 0.3);
        phase = (phase + TAU * frequency / sample_rate) % TAU;
        let body = phase.sin() * env_ad(t, 0.002, duration * 0.55);
        let noise = low.process(rng.bipolar()) * env_ad(t, 0.001, profile.noise * scale) * profile.breath * (0.2 + 0.8 * spec.brightness);
        out.push(body * 0.85 + partial * 0.45 + noise * 0.7);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{spec::Family, voices::render};

    const RATE: f32 = 44_100.0;

    fn impact(material: Material) -> Vec<[f32; 2]> {
        let mut spec = SfxSpec::new(Family::Impact, 0.4);
        spec.material = Some(material);
        render(&spec, RATE).expect("valid")
    }

    #[test]
    fn no_material_keeps_the_family_waveform() {
        let plain = render(&SfxSpec::new(Family::Impact, 0.4), RATE).expect("valid");
        assert_eq!(impact(Material::Neutral), plain);
        let tick = render(&SfxSpec::new(Family::Tick, 0.1), RATE).expect("valid");
        let mut neutral = SfxSpec::new(Family::Tick, 0.1);
        neutral.material = Some(Material::Neutral);
        assert_eq!(render(&neutral, RATE).expect("valid"), tick);
    }

    #[test]
    fn every_material_sounds_different() {
        let cases = [Material::Wood, Material::Metal, Material::Glass, Material::Stone, Material::Cloth, Material::Water, Material::Paper];
        let rendered: Vec<_> = cases.iter().map(|material| impact(*material)).collect();
        for (index, left) in rendered.iter().enumerate() {
            assert!(left.iter().flatten().any(|sample| sample.abs() > 0.01), "{} is silent", cases[index].as_str());
            for (other, right) in rendered.iter().enumerate().skip(index + 1) {
                assert_ne!(left, right, "{} and {} render the same samples", cases[index].as_str(), cases[other].as_str());
            }
        }
    }

    #[test]
    fn metal_rings_longer_than_wood() {
        let tail = |frames: &[[f32; 2]]| -> f32 { frames[(0.15 * RATE) as usize..].iter().map(|frame| frame[0] * frame[0]).sum() };
        let metal = tail(&impact(Material::Metal));
        let wood = tail(&impact(Material::Wood));
        assert!(metal > wood * 4.0, "metal tail {metal} vs wood tail {wood}");
    }

    #[test]
    fn glass_is_brighter_than_stone() {
        // 一阶差分的能量占比近似亮度，避免在这里引入频谱分析。
        let detail = |frames: &[[f32; 2]]| -> f32 {
            let diff: f32 = frames.windows(2).map(|pair| (pair[1][0] - pair[0][0]).powi(2)).sum();
            diff / frames.iter().map(|frame| frame[0] * frame[0]).sum::<f32>()
        };
        assert!(detail(&impact(Material::Glass)) > detail(&impact(Material::Stone)) * 2.0);
    }

    #[test]
    fn tick_takes_materials_and_other_families_are_rejected() {
        let plain = render(&SfxSpec::new(Family::Tick, 0.1), RATE).expect("valid");
        let mut metal = SfxSpec::new(Family::Tick, 0.1);
        metal.material = Some(Material::Metal);
        let rendered = render(&metal, RATE).expect("valid");
        assert_eq!(rendered.len(), plain.len(), "材质不改时长");
        assert_ne!(rendered, plain);
        let mut whoosh = SfxSpec::new(Family::Whoosh, 0.3);
        whoosh.material = Some(Material::Metal);
        let error = render(&whoosh, RATE).expect_err("material only applies to contact families");
        assert_eq!(error.code(), "invalid_input");
        assert!(error.to_string().contains("impact or tick"), "{error}");
    }

    #[test]
    fn the_material_name_round_trips_and_stays_off_the_wire_by_default() {
        for material in Material::ALL {
            assert_eq!(Material::parse(material.as_str()), Some(material));
        }
        assert_eq!(Material::parse("METAL"), None);
        let mut spec = SfxSpec::new(Family::Impact, 0.4);
        let plain_json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&spec)).expect("json");
        assert!(!plain_json.contains("material"), "缺省材质不落字段");
        spec.material = Some(Material::Glass);
        let json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&spec)).expect("json");
        assert!(json.contains("\"material\":\"glass\""), "{json}");
        let value = data_text_json::data::parse_data(&json).expect("read back");
        let read = <SfxSpec as data_model::FromData>::from_data(&value).expect("read back");
        assert_eq!(read, spec);
    }
}
