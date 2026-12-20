//! Reopening a delivered file and reporting what it actually contains.
//!
//! A render report describes what the renderer *intended* to write. This module
//! opens the delivered file again with the decoder and reports facts: the frame
//! size, whether sampled frames decode, how bright they are, and the measured
//! audio level. It exists so a delivery can be checked without trusting the
//! process that produced it.
//!
//! Limits that are stated instead of hidden:
//!
//! - Frames are *sampled* at evenly spaced times. This proves the file decodes
//!   at those points; it is not a full frame count. The audio track gives an
//!   exact duration when one exists.
//! - A near-black sample and a frozen pair are reported as suspects, not as
//!   automatic failures: a dark scene and a held shot are legitimate.
//! - Nothing here re-encodes or repairs the file.

use std::path::Path;

use media_codec::{DecodeLimits, MediaLibrary};
use media_types::Error;

/// One sampled frame.
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
pub struct SampleReport {
    /// Sample index, `0..probes`.
    pub index: usize,
    /// Time in seconds the sample was taken at.
    pub seconds: f64,
    /// Mean luminance in `0..=1`.
    pub mean_luma: f32,
    /// Absolute luminance change from the previous sample; `0.0` for the first.
    pub jump: f32,
    /// Signed luminance change from the previous sample, for flash detection.
    #[serde(default)]
    pub delta: f32,
    /// Whether two neighbouring samples are byte-identical.
    pub frozen: bool,
}

/// Measured audio facts of the delivered file.
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
pub struct AudioReport {
    /// Decoded sample rate.
    pub sample_rate: u32,
    /// Channels the decoded track actually carries.
    pub channels: u32,
    /// Interleaved frames measured.
    pub frames: u64,
    /// Exact duration of the decoded audio.
    pub seconds: f64,
    /// Peak level in dBFS.
    pub peak_db: f32,
    /// RMS level in dBFS.
    pub rms_db: f32,
    /// Samples at or beyond full scale.
    pub clipped: u64,
    /// Gated integrated loudness in LUFS.
    pub integrated_lufs: f32,
    /// Oversampled true peak in dBFS.
    pub true_peak_db: f32,
    /// Which meter produced `true_peak_db`.
    pub true_peak_method: String,
}

/// One delivery target a finished file has to meet.
///
/// A render asks for a target; this gate judges the encoded file against it.
/// The two are separate on purpose: normalization happens before the encoder,
/// and only a decode of the delivered file says what was actually shipped.
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
pub struct LoudnessGate {
    /// Integrated loudness the file must measure, in LUFS.
    pub target_lufs: f32,
    /// How far the measured loudness may sit from `target_lufs`, in LU.
    pub tolerance_lu: f32,
    /// Highest oversampled true peak the file may measure, in dBFS.
    pub max_true_peak_db: f32,
}

/// Facts read back from a delivered file.
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
pub struct DeliveryReport {
    /// File that was inspected.
    pub path: String,
    /// Decoded frame width.
    pub width: u32,
    /// Decoded frame height.
    pub height: u32,
    /// Sampled frames.
    pub samples: Vec<SampleReport>,
    /// Audio facts, when the file carries a decodable track.
    pub audio: Option<AudioReport>,
    /// Duration the samples were spread over. `None` means the file has no
    /// audio track, so the duration is unknown and only the opening seconds
    /// were sampled.
    pub span_seconds: Option<f64>,
    /// Human-readable suspects; empty means nothing looked wrong.
    pub suspects: Vec<String>,
    /// Structured loudness-gate failures for this report. Empty when no gate
    /// was supplied or every threshold passed.
    #[serde(default)]
    pub loudness_violations: Vec<String>,
}

impl DeliveryReport {
    /// Whether nothing was flagged.
    #[must_use]
    pub fn is_clean(&self) -> bool {
        self.suspects.is_empty()
    }

    /// Compares the measured duration with the length the source project
    /// declared.
    ///
    /// Only a file with an audio track has a measured duration; a video-only
    /// delivery returns `None` because there is nothing to compare, not because
    /// the length is right. The returned line names both values and the
    /// tolerance so the reader can judge it.
    #[must_use]
    pub fn duration_suspect(&self, expected_seconds: f64, tolerance: f64) -> Option<String> {
        let measured = self.span_seconds?;
        let drift = (measured - expected_seconds).abs();
        if drift <= tolerance {
            return None;
        }
        Some(format!(
            "delivered {measured:.2}s but the project declares {expected_seconds:.2}s, {drift:.2}s beyond the {tolerance:.2}s tolerance"
        ))
    }

