//! Song analysis: read a PCM WAV song into a deterministic profile.
//!
//! This is the neutral home of the structure a music-video flow starts from:
//! short-time energy, onset strength (energy rising edges), autocorrelation
//! tempo detection, beat phase and bar-energy segmentation. Everything is
//! deterministic — no random source and no trained model — and decoding goes
//! through `media.codec`, so every host gets the same answer for the same file.
//!
//! Supported inputs are PCM16, PCM24 and 32-bit float RIFF/WAVE. Other
//! containers are an explicit error: convert first, never guess.

use data_binary_wav::{parse_wav_f32, parse_wav_pcm16, parse_wav_pcm24};
use media_types::Error;

// Keep approximately 11.6 ms per analysis step at every source rate.
const HOP_SECONDS: f64 = 512.0 / 44_100.0;
const MIN_BPM: f64 = 60.0;
const MAX_BPM: f64 = 180.0;
const BEATS_PER_BAR: u32 = 4;

/// A section type derived from energy and position, not from annotation.
#[derive(Clone, Copy, Debug, PartialEq, Eq, data_model::ToData, data_model::FromData)]
#[serde(rename_all = "lowercase")]
pub enum SectionKind {
    /// Opening low-energy section.
    Intro,
    /// Main low/mid-energy section.
    Verse,
    /// High-energy section, or the relative loudest one.
    Chorus,
    /// Closing low-energy section.
    Outro,
}

/// One detected section: bar-aligned start/end and its peak energy.
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
pub struct SongSection {
    /// Stable identifier in section order, `s1`, `s2`, …
    pub id: String,
    /// Derived kind.
    pub kind: SectionKind,
    /// Start in seconds relative to the audio start.
    pub start: f64,
    /// End in seconds relative to the audio start.
    pub end: f64,
    /// Mean energy of the loudest 10% frames, normalized to 0..=1.
    pub energy: f64,
    /// Nearest number of bars, counting a short section as one.
    pub bars: u32,
}

/// The first-hand facts an MV flow consumes: tempo, beat phase and sections.
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
pub struct SongProfile {
    /// Detected tempo in beats per minute, one decimal place.
    pub bpm: f64,
    /// Beats per bar the analysis assumes (4).
    pub beats_per_bar: u32,
    /// Audio length in seconds.
    pub duration_seconds: f64,
    /// Sample rate declared by the file.
    pub sample_rate: u32,
    /// Offset of the first beat from the audio start, in seconds.
    pub beat_offset_seconds: f64,
    /// Detected sections in time order.
    pub sections: Vec<SongSection>,
    /// 速度置信度 `0..=1`：最佳网格相对最近竞争网格的领先幅度。
    /// 缺失表示旧版存档，无法据此判断可信度。
    #[serde(default)]
    pub confidence: f64,
    /// 产生该档案的分析器版本，旧版存档为空。
    #[serde(default)]
    pub analyzer: String,
    /// 输入文件的内容摘要，旧版存档或内存入口为空。
    #[serde(default)]
    pub input_digest: String,
}

/// 当前分析器版本，写进档案以便判断结果来源。
pub const ANALYZER_VERSION: &str = "media.audio/profile-v2";

/// Analyzes a PCM WAV song on disk.
///
/// A missing file, an unsupported container/format or an audio shorter than one
/// second is an explicit `invalid_input` error.
pub fn analyze_wav(path: &str) -> Result<SongProfile, Error> {
    let bytes = std::fs::read(path).map_err(|error| Error::invalid_input(format!("wav: cannot read {path}: {error}")))?;
    let (sample_rate, samples) =
        decode_mono(&bytes).ok_or_else(|| Error::invalid_input(format!("wav: {path} is not a PCM16, PCM24 or float32 RIFF/WAVE file")))?;
    let mut profile = analyze_mono(&samples, sample_rate)?;
    profile.input_digest = media_types::digest(&bytes);
    Ok(profile)
}

