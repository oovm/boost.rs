//! 单声部乐句：跨音符保存振荡器相位、滤波器、噪声流与包络状态。
//!
//! 与 [`crate::instruments`] 的一次性发声分立：这里描述的是“一条连续演奏
//! 的旋律线”。同一个音源在断奏、连奏与换弓下的区别是显式合同而不是巧合：
//! - [`Articulation::Retrigger`] 重新起音（新的音头与包络）；
//! - [`Articulation::Legato`] 不重新起音，音高在 `glide` 秒内向目标滑入，
//!   相位、低通状态与噪声流全部延续；
//! - [`Articulation::BowChange`] 相位延续但弓向翻转，在边界留下短促的弓噪
//!   与一次幅度凹陷，不产生新的音头。
//!
//! 持续类乐器（[`sustains`]）支持全部三种；拨奏与打击类只接受重触发，
//! 越界 articulation 报 `invalid_input`。
//! 渲染是单遍前向的：任意起点的后缀样本与整句渲染逐字节一致。

use crate::instruments::{Instrument, midi_to_hz, saw, shaped};
use media_digital_signal_processing::{Biquad, Rng};
use media_types::Error;
use std::f32::consts::TAU;

/// 音符起音方式。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, Default, PartialEq, Eq)]
#[serde(rename_all = "kebab-case")]
pub enum Articulation {
    /// 新的音头：包络从静默重新起振。
    #[default]
    Retrigger,
    /// 连奏：延续上一音符的包络与音色状态，音高滑入。
    Legato,
    /// 换弓：延续振动状态，弓向翻转并留下弓噪。
    BowChange,
}

impl Articulation {
    /// kebab-case 正式拼写，与 serde tag 一致。
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Retrigger => "retrigger",
            Self::Legato => "legato",
            Self::BowChange => "bow-change",
        }
    }

    /// 解析正式拼写。拼写的唯一持有者在这里，宿主不得另抄 match 表。
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "retrigger" => Some(Self::Retrigger),
            "legato" => Some(Self::Legato),
            "bow-change" => Some(Self::BowChange),
            _ => None,
        }
    }
}

/// 乐句里的一个音符。时间是相对乐句起点的秒。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct PhraseNote {
    /// 起音时刻（秒）。
    pub at: f32,
    /// 时值（秒），释放尾巴另计。
    pub duration: f32,
    /// MIDI 音高。
    pub note: u8,
    /// 力度 0..=1，同时驱动亮度。
    #[serde(default = "one")]
    pub velocity: f32,
    /// 起音方式。首音符必须是重触发。
    #[serde(default)]
    pub articulation: Articulation,
    /// 连奏滑入时长（秒），仅在非重触发时生效。
    #[serde(default)]
    pub glide: f32,
}

fn one() -> f32 {
    1.0
}

/// 乐器是否支持跨音符的连续演奏状态。
#[must_use]
pub const fn sustains(instrument: Instrument) -> bool {
    matches!(
        instrument,
        Instrument::Bass | Instrument::Lead | Instrument::Pad | Instrument::Strings | Instrument::BowedSection | Instrument::GlideBass
    )
}

/// 校验乐句合同。
///
/// # Errors
/// 非有限时间、越界力度、乱序音符、首音符非重触发时为 `invalid_input`。
fn validate(sample_rate: f32, notes: &[PhraseNote]) -> Result<(), Error> {
    if !sample_rate.is_finite() || sample_rate <= 0.0 {
        return Err(Error::invalid_input(format!("phrase sample rate {sample_rate} must be finite and positive")));
    }
    if notes.is_empty() {
        return Err(Error::invalid_input("a phrase needs at least one note"));
    }
    if notes[0].articulation != Articulation::Retrigger {
        return Err(Error::invalid_input("the first note of a phrase must retrigger"));
    }
    let mut previous_at = 0.0_f32;
    let mut previous_end = 0.0_f32;
    for (index, note) in notes.iter().enumerate() {
        if !note.at.is_finite()
            || note.at < 0.0
            || !note.duration.is_finite()
            || note.duration <= 0.0
            || !note.glide.is_finite()
            || note.glide < 0.0
            || !note.velocity.is_finite()
            || !(0.0..=1.0).contains(&note.velocity)
        {
            return Err(Error::invalid_input(format!("phrase note {index} has a non-finite or out-of-range time, glide or velocity")));
        }
        if index > 0 && note.at < previous_at {
            return Err(Error::invalid_input(format!("phrase note {index} starts before its predecessor")));
        }
        // 单声部接管后不允许旧音符复活：结束时刻必须同样单调不减。
        if index > 0 && note.at + note.duration < previous_end {
            return Err(Error::invalid_input(format!("phrase note {index} ends before its predecessor, which would revive it")));
        }
        previous_at = note.at;
        previous_end = previous_end.max(note.at + note.duration);
    }
    Ok(())
}

