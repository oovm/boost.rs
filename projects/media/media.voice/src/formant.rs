//! GOLF 风格人声合成引擎：LF 声门流波表 + 级联全极点声道 + 谐波/噪声模型。
//!
//! 相对旧版「锯齿波 + 并联带通」的本质改进（GOLF, Yu & Fazekas 2024）：
//! - 激励源：LF 模型单参数 `R_d` 波表（真实声门脉冲频谱倾斜与闭合峰）；
//! - 声道：共振峰极点 → 级联 2 极点全极点 IIR（共振峰相互作用真实存在）；
//! - 气声：谐波 + 噪声模型，噪声经同一声道滤波（GOLF §3.1）。
//!
//! 一首歌是一条连续发声链，不是若干独立音块：
//! - 声道滤波器跨音节保留状态，只在相邻元音之间做共振峰过渡（协同发音），
//!   禁止每音节重建滤波器（那会在接缝处产生爆音）；
//! - 声门相位跨音节连续推进，颤音相位按整曲时间计算，不在每个音符重置；
//! - 包络只在整曲首尾做淡入淡出，音节之间保持连音；
//! - 响度合同是固定的源增益 × `volume`（不做整曲峰值归一化——那会让前段
//! 输出依赖后段内容）。
//!
//! 全部确定性：同 spec+seed 字节级复现。

use crate::{
    lf::GlottalTables,
    spec::{Coda, Onset, Syllable, VoiceSpec},
    tract::AllPole,
};
use media_digital_signal_processing::Rng;
use media_types::Error;

/// 每个共振峰的固定带宽（Hz）。
const FORMANT_BANDWIDTH: f32 = 90.0;
/// 相邻音节之间的共振峰过渡长度（秒）；起音类 `Onset::R/W/Y` 用滑音起点。
const TRANSITION_SECONDS: f32 = 0.06;
/// 起音前导结束时的短淡入（秒），避免前导与元音接缝处的阶跃。
const LEAD_FADE_SECONDS: f32 = 0.006;
/// 共振峰过渡期间更新滤波器系数的样本间隔。
const FORMANT_UPDATE_INTERVAL: usize = 16;
/// 起音事件（擦音/爆音/鼻音）相对元音声道的固定电平。
///
/// 噪声激励与 LF 激励的能量分布不同，直接沿用单位峰值增益会让擦音比
/// 元音高出约 20 倍；用固定系数把起音压到元音以下，符合语音里辅音
/// 弱于元音的实际关系，也避免依赖整曲峰值归一。
const ONSET_LEVEL: f32 = 0.03;
/// 整曲首尾包络（秒）。
const ATTACK_SECONDS: f32 = 0.015;
const RELEASE_SECONDS: f32 = 0.045;
/// 鼻音韵尾长度（秒）；短音符按剩余时值缩短，元音至少留一个样本。
const CODA_SECONDS: f32 = 0.14;
/// 鼻音韵尾相对元音的电平。
///
/// 鼻腔耦合会泄掉一部分口腔辐射能量，实测鼻音比同增益的元音弱；峰值归一只
/// 保证滤波器增益一致，不保证辐射功率一致，所以这里显式降一档，而不是让
/// 「ん」唱得比「あ」响。
const CODA_LEVEL: f32 = 0.7;
/// 固定输出增益：LF 表按周期单位能量构造、声道按**峰值**响应归一，此常量
/// 把中性元音放在中等电平（实测峰值约 0.2–0.3）；`volume` 只做线性缩放，
/// 不对整曲峰值再归一。
const OUTPUT_GAIN: f32 = 12.0;