/// Analyzes already-decoded mono samples at their real sample rate.
///
/// `sample_rate` is the input contract: nothing is resampled, and a rate of 0
/// or audio shorter than one second is rejected instead of guessed around.
pub fn analyze_mono(samples: &[f32], sample_rate: u32) -> Result<SongProfile, Error> {
    if sample_rate == 0 {
        return Err(Error::invalid_input("song: sample rate must be positive"));
    }
    let rate = f64::from(sample_rate);
    let duration_seconds = samples.len() as f64 / rate;
    if duration_seconds < 1.0 {
        return Err(Error::invalid_input(format!("song: need at least 1 second of audio, got {duration_seconds:.2}s")));
    }

    let hop = (rate * HOP_SECONDS).round().max(1.0) as usize;
    let window = hop * 2;
    let frames = if samples.len() >= window { (samples.len() - window) / hop + 1 } else { 1 };
    let mut energy = vec![0.0f64; frames];
    let mut onset = vec![0.0; frames];
    let mut previous = 0.0;
    for (frame, slot) in energy.iter_mut().enumerate() {
        let start = frame * hop;
        let mut sum = 0.0;
        let mut transient = 0.0;
        let mut last = if start == 0 { 0.0 } else { f64::from(samples[start - 1]) };
        for &value in &samples[start..(start + window).min(samples.len())] {
            let sample = f64::from(value);
            sum += sample * sample;
            transient += (sample - last).powi(2);
            last = sample;
        }
        *slot = (sum / window as f64).sqrt();
        // First differences emphasize attacks over sustained bass and pads.
        // Keep the full-band energy above for the separate section decision.
        let level = transient.sqrt();
        onset[frame] = (level - previous).max(0.0);
        previous = level;
    }
    let (bpm, beat_offset_seconds, confidence) = detect_tempo(&onset, &energy, rate / hop as f64)?;
    let bar_seconds = 60.0 * f64::from(BEATS_PER_BAR) / bpm;
    let sections = segment(&energy, bar_seconds, hop as f64 / rate, duration_seconds, beat_offset_seconds);

    Ok(SongProfile {
        bpm,
        beats_per_bar: BEATS_PER_BAR,
        duration_seconds,
        sample_rate,
        beat_offset_seconds,
        sections,
        confidence,
        analyzer: ANALYZER_VERSION.to_string(),
        input_digest: String::new(),
    })
}

/// Decodes a RIFF/WAVE payload into a mono envelope source.
fn decode_mono(bytes: &[u8]) -> Option<(u32, Vec<f32>)> {
    if let Some(wav) = parse_wav_pcm16(bytes) {
        return Some((wav.sample_rate, downmix(&wav.frames)));
    }
    if let Some(wav) = parse_wav_pcm24(bytes) {
        return Some((wav.sample_rate, downmix(&wav.frames)));
    }
    let wav = parse_wav_f32(bytes)?;
    Some((wav.sample_rate, downmix(&wav.frames)))
}

fn downmix(frames: &[[f32; 2]]) -> Vec<f32> {
    frames.iter().map(|[left, right]| 0.5 * (left + right)).collect()
}