/// 释放尾巴长度（秒）。
fn release_seconds(notes: &[PhraseNote]) -> f32 {
    let loud = notes.last().is_some_and(|note| note.velocity > 0.2);
    if loud { 0.3 } else { 0.12 }
}

/// 校验合同并返回总帧数（含释放尾巴）。不渲染。
///
/// # Errors
/// 见 [`validate`]。
pub fn phrase_frame_count(sample_rate: f32, notes: &[PhraseNote]) -> Result<usize, Error> {
    validate(sample_rate, notes)?;
    let last = notes.iter().map(|note| note.at + note.duration).fold(0.0_f32, f32::max);
    Ok(((last + release_seconds(notes)) * sample_rate).ceil() as usize)
}

/// 渲染整句为立体声 f32。
///
/// # Errors
/// 见 [`validate`]；不支持连奏的乐器使用连奏类 articulation 时为 `invalid_input`。
pub fn render_phrase(instrument: Instrument, seed: u32, sample_rate: f32, notes: &[PhraseNote]) -> Result<Vec<[f32; 2]>, Error> {
    render_phrase_from(instrument, seed, sample_rate, notes, 0.0)
}

/// 从 `start_seconds` 起渲染乐句后缀。前向推进到起点后逐样本输出，
/// 结果与整句渲染的对应区间逐字节一致，供区间定位与乱序取段复用。
///
/// # Errors
/// 同 [`render_phrase`]。
pub fn render_phrase_from(
    instrument: Instrument,
    seed: u32,
    sample_rate: f32,
    notes: &[PhraseNote],
    start_seconds: f32,
) -> Result<Vec<[f32; 2]>, Error> {
    validate(sample_rate, notes)?;
    if !start_seconds.is_finite() || start_seconds < 0.0 {
        return Err(Error::invalid_input(format!("phrase start {start_seconds} must be finite and non-negative")));
    }
    if !sustains(instrument) && notes.iter().any(|note| note.articulation != Articulation::Retrigger) {
        return Err(Error::invalid_input(format!("{} cannot sustain across notes; only retrigger is available", instrument.as_str())));
    }
    let total = phrase_frame_count(sample_rate, notes)?;
    let skip = ((start_seconds * sample_rate).floor() as usize).min(total);
    let mut voice = PhraseVoice::new(instrument, seed, sample_rate);
    let mut out = Vec::with_capacity(total - skip);
    for index in 0..total {
        let t = index as f32 / sample_rate;
        let frame = voice.sample(t, notes);
        if index >= skip {
            out.push(frame);
        }
    }
    Ok(out)
}

/// 跨音符延续的演奏状态。
struct PhraseVoice {
    instrument: Instrument,
    sample_rate: f32,
    /// 主振荡与失谐声部的相位跨音符延续。
    phases: [f32; 3],
    sub_phase: f32,
    low: Biquad,
    bow: Biquad,
    rng: Rng,
    /// 上一帧的包络值，连奏与换弓从它继续。
    last_envelope: f32,
    /// 音符起音瞬间记录的包络锚点。
    envelope_anchor: f32,
    bow_direction: f32,
    /// 滑音窗口。
    glide_from: f32,
    glide_target: f32,
    glide_start: f32,
    glide_end: f32,
    /// 当前发声音符的下标；usize::MAX 表示尚未起音。
    sounding: usize,
    /// 上一音符的结束时刻（秒）。
    previous_end: f32,
    /// 换弓弓噪的收尾时刻（秒），0 表示无窗口。
    bite_until: f32,
    /// 上一帧的实际音高，释放段与下一段滑音从这里继续。
    last_pitch: f32,
}