/// 渲染为立体声 f32（双声道同相；与 `media.synthesis` 合同一致）。
pub fn render(spec: &VoiceSpec, sample_rate: f32) -> Result<Vec<[f32; 2]>, Error> {
    spec.validate()?;
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return Err(Error::invalid_input(format!("voice: sample rate {sample_rate} must be positive")));
    }

    let beat_seconds = 60.0 / spec.tempo_bpm;
    let frames = |beats: f32| ((beats * beat_seconds * sample_rate).round() as usize).max(1);
    // 段落覆盖只改声明过的段落；没有段落时走原来的整首速率，旧歌逐字节不变。
    let lengths: Vec<usize> = if spec.sections.is_empty() {
        spec.syllables.iter().map(|syllable| frames(syllable.beats)).collect()
    }
    else {
        spec.syllables
            .iter()
            .enumerate()
            .map(|(index, syllable)| ((syllable.beats * 60.0 / spec.tempo_at(index) * sample_rate).round() as usize).max(1))
            .collect()
    };
    // 换气是纯静音：它只把后面的音节推后，不参与发声状态。
    let rests: Vec<usize> = (0..=spec.syllables.len())
        .map(|position| {
            let beats = spec.rest_beats_before(position);
            if spec.sections.is_empty() {
                (beats * beat_seconds * sample_rate).round() as usize
            }
            else {
                (beats * 60.0 / spec.tempo_at(position) * sample_rate).round() as usize
            }
        })
        .collect();
    let total: usize = lengths.iter().sum::<usize>() + rests.iter().sum::<usize>();

    let first_formants = spec.syllables[0].vowel.formants();
    let scale = spec.formant_scale;
    let mut engine = Engine {
        spec,
        sample_rate,
        scale,
        tables: GlottalTables::new(),
        rng: Rng::new(spec.seed),
        phase: 0.0,
        tract: AllPole::from_formants(&pairs(first_formants, scale), sample_rate),
        tract_gain: 1.0,
        formants: first_formants,
        attack: (ATTACK_SECONDS * sample_rate).round() as usize,
        release: (RELEASE_SECONDS * sample_rate).round() as usize,
    };
    engine.tract_gain = engine.tract.peak_gain(sample_rate);

    let mut mono = vec![0.0_f32; total];
    let mut cursor = rests[0];
    for (index, syllable) in spec.syllables.iter().enumerate() {
        if !spec.sections.is_empty() {
            engine.scale = spec.formant_scale_at(index);
        }
        let length = lengths[index];
        let end = cursor + length;
        engine.note(syllable, &mut mono[cursor..end], cursor, total, index == 0);
        if !spec.sections.is_empty() {
            let volume = spec.volume_at(index);
            for sample in &mut mono[cursor..end] {
                *sample *= volume;
            }
        }
        cursor = end + rests[index + 1];
    }

    // 有段落时每段已经按自己的音量缩放过，这里只乘固定输出增益。
    let gain = if spec.sections.is_empty() { spec.volume * OUTPUT_GAIN } else { OUTPUT_GAIN };
    Ok(mono
        .into_iter()
        .map(|sample| {
            let value = (sample * gain).clamp(-1.0, 1.0);
            [value, value]
        })
        .collect())
}

fn pairs(formants: [f32; 3], scale: f32) -> [(f32, f32); 3] {
    formants.map(|frequency| (frequency * scale, FORMANT_BANDWIDTH))
}

/// 整曲发声状态：一条声门相位、一个声道滤波器、一条随机流。
struct Engine<'a> {
    spec: &'a VoiceSpec,
    sample_rate: f32,
    /// 共振峰缩放：只作用于滤波器中心频率，元音之间的插值仍在原尺度上做。
    scale: f32,
    tables: GlottalTables,
    rng: Rng,
    /// 声门相位，单位「周期」，始终折叠在 `0..1`。
    phase: f32,
    tract: AllPole,
    tract_gain: f32,
    /// 上一个音符结束时的共振峰（协同发音过渡的起点）。
    formants: [f32; 3],
    attack: usize,
    release: usize,
}

