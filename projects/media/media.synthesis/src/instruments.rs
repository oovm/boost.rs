//! 乐器：鼓组与旋律乐器的一次性发声。
//!
//! 与八族音效（[`crate::spec`]）分立：音效描述的是“环境事件”（whoosh、
//! impact、riser），乐器描述的是“可演奏的音符”（底鼓、军鼓、贝斯、铺底）。
//! 两者共用 `media.digital-signal-processing` 的随机流与滤波器，但输入合同不同：乐器有 MIDI 音高、
//! 力度与衰减。
//!
//! 全部为程序化合成：没有采样、没有波表资产、没有学习权重。振荡器用
//! PolyBLEP 带限，拨弦用 Karplus-Strong 延迟线，金属类用非谐波方波堆叠；
//! 同 spec + seed 逐字节复现。

use media_digital_signal_processing::{Biquad, Rng};
use media_types::Error;

mod performance;

/// One target in a sustained stroke. Interpolate pitch in semitones and
/// pressure as a linear fraction, retaining oscillator and envelope state.
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ExpressionPoint {
    /// Seconds from the performed onset.
    pub at: f32,
    /// Absolute MIDI pitch, including fractional semitones.
    pub note: f32,
    /// Relative strength, zero to one.
    #[serde(default = "one")]
    pub pressure: f32,
}

/// 可演奏的乐器。前九个是鼓组，后面是旋律乐器。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Instrument {
    Kick,
    Snare,
    Clap,
    HatClosed,
    HatOpen,
    Tom,
    Rim,
    Shaker,
    Crash,
    Bass,
    Pluck,
    Pad,
    Lead,
    Bell,
    Marimba,
    Keys,
    Strings,
    /// Bow pressure and independent vibrato per player.
    BowedSection,
    /// Struck bronze with independently damped modes.
    BronzeBell,
    /// Felt impact and pitch-swept membrane.
    MembraneKick,
    /// A short pitch scoop into a sustained bass note.
    GlideBass,
    /// A plucked string with velocity-dependent damping.
    FingerPluck,
    /// Three detuned players behind a brightness envelope that settles as the
    /// note sustains, plus a presence peak — the brass "blat".
    BrassSection,
    /// A reed pipe: odd harmonics only over a breath band, with a short
    /// onset scoop and a tone-controlled harmonic tilt.
    ReedPipe,
    /// Two-operator FM bell: an inharmonic modulator collapses its index over
    /// the note, so the attack rings metallic and the tail settles pure.
    FmBell,
}

impl Instrument {
    /// 全部乐器，按鼓组 → 旋律顺序（绑定与 UI 都从这里列能力）。
    pub const ALL: [Self; 25] = [
        Self::Kick,
        Self::Snare,
        Self::Clap,
        Self::HatClosed,
        Self::HatOpen,
        Self::Tom,
        Self::Rim,
        Self::Shaker,
        Self::Crash,
        Self::Bass,
        Self::Pluck,
        Self::Pad,
        Self::Lead,
        Self::Bell,
        Self::Marimba,
        Self::Keys,
        Self::Strings,
        Self::BowedSection,
        Self::BronzeBell,
        Self::MembraneKick,
        Self::GlideBass,
        Self::FingerPluck,
        Self::BrassSection,
        Self::ReedPipe,
        Self::FmBell,
    ];

    /// kebab-case 正式拼写，与 serde tag 一致。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Kick => "kick",
            Self::Snare => "snare",
            Self::Clap => "clap",
            Self::HatClosed => "hat-closed",
            Self::HatOpen => "hat-open",
            Self::Tom => "tom",
            Self::Rim => "rim",
            Self::Shaker => "shaker",
            Self::Crash => "crash",
            Self::Bass => "bass",
            Self::Pluck => "pluck",
            Self::Pad => "pad",
            Self::Lead => "lead",
            Self::Bell => "bell",
            Self::Marimba => "marimba",
            Self::Keys => "keys",
            Self::Strings => "strings",
            Self::BowedSection => "bowed-section",
            Self::BronzeBell => "bronze-bell",
            Self::MembraneKick => "membrane-kick",
            Self::GlideBass => "glide-bass",
            Self::FingerPluck => "finger-pluck",
            Self::BrassSection => "brass-section",
            Self::ReedPipe => "reed-pipe",
            Self::FmBell => "fm-bell",
        }
    }

    /// 解析 kebab-case 名称。
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|instrument| instrument.as_str() == name)
    }

    /// 是否按 MIDI 音高发声（鼓组忽略音高，只做音色微调）。
    #[must_use]
    pub const fn is_pitched(self) -> bool {
        matches!(
            self,
            Self::Bass
                | Self::Pluck
                | Self::Pad
                | Self::Lead
                | Self::Bell
                | Self::Marimba
                | Self::Keys
                | Self::Strings
                | Self::BowedSection
                | Self::BronzeBell
                | Self::GlideBass
                | Self::FingerPluck
                | Self::BrassSection
                | Self::ReedPipe
                | Self::FmBell
        )
    }

    /// 打击类的自然尾音长度（秒），用于节奏型里没有显式时值的音符。
    #[must_use]
    pub const fn natural_duration(self) -> f32 {
        match self {
            Self::Kick | Self::MembraneKick | Self::Tom => 0.45,
            Self::Snare => 0.32,
            Self::Clap => 0.38,
            Self::HatClosed => 0.12,
            Self::HatOpen => 0.55,
            Self::Rim => 0.1,
            Self::Shaker => 0.16,
            Self::Crash => 1.8,
            _ => 0.6,
        }
    }
}

fn default_seed() -> u32 {
    1
}

fn default_note() -> u8 {
    60
}

fn one() -> f32 {
    1.0
}

fn half() -> f32 {
    0.5
}

/// 一次乐器发声。
///
/// `note` 是 MIDI 音高（A4 = 69 = 440 Hz），鼓组忽略音高但保留字段以统一
/// 数据形状；`decay` 控制尾音长短，`tone` 控制亮度，`gain` 是输出电平。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
pub struct InstrumentSpec {
    pub instrument: Instrument,
    #[serde(default = "default_seed")]
    pub seed: u32,
    #[serde(default = "default_note")]
    pub note: u8,
    /// 发声时长（秒）。
    pub duration: f32,
    #[serde(default = "half")]
    pub decay: f32,
    #[serde(default = "half")]
    pub tone: f32,
    #[serde(default = "one")]
    pub gain: f32,
    #[serde(default)]
    pub pan: f32,
    /// 触键力度 0..=1：只改音色与尾音，不改电平也不改时长。
    ///
    /// 缺省不启用，此时波形与引入该字段之前逐字节一致。力度与 `gain` 分工
    /// 明确——`gain` 是轨道电平，力度是演奏表情，两者可以独立变化。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub velocity: Option<f32>,
}