impl PhraseVoice {
    fn new(instrument: Instrument, seed: u32, sample_rate: f32) -> Self {
        let rng = Rng::new(seed);
        Self {
            instrument,
            sample_rate,
            // 相位必须落在 saw 的 [0,1) 定义域内；且三个声部同相起振——
            // 均分相移会让锯齿基音三相抵消，只剩 sub 与高次谐波。
            phases: [0.0, 0.0, 0.0],
            sub_phase: 0.0,
            low: Biquad::low_pass(1200.0, 0.7, sample_rate),
            bow: Biquad::band_pass(2600.0, 0.8, sample_rate),
            rng,
            last_envelope: 0.0,
            envelope_anchor: 0.0,
            bow_direction: 1.0,
            glide_from: 0.0,
            glide_target: 0.0,
            glide_start: 0.0,
            glide_end: 0.0,
            sounding: usize::MAX,
            previous_end: 0.0,
            bite_until: 0.0,
            last_pitch: 0.0,
        }
    }

    /// 推进到时间 `t`，返回一帧立体声。
    fn sample(&mut self, t: f32, notes: &[PhraseNote]) -> [f32; 2] {
        let (frequency, envelope, brightness) = self.advance(t, notes);
        let dt = frequency / self.sample_rate;
        // 失谐要小到基音在乐句尺度内不互相抵消（±0.3% 会在半秒内滑向
        // 反相），又保留拍频带来的活体感。
        let detune = [0.9995_f32, 1.0, 1.0005];
        let mut mix = 0.0_f32;
        for (slot, factor) in detune.into_iter().enumerate() {
            self.phases[slot] = (self.phases[slot] + dt * factor) % 1.0;
            mix += saw(self.phases[slot], dt * factor);
        }
        let cutoff = (frequency * (2.5 + brightness * 7.5)).clamp(90.0, self.sample_rate * 0.45);
        self.low.set_low_pass(cutoff, 0.7, self.sample_rate);
        let mut y = self.low.process(mix / 3.0) * 0.8;
        if matches!(self.instrument, Instrument::Bass | Instrument::GlideBass) {
            // 次振荡是支撑不是主角：dt 已是 frequency/sample_rate，直接乘 0.5 即可。
            self.sub_phase = (self.sub_phase + dt * 0.5) % 1.0;
            y += (TAU * self.sub_phase).sin() * 0.22;
        }
        if matches!(self.instrument, Instrument::BowedSection) {
            y += self.bow.process(self.rng.bipolar()) * (0.02 + 0.05 * brightness);
        }
        let bite = self.bow_bite(t);
        if bite > 0.0 {
            // 换弓擦弦：短促带通噪声，随窗口收尾，方向随弓向翻转。
            y += self.bow.process(self.rng.bipolar()) * 0.10 * bite * self.bow_direction;
        }
        let level = (y * envelope * 0.6).clamp(-1.0, 1.0);
        [level, level]
    }

    /// 换弓弓噪的剩余强度（0..=1），窗口外为 0。
    fn bow_bite(&self, t: f32) -> f32 {
        if self.bite_until <= 0.0 || t >= self.bite_until {
            return 0.0;
        }
        ((self.bite_until - t) / 0.035).min(1.0)
    }

    /// 推进状态机，返回本帧的音高、包络与亮度。
    fn advance(&mut self, t: f32, notes: &[PhraseNote]) -> (f32, f32, f32) {
        // 单声部：重叠时最晚起音的音符接管，这正是连奏与换弓的窗口。
        let mut sounding = None;
        for (index, note) in notes.iter().enumerate().rev() {
            if t >= note.at && t < note.at + note.duration {
                sounding = Some(index);
                break;
            }
        }
        match sounding {
            Some(index) => {
                if index != self.sounding {
                    self.onset(index, notes, t);
                }
                let note = notes[index];
                let elapsed = t - note.at;
                let target = 0.55 + 0.45 * note.velocity;
                let envelope = match note.articulation {
                    Articulation::Retrigger => shaped(elapsed, note.duration, 0.012, 0.08).max(0.0),
                    Articulation::Legato => {
                        let u = (elapsed / 0.05).min(1.0);
                        self.envelope_anchor + (target - self.envelope_anchor) * u
                    }
                    Articulation::BowChange => {
                        let u = (elapsed / 0.03).min(1.0);
                        self.envelope_anchor * (0.82 + 0.18 * u) + (target - self.envelope_anchor) * u
                    }
                };
                self.last_envelope = envelope;
                let frequency = self.pitch(t, midi_to_hz(note.note));
                (frequency, envelope, note.velocity)
            }
            None => {
                // 音符间隙或句尾：释放段，包络从上一帧值线性收尾。
                if self.sounding != usize::MAX {
                    self.previous_end = notes[self.sounding].at + notes[self.sounding].duration;
                    self.sounding = usize::MAX;
                }
                let release = release_seconds(notes);
                let since = (t - self.previous_end).max(0.0);
                let envelope = self.last_envelope * (1.0 - since / release).max(0.0);
                self.last_envelope = envelope;
                (self.last_pitch.max(1.0), envelope, 0.5)
            }
        }
    }

