//! Voice spec: the singing-voice input contract.
//!
//! A song is a spec, not an audio asset: syllables with an onset consonant, a
//! vowel, a pitch and a duration in beats. Everything is deterministic — the
//! same spec and seed render byte-identical samples. This is categorical
//! (formant) synthesis with explicit, honest control: pitch, duration, vowel
//! quality and onset class. It is not a neural voicebank and does not pretend
//! to be one; per-speaker timbre modelling is a separate, later contract.

use media_types::Error;
use serde::{Deserialize, Serialize};

/// A sung vowel. The five cardinal vowels are the first contract; diphthongs
/// and reduced vowels are future work and must not be smuggled in as strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(rename_all = "lowercase")]
pub enum Vowel {
    /// 「あ / a / 阿」
    A,
    /// 「え / e / 诶」
    E,
    /// 「い / i / 衣」
    I,
    /// 「お / o / 哦」
    O,
    /// 「う / u / 乌」
    U,
}

impl Vowel {
    /// Every contracted vowel, in canonical order (bindings list capabilities
    /// from this one source — never a hand-copied string array).
    pub const ALL: [Self; 5] = [Self::A, Self::E, Self::I, Self::O, Self::U];

    /// kebab-case spelling, authoritative for spec parsing.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::A => "a",
            Self::E => "e",
            Self::I => "i",
            Self::O => "o",
            Self::U => "u",
        }
    }

    /// Parses the kebab-case spelling.
    ///
    /// # Errors
    /// Unknown names are an explicit `invalid_input`, never a silent vowel
    /// fallback.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "a" => Ok(Self::A),
            "e" => Ok(Self::E),
            "i" => Ok(Self::I),
            "o" => Ok(Self::O),
            "u" => Ok(Self::U),
            other => Err(Error::invalid_input(format!("unknown vowel `{other}` (a|e|i|o|u)"))),
        }
    }

    /// Formant centre frequencies (F1, F2, F3) in Hz for a neutral adult voice.
    #[must_use]
    pub const fn formants(self) -> [f32; 3] {
        match self {
            Self::A => [800.0, 1200.0, 2550.0],
            Self::E => [400.0, 2000.0, 2550.0],
            Self::I => [300.0, 2300.0, 3000.0],
            Self::O => [450.0, 900.0, 2450.0],
            Self::U => [325.0, 850.0, 2350.0],
        }
    }
}

/// A syllable-onset consonant class. Classes, not phones: the contract is the
/// audible event (fricative, plosive, nasal, glide), not an IPA inventory.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(rename_all = "lowercase")]
pub enum Onset {
    /// Noisy fricative (s / sh / し).
    S,
    /// Plosive burst (t / k / た行).
    T,
    /// Nasal hum (n / m / な行・ま行).
    N,
    /// Liquid glide (r / l / ら行).
    R,
    /// Glide from the /u/ colour (w / わ行).
    W,
    /// Glide from the /i/ colour (y / や行).
    Y,
    /// Labial fricative-ish (f / h / ふ行).
    F,
}

impl Onset {
    /// Every contracted onset class, in canonical order.
    pub const ALL: [Self; 7] = [Self::S, Self::T, Self::N, Self::R, Self::W, Self::Y, Self::F];

    /// kebab-case spelling, authoritative for spec parsing.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::S => "s",
            Self::T => "t",
            Self::N => "n",
            Self::R => "r",
            Self::W => "w",
            Self::Y => "y",
            Self::F => "f",
        }
    }

    /// Parses the kebab-case spelling.
    ///
    /// # Errors
    /// Unknown names are an explicit `invalid_input`.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "s" => Ok(Self::S),
            "t" => Ok(Self::T),
            "n" => Ok(Self::N),
            "r" => Ok(Self::R),
            "w" => Ok(Self::W),
            "y" => Ok(Self::Y),
            "f" => Ok(Self::F),
            other => Err(Error::invalid_input(format!("unknown onset `{other}` (s|t|n|r|w|y|f)"))),
        }
    }
}

/// A syllable-final nasal coda.
///
/// Sung syllables in Japanese and Mandarin end on a nasal far more often than
/// on an open vowel, so without codas 「ほん」 can only ever be sung as 「ほ」.
/// Only the three voiced nasal codas are contracted: they continue the one
/// phonation chain instead of interrupting it. Oral stops and fricative codas
/// are not part of this contract and must not be smuggled in as strings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(rename_all = "lowercase")]
pub enum Coda {
    /// Alveolar nasal 「ん / n / 恩」.
    N,
    /// Bilabial nasal 「m / む」.
    M,
    /// Velar nasal 「ng / エヌ」.
    Ng,
}