/// MIDI 音高 → 频率（Hz）。
#[must_use]
pub fn midi_to_hz(note: u8) -> f32 {
    440.0 * 2.0_f32.powf((f32::from(note) - 69.0) / 12.0)
}

impl InstrumentSpec {
    /// 以乐器的默认尾音长度为时长构造。
    #[must_use]
    pub fn new(instrument: Instrument, note: u8) -> Self {
        Self {
            instrument,
            seed: 1,
            note,
            duration: if instrument.is_pitched() { 0.6 } else { instrument.natural_duration() },
            decay: 0.5,
            tone: 0.5,
            gain: 1.0,
            pan: 0.0,
            velocity: None,
        }
    }

    /// 参数范围合同：时长、音高、decay/tone/gain 与有限性都显式校验。
    ///
    /// # Errors
    /// 越界或非有限值为 `invalid_input`。
    pub fn validate(&self) -> Result<(), Error> {
        if !self.duration.is_finite() || !(0.02..=8.0).contains(&self.duration) {
            return Err(Error::invalid_input(format!("instrument duration {} must be within 0.02..=8 seconds", self.duration)));
        }
        if !(21..=108).contains(&self.note) {
            return Err(Error::invalid_input(format!("instrument note {} must be within 21..=108", self.note)));
        }
        for (name, value) in [("decay", self.decay), ("tone", self.tone), ("gain", self.gain)] {
            if !value.is_finite() || !(0.0..=1.0).contains(&value) {
                return Err(Error::invalid_input(format!("instrument {name} {value} must be within 0..=1")));
            }
        }
        if !self.pan.is_finite() {
            return Err(Error::invalid_input(format!("instrument pan {} must be finite", self.pan)));
        }
        if let Some(velocity) = self.velocity {
            if !velocity.is_finite() || !(0.0..=1.0).contains(&velocity) {
                return Err(Error::invalid_input(format!("instrument velocity {velocity} must be within 0..=1")));
            }
        }
        Ok(())
    }
}

/// 渲染为立体声 f32。`sample_rate` 是显式输入合同。
///
/// # Errors
/// 越界参数或非法采样率为 `invalid_input`。
pub fn render_instrument(spec: &InstrumentSpec, sample_rate: f32) -> Result<Vec<[f32; 2]>, Error> {
    render_stroke(spec, &[], sample_rate)
}

/// Render a single attack with optional connected pitch and pressure targets.
/// Without targets the original instrument articulation is preserved.
///
/// # Errors
/// Reject unsupported instruments and non-finite, unordered or out-of-range targets.
pub fn render_stroke(spec: &InstrumentSpec, expression: &[ExpressionPoint], sample_rate: f32) -> Result<Vec<[f32; 2]>, Error> {
    let frames = stroke_frame_count(spec, expression, sample_rate)?;
    // 力度只改音色：轻触更暗、尾音更短，电平与时长仍由 `gain` 与 `duration`
    // 决定。`velocity` 为 `None` 时这里原样传下去，所以旧波形逐字节不变。
    let shaped;
    let spec = match spec.velocity {
        Some(velocity) => {
            shaped = InstrumentSpec { tone: spec.tone * (0.5 + 0.5 * velocity), decay: spec.decay * (0.6 + 0.4 * velocity), ..*spec };
            &shaped
        }
        None => spec,
    };
    let mono = match (spec.instrument, expression.is_empty()) {
        (Instrument::BowedSection, false) => performance::bowed(spec, sample_rate, frames, midi_to_hz(spec.note), expression),
        (Instrument::GlideBass, false) => performance::glide_bass(spec, sample_rate, frames, midi_to_hz(spec.note), expression),
        _ => render_mono(spec, sample_rate, frames),
    };
    let (left, right) = media_digital_signal_processing::pan_gains(spec.pan);
    let gain = spec.gain * 0.9;
    Ok(mono
        .into_iter()
        .map(|sample| {
            let value = (sample * gain).clamp(-1.0, 1.0);
            [value * left, value * right]
        })
        .collect())
}

/// Validates a stroke and returns its exact stereo frame count without rendering.
pub fn stroke_frame_count(spec: &InstrumentSpec, expression: &[ExpressionPoint], sample_rate: f32) -> Result<usize, Error> {
    spec.validate()?;
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return Err(Error::invalid_input(format!("instrument sample rate {sample_rate} must be finite and positive")));
    }
    if !expression.is_empty() {
        let mut previous = -1.0;
        for (index, point) in expression.iter().enumerate() {
            if !(0.0..=spec.duration).contains(&point.at)
                || point.at <= previous
                || !(21.0..=108.0).contains(&point.note)
                || !(0.0..=1.0).contains(&point.pressure)
            {
                return Err(Error::invalid_input(format!("invalid expression target {index}: check time, pitch and pressure")));
            }
            previous = point.at;
        }
        if !matches!(spec.instrument, Instrument::BowedSection | Instrument::GlideBass) {
            return Err(Error::invalid_input(format!("{} does not support expression", spec.instrument.as_str())));
        }
    }
    Ok((spec.duration * sample_rate).round().max(1.0) as usize)
}

fn render_mono(spec: &InstrumentSpec, sample_rate: f32, frames: usize) -> Vec<f32> {
    let frequency = midi_to_hz(spec.note);
    match spec.instrument {
        Instrument::Kick => kick(spec, sample_rate, frames),
        Instrument::Snare => snare(spec, sample_rate, frames),
        Instrument::Clap => clap(spec, sample_rate, frames),
        Instrument::HatClosed => hat(spec, sample_rate, frames, 90.0),
        Instrument::HatOpen => hat(spec, sample_rate, frames, 9.0),
        Instrument::Tom => tom(spec, sample_rate, frames, frequency),
        Instrument::Rim => rim(spec, sample_rate, frames),
        Instrument::Shaker => shaker(spec, sample_rate, frames),
        Instrument::Crash => crash(spec, sample_rate, frames),
        Instrument::Bass => bass(spec, sample_rate, frames, frequency),
        Instrument::Pluck => pluck(spec, sample_rate, frames, frequency),
        Instrument::Pad => pad(spec, sample_rate, frames, frequency),
        Instrument::Lead => lead(spec, sample_rate, frames, frequency),
        Instrument::Bell => bell(spec, sample_rate, frames, frequency),
        Instrument::Marimba => marimba(spec, sample_rate, frames, frequency),
        Instrument::Keys => keys(spec, sample_rate, frames, frequency),
        Instrument::Strings => strings(spec, sample_rate, frames, frequency),
        Instrument::BowedSection => performance::bowed(spec, sample_rate, frames, frequency, &[]),
        Instrument::BronzeBell => performance::bronze(spec, sample_rate, frames, frequency),
        Instrument::MembraneKick => performance::membrane(spec, sample_rate, frames),
        Instrument::GlideBass => performance::glide_bass(spec, sample_rate, frames, frequency, &[]),
        Instrument::FingerPluck => performance::finger(spec, sample_rate, frames, frequency),
        Instrument::BrassSection => brass(spec, sample_rate, frames, frequency),
        Instrument::ReedPipe => reed(spec, sample_rate, frames, frequency),
        Instrument::FmBell => fm_bell(spec, sample_rate, frames, frequency),
    }
}

