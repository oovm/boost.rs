//! Reopening a delivered file and reporting what it actually contains.
//!
//! A render report describes what the renderer *intended* to write. This module
//! opens the delivered file again with the decoder and reports facts: the frame
//! size, which samples decode, how bright they are, and the measured audio
//! level. It exists so a delivery can be checked without trusting the process
//! that produced it.
//!
//! Limits that are stated instead of hidden:
//!
//! - The visual span comes from the video track itself: the decoder reads its
//!   timebase, per-frame PTS and the last sample's own duration. The audio
//!   track is a separate measurement and never sets the visual span. When the
//!   host exposes neither an index nor a reliable sequential read, the duration
//!   is reported as unknown rather than clamped to the last held frame.
//! - Frames are *sampled* at evenly spaced times. The default sample set covers
//!   the opening and closing of the known span; the caller may add its own
//!   points (for example, frames either side of a shot boundary).
//! - A near-black sample and a frozen pair are reported as suspects, not as
//!   automatic failures: a dark scene and a held shot are legitimate.
//! - Nothing here re-encodes or repairs the file.

use std::path::Path;

use media_codec::{DecodeLimits, MediaLibrary, TrajectoryBasis, VideoTrajectory};
use media_types::Error;
use serde::{Deserialize, Serialize};

/// How the video track's own time range was obtained.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq)]
pub enum VideoBasis {
    /// Container/index metadata (presentation descriptor or sample table).
    #[serde(rename = "container-index")]
    ContainerIndex,
    /// A sequential decode pass walked every video sample to read PTS and
    /// sample durations.
    #[serde(rename = "sequential-decode")]
    SequentialDecode,
    /// Neither the index nor a reliable sequential read gave a range; the
    /// duration stays unknown instead of being clamped to the last frame.
    #[serde(rename = "unknown")]
    Unknown,
}

impl From<TrajectoryBasis> for VideoBasis {
    fn from(basis: TrajectoryBasis) -> Self {
        match basis {
            TrajectoryBasis::ContainerIndex => Self::ContainerIndex,
            TrajectoryBasis::SequentialDecode => Self::SequentialDecode,
            TrajectoryBasis::Unknown => Self::Unknown,
        }
    }
}

/// Facts read back from the video track's own time range, independent of audio.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct VideoReport {
    /// Number of decoded video samples, when counted.
    pub frame_count: Option<u64>,
    /// Declared frame rate as rational numerator/denominator, when known.
    pub frame_rate: Option<(u32, u32)>,
    /// PTS of the first video sample, in seconds, when known.
    pub first_seconds: Option<f64>,
    /// PTS of the last video sample, in seconds, when known.
    pub last_seconds: Option<f64>,
    /// Duration of the last video sample, in seconds, when known.
    pub last_duration: Option<f64>,
    /// Measured visual span: last PTS plus last sample duration, when derivable.
    pub span_seconds: Option<f64>,
    /// How this range was obtained.
    pub basis: VideoBasis,
}

impl From<VideoTrajectory> for VideoReport {
    fn from(trajectory: VideoTrajectory) -> Self {
        Self {
            frame_count: trajectory.frame_count,
            frame_rate: trajectory.frame_rate,
            first_seconds: trajectory.first_pts,
            last_seconds: trajectory.last_pts,
            last_duration: trajectory.last_duration,
            span_seconds: trajectory.span_seconds,
            basis: trajectory.basis.into(),
        }
    }
}

/// One sampled frame.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SampleReport {
    /// Sample entry index, `0..samples.len()`.
    pub index: usize,
    /// Time in seconds the sample was requested at. Kept as `seconds` for older
    /// consumers; `requested_seconds` carries the same value.
    pub seconds: f64,
    /// Time in seconds the sample was requested at.
    #[serde(default)]
    pub requested_seconds: f64,
    /// Index of the frame the decoder actually returned, when the backend
    /// tracks it.
    #[serde(default)]
    pub frame_index: Option<u64>,
    /// PTS of the frame the decoder actually returned, in seconds, when known.
    #[serde(default)]
    pub hit_seconds: Option<f64>,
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
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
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
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
pub struct LoudnessGate {
    /// Integrated loudness the file must measure, in LUFS.
    pub target_lufs: f32,
    /// How far the measured loudness may sit from `target_lufs`, in LU.
    pub tolerance_lu: f32,
    /// Highest oversampled true peak the file may measure, in dBFS.
    pub max_true_peak_db: f32,
}