impl Coda {
    /// Every contracted coda, in canonical order.
    pub const ALL: [Self; 3] = [Self::N, Self::M, Self::Ng];

    /// kebab-case spelling, authoritative for spec parsing.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::N => "n",
            Self::M => "m",
            Self::Ng => "ng",
        }
    }

    /// Parses the kebab-case spelling.
    ///
    /// # Errors
    /// Unknown names are an explicit `invalid_input`, never a silent coda
    /// fallback.
    pub fn parse(raw: &str) -> Result<Self, Error> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "n" => Ok(Self::N),
            "m" => Ok(Self::M),
            "ng" => Ok(Self::Ng),
            other => Err(Error::invalid_input(format!("unknown coda `{other}` (n|m|ng)"))),
        }
    }

    /// Nasal formant centres (F1, F2, F3) in Hz.
    ///
    /// F1 sits at the nasal low-frequency resonance and F3 keeps the tract order
    /// identical to a vowel, so switching into a coda never rebuilds the filter
    /// and never drops the shared vocal-tract state.
    #[must_use]
    pub const fn formants(self) -> [f32; 3] {
        match self {
            Self::N => [250.0, 1000.0, 2400.0],
            Self::M => [250.0, 800.0, 2400.0],
            Self::Ng => [250.0, 2100.0, 2400.0],
        }
    }
}

/// One sung syllable.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct Syllable {
    /// Onset consonant class; `None` sings the vowel alone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub onset: Option<Onset>,
    /// The vowel the syllable settles on.
    pub vowel: Vowel,
    /// Nasal coda closing the syllable; `None` ends on the open vowel.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub coda: Option<Coda>,
    /// Fundamental frequency in Hz (40..1200).
    pub pitch: f32,
    /// Duration in beats at the song tempo (0.05..8).
    pub beats: f32,
}

/// Vibrato: periodic pitch modulation while a syllable sustains.
#[derive(Clone, Copy, Debug, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(default, deny_unknown_fields)]
pub struct Vibrato {
    /// Modulation rate in Hz (0..10).
    pub rate_hz: f32,
    /// Pitch depth as a fraction of the carrier (0..0.3).
    pub depth: f32,
    /// Seconds after syllable onset before vibrato reaches full depth.
    pub delay_s: f32,
}

impl Default for Vibrato {
    fn default() -> Self {
        Self { rate_hz: 5.5, depth: 0.02, delay_s: 0.12 }
    }
}

fn default_formant_scale() -> f32 {
    1.0
}

/// 一处换气：在第 `before` 个音节之前插入一段静音。
///
/// 长句需要换气点，而换气不是音节：它没有元音、没有音高，也不参与协同发音，
/// 只把后面的音节整体后移。`before` 等于音节数时是收尾的静音。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct Rest {
    /// 第几个音节之前换气，0..=音节数。
    pub before: usize,
    /// 换气长度（拍），0.05..=16。
    pub beats: f32,
}

/// 一段乐句：从第 `from` 个音节起覆盖速率、音量与共振峰缩放。
///
/// 段落不是新的音符层，只是把整首的默认值按位置切开：没写的字段沿用整首，
/// 第一段之前的部分也沿用整首。`from` 必须严格递增且落在歌词之内。
#[derive(Clone, Copy, Debug, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct Section {
    /// 起点音节下标，0..音节数；不必是 0。
    pub from: usize,
    /// 该段的速率（BPM），20..=400；缺省沿用整首。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub tempo_bpm: Option<f32>,
    /// 该段的音量，0..=1；缺省沿用整首。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub volume: Option<f32>,
    /// 该段的共振峰缩放，0.5..=2；缺省沿用整首。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub formant_scale: Option<f32>,
}