// ---- 鼓组 ------------------------------------------------------------------

/// 底鼓：正弦音高包络（约 120 → 45 Hz）+ 短促 click。
fn kick(spec: &InstrumentSpec, sample_rate: f32, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut phase = 0.0_f32;
    let mut click = Biquad::high_pass(1400.0, 0.8, sample_rate);
    let mut rng = Rng::new(spec.seed);
    let rate = 4.5 + spec.decay * 9.0;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let frequency = 44.0 + (120.0 - 44.0) * (-t * 28.0).exp();
        phase = (phase + std::f32::consts::TAU * frequency / sample_rate) % std::f32::consts::TAU;
        let body = phase.sin() * (-t * rate).exp();
        let transient = click.process(rng.bipolar()) * (-t * 180.0).exp() * spec.tone * 0.35;
        out.push(body * 0.95 + transient);
    }
    out
}

/// 军鼓：两个音高体 + 带通噪声。
fn snare(spec: &InstrumentSpec, sample_rate: f32, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let mut noise = Biquad::band_pass(1500.0 + spec.tone * 2500.0, 0.7, sample_rate);
    let mut high = Biquad::high_pass(4000.0, 0.7, sample_rate);
    let noise_rate = 9.0 + (1.0 - spec.decay) * 14.0;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let body = (std::f32::consts::TAU * 185.0 * t).sin() * (-t * 26.0).exp() * 0.5
            + (std::f32::consts::TAU * 330.0 * t).sin() * (-t * 34.0).exp() * 0.2;
        let hiss = noise.process(rng.bipolar()) * 0.75 + high.process(rng.bipolar()) * 0.25;
        out.push(body + hiss * (-t * noise_rate).exp());
    }
    out
}

/// 拍手：三次短噪声爆发 + 尾巴。
fn clap(spec: &InstrumentSpec, sample_rate: f32, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let mut band = Biquad::band_pass(1100.0 + spec.tone * 1200.0, 1.4, sample_rate);
    let mut high = Biquad::high_pass(2500.0, 0.7, sample_rate);
    let bursts = [0.0_f32, 0.011, 0.023];
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let mut envelope = 0.0_f32;
        for offset in bursts {
            if t >= offset {
                envelope += (-(t - offset) * 110.0).exp();
            }
        }
        let tail = (-t * 12.0).exp() * 0.35;
        let noise = band.process(rng.bipolar()) * 0.7 + high.process(rng.bipolar()) * 0.3;
        out.push(noise * (envelope * 0.5 + tail));
    }
    out
}

/// 踩镲：非谐波方波堆叠 + 高通噪声，`rate` 决定开/闭。
fn hat(spec: &InstrumentSpec, sample_rate: f32, frames: usize, rate: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let ratios = [1.0_f32, 1.483, 1.932, 2.546, 3.117, 4.271];
    let base = 6200.0 + spec.tone * 2200.0;
    let mut phases = [0.0_f32; 6];
    let mut high = Biquad::high_pass(6000.0, 0.8, sample_rate);
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let mut metallic = 0.0_f32;
        for (slot, ratio) in ratios.iter().enumerate() {
            let frequency = base * ratio;
            if frequency >= sample_rate * 0.45 {
                continue;
            }
            phases[slot] = (phases[slot] + frequency / sample_rate) % 1.0;
            metallic += if phases[slot] < 0.5 { 1.0 } else { -1.0 };
        }
        metallic /= ratios.len() as f32;
        let noise = high.process(rng.bipolar());
        let envelope = (-t * rate).exp();
        out.push((metallic * 0.55 + noise * 0.45) * envelope * 0.5);
    }
    out
}

/// 通鼓：正弦下滑 + 噪声攻击。
fn tom(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let base = frequency.clamp(70.0, 240.0);
    let mut out = Vec::with_capacity(frames);
    let mut phase = 0.0_f32;
    let mut rng = Rng::new(spec.seed);
    let mut noise = Biquad::low_pass(2500.0, 0.7, sample_rate);
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let swept = base * (1.0 + 0.6 * (-t * 14.0).exp());
        phase = (phase + std::f32::consts::TAU * swept / sample_rate) % std::f32::consts::TAU;
        let body = phase.sin() * (-t * (4.0 + spec.decay * 6.0)).exp();
        let attack = noise.process(rng.bipolar()) * (-t * 90.0).exp() * 0.25;
        out.push(body * 0.9 + attack);
    }
    out
}

/// 边击：极短的带通噪声 + 木质感。
fn rim(spec: &InstrumentSpec, sample_rate: f32, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let mut band = Biquad::band_pass(2400.0 + spec.tone * 1800.0, 3.0, sample_rate);
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let wooden = (std::f32::consts::TAU * 820.0 * t).sin() * (-t * 220.0).exp() * 0.4;
        let click = band.process(rng.bipolar()) * (-t * 260.0).exp();
        out.push(wooden + click * 0.8);
    }
    out
}

/// 沙锤：高通噪声 + 短包络。
fn shaker(spec: &InstrumentSpec, sample_rate: f32, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let mut high = Biquad::high_pass(5000.0 + spec.tone * 2000.0, 0.9, sample_rate);
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let attack = (t / 0.004).min(1.0);
        let envelope = attack * (-t * (20.0 + (1.0 - spec.decay) * 40.0)).exp();
        out.push(high.process(rng.bipolar()) * envelope * 0.55);
    }
    out
}