    /// Every way the decoded audio misses `gate`; empty means the file passes.
    ///
    /// This is the acceptance reading. A file without a decodable audio track
    /// cannot satisfy a loudness gate, so it reports that instead of passing
    /// silently.
    #[must_use]
    pub fn loudness_violations(&self, gate: &LoudnessGate) -> Vec<String> {
        report_audio_violations(self.audio.as_ref(), gate)
    }
}

fn report_audio_violations(audio: Option<&AudioReport>, gate: &LoudnessGate) -> Vec<String> {
    let Some(audio) = audio
    else {
        return vec!["the gate needs a loudness reading but the file carries no decodable audio track".to_string()];
    };
    let mut violations = Vec::new();
    let drift = audio.integrated_lufs - gate.target_lufs;
    if !drift.is_finite() || drift.abs() > gate.tolerance_lu {
        violations.push(format!(
            "delivered audio measures {:.2} LUFS, {:.2} LU from the {:.2} LUFS target (tolerance {:.2} LU)",
            audio.integrated_lufs,
            drift.abs(),
            gate.target_lufs,
            gate.tolerance_lu
        ));
    }
    if !audio.true_peak_db.is_finite() || audio.true_peak_db > gate.max_true_peak_db {
        violations.push(format!(
            "delivered audio true peak measures {:.2} dBFS, above the {:.2} dBFS ceiling",
            audio.true_peak_db, gate.max_true_peak_db
        ));
    }
    violations
}

/// Explicit thresholds used when flagging a delivery.
///
/// They are constants rather than hidden magic numbers so a report can be read
/// against the same numbers that produced it.
pub mod threshold {
    /// A sampled frame darker than this is reported as near black.
    pub const BLACK_LUMA: f32 = 0.02;
    /// An audio track quieter than this across the whole file is reported as silent.
    pub const SILENCE_RMS_DB: f32 = -60.0;
    /// Peak above this leaves no headroom for lossy re-encoding downstream.
    pub const HEADROOM_PEAK_DB: f32 = -0.1;
    /// A luminance step this large between neighbouring samples is reported as
    /// a visible jump; a deliberate cut can trip it, so it stays advisory.
    pub const JUMP_LUMA: f32 = 0.35;
}