impl Engine<'_> {
    fn note(&mut self, syllable: &Syllable, out: &mut [f32], start: usize, total: usize, first: bool) {
        let length = out.len();
        let sample_rate = self.sample_rate;
        let target = syllable.vowel.formants();
        let coda_target = syllable.coda.map(Coda::formants);
        let rd = rd_for(syllable.onset);
        let onset = onset_kind(syllable.onset);

        let lead = match onset {
            OnsetKind::Fricative { .. } => (0.045 * sample_rate).round() as usize,
            OnsetKind::Plosive => (0.030 * sample_rate).round() as usize,
            OnsetKind::Nasal => (0.040 * sample_rate).round() as usize,
            OnsetKind::Glide { .. } | OnsetKind::None => 0,
        }
        .min(length);

        // 韵尾占用音符尾部，但必须落在起音前导之后、且给元音留出样本。
        let coda_len =
            coda_target.map_or(0, |_| ((CODA_SECONDS * sample_rate).round() as usize).min(length.saturating_sub(lead).saturating_sub(1)));
        let coda_start = length - coda_len;

        let mut fricative = match &onset {
            OnsetKind::Fricative { center, bandwidth } => {
                let filter = AllPole::from_formants(&[(*center * self.scale, *bandwidth)], sample_rate);
                let gain = filter.peak_gain(sample_rate);
                Some((filter, gain))
            }
            _ => None,
        };
        let mut nasal = match &onset {
            OnsetKind::Nasal => {
                let filter = AllPole::from_formants(&[(250.0 * self.scale, 100.0), (1000.0 * self.scale, 150.0)], sample_rate);
                let gain = filter.peak_gain(sample_rate);
                Some((filter, gain))
            }
            _ => None,
        };

        // 协同发音：从上一音符的共振峰（或滑音起点）过渡到目标元音。
        let from = match onset {
            OnsetKind::Glide { from } => from,
            _ if first => target,
            _ => self.formants,
        };
        let transition = ((TRANSITION_SECONDS * sample_rate).round() as usize).max(1);
        let glides = from != target;
        if glides {
            self.set_formants(from);
        }
        else {
            self.set_formants(target);
        }
        let mut done = !glides;
        let mut coda_done = coda_len == 0;

        let lead_fade = (LEAD_FADE_SECONDS * sample_rate).round() as usize;
        let note_start_seconds = start as f32 / sample_rate;

        for (index, slot) in out.iter_mut().enumerate() {
            let absolute = start + index;

            // --- 起音前导：擦音/爆音/鼻音 -------------------------------------
            if index < lead {
                *slot = ONSET_LEVEL
                    * match &onset {
                        OnsetKind::Fricative { .. } => {
                            let raw = self.rng.bipolar();
                            let (filter, gain) = fricative.as_mut().expect("fricative filter");
                            filter.process(raw) * *gain
                        }
                        OnsetKind::Plosive => {
                            if index as f32 > 0.022 * sample_rate {
                                self.rng.bipolar()
                            }
                            else {
                                0.0
                            }
                        }
                        OnsetKind::Nasal => {
                            self.phase = (self.phase + syllable.pitch / sample_rate).fract();
                            let source = self.tables.sample(rd, self.phase);
                            let (filter, gain) = nasal.as_mut().expect("nasal filter");
                            filter.process(source) * *gain
                        }
                        OnsetKind::Glide { .. } | OnsetKind::None => 0.0,
                    };
                continue;
            }

            // --- 声道共振峰过渡 -----------------------------------------------
            // 韵尾优先：短音符里元音过渡可能还没跑完，但离开元音进入鼻音是
            // 更近的事实，不能让鼻腔共振被未完成的元音滑音覆盖。
            if index >= coda_start && !coda_done {
                let local = index - coda_start;
                let progress = (local as f32 / transition as f32).min(1.0);
                if local % FORMANT_UPDATE_INTERVAL == 0 || progress >= 1.0 {
                    let nasal = coda_target.expect("韵尾只在存在时才排进来");
                    let blended = [
                        target[0] + (nasal[0] - target[0]) * progress,
                        target[1] + (nasal[1] - target[1]) * progress,
                        target[2] + (nasal[2] - target[2]) * progress,
                    ];
                    self.set_formants(blended);
                }
                if progress >= 1.0 {
                    coda_done = true;
                }
            }
            else if !done {
                let voiced_index = index - lead;
                let progress = (voiced_index as f32 / transition as f32).min(1.0);
                // 每 16 个样本更新一次系数：逐样本换系数会让高 Q 滤波器
                // 在每个样本上重新分配能量，产生远高于稳态电平的瞬态。
                if voiced_index % FORMANT_UPDATE_INTERVAL == 0 || progress >= 1.0 {
                    let blended = [
                        from[0] + (target[0] - from[0]) * progress,
                        from[1] + (target[1] - from[1]) * progress,
                        from[2] + (target[2] - from[2]) * progress,
                    ];
                    self.set_formants(blended);
                }
                if progress >= 1.0 {
                    done = true;
                }
            }

            // --- 颤音：相位跟随整曲时间，深度按音符内延迟渐入 ----------------
            let seconds = absolute as f32 / sample_rate;
            let vibrato = if self.spec.vibrato.depth > 0.0 {
                let since = seconds - note_start_seconds;
                if since > self.spec.vibrato.delay_s {
                    let ramp = ((since - self.spec.vibrato.delay_s) / 0.15).min(1.0);
                    let lfo = (std::f32::consts::TAU * self.spec.vibrato.rate_hz * seconds).sin();
                    self.spec.vibrato.depth * ramp * lfo
                }
                else {
                    0.0
                }
            }
            else {
                0.0
            };

            // --- LF 声门源 + 气声噪声 ------------------------------------------
            self.phase = (self.phase + syllable.pitch * (1.0 + vibrato) / sample_rate).fract();
            let source = self.tables.sample(rd, self.phase);
            let mixed = source + self.rng.bipolar() * self.spec.breath;
            let shaped = self.tract.process(mixed) * self.tract_gain;

            // --- 包络：整曲首尾 + 起音前导接缝 --------------------------------
            let mut envelope = 1.0_f32;
            if absolute < self.attack {
                envelope *= absolute as f32 / self.attack.max(1) as f32;
            }
            let from_end = total - absolute;
            if from_end < self.release {
                envelope *= from_end as f32 / self.release.max(1) as f32;
            }
            if lead > 0 && index - lead < lead_fade {
                envelope *= (index - lead) as f32 / lead_fade.max(1) as f32;
            }
            let level = if index >= coda_start { CODA_LEVEL } else { 1.0 };
            *slot = shaped * envelope * level;
        }

        // 下一音符的协同发音从这个鼻音出发，而不是从元音出发。
        self.formants = coda_target.unwrap_or(target);
    }

    fn set_formants(&mut self, formants: [f32; 3]) {
        self.tract.set_formants(&pairs(formants, self.scale), self.sample_rate);
        self.tract_gain = self.tract.peak_gain(self.sample_rate);
    }
}