/// 吊镲：宽带噪声 + 非谐波金属尾音。
fn crash(spec: &InstrumentSpec, sample_rate: f32, frames: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let ratios = [1.0_f32, 1.341, 1.767, 2.229, 2.872, 3.519, 4.211, 5.107];
    let base = 3200.0 + spec.tone * 1800.0;
    let mut phases = [0.0_f32; 8];
    let mut high = Biquad::high_pass(3500.0, 0.7, sample_rate);
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let mut metallic = 0.0_f32;
        for (slot, ratio) in ratios.iter().enumerate() {
            let frequency = base * ratio;
            if frequency >= sample_rate * 0.45 {
                continue;
            }
            phases[slot] = (phases[slot] + frequency / sample_rate) % 1.0;
            metallic += (std::f32::consts::TAU * phases[slot]).sin();
        }
        metallic /= ratios.len() as f32;
        let noise = high.process(rng.bipolar());
        let envelope = (-t * (1.2 + (1.0 - spec.decay) * 2.0)).exp();
        out.push((noise * 0.75 + metallic * 0.25) * envelope * 0.55);
    }
    out
}

// ---- 旋律乐器 --------------------------------------------------------------

/// PolyBLEP 修正项：去除锯齿/方波在跳变处的混叠。
pub(crate) fn poly_blep(t: f32, dt: f32) -> f32 {
    if t < dt {
        let x = t / dt;
        x + x - x * x - 1.0
    }
    else if t > 1.0 - dt {
        let x = (t - 1.0) / dt;
        x * x + x + x + 1.0
    }
    else {
        0.0
    }
}

pub(crate) fn saw(phase: f32, dt: f32) -> f32 {
    (2.0 * phase - 1.0) - poly_blep(phase, dt)
}

fn square(phase: f32, dt: f32) -> f32 {
    let raw = if phase < 0.5 { 1.0 } else { -1.0 };
    raw + poly_blep(phase, dt) - poly_blep((phase + 0.5) % 1.0, dt)
}

/// 力度包络：短攻 + 保持 + 释放，`duration` 是整段长度。
pub(crate) fn shaped(t: f32, duration: f32, attack: f32, release: f32) -> f32 {
    let attack_gain = if attack <= 0.0 { 1.0 } else { (t / attack).min(1.0) };
    let remaining = duration - t;
    let release_gain = if remaining < release { (remaining / release.max(1e-4)).max(0.0) } else { 1.0 };
    attack_gain * release_gain
}

/// 贝斯：锯齿 + 低八度正弦，低通随音高变化。
fn bass(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut phase = 0.0_f32;
    let mut sub = 0.0_f32;
    let cutoff = (frequency * (2.0 + spec.tone * 8.0)).clamp(80.0, sample_rate * 0.45);
    let mut low = Biquad::low_pass(cutoff, 0.8, sample_rate);
    let dt = frequency / sample_rate;
    let duration = spec.duration;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        phase = (phase + dt) % 1.0;
        sub = (sub + frequency * 0.5 / sample_rate) % 1.0;
        let tone = low.process(saw(phase, dt));
        let envelope = shaped(t, duration, 0.008, 0.06) * (-t * (1.2 - spec.decay * 0.8)).exp();
        out.push((tone * 0.7 + (std::f32::consts::TAU * sub).sin() * 0.45) * envelope);
    }
    out
}

/// 拨弦：Karplus-Strong 延迟线（噪声激励 + 平均滤波反馈）。
fn pluck(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut rng = Rng::new(spec.seed);
    let length = ((sample_rate / frequency).round() as usize).clamp(2, frames.max(2));
    let mut buffer: Vec<f32> = (0..length).map(|_| rng.bipolar()).collect();
    let damping = 0.9 + spec.decay * 0.09;
    let mut cursor = 0_usize;
    let mut out = Vec::with_capacity(frames);
    for index in 0..frames {
        let current = buffer[cursor];
        let next_index = (cursor + 1) % length;
        let filtered = 0.5 * (current + buffer[next_index]) * damping;
        buffer[cursor] = filtered;
        cursor = next_index;
        let t = index as f32 / sample_rate;
        out.push(current * shaped(t, spec.duration, 0.002, 0.05));
    }
    out
}

/// 铺底：三个失谐锯齿 + 慢起音。
fn pad(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut phases = [0.0_f32; 3];
    let detune = [0.997_f32, 1.0, 1.004];
    let dt = frequency / sample_rate;
    let cutoff = (600.0 + spec.tone * 2600.0).clamp(200.0, sample_rate * 0.45);
    let mut low = Biquad::low_pass(cutoff, 0.6, sample_rate);
    let attack = 0.25;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let mut mix = 0.0_f32;
        for slot in 0..3 {
            phases[slot] = (phases[slot] + dt * detune[slot]) % 1.0;
            mix += saw(phases[slot], dt);
        }
        let envelope = shaped(t, spec.duration, attack, 0.3) * 0.5;
        out.push(low.process(mix / 3.0) * envelope);
    }
    out
}

/// 主音：锯齿 + 方波 + 轻微颤音。
fn lead(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut phase = 0.0_f32;
    let mut phase_square = 0.0_f32;
    let duration = spec.duration;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let vibrato = 1.0 + 0.004 * (std::f32::consts::TAU * 5.2 * t).sin();
        let dt = frequency * vibrato / sample_rate;
        phase = (phase + dt) % 1.0;
        phase_square = (phase_square + dt * 0.5) % 1.0;
        let mix = saw(phase, dt) * 0.7 + square(phase_square, dt * 0.5) * 0.3;
        let envelope = shaped(t, duration, 0.012, 0.08);
        out.push(mix * envelope * 0.55);
    }
    out
}

/// 铃：FM（非整数调制比）+ 长衰减。
fn bell(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut carrier = 0.0_f32;
    let mut modulator = 0.0_f32;
    let ratio = 3.5_f32;
    let duration = spec.duration;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let index_amount = 3.0 * (-t * 3.0).exp();
        modulator = (modulator + frequency * ratio / sample_rate) % 1.0;
        let mod_signal = (std::f32::consts::TAU * modulator).sin() * index_amount;
        carrier = (carrier + frequency / sample_rate) % 1.0;
        let tone = (std::f32::consts::TAU * carrier + mod_signal).sin();
        let envelope = shaped(t, duration, 0.002, 0.25) * (-t * 1.8).exp();
        out.push(tone * envelope * 0.55);
    }
    out
}

/// 马林巴：基音 + 四次谐波 + 槌击噪声。
fn marimba(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let mut mallet = Biquad::band_pass(3000.0, 1.0, sample_rate);
    let duration = spec.duration;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let fundamental = (std::f32::consts::TAU * frequency * t).sin() * (-t * 12.0).exp();
        let overtone = (std::f32::consts::TAU * frequency * 4.0 * t).sin() * (-t * 30.0).exp() * 0.3;
        let strike = mallet.process(rng.bipolar()) * (-t * 260.0).exp() * 0.2 * spec.tone;
        out.push((fundamental + overtone + strike) * shaped(t, duration, 0.002, 0.08) * 0.6);
    }
    out
}