/// Facts read back from a delivered file.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct DeliveryReport {
    /// File that was inspected.
    pub path: String,
    /// Decoded frame width.
    pub width: u32,
    /// Decoded frame height.
    pub height: u32,
    /// Sampled frames, in request order.
    pub samples: Vec<SampleReport>,
    /// Video track facts, when a video track could be opened.
    #[serde(default)]
    pub video: Option<VideoReport>,
    /// Audio facts, when the file carries a decodable track.
    pub audio: Option<AudioReport>,
    /// Visual span the samples were spread over, read from the video track.
    /// `None` means the video range could not be established, so only the
    /// opening seconds were sampled.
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

    /// Compares the measured visual duration with the length the source project
    /// declared.
    ///
    /// Only a file whose video track established a range has a measured span;
    /// a video range that cannot be read returns `None` because there is
    /// nothing to compare, not because the length is right. The returned line
    /// names both values and the tolerance so the reader can judge it.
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
/// The default sample set spreads `probes` points across the video track's own
/// span, covering the opening and closing. Callers may pass additional points
/// through [`inspect_delivery_with`]. A file that cannot be decoded at all is an
/// error: silence about a broken delivery is worse than a failure.
pub fn inspect_delivery(path: &Path, probes: usize, sample_rate: u32, gate: Option<LoudnessGate>) -> Result<DeliveryReport, Error> {
    inspect_delivery_with(path, probes, sample_rate, gate, &[])
}

/// Reopens `path` and reports what the decoder sees, adding `extra_times`
/// (seconds) to the default sample set.
///
/// The visual span is read from the video track; extra points are appended in
/// caller order, and each report records the frame actually returned. Times
/// outside the known range are still requested; the decoder's hit frame is
/// reported instead of silently clamping the request.
pub fn inspect_delivery_with(
    path: &Path,
    probes: usize,
    sample_rate: u32,
    gate: Option<LoudnessGate>,
    extra_times: &[f64],
) -> Result<DeliveryReport, Error> {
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

    // The visual span comes from the video track, never from audio. If the host
    // cannot establish it, samples stay on the opening seconds and the report
    // says the basis is unknown.
    let trajectory = library.video_trajectory(&display, limits)?;
    let video = VideoReport::from(trajectory);
    let span = video.span_seconds;

    let mut times: Vec<f64> = Vec::with_capacity(probes + extra_times.len());
    match span {
        Some(last) => {
            let first = video.first_seconds.unwrap_or(0.0);
            let scale = (probes - 1).max(1) as f64;
            for index in 0..probes {
                times.push(if last > first { first + (last - first) * index as f64 / scale } else { first });
            }
        }
        None => {
            for index in 0..probes {
                times.push(0.25 + index as f64 * 0.25);
            }
        }
    }
    times.extend_from_slice(extra_times);

    let mut samples = Vec::with_capacity(times.len());
    let mut previous: Option<Vec<u8>> = None;
    let mut previous_luma = 0.0f32;
    let (mut width, mut height) = (0u32, 0u32);
    for (index, &seconds) in times.iter().enumerate() {
        let frame = library.video_frame(&display, seconds, limits)?;
        width = frame.width;
        height = frame.height;
        let (frame_index, hit_seconds) = library
            .last_video_hit(&display)
            .map_or((None, None), |(hit_index, hit_pts)| (Some(hit_index), Some(hit_pts)));
        let mean_luma = mean_luma(&frame.rgba);
        let delta = if index == 0 { 0.0 } else { mean_luma - previous_luma };
        let jump = delta.abs();
        let frozen = previous.as_ref().is_some_and(|prev| prev == &frame.rgba);
        previous = Some(frame.rgba.clone());
        previous_luma = mean_luma;
        samples.push(SampleReport {
            index,
            seconds,
            requested_seconds: seconds,
            frame_index,
            hit_seconds,
            mean_luma,
            jump,
            delta,
            frozen,
        });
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

    Ok(DeliveryReport {
        path: display,
        width,
        height,
        samples,
        video: Some(video),
        audio,
        span_seconds: span,
        suspects,
        loudness_violations,
    })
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