    /// 音符起点：记录包络锚点、滑音窗口、弓噪与弓向。
    fn onset(&mut self, index: usize, notes: &[PhraseNote], t: f32) {
        let note = notes[index];
        self.envelope_anchor = if note.articulation == Articulation::Retrigger { 0.0 } else { self.last_envelope };
        let target = midi_to_hz(note.note);
        if note.articulation == Articulation::Retrigger || note.glide <= 0.0 || index == 0 {
            self.glide_from = target;
            self.glide_start = t;
            self.glide_end = t;
        }
        else {
            // 滑音从当前实际音高出发，半音等速滑向目标。
            self.glide_from = self.last_pitch.max(target / 4.0);
            self.glide_start = note.at;
            self.glide_end = note.at + note.glide;
        }
        self.glide_target = target;
        if note.articulation == Articulation::BowChange {
            self.bow_direction = -self.bow_direction;
            self.bite_until = note.at + 0.035;
        }
        else {
            self.bite_until = 0.0;
        }
        self.sounding = index;
    }

    /// 滑音期间的瞬时音高（半音等速）；滑音结束后保持目标。
    fn pitch(&mut self, t: f32, target: f32) -> f32 {
        let value = if self.glide_end > self.glide_start && t < self.glide_end && self.glide_from > 0.0 {
            let u = (t - self.glide_start) / (self.glide_end - self.glide_start);
            let from = self.glide_from.log2();
            let to = target.log2();
            2.0_f32.powf(from + (to - from) * u)
        }
        else {
            target
        };
        self.last_pitch = value;
        value
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn phrase(notes: &[PhraseNote]) -> Vec<[f32; 2]> {
        render_phrase(Instrument::Bass, 7, 48000.0, notes).unwrap()
    }

    fn note(at: f32, duration: f32, pitch: u8, articulation: Articulation, glide: f32) -> PhraseNote {
        PhraseNote { at, duration, note: pitch, velocity: 0.9, articulation, glide }
    }

    /// 平滑包络（5 ms RMS 窗口）里显著音头的数量。
    fn attacks(samples: &[[f32; 2]]) -> usize {
        let window = 240;
        let envelope: Vec<f32> = samples
            .chunks(window)
            .map(|chunk| (chunk.iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / chunk.len() as f32).sqrt())
            .collect();
        let peak = envelope.iter().fold(0.0_f32, |acc, &value| acc.max(value));
        let mut heads = 0;
        let mut below = true;
        for value in &envelope {
            if *value < peak * 0.25 {
                below = true;
            }
            else if below && *value > peak * 0.5 {
                heads += 1;
                below = false;
            }
        }
        heads
    }

    /// Goertzel 主频检测（取给定样本窗）。
    fn dominant(window: &[f32], sample_rate: f32) -> f32 {
        let mut best = (0.0_f32, 0.0_f32);
        let mut hz = 40.0_f32;
        while hz <= 900.0 {
            let w = TAU * hz / sample_rate;
            let (mut s1, mut s2) = (0.0_f32, 0.0_f32);
            let mut s0 = 0.0_f32;
            for &x in window {
                s0 = x + 2.0 * w.cos() * s1 - s2;
                s2 = s1;
                s1 = s0;
            }
            let power = s1 * s1 + s2 * s2 - 2.0 * w.cos() * s1 * s2;
            if power > best.1 {
                best = (hz, power);
            }
            hz *= 1.02;
        }
        best.0
    }

    #[test]
    fn legato_has_one_attack_and_retrigger_has_two() {
        // 同一谱面：第二个音符在前一音符释放段开始前起音，断奏重起音、连奏不起音。
        let detached = phrase(&[note(0.0, 0.35, 45, Articulation::Retrigger, 0.0), note(0.28, 0.35, 48, Articulation::Retrigger, 0.0)]);
        let connected = phrase(&[note(0.0, 0.35, 45, Articulation::Retrigger, 0.0), note(0.28, 0.35, 48, Articulation::Legato, 0.04)]);
        assert_eq!(attacks(&detached), 2);
        assert_eq!(attacks(&connected), 1);
    }

    #[test]
    fn legato_glide_lands_on_the_target_pitch() {
        let samples = phrase(&[note(0.0, 0.4, 45, Articulation::Retrigger, 0.0), note(0.4, 0.6, 57, Articulation::Legato, 0.15)]);
        // 滑音结束后的稳态段主频必须落在目标 A#3 ≈ 233 Hz。
        let window: Vec<f32> = samples[(48000.0 * 0.62) as usize..(48000.0 * 0.72) as usize].iter().map(|frame| frame[0]).collect();
        let hz = dominant(&window, 48000.0);
        assert!((hz - midi_to_hz(57)).abs() / midi_to_hz(57) < 0.03, "glide settled at {hz} Hz");
    }

    #[test]
    fn bow_change_marks_the_boundary_without_a_new_attack() {
        // 换弓发生在持续发音的中段：前一音符尚未释放。
        let notes = [note(0.0, 0.6, 55, Articulation::Retrigger, 0.0), note(0.35, 0.35, 55, Articulation::BowChange, 0.0)];
        let samples = phrase(&notes);
        assert_eq!(attacks(&samples), 1, "a bow change must not restart the envelope");
        let rms = |range: std::ops::Range<usize>| {
            let chunk = &samples[range];
            (chunk.iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / chunk.len() as f32).sqrt()
        };
        let at_boundary = rms((48000.0 * 0.35) as usize..(48000.0 * 0.35) as usize + 240);
        let settled = rms((48000.0 * 0.5) as usize..(48000.0 * 0.5) as usize + 240);
        assert!(at_boundary > settled, "bow noise should raise boundary energy: {at_boundary} vs {settled}");
    }

    #[test]
    fn phrase_suffix_matches_the_whole_render_and_ends_quietly() {
        let notes = [note(0.0, 0.25, 45, Articulation::Retrigger, 0.0), note(0.25, 0.25, 50, Articulation::Legato, 0.05)];
        let whole = phrase(&notes);
        let suffix = render_phrase_from(Instrument::Bass, 7, 48000.0, &notes, 0.2).unwrap();
        assert_eq!(suffix, whole[(48000.0 * 0.2) as usize..], "positioning replays the same PCM");
        let tail = &whole[whole.len() - 240..];
        let level = (tail.iter().map(|frame| frame[0] * frame[0]).sum::<f32>() / tail.len() as f32).sqrt();
        assert!(level < 0.01, "the release must fade out, got {level}");
        let mut jump = 0.0_f32;
        for pair in whole.windows(2) {
            jump = jump.max((pair[1][0] - pair[0][0]).abs());
        }
        assert!(jump < 0.2, "no click at note boundaries, worst jump {jump}");
    }

    #[test]
    fn phrase_is_deterministic_and_validated() {
        let notes = [note(0.0, 0.2, 45, Articulation::Retrigger, 0.0), note(0.2, 0.2, 47, Articulation::Legato, 0.03)];
        assert_eq!(phrase(&notes), phrase(&notes));
        assert!(
            render_phrase(Instrument::Bass, 7, 48000.0, &[note(0.2, 0.2, 47, Articulation::Legato, 0.0)]).is_err(),
            "first note must retrigger"
        );
        assert!(
            render_phrase(
                Instrument::Pluck,
                7,
                48000.0,
                &[note(0.0, 0.2, 45, Articulation::Retrigger, 0.0), note(0.2, 0.2, 47, Articulation::Legato, 0.0)]
            )
            .is_err(),
            "a pluck cannot sustain"
        );
        assert!(
            render_phrase(
                Instrument::Bass,
                7,
                48000.0,
                &[note(0.3, 0.2, 45, Articulation::Retrigger, 0.0), note(0.1, 0.2, 47, Articulation::Retrigger, 0.0)]
            )
            .is_err(),
            "notes must be ordered"
        );
        assert!(
            render_phrase(
                Instrument::Bass,
                7,
                48000.0,
                &[note(0.0, 0.6, 45, Articulation::Retrigger, 0.0), note(0.2, 0.2, 47, Articulation::Legato, 0.0)]
            )
            .is_err(),
            "a taken-over voice must not revive the older note"
        );
        let single = [note(0.0, 0.5, 45, Articulation::Retrigger, 0.0)];
        assert_eq!(phrase_frame_count(48000.0, &single).unwrap(), ((0.5 + release_seconds(&single)) * 48000.0).ceil() as usize);
    }
}