/// 电钢：双算子 FM（tine 音叉）+ 中长衰减。
fn keys(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut carrier = 0.0_f32;
    let mut modulator = 0.0_f32;
    let duration = spec.duration;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let index_amount = 2.0 * (-t * 8.0).exp();
        modulator = (modulator + frequency * 14.0 / sample_rate) % 1.0;
        let mod_signal = (std::f32::consts::TAU * modulator).sin() * index_amount;
        carrier = (carrier + frequency / sample_rate) % 1.0;
        let tone = (std::f32::consts::TAU * carrier + mod_signal).sin() + (std::f32::consts::TAU * carrier * 2.0).sin() * 0.2;
        let envelope = shaped(t, duration, 0.004, 0.12) * (-t * 2.6).exp();
        out.push(tone * envelope * 0.5);
    }
    out
}

/// 弦乐：四个失谐锯齿 + 慢起音。
fn strings(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut phases = [0.0_f32; 4];
    let detune = [0.994_f32, 0.999, 1.001, 1.006];
    let dt = frequency / sample_rate;
    let cutoff = (1400.0 + spec.tone * 2600.0).clamp(400.0, sample_rate * 0.45);
    let mut low = Biquad::low_pass(cutoff, 0.7, sample_rate);
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let mut mix = 0.0_f32;
        for slot in 0..4 {
            phases[slot] = (phases[slot] + dt * detune[slot]) % 1.0;
            mix += saw(phases[slot], dt);
        }
        let envelope = shaped(t, spec.duration, 0.18, 0.25);
        out.push(low.process(mix / 4.0) * envelope * 0.5);
    }
    out
}

/// 铜管组：三支失谐锯齿过一条随时间关闭的一阶低通，再加一层固定中频强调。
///
/// 起音瞬间亮度开到最高、随后按 `decay` 回落，所以同一音符前半段更「炸」、
/// 后半段更厚；三支各自带极轻的颤音与不同起始相位，叠起来才有「组」的宽度。
/// `tone` 同时抬高静态截止与强调量，`decay` 只改亮度回落速度，不改时长。
fn brass(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let mut phases = [0.0_f32; 3];
    for phase in &mut phases {
        *phase = rng.unit();
    }
    let detune = [0.9955_f32, 1.0, 1.0045];
    let vibrato = [5.1_f32, 5.6, 5.3];
    let dt = frequency / sample_rate;
    let base = (450.0 + spec.tone * 900.0).clamp(200.0, sample_rate * 0.45);
    let bright = (3200.0 + spec.tone * 2600.0).clamp(base, sample_rate * 0.45);
    let fall = 5.0 + spec.decay * 9.0;
    let mut presence = Biquad::band_pass((1000.0 + spec.tone * 1200.0).clamp(300.0, sample_rate * 0.45), 1.1, sample_rate);
    let mut state = 0.0_f32;
    let duration = spec.duration;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let mut mix = 0.0_f32;
        for slot in 0..3 {
            let wobble = 1.0 + 0.0035 * (std::f32::consts::TAU * vibrato[slot] * t).sin();
            phases[slot] = (phases[slot] + dt * detune[slot] * wobble) % 1.0;
            mix += saw(phases[slot], dt);
        }
        let cutoff = base + (bright - base) * (-t * fall).exp();
        let alpha = 1.0 - (-std::f32::consts::TAU * cutoff / sample_rate).exp();
        state += alpha * (mix / 3.0 - state);
        let envelope = shaped(t, duration, 0.03, 0.12);
        out.push((state + presence.process(state) * 0.35) * envelope * 0.6);
    }
    out
}

/// 簧片管：只保留奇次谐波，再叠一层会衰减的气声带。
///
/// 奇次分音让同一个周期的前后半周互为反相，所以波形天然是「空心」的；
/// `tone` 抬高 3/5/7 次分音与气声量，`decay` 决定气声衰减速度。起音带一个
/// 很短的上滑，模仿簧片起振，时长与电平仍由 `duration` 与 `gain` 决定。
fn reed(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let mut rng = Rng::new(spec.seed);
    let mut phase = 0.0_f32;
    let mut breath = Biquad::band_pass((2200.0 + spec.tone * 1200.0).clamp(300.0, sample_rate * 0.45), 1.0, sample_rate);
    let dt = frequency / sample_rate;
    let duration = spec.duration;
    let fall = 4.0 + spec.decay * 8.0;
    let air = 0.10 + spec.tone * 0.10;
    for index in 0..frames {
        let t = index as f32 / sample_rate;
        let scoop = 1.0 + 0.004 * (-t * 40.0).exp();
        phase = (phase + dt * scoop) % 1.0;
        let base = (std::f32::consts::TAU * phase).sin();
        let third = (std::f32::consts::TAU * phase * 3.0).sin() * (0.18 + spec.tone * 0.22);
        let fifth = (std::f32::consts::TAU * phase * 5.0).sin() * (0.06 + spec.tone * 0.12);
        let seventh = (std::f32::consts::TAU * phase * 7.0).sin() * (0.02 + spec.tone * 0.06);
        let hiss = breath.process(rng.bipolar()) * (-t * fall).exp() * air;
        out.push(((base + third + fifth + seventh) * 0.45 + hiss) * shaped(t, duration, 0.02, 0.1));
    }
    out
}

/// 双算子 FM 铃：载波落在基音上，调制器取非整数比。
///
/// 调制指数随 `decay` 收敛，所以起音那一瞬间边带最宽、听感金属，尾音只剩
/// 基音与少数边带；`tone` 同时抬高频率比与初始指数，音色更亮更「叮」。分音
/// 落在非整数倍上，这是 FM 铃与加性铃（`bell`、`bronze-bell`）的关键差别。
fn fm_bell(spec: &InstrumentSpec, sample_rate: f32, frames: usize, frequency: f32) -> Vec<f32> {
    let mut out = Vec::with_capacity(frames);
    let ratio = 1.41 + 0.9 * spec.tone;
    let index = 0.6 + 6.0 * spec.tone;
    let fall = 3.0 + 12.0 * spec.decay;
    let decay = 1.2 + 2.5 * spec.decay;
    let duration = spec.duration;
    let dt = frequency / sample_rate;
    let mut carrier = 0.0_f32;
    let mut modulator = 0.0_f32;
    for frame in 0..frames {
        let t = frame as f32 / sample_rate;
        carrier = (carrier + dt) % 1.0;
        modulator = (modulator + dt * ratio) % 1.0;
        let swing = index * (-t * fall).exp();
        let amplitude = (-t * decay).exp();
        let sample = (std::f32::consts::TAU * carrier + swing * (std::f32::consts::TAU * modulator).sin()).sin();
        out.push(sample * amplitude * shaped(t, duration, 0.004, 0.2));
    }
    out
}