/// Search a fractional beat period instead of rounding each beat to a hop.
/// A recurring syncopation may dominate a single lag. Reward attacks that
/// stay together over the whole excerpt and repeat over one and two bars.
fn detect_tempo(onset: &[f64], energy: &[f64], hops_per_second: f64) -> Result<(f64, f64, f64), Error> {
    let max_period = (hops_per_second * 60.0 / MIN_BPM).ceil() as usize;
    let power: f64 = onset.iter().map(|x| x * x).sum();
    if power <= 0.0 || !power.is_finite() {
        return Err(Error::invalid_input("song: cannot infer tempo from silence or non-finite samples"));
    }
    let max_lag = (max_period * 8 + 2).min(onset.len());
    let correlations: Vec<_> = (0..max_lag)
        .map(|lag| onset.iter().zip(&onset[lag..]).map(|(a, b)| a * b).sum::<f64>() / power)
        .collect();
    let mut bins = vec![0.0_f64; max_period.max(1)];
    let mut best = (0.0, MIN_BPM);
    let mut scored = Vec::with_capacity(((MAX_BPM - MIN_BPM) * 10.0) as usize);
    for tenth in (MIN_BPM * 10.0) as u32..=(MAX_BPM * 10.0) as u32 {
        let bpm = f64::from(tenth) / 10.0;
        let period = 60.0 * hops_per_second / bpm;
        let count = (period.round() as usize).max(1);
        bins[..count].fill(0.0);
        for (i, &strength) in onset.iter().enumerate() {
            if strength > 0.0 {
                // A rising edge enters the second half of the analysis window.
                let phase = (i as f64 + 1.5) * count as f64 / period;
                bins[phase.round() as usize % count] += strength;
            }
        }
        let (pulse, _) = strongest_pulse(&bins[..count]);
        let mut repetition = 1.0;
        for (beats, weight) in [(1.0, 0.30), (2.0, 0.35), (4.0, 0.60), (8.0, 0.30)] {
            let lag = (period * beats).round() as usize;
            let peak = (lag.saturating_sub(1)..=lag + 1)
                .filter_map(|k| correlations.get(k)).copied().fold(0.0_f64, f64::max);
            repetition += weight * peak;
        }
        // Short grids collect more accidental coincidences. Correct for this
        // without privileging a specific genre or making half-time compulsory.
        let score = pulse * period.powf(0.3) * repetition;
        scored.push((bpm, score));
        if score > best.0 {
            best = (score, bpm);
        }
    }
    // 置信度是“最佳网格比最近的竞争网格强多少”：稳定节拍得到高分，噪声或自由速度
    // 得到低分。半速与倍速描述的是同一套节拍网格（只是疏密不同），不作为竞争读数。
    let metrical = |bpm: f64| {
        let ratio = bpm / best.1;
        [1.0, 0.5, 2.0].iter().any(|target| (ratio - target).abs() / target < 0.06)
    };
    let rival = scored
        .iter()
        .filter(|(bpm, _)| !metrical(*bpm))
        .map(|(_, score)| *score)
        .fold(0.0_f64, f64::max);
    let confidence = if best.0 > 0.0 { ((best.0 - rival) / best.0).clamp(0.0, 1.0) } else { 0.0 };
    // Hi-hat patterns often stress the offbeat. Recover phase separately
    // from the full-band pulse (kick) and the transient pulse (snare).
    let period = 60.0 * hops_per_second / best.1;
    let count = (period.round() as usize).max(1);
    bins[..count].fill(0.0);
    let rise = |i: usize| {
        let previous = if i == 0 { 0.0 } else { energy[i - 1] };
        (energy[i] - previous).max(0.0).powi(2)
    };
    let bass_mass = (0..energy.len()).map(rise).sum::<f64>().max(f64::MIN_POSITIVE);
    let edge_mass = onset.iter().sum::<f64>();
    for (i, &strength) in onset.iter().enumerate() {
        let phase = (i as f64 + 1.5) * count as f64 / period;
        // Window zero may contain the very first note before a rise is
        // measurable. Anchor it at the file edge, not a window and a half in.
        let bin = if i == 0 { 0 } else { phase.round() as usize % count };
        bins[bin] += 2.0 * rise(i) / bass_mass + strength / edge_mass;
    }
    let (_, phase) = strongest_pulse(&bins[..count]);
    let offset = if phase <= 1 || phase + 1 == count { 0.0 } else { phase as f64 * 60.0 / (count as f64 * best.1) };
    Ok((best.1, offset, confidence))
}