/// The singing-voice input contract: one deterministic, controllable song.
///
/// The wire shape is the Rust snake_case field names (`tempo_bpm`,
/// `rate_hz`, `delay_s`) — domain crates never rename fields to JS style;
/// bindings do that mapping at their own boundary. Unknown keys are rejected
/// instead of silently ignored, so a misspelt control can never render a
/// different song than the author asked for.
#[derive(Clone, Debug, Serialize, Deserialize, data_model::ToData, data_model::FromData)]
#[serde(default, deny_unknown_fields)]
pub struct VoiceSpec {
    /// The lyric: an ordered list of syllables. Empty is invalid.
    pub syllables: Vec<Syllable>,
    /// Song tempo in beats per minute (20..400).
    pub tempo_bpm: f32,
    /// Sustained-vowel vibrato.
    pub vibrato: Vibrato,
    /// Breath noise mixed into the voiced source, 0..1 (default 0.08).
    pub breath: f32,
    /// 整体增益，0..1（默认 0.8）。
    pub volume: f32,
    /// 共振峰缩放，0.5..=2（默认 1），大于 1 更像小体型、小于 1 更低沉。
    #[serde(default = "default_formant_scale")]
    pub formant_scale: f32,
    /// Random seed for the breath stream (`media.digital-signal-processing::Rng` contract, default 1).
    pub seed: u32,
    /// 歌词里的词：把连续音节分组，供词级对齐使用。缺省为空，此时只给音节时间。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub words: Vec<crate::timing::WordSpan>,
    /// 换气点：在每个声明的音节之前插入静音。缺省为空，旧歌逐字节不变。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub rests: Vec<Rest>,
    /// 段落覆盖：按音节下标切开速率、音量与共振峰缩放。缺省为空。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub sections: Vec<Section>,
}

impl VoiceSpec {
    /// A spec with defaults for tempo, vibrato, breath, volume and seed.    #[must_use]
    pub fn new(syllables: Vec<Syllable>) -> Self {
        Self {
            syllables,
            tempo_bpm: 120.0,
            vibrato: Vibrato::default(),
            breath: 0.08,
            volume: 0.8,
            formant_scale: default_formant_scale(),
            seed: 1,
            words: Vec::new(),
            rests: Vec::new(),
            sections: Vec::new(),
        }
    }

    /// Total duration in seconds including the rests and the section tempos.
    #[must_use]
    pub fn duration_seconds(&self) -> f32 {
        if self.sections.is_empty() {
            let beats: f32 =
                self.syllables.iter().map(|s| s.beats.max(0.0)).sum::<f32>() + self.rests.iter().map(|rest| rest.beats.max(0.0)).sum::<f32>();
            return beats * 60.0 / self.tempo_bpm.max(1.0);
        }
        let mut seconds = 0.0;
        for index in 0..self.syllables.len() {
            let tempo = self.tempo_at(index).max(1.0);
            seconds += (self.rest_beats_before(index) + self.syllables[index].beats) * 60.0 / tempo;
        }
        let tail = self.rest_beats_before(self.syllables.len());
        seconds + tail * 60.0 / self.tempo_at(self.syllables.len()).max(1.0)
    }

    /// 第 `before` 个音节之前要换多少拍；同一位置只允许一处换气。
    #[must_use]
    pub fn rest_beats_before(&self, before: usize) -> f32 {
        self.rests.iter().filter(|rest| rest.before == before).map(|rest| rest.beats).sum()
    }

    /// 第 `index` 个音节所在的段落；`index` 可以等于音节数（收尾换气用）。
    fn section_at(&self, index: usize) -> Option<&Section> {
        self.sections.iter().rev().find(|section| section.from <= index)
    }

    /// 第 `index` 个音节的速率，段落覆盖优先。
    #[must_use]
    pub fn tempo_at(&self, index: usize) -> f32 {
        self.section_at(index).and_then(|section| section.tempo_bpm).unwrap_or(self.tempo_bpm)
    }

    /// 第 `index` 个音节的音量，段落覆盖优先。
    #[must_use]
    pub fn volume_at(&self, index: usize) -> f32 {
        self.section_at(index).and_then(|section| section.volume).unwrap_or(self.volume)
    }

    /// 第 `index` 个音节的共振峰缩放，段落覆盖优先。
    #[must_use]
    pub fn formant_scale_at(&self, index: usize) -> f32 {
        self.section_at(index).and_then(|section| section.formant_scale).unwrap_or(self.formant_scale)
    }