/// 命名乐器预设：稳定的名字 + 默认参数，宿主存名字而不是下标。
pub struct InstrumentPreset {
    pub name: &'static str,
    pub description: &'static str,
    pub spec: InstrumentSpec,
}

const fn preset_spec(instrument: Instrument, note: u8, duration: f32, decay: f32, tone: f32, pan: f32) -> InstrumentSpec {
    InstrumentSpec { instrument, seed: 1, note, duration, decay, tone, gain: 1.0, pan, velocity: None }
}

/// 常用乐器预设目录。
pub const INSTRUMENT_PRESETS: &[InstrumentPreset] = &[
    InstrumentPreset { name: "kick-808", description: "长尾 808 底鼓", spec: preset_spec(Instrument::Kick, 36, 0.9, 0.85, 0.4, 0.0) },
    InstrumentPreset {
        name: "kick-tight", description: "短促的 house 底鼓", spec: preset_spec(Instrument::Kick, 36, 0.32, 0.15, 0.6, 0.0)
    },
    InstrumentPreset { name: "snare-crack", description: "明亮军鼓", spec: preset_spec(Instrument::Snare, 60, 0.3, 0.35, 0.75, 0.0) },
    InstrumentPreset { name: "snare-soft", description: "柔和军鼓", spec: preset_spec(Instrument::Snare, 60, 0.28, 0.6, 0.35, 0.0) },
    InstrumentPreset { name: "clap-wide", description: "宽拍手", spec: preset_spec(Instrument::Clap, 60, 0.4, 0.5, 0.55, 0.0) },
    InstrumentPreset { name: "hat-closed", description: "闭镲", spec: preset_spec(Instrument::HatClosed, 60, 0.1, 0.4, 0.55, 0.15) },
    InstrumentPreset { name: "hat-open", description: "开镲", spec: preset_spec(Instrument::HatOpen, 60, 0.5, 0.6, 0.5, -0.15) },
    InstrumentPreset { name: "tom-low", description: "低通鼓", spec: preset_spec(Instrument::Tom, 43, 0.45, 0.5, 0.4, -0.2) },
    InstrumentPreset { name: "tom-high", description: "高通鼓", spec: preset_spec(Instrument::Tom, 55, 0.4, 0.45, 0.6, 0.2) },
    InstrumentPreset { name: "rim-click", description: "边击", spec: preset_spec(Instrument::Rim, 60, 0.1, 0.3, 0.6, 0.1) },
    InstrumentPreset { name: "shaker-soft", description: "轻沙锤", spec: preset_spec(Instrument::Shaker, 60, 0.16, 0.4, 0.5, 0.25) },
    InstrumentPreset { name: "crash-bright", description: "明亮吊镲", spec: preset_spec(Instrument::Crash, 60, 1.8, 0.6, 0.7, 0.0) },
    InstrumentPreset { name: "bass-sub", description: "低音贝斯", spec: preset_spec(Instrument::Bass, 36, 0.9, 0.5, 0.25, 0.0) },
    InstrumentPreset { name: "bass-pick", description: "拨片贝斯", spec: preset_spec(Instrument::Bass, 40, 0.6, 0.3, 0.6, 0.0) },
    InstrumentPreset { name: "pluck-nylon", description: "尼龙拨弦", spec: preset_spec(Instrument::Pluck, 60, 0.8, 0.55, 0.5, 0.0) },
    InstrumentPreset { name: "pad-warm", description: "暖铺底", spec: preset_spec(Instrument::Pad, 57, 2.0, 0.6, 0.4, 0.0) },
    InstrumentPreset { name: "lead-square", description: "方波主音", spec: preset_spec(Instrument::Lead, 72, 0.8, 0.5, 0.6, 0.0) },
    InstrumentPreset { name: "bell-glass", description: "玻璃铃", spec: preset_spec(Instrument::Bell, 84, 2.0, 0.7, 0.6, 0.0) },
    InstrumentPreset { name: "marimba-wood", description: "木质马林巴", spec: preset_spec(Instrument::Marimba, 72, 1.0, 0.5, 0.5, 0.0) },
    InstrumentPreset { name: "keys-electric", description: "电钢", spec: preset_spec(Instrument::Keys, 60, 1.6, 0.55, 0.5, 0.0) },
    InstrumentPreset { name: "strings-swell", description: "弦乐渐强", spec: preset_spec(Instrument::Strings, 57, 2.0, 0.6, 0.5, 0.0) },
    InstrumentPreset {
        name: "brass-section", description: "铜管组起音", spec: preset_spec(Instrument::BrassSection, 60, 1.4, 0.55, 0.6, 0.0)
    },
    InstrumentPreset { name: "reed-pipe", description: "簧片管", spec: preset_spec(Instrument::ReedPipe, 60, 1.2, 0.5, 0.45, 0.0) },
    InstrumentPreset { name: "fm-bell", description: "FM 金属铃", spec: preset_spec(Instrument::FmBell, 84, 2.2, 0.6, 0.55, 0.0) },
];

/// 按名字取乐器预设。
#[must_use]
pub fn instrument_preset(name: &str) -> Option<InstrumentSpec> {
    INSTRUMENT_PRESETS.iter().find(|preset| preset.name == name).map(|preset| preset.spec)
}

/// 全部乐器预设名，按目录顺序。
#[must_use]
pub fn instrument_preset_names() -> Vec<&'static str> {
    INSTRUMENT_PRESETS.iter().map(|preset| preset.name).collect()
}

#[cfg(test)]
mod brass_tests {
    use super::*;

    const RATE: f32 = 44_100.0;

    fn note() -> InstrumentSpec {
        let mut spec = InstrumentSpec::new(Instrument::BrassSection, 60);
        spec.duration = 1.0;
        spec
    }

    fn detail_in(frames: &[[f32; 2]], from: usize, to: usize) -> f32 {
        let slice = &frames[from..to];
        let diff: f32 = slice.windows(2).map(|pair| (pair[1][0] - pair[0][0]).powi(2)).sum();
        diff / slice.iter().map(|frame| frame[0] * frame[0]).sum::<f32>()
    }