/// Reopens `path` and reports what the decoder sees.
///
/// `probes` frames are taken evenly across the audio duration when a track
/// exists, and across `probes` one-second steps otherwise. A file that cannot
/// be decoded at all is an error: silence about a broken delivery is worse than
/// a failure.
pub fn inspect_delivery(path: &Path, probes: usize, sample_rate: u32, gate: Option<LoudnessGate>) -> Result<DeliveryReport, Error> {
    let display = path.to_string_lossy().into_owned();
    let probes = probes.max(2);
    let mut library = MediaLibrary::new();
    let limits = DecodeLimits::unbounded();

    let audio = match library.audio_pcm(&display, sample_rate, limits) {
        Ok(pcm) if !pcm.is_empty() => {
            let channels = pcm.first().map(|frame| frame.len()).unwrap_or(2).max(1);
            let interleaved: Vec<f32> = pcm.iter().flat_map(|frame| frame.iter().copied()).collect();
            let level = media_harness::measure_f32(&interleaved);
            let loudness = media_digital_signal_processing::measure_loudness(&interleaved, channels, sample_rate);
            let frames = pcm.len() as u64;
            Some(AudioReport {
                sample_rate,
                channels: channels as u32,
                frames,
                seconds: frames as f64 / sample_rate as f64,
                peak_db: level.peak_db,
                rms_db: level.rms_db,
                clipped: level.clipped as u64,
                integrated_lufs: loudness.integrated_lufs,
                true_peak_db: loudness.true_peak_db,
                true_peak_method: loudness.true_peak_method.as_str().to_string(),
            })
        }
        _ => None,
    };

    // A video-only file gives no duration: the decoder clamps a late request to
    // the last frame instead of failing, so walking forward would report a fake
    // span. Sample the opening seconds at a fixed step and say so.
    let span = audio.as_ref().map(|audio| audio.seconds.max(0.001));
    let mut samples = Vec::with_capacity(probes);
    let mut previous: Option<Vec<u8>> = None;
    let mut previous_luma = 0.0f32;
    let (mut width, mut height) = (0u32, 0u32);
    for index in 0..probes {
        let seconds = match span {
            Some(span) => span * (index as f64 + 0.5) / probes as f64,
            None => 0.25 + index as f64 * 0.25,
        };
        let frame = library.video_frame(&display, seconds, limits)?;
        width = frame.width;
        height = frame.height;
        let mean_luma = mean_luma(&frame.rgba);
        let delta = if index == 0 { 0.0 } else { mean_luma - previous_luma };
        let jump = delta.abs();
        let frozen = previous.as_ref().is_some_and(|prev| prev == &frame.rgba);
        previous = Some(frame.rgba.clone());
        previous_luma = mean_luma;
        samples.push(SampleReport { index, seconds, mean_luma, jump, delta, frozen });
    }
    if width == 0 || height == 0 {
        return Err(Error::media(format!("{display} decoded no frame")));
    }

    let mut suspects = Vec::new();
    for sample in &samples {
        if sample.mean_luma < threshold::BLACK_LUMA {
            suspects.push(format!("sample {} at {:.2}s is near black", sample.index, sample.seconds));
        }
        if sample.frozen {
            suspects.push(format!(
                "sample {} at {:.2}s is byte-identical to the previous one; check for a frozen shot",
                sample.index, sample.seconds
            ));
        }
        if sample.jump > threshold::JUMP_LUMA {
            suspects.push(format!(
                "sample {} at {:.2}s jumps {:.2} in luminance, above the {:.2} threshold",
                sample.index,
                sample.seconds,
                sample.jump,
                threshold::JUMP_LUMA
            ));
        }
    }
    // 闪帧：相邻两个采样一升一降且都超过阈值，说明存在只持续一帧的亮度尖峰。
    for pair in samples.windows(2) {
        let (peak, after) = (&pair[0], &pair[1]);
        if peak.delta > threshold::JUMP_LUMA && after.delta < -threshold::JUMP_LUMA {
            suspects.push(format!(
                "sample {} at {:.2}s flashes {:.2} brighter and back in one sample; check for a single-frame flash",
                peak.index, peak.seconds, peak.delta
            ));
        }
        else if peak.delta < -threshold::JUMP_LUMA && after.delta > threshold::JUMP_LUMA {
            suspects.push(format!(
                "sample {} at {:.2}s flashes {:.2} darker and back in one sample; check for a single-frame dropout",
                peak.index, peak.seconds, peak.delta
            ));
        }
    }
    if let Some(audio) = &audio {
        if audio.rms_db < threshold::SILENCE_RMS_DB {
            suspects.push(format!(
                "audio averages {:.1} dBFS, below the {:.0} dBFS silence threshold",
                audio.rms_db,
                threshold::SILENCE_RMS_DB
            ));
        }
        if audio.clipped > 0 {
            suspects.push(format!("audio clips on {} samples", audio.clipped));
        }
        if audio.peak_db > threshold::HEADROOM_PEAK_DB {
            suspects.push(format!("audio peak {:.1} dBFS leaves no delivery headroom", audio.peak_db));
        }
        if audio.true_peak_db > threshold::HEADROOM_PEAK_DB && audio.peak_db <= threshold::HEADROOM_PEAK_DB {
            suspects
                .push(format!("inter-sample peak reaches {:.1} dBFS while sample peaks stay at {:.1} dBFS", audio.true_peak_db, audio.peak_db));
        }
    }

    let loudness_violations = gate.map(|gate| report_audio_violations(audio.as_ref(), &gate)).unwrap_or_default();

    Ok(DeliveryReport { path: display, width, height, samples, audio, span_seconds: span, suspects, loudness_violations })
}

/// Mean luminance in `0..=1`.
fn mean_luma(rgba: &[u8]) -> f32 {
    let pixels = rgba.len() / 4;
    if pixels == 0 {
        return 0.0;
    }
    let mut sum = 0.0f32;
    for chunk in rgba.chunks_exact(4) {
        sum += 0.2126 * chunk[0] as f32 + 0.7152 * chunk[1] as f32 + 0.0722 * chunk[2] as f32;
    }
    sum / (pixels as f32 * 255.0)
}