    /// Validates every range: empty lyric, out-of-range pitch/beats/tempo,
    /// non-finite values and volume/breath bounds are explicit
    /// `invalid_input` errors — the Rust domain owns the contract, bindings
    /// only map errors.
    ///
    /// # Errors
    /// Returns `invalid_input` describing the first violated range.
    pub fn validate(&self) -> Result<(), Error> {
        if self.syllables.is_empty() {
            return Err(Error::invalid_input("voice: the lyric must have at least one syllable"));
        }
        if !(20.0..=400.0).contains(&self.tempo_bpm) || !self.tempo_bpm.is_finite() {
            return Err(Error::invalid_input(format!("voice: tempo {} outside 20..400 bpm", self.tempo_bpm)));
        }
        if !(0.0..=1.0).contains(&self.volume) || !self.volume.is_finite() {
            return Err(Error::invalid_input(format!("voice: volume {} outside 0..1", self.volume)));
        }
        if !(0.5..=2.0).contains(&self.formant_scale) || !self.formant_scale.is_finite() {
            return Err(Error::invalid_input(format!("voice: formant scale {} outside 0.5..2", self.formant_scale)));
        }
        if !(0.0..=1.0).contains(&self.breath) || !self.breath.is_finite() {
            return Err(Error::invalid_input(format!("voice: breath {} outside 0..1", self.breath)));
        }
        if !(0.0..=10.0).contains(&self.vibrato.rate_hz) || !self.vibrato.rate_hz.is_finite() {
            return Err(Error::invalid_input(format!("voice: vibrato rate {} outside 0..10 Hz", self.vibrato.rate_hz)));
        }
        if !(0.0..=0.3).contains(&self.vibrato.depth) || !self.vibrato.depth.is_finite() {
            return Err(Error::invalid_input(format!("voice: vibrato depth {} outside 0..0.3", self.vibrato.depth)));
        }
        if !(0.0..=2.0).contains(&self.vibrato.delay_s) || !self.vibrato.delay_s.is_finite() {
            return Err(Error::invalid_input(format!("voice: vibrato delay {} outside 0..2 s", self.vibrato.delay_s)));
        }
        for (index, syllable) in self.syllables.iter().enumerate() {
            if !(40.0..=1200.0).contains(&syllable.pitch) || !syllable.pitch.is_finite() {
                return Err(Error::invalid_input(format!("voice: syllable {index} pitch {} outside 40..1200 Hz", syllable.pitch)));
            }
            if !(0.05..=8.0).contains(&syllable.beats) || !syllable.beats.is_finite() {
                return Err(Error::invalid_input(format!("voice: syllable {index} beats {} outside 0.05..8", syllable.beats)));
            }
        }
        if !self.words.is_empty() {
            for (index, word) in self.words.iter().enumerate() {
                if word.text.trim().is_empty() || word.syllables == 0 {
                    return Err(Error::invalid_input(format!("voice: word {index} needs a non-empty text and at least one syllable")));
                }
            }
            let covered: usize = self.words.iter().map(|word| word.syllables).sum();
            if covered != self.syllables.len() {
                return Err(Error::invalid_input(format!("voice: words cover {covered} syllables but the lyric has {}", self.syllables.len())));
            }
        }
        let mut previous = None;
        for (index, rest) in self.rests.iter().enumerate() {
            if rest.before > self.syllables.len() {
                return Err(Error::invalid_input(format!(
                    "voice: rest {index} sits before syllable {} but the lyric has {}",
                    rest.before,
                    self.syllables.len()
                )));
            }
            if !(0.05..=16.0).contains(&rest.beats) || !rest.beats.is_finite() {
                return Err(Error::invalid_input(format!("voice: rest {index} beats {} outside 0.05..16", rest.beats)));
            }
            if previous.is_some_and(|last| rest.before <= last) {
                return Err(Error::invalid_input("voice: rests must be declared once per position in lyric order"));
            }
            previous = Some(rest.before);
        }
        let mut previous = None;
        for (index, section) in self.sections.iter().enumerate() {
            if section.from >= self.syllables.len() || previous.is_some_and(|last| section.from <= last) {
                return Err(Error::invalid_input(format!(
                    "voice: section {index} starts at syllable {} outside the lyric or out of order",
                    section.from
                )));
            }
            if section.tempo_bpm.is_none() && section.volume.is_none() && section.formant_scale.is_none() {
                return Err(Error::invalid_input(format!("voice: section {index} overrides nothing")));
            }
            if let Some(tempo) = section.tempo_bpm {
                if !(20.0..=400.0).contains(&tempo) || !tempo.is_finite() {
                    return Err(Error::invalid_input(format!("voice: section {index} tempo {tempo} outside 20..400 bpm")));
                }
            }
            if let Some(volume) = section.volume {
                if !(0.0..=1.0).contains(&volume) || !volume.is_finite() {
                    return Err(Error::invalid_input(format!("voice: section {index} volume {volume} outside 0..1")));
                }
            }
            if let Some(scale) = section.formant_scale {
                if !(0.5..=2.0).contains(&scale) || !scale.is_finite() {
                    return Err(Error::invalid_input(format!("voice: section {index} formant scale {scale} outside 0.5..2")));
                }
            }
            previous = Some(section.from);
        }
        Ok(())
    }
}

impl Default for VoiceSpec {
    fn default() -> Self {
        Self::new(Vec::new())
    }
}