    #[test]
    fn a_brass_section_opens_bright_and_settles() {
        let samples = render_instrument(&note(), RATE).expect("valid");
        let early = detail_in(&samples, 0, 4_410);
        let late = detail_in(&samples, 20_000, 38_000);
        assert!(early > late * 1.2, "起音更亮、随后变厚: {early} vs {late}");
        assert!(samples.iter().any(|frame| frame[0].abs() > 0.05), "确实发声");
    }

    #[test]
    fn tone_and_decay_shape_the_brightness() {
        let mut dull = note();
        dull.tone = 0.0;
        let mut bright = note();
        bright.tone = 1.0;
        let dull = render_instrument(&dull, RATE).expect("valid");
        let bright = render_instrument(&bright, RATE).expect("valid");
        assert!(detail_in(&bright, 0, 8_820) > detail_in(&dull, 0, 8_820), "tone 抬高亮度");

        let mut slow = note();
        slow.decay = 0.0;
        let mut fast = note();
        fast.decay = 1.0;
        let slow = render_instrument(&slow, RATE).expect("valid");
        let fast = render_instrument(&fast, RATE).expect("valid");
        assert!(detail_in(&fast, 20_000, 38_000) < detail_in(&slow, 20_000, 38_000), "decay 让亮度回落更快");
    }

    #[test]
    fn the_name_round_trips() {
        assert_eq!(Instrument::parse("brass-section"), Some(Instrument::BrassSection));
        assert_eq!(Instrument::BrassSection.as_str(), "brass-section");
        assert!(Instrument::BrassSection.is_pitched());
        assert!(Instrument::ALL.contains(&Instrument::BrassSection));
        assert!(instrument_preset("brass-section").is_some(), "预设目录里也有它");
    }
}

#[cfg(test)]
mod reed_tests {
    use super::*;

    const RATE: f32 = 44_100.0;
    const TAU: f32 = std::f32::consts::TAU;

    fn note(tone: f32, decay: f32) -> InstrumentSpec {
        let mut spec = InstrumentSpec::new(Instrument::ReedPipe, 60);
        spec.duration = 1.0;
        spec.tone = tone;
        spec.decay = decay;
        spec
    }

    /// 某个频率上的幅度，用一整段稳态窗口做单频投影。
    fn magnitude(frames: &[[f32; 2]], hz: f32) -> f32 {
        let mut re = 0.0_f32;
        let mut im = 0.0_f32;
        for (index, frame) in frames.iter().enumerate().skip(frames.len() / 3) {
            let angle = TAU * hz * index as f32 / RATE;
            re += frame[0] * angle.cos();
            im += frame[0] * angle.sin();
        }
        (re * re + im * im).sqrt()
    }

    fn detail(frames: &[[f32; 2]]) -> f32 {
        let diff: f32 = frames.windows(2).map(|pair| (pair[1][0] - pair[0][0]).powi(2)).sum();
        diff / frames.iter().map(|frame| frame[0] * frame[0]).sum::<f32>()
    }

    #[test]
    fn a_reed_pipe_keeps_odd_harmonics() {
        let samples = render_instrument(&note(0.4, 0.5), RATE).expect("valid");
        let fundamental = magnitude(&samples, midi_to_hz(60));
        let second = magnitude(&samples, midi_to_hz(60) * 2.0);
        let third = magnitude(&samples, midi_to_hz(60) * 3.0);
        assert!(fundamental > 0.05, "基音存在: {fundamental}");
        assert!(second < fundamental * 0.2, "二次谐波几乎不存在: {second} vs {fundamental}");
        assert!(third > second, "三次谐波比二次强: {third} vs {second}");
    }

    #[test]
    fn tone_and_decay_shape_the_reed() {
        let dull = render_instrument(&note(0.0, 0.5), RATE).expect("valid");
        let bright = render_instrument(&note(1.0, 0.5), RATE).expect("valid");
        assert!(detail(&bright) > detail(&dull), "tone 抬高谐波与气声");

        let slow = render_instrument(&note(0.4, 0.0), RATE).expect("valid");
        let fast = render_instrument(&note(0.4, 1.0), RATE).expect("valid");
        assert!(detail(&fast) < detail(&slow), "decay 让气声更快衰减");
    }

    #[test]
    fn the_name_round_trips() {
        assert_eq!(Instrument::parse("reed-pipe"), Some(Instrument::ReedPipe));
        assert_eq!(Instrument::ReedPipe.as_str(), "reed-pipe");
        assert!(Instrument::ReedPipe.is_pitched());
        assert!(Instrument::ALL.contains(&Instrument::ReedPipe));
        assert!(instrument_preset("reed-pipe").is_some(), "预设目录里也有它");
    }
}

#[cfg(test)]
mod fm_bell_tests {
    use super::*;

    const RATE: f32 = 44_100.0;
    const TAU: f32 = std::f32::consts::TAU;

    fn note(tone: f32, decay: f32, duration: f32) -> InstrumentSpec {
        let mut spec = InstrumentSpec::new(Instrument::FmBell, 72);
        spec.duration = duration;
        spec.tone = tone;
        spec.decay = decay;
        spec
    }

    /// 某个频率在给定秒数窗口内的幅度，用单频投影。
    fn magnitude_between(frames: &[[f32; 2]], hz: f32, from: f32, to: f32) -> f32 {
        let start = (from * RATE) as usize;
        let end = ((to * RATE) as usize).min(frames.len());
        let mut re = 0.0_f32;
        let mut im = 0.0_f32;
        for (index, frame) in frames.iter().enumerate().take(end).skip(start) {
            let angle = TAU * hz * index as f32 / RATE;
            re += frame[0] * angle.cos();
            im += frame[0] * angle.sin();
        }
        (re * re + im * im).sqrt()
    }

    /// 分音落在非整数倍上：调制器是 1.41 倍，边带因此出现在 1.82 倍与 3.82 倍，
    /// 八度位置基本没有能量；边带随调制指数收敛，尾音只剩基音。
    #[test]
    fn an_fm_bell_puts_energy_on_an_inharmonic_partial() {
        let samples = render_instrument(&note(0.5, 0.5, 1.5), RATE).expect("valid");
        let base = midi_to_hz(72);
        let attack_inharmonic = magnitude_between(&samples, base * 1.82, 0.0, 0.15);
        let attack_octave = magnitude_between(&samples, base * 2.0, 0.0, 0.15);
        let tail_inharmonic = magnitude_between(&samples, base * 1.82, 0.9, 1.4);
        assert!(magnitude_between(&samples, base, 0.0, 0.15) > 0.05, "基音存在");
        assert!(attack_inharmonic > attack_octave, "非整数分音强于八度: {attack_inharmonic} vs {attack_octave}");
        assert!(attack_inharmonic > tail_inharmonic * 2.5, "边带在尾音里收敛: {attack_inharmonic} vs {tail_inharmonic}");
    }