/// 音节级 Rd：辅音类决定发声力度（高 R_d = 压喉短开相）。
/// T 爆音起音压得最紧；S/F 擦音段本身是噪声、其后元音偏松。
fn rd_for(onset: Option<Onset>) -> f32 {
    match onset {
        Some(Onset::T) => 2.4,
        Some(Onset::S | Onset::F) => 0.6,
        Some(Onset::N) => 1.2,
        Some(Onset::R | Onset::W | Onset::Y) => 1.5,
        None => 1.5,
    }
}

/// 起音事件：擦音/爆音/鼻音/滑音的声道前导处理。
enum OnsetKind {
    /// 擦音：高频噪声（S 5500 Hz / F 2200 Hz）经声道滤波。
    Fricative { center: f32, bandwidth: f32 },
    /// 爆音：静音 + 宽带 click。
    Plosive,
    /// 鼻音：低通声道（250/1000 Hz 双共振峰）。
    Nasal,
    /// 滑音：共振峰从起始滑入目标。
    Glide { from: [f32; 3] },
    /// 无起音。
    None,
}

fn onset_kind(onset: Option<Onset>) -> OnsetKind {
    match onset {
        Some(Onset::S) => OnsetKind::Fricative { center: 5500.0, bandwidth: 1500.0 },
        Some(Onset::F) => OnsetKind::Fricative { center: 2200.0, bandwidth: 1500.0 },
        Some(Onset::T) => OnsetKind::Plosive,
        Some(Onset::N) => OnsetKind::Nasal,
        Some(Onset::R) => OnsetKind::Glide { from: [350.0, 1100.0, 2400.0] },
        Some(Onset::W) => OnsetKind::Glide { from: [325.0, 850.0, 2350.0] },
        Some(Onset::Y) => OnsetKind::Glide { from: [300.0, 2300.0, 3000.0] },
        None => OnsetKind::None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{Rest, Syllable, Vowel};

    fn note(beats: f32) -> Syllable {
        Syllable { onset: None, vowel: Vowel::A, coda: None, pitch: 220.0, beats }
    }

    #[test]
    fn a_rest_leaves_an_exact_silent_gap() {
        let rate = 8_000.0;
        let mut spec = VoiceSpec::new(vec![note(1.0), note(1.0)]);
        spec.rests = vec![Rest { before: 1, beats: 1.0 }];
        let samples = render(&spec, rate).expect("renders");
        assert_eq!(samples.len(), (spec.duration_seconds() * rate).round() as usize);
        let beat = (0.5 * rate) as usize;
        assert!(samples[beat..beat * 2].iter().all(|frame| *frame == [0.0, 0.0]), "换气是纯静音");
        assert!(samples[..beat].iter().any(|frame| frame[0] != 0.0), "换气之前有声音");
        assert!(samples[beat * 2..].iter().any(|frame| frame[0] != 0.0), "换气之后还有声音");
    }

    #[test]
    fn a_trailing_rest_extends_the_song_and_stays_silent() {
        let spec = VoiceSpec { rests: vec![Rest { before: 1, beats: 1.0 }], ..VoiceSpec::new(vec![note(1.0)]) };
        let samples = render(&spec, 8_000.0).expect("renders");
        assert_eq!(samples.len(), 8_000, "一拍音节加一拍换气是一秒");
        assert!(samples[4_000..].iter().all(|frame| *frame == [0.0, 0.0]), "收尾换气保持静音");
    }

    #[test]
    fn a_section_overrides_its_own_tempo_and_volume() {
        let rate = 8_000.0;
        let mut spec = VoiceSpec::new(vec![note(1.0), note(1.0)]);
        spec.sections = vec![crate::spec::Section { from: 1, tempo_bpm: Some(240.0), volume: Some(0.2), formant_scale: None }];
        let samples = render(&spec, rate).expect("renders");
        assert_eq!(samples.len(), 6_000, "第二段按两倍速只占四分之一秒");
        let first = samples[..4_000].iter().fold(0.0_f32, |peak, frame| peak.max(frame[0].abs()));
        let second = samples[4_000..].iter().fold(0.0_f32, |peak, frame| peak.max(frame[0].abs()));
        assert!(first > 0.05, "第一段照常发声: {first}");
        assert!((second / first - 0.2).abs() < 0.05, "第二段按自己的音量缩小: {} vs {first}", second);
    }
}