fn strongest_pulse(bins: &[f64]) -> (f64, usize) {
    let count = bins.len();
    let mut phase = 0;
    let mut strongest = 0.0;
    for i in 0..count {
        let pulse = bins[i] + (bins[(i + count - 1) % count] + bins[(i + 1) % count]) * 0.66;
        if pulse > strongest {
            (phase, strongest) = (i, pulse);
        }
    }
    (strongest, phase)
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Bucket {
    High,
    Low,
    Mid,
}

fn bucket(value: f64) -> Bucket {
    if value > 0.72 {
        Bucket::High
    }
    else if value < 0.45 {
        Bucket::Low
    }
    else {
        Bucket::Mid
    }
}

#[derive(Clone, Copy)]
struct Run {
    from: usize,
    to: usize,
}

fn average(values: &[f64], run: Run) -> f64 {
    let mut sum = 0.0f64;
    for index in run.from..=run.to {
        sum += values.get(index).copied().unwrap_or(0.0);
    }
    sum / (run.to - run.from + 1).max(1) as f64
}

fn segment(energy: &[f64], bar_seconds: f64, frame_seconds: f64, duration_seconds: f64, offset: f64) -> Vec<SongSection> {
    // Round each boundary once. Carry pickups and the last partial measure
    // into the outer sections so timed lyrics can cover the whole recording.
    let bar_count = ((duration_seconds - offset) / bar_seconds).round().max(1.0) as usize;
    let boundary = |bar: usize| {
        if bar == 0 { 0.0 } else if bar == bar_count { duration_seconds } else { offset + bar as f64 * bar_seconds }
    };
    let mut bar_energy = Vec::with_capacity(bar_count);
    for bar in 0..bar_count {
        let start = (boundary(bar) / frame_seconds).round() as usize;
        let end = ((boundary(bar + 1) / frame_seconds).round() as usize).min(energy.len());
        // The loudest 10% frames per bar: sparse hits are not averaged away and
        // a boundary bar is not flattened by the 50/50 split.
        let mut window: Vec<f64> = if start < end { energy[start..end].to_vec() } else { Vec::new() };
        window.sort_by(|left, right| right.partial_cmp(left).unwrap_or(std::cmp::Ordering::Equal));
        let top = ((window.len() as f64 * 0.1).floor() as usize).max(1);
        let mut sum = 0.0f64;
        for value in window.iter().take(top) {
            sum += value;
        }
        bar_energy.push(sum / top as f64);
    }
    let peak = bar_energy.iter().copied().fold(0.0f64, f64::max).max(1e-9);
    let normalized: Vec<f64> = bar_energy.iter().map(|value| value / peak).collect();

    let mut runs: Vec<Run> = Vec::new();
    for (index, value) in normalized.iter().enumerate() {
        if let Some(last) = runs.last_mut() {
            if bucket(*value) == bucket(average(&normalized, *last)) {
                last.to = index;
                continue;
            }
        }
        runs.push(Run { from: index, to: index });
    }

    // Fold internal runs shorter than two bars into the energy-closer
    // neighbour; the first and last run stay short because short intro/outro
    // sections are real.
    let mut merged = true;
    while merged && runs.len() > 1 {
        merged = false;
        let mut index = 0;
        while index < runs.len() {
            let run = runs[index];
            if run.to - run.from + 1 >= 2 || index == 0 || index == runs.len() - 1 {
                index += 1;
                continue;
            }
            let own = average(&normalized, run);
            let previous = index.checked_sub(1).map(|at| (at, (average(&normalized, runs[at]) - own).abs()));
            let next = (index + 1 < runs.len()).then(|| (index + 1, (average(&normalized, runs[index + 1]) - own).abs()));
            let target = match (previous, next) {
                (None, None) => None,
                (Some(previous), None) => Some(previous.0),
                (None, Some(next)) => Some(next.0),
                (Some(previous), Some(next)) => Some(if previous.1 <= next.1 { previous.0 } else { next.0 }),
            };
            let Some(target) = target
            else {
                break;
            };
            let (from, to) = (run.from, run.to);
            runs[target].from = runs[target].from.min(from);
            runs[target].to = runs[target].to.max(to);
            runs.remove(index);
            merged = true;
            break;
        }
    }

    let mut sections: Vec<SongSection> = runs
        .iter()
        .enumerate()
        .map(|(index, run)| {
            let start = boundary(run.from);
            let end = boundary(run.to + 1);
            let energy_value = average(&normalized, *run);
            let kind = match bucket(energy_value) {
                Bucket::High => SectionKind::Chorus,
                Bucket::Low if index == 0 => SectionKind::Intro,
                Bucket::Low if index == runs.len() - 1 => SectionKind::Outro,
                _ => SectionKind::Verse,
            };
            SongSection {
                id: format!("s{}", index + 1),
                kind,
                start,
                end,
                energy: (energy_value * 100.0).round() / 100.0,
                bars: (run.to - run.from + 1) as u32,
            }
        })
        .collect();

    // Relative call: the clearly loudest section is the chorus even when no
    // absolute threshold was crossed.
    let mut energies: Vec<f64> = sections.iter().map(|section| section.energy).collect();
    energies.sort_by(|left, right| left.partial_cmp(right).unwrap_or(std::cmp::Ordering::Equal));
    let median = energies.get(energies.len() / 2).copied().unwrap_or(0.0);
    let mut loudest = 0usize;
    for (index, section) in sections.iter().enumerate() {
        if section.energy > sections[loudest].energy {
            loudest = index;
        }
    }
    let peak_energy = sections[loudest].energy;
    if sections[loudest].kind != SectionKind::Chorus && peak_energy > 0.5 && peak_energy > median * 1.35 {
        sections[loudest].kind = SectionKind::Chorus;
    }
    sections
}


#[cfg(test)]
mod tests {
    use super::*;

    fn click_track(bpm: f64, seconds: f64, sample_rate: u32) -> Vec<f32> {
        let total = (seconds * f64::from(sample_rate)) as usize;
        let mut samples = vec![0.0f32; total];
        let period = (60.0 / bpm * f64::from(sample_rate)) as usize;
        let burst = (sample_rate as usize / 125).max(1);
        let mut at = 0;
        while at < total {
            for i in 0..burst {
                if at + i >= total {
                    break;
                }
                let t = i as f32 / sample_rate as f32;
                let envelope = (-40.0 * t).exp();
                samples[at + i] = (std::f32::consts::TAU * 1000.0 * t).sin() * envelope * 0.8;
            }
            at += period;
        }
        samples
    }

    #[test]
    fn a_steady_click_track_reports_tempo_with_high_confidence() {
        let profile = analyze_mono(&click_track(120.0, 6.0, 44_100), 44_100).unwrap();
        assert!((profile.bpm - 120.0).abs() < 1.0, "{}", profile.bpm);
        assert!(profile.confidence > 0.5, "{}", profile.confidence);
        assert_eq!(profile.analyzer, ANALYZER_VERSION);
        assert!(profile.input_digest.is_empty());
    }

    #[test]
    fn noise_scores_lower_confidence_than_a_steady_beat() {
        let mut state = 0x5eed_f00du32;
        let noise: Vec<f32> = (0..44_100 * 4)
            .map(|_| {
                state = state.wrapping_mul(1_664_525).wrapping_add(1_013_904_223);
                (state >> 8) as f32 / (1u32 << 24) as f32 * 2.0 - 1.0
            })
            .collect();
        let noisy = analyze_mono(&noise, 44_100).unwrap();
        let clicked = analyze_mono(&click_track(120.0, 4.0, 44_100), 44_100).unwrap();
        assert!(clicked.confidence > noisy.confidence, "{} vs {}", clicked.confidence, noisy.confidence);
    }

    #[test]
    fn a_legacy_profile_without_provenance_still_loads() {
        let json = r#"{"bpm":120.0,"beats_per_bar":4,"duration_seconds":10.0,"sample_rate":44100,"beat_offset_seconds":0.0,"sections":[]}"#;
        let value = data_text_json::data::parse_data(json).unwrap();
        let profile = <SongProfile as data_model::FromData>::from_data(&value).unwrap();
        assert_eq!(profile.confidence, 0.0);
        assert!(profile.analyzer.is_empty());
        assert!(profile.input_digest.is_empty());
    }
}