    /// 高频细节量，衡量亮度。
    fn detail(frames: &[[f32; 2]]) -> f32 {
        let diff: f32 = frames.windows(2).map(|pair| (pair[1][0] - pair[0][0]).powi(2)).sum();
        diff / frames.iter().map(|frame| frame[0] * frame[0]).sum::<f32>()
    }

    /// `tone` 抬高频率比与初始指数，`decay` 让指数更快收敛。
    #[test]
    fn tone_brightens_the_attack_and_decay_purifies_the_tail() {
        let dull = render_instrument(&note(0.0, 0.5, 1.5), RATE).expect("valid");
        let bright = render_instrument(&note(1.0, 0.5, 1.5), RATE).expect("valid");
        assert!(detail(&bright) > detail(&dull), "tone 抬高边带密度");

        let slow = render_instrument(&note(0.6, 0.0, 1.5), RATE).expect("valid");
        let fast = render_instrument(&note(0.6, 1.0, 1.5), RATE).expect("valid");
        assert!(detail(&fast) < detail(&slow), "decay 让尾音的边带更早收敛");
    }

    /// kebab-case 名称经 `parse`/`ALL`/`is_pitched`/预设目录往返。
    #[test]
    fn the_name_round_trips() {
        assert_eq!(Instrument::parse("fm-bell"), Some(Instrument::FmBell));
        assert_eq!(Instrument::FmBell.as_str(), "fm-bell");
        assert!(Instrument::FmBell.is_pitched());
        assert_eq!(Instrument::ALL.len(), 25);
        assert!(Instrument::ALL.contains(&Instrument::FmBell));
        assert!(instrument_preset("fm-bell").is_some(), "预设目录里也有它");
    }
}

#[cfg(test)]
mod velocity_tests {
    use super::*;

    const RATE: f32 = 44_100.0;

    fn hit(instrument: Instrument, velocity: Option<f32>) -> InstrumentSpec {
        let mut spec = InstrumentSpec::new(instrument, 60);
        spec.duration = 0.5;
        spec.velocity = velocity;
        spec
    }

    fn peak(frames: &[[f32; 2]]) -> f32 {
        frames.iter().fold(0.0_f32, |acc, frame| acc.max(frame[0].abs()))
    }

    fn detail(frames: &[[f32; 2]]) -> f32 {
        let diff: f32 = frames.windows(2).map(|pair| (pair[1][0] - pair[0][0]).powi(2)).sum();
        diff / frames.iter().map(|frame| frame[0] * frame[0]).sum::<f32>()
    }

    fn tail_share(frames: &[[f32; 2]]) -> f32 {
        let half = frames.len() / 2;
        let total: f32 = frames.iter().map(|frame| frame[0] * frame[0]).sum();
        frames[half..].iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / total
    }

    #[test]
    fn full_velocity_is_the_same_as_no_velocity() {
        let plain = render_instrument(&hit(Instrument::Snare, None), RATE).expect("valid");
        let full = render_instrument(&hit(Instrument::Snare, Some(1.0)), RATE).expect("valid");
        assert_eq!(plain, full, "满力度是中性，不改变音色");
        let quiet = render_instrument(&hit(Instrument::Snare, Some(0.0)), RATE).expect("valid");
        assert_eq!(quiet.len(), plain.len(), "力度不改时长");
        assert_ne!(quiet, plain, "零力度必须更暗");
    }

    #[test]
    fn a_soft_hit_is_darker_and_shorter_without_losing_level() {
        let loud = render_instrument(&hit(Instrument::Snare, Some(1.0)), RATE).expect("valid");
        let soft = render_instrument(&hit(Instrument::Snare, Some(0.2)), RATE).expect("valid");
        assert!(detail(&soft) < detail(&loud), "轻触更暗: {} vs {}", detail(&soft), detail(&loud));
        let ratio = peak(&soft) / peak(&loud);
        assert!((0.75..=1.25).contains(&ratio), "力度不该缩放电平: {ratio}");
        assert!(tail_share(&soft) < tail_share(&loud), "轻触尾音更短");
    }

    #[test]
    fn velocity_is_bounded_and_stays_off_the_wire_by_default() {
        for velocity in [1.2_f32, -0.1, f32::NAN] {
            let error = render_instrument(&hit(Instrument::Snare, Some(velocity)), RATE).expect_err("越界力度");
            assert_eq!(error.code(), "invalid_input", "{velocity}");
            assert!(error.to_string().contains("velocity"), "{error}");
        }
        let plain = hit(Instrument::Snare, None);
        let plain_json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&plain)).expect("json");
        assert!(!plain_json.contains("velocity"), "缺省不落字段");
        let json = data_text_json::data::to_json_string(&data_model::ToData::to_data(&hit(Instrument::Snare, Some(0.4)))).expect("json");
        assert!(json.contains("\"velocity\":0.4"), "{json}");
        let value = data_text_json::data::parse_data(&json).expect("read back");
        let read = <InstrumentSpec as data_model::FromData>::from_data(&value).expect("read back");
        assert_eq!(read.velocity, Some(0.4));
    }

    #[test]
    fn every_instrument_takes_a_soft_hit() {
        // 力度只经 `tone` 与 `decay` 生效，所以先确认该乐器确实响应这两个参数；
        // 不响应音色的乐器不该被要求凭空改变样本。
        let responds_to_timbre = |instrument: Instrument| {
            let mut dull = hit(instrument, None);
            dull.tone = 0.0;
            dull.decay = 0.0;
            let mut bright = hit(instrument, None);
            bright.tone = 1.0;
            bright.decay = 1.0;
            render_instrument(&dull, RATE).expect("valid") != render_instrument(&bright, RATE).expect("valid")
        };
        for instrument in Instrument::ALL {
            let loud = render_instrument(&hit(instrument, Some(1.0)), RATE).expect("valid");
            let soft = render_instrument(&hit(instrument, Some(0.1)), RATE).expect("valid");
            assert_eq!(soft.len(), loud.len(), "{} 不改长度", instrument.as_str());
            if responds_to_timbre(instrument) {
                assert_ne!(soft, loud, "{} 的力度必须起作用", instrument.as_str());
            }
        }
    }
}
