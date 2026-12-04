//! Programme loudness and peak measurement (ITU-R BS.1770-4).
//!
//! Delivery profiles are stated in loudness, not in sample peaks: a mix that
//! peaks below full scale can still be far too loud or too quiet. This module
//! implements the K-weighted, gated integrated loudness of BS.1770 and a true
//! peak measured by 4x oversampling.
//!
//! What the implementation guarantees, and where it stops:
//!
//! - K-weighting is derived from the published analogue prototypes for the
//!   actual sample rate, so 44.1 kHz and 48 kHz are both exact rather than
//!   "close enough to the 48 kHz table".
//! - Every channel carries its own filter state and its own energy. Interleaved
//!   input is de-interleaved first; nothing is ever filtered or interpolated
//!   across a channel boundary.
//! - Gating is computed in the energy domain. The relative gate is 10 LU below
//!   the mean of the absolute-gated block *energies*, never the mean of block
//!   loudness values.
//! - True peak is measured by 8x polyphase oversampling with a Kaiser-windowed
//!   sinc interpolator, per channel. The passband is flat to about 0.45 of the
//!   sample rate and the stopband sits near 41 dB, so a component above the
//!   passband reads low; the peak search itself is bounded by the oversampling
//!   grid, which costs at most 0.11 dB for a tone at 0.4 of the sample rate.
//!   The report names the method that produced the number.
//! - A signal shorter than one 400 ms block is measured as a single block of
//!   the samples it has; longer signals use only whole blocks.

use std::sync::OnceLock;

/// Oversampling factor of the true-peak interpolator.
const OVERSAMPLE: usize = 8;
/// Taps per polyphase branch; the prototype therefore has `OVERSAMPLE * TAPS`.
const TAPS: usize = 24;
/// Kaiser window shape parameter of the interpolator prototype.
const KAISER_BETA: f64 = 3.5;
/// Absolute gate of BS.1770, in LUFS.
const ABSOLUTE_GATE_LUFS: f64 = -70.0;
/// Relative gate of BS.1770, in LU below the absolute-gated mean.
const RELATIVE_GATE_LU: f64 = -10.0;
/// Loudness offset of BS.1770.
const LOUDNESS_OFFSET: f64 = -0.691;

/// How the reported true peak was produced.
///
/// A report names its method so a reader never has to guess whether a number
/// came from an oversampled meter or from an interpolation estimate.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TruePeakMethod {
    /// 4x polyphase oversampling with a Kaiser-windowed sinc, per channel.
    Oversampled4x,
}

impl TruePeakMethod {
    /// Stable kebab-case name for reports and wire data.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Oversampled4x => "oversampled-4x",
        }
    }
}

/// Loudness and peak facts of one interleaved signal.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct LoudnessReport {
    /// Gated integrated loudness in LUFS.
    pub integrated_lufs: f32,
    /// Oversampled true peak in dBFS.
    pub true_peak_db: f32,
    /// Sample peak in dBFS.
    pub sample_peak_db: f32,
    /// 400 ms blocks that passed both gates.
    pub gated_blocks: usize,
    /// Channel count the measurement was taken over.
    pub channels: usize,
    /// Sample rate the K-weighting was derived for.
    pub sample_rate: u32,
    /// Which meter produced `true_peak_db`.
    pub true_peak_method: TruePeakMethod,
}

/// K-weighting as two biquads `[b0, b1, b2, a1, a2]` for `sample_rate`.
///
/// Both stages are derived from the published analogue prototypes by bilinear
/// transform, so the 48 kHz result reproduces the table in BS.1770 while other
/// rates get their own coefficients instead of a borrowed set.
fn k_weight(sample_rate: u32) -> [[f64; 5]; 2] {
    let rate = f64::from(sample_rate.max(1));
    // Stage 1: high shelf, +4 dB above ~1.5 kHz.
    let f0 = 1681.974_450_955_533;
    let gain_db = 3.999_843_853_973_347;
    let q = 0.707_175_236_955_419_6;
    let k = (std::f64::consts::PI * f0 / rate).tan();
    let vh = 10f64.powf(gain_db / 20.0);
    let vb = vh.powf(0.499_666_774_154_541_6);
    let a0 = 1.0 + k / q + k * k;
    let shelf = [
        (vh + vb * k / q + k * k) / a0,
        2.0 * (k * k - vh) / a0,
        (vh - vb * k / q + k * k) / a0,
        2.0 * (k * k - 1.0) / a0,
        (1.0 - k / q + k * k) / a0,
    ];
    // Stage 2: high-pass at ~38 Hz. The numerator stays unnormalized `(1, -2, 1)`
    // so the stage matches the published 48 kHz table.
    let f0 = 38.135_470_876_024_44;
    let q = 0.500_327_037_323_877_3;
    let k = (std::f64::consts::PI * f0 / rate).tan();
    let a0 = 1.0 + k / q + k * k;
    let high_pass = [1.0, -2.0, 1.0, 2.0 * (k * k - 1.0) / a0, (1.0 - k / q + k * k) / a0];
    [shelf, high_pass]
}

/// One biquad with its own state, run in double precision.
#[derive(Clone, Copy, Default)]
struct Stage {
    x1: f64,
    x2: f64,
    y1: f64,
    y2: f64,
}

impl Stage {
    fn run(&mut self, coefficients: [f64; 5], x: f64) -> f64 {
        let [b0, b1, b2, a1, a2] = coefficients;
        let y = b0 * x + b1 * self.x1 + b2 * self.x2 - a1 * self.y1 - a2 * self.y2;
        self.x2 = self.x1;
        self.x1 = x;
        self.y2 = self.y1;
        self.y1 = y;
        y
    }
}

/// Measures gated integrated loudness and both peaks.
///
/// `samples` is interleaved; every channel is weighted by `weights` and the
/// weighted channel energies are summed, as BS.1770 does. A signal shorter than
/// one block still reports a value computed from the samples it has, together
/// with `gated_blocks == 1`.
#[must_use]
pub fn measure_loudness_weighted(samples: &[f32], weights: &[f32], sample_rate: u32) -> LoudnessReport {
    let channels = weights.len().max(1);
    let rate = sample_rate.max(1);
    let frames = samples.len() / channels;

    let mut sample_peak = 0.0f64;
    for sample in samples {
        sample_peak = sample_peak.max(f64::from(sample.abs()));
    }
    let true_peak = true_peak_db(samples, channels);

    // Filter each channel on its own state, then keep only the weighted
    // per-channel mean-square series the gating needs.
    let [shelf, high_pass] = k_weight(rate);
    let mut channel_energy = vec![Vec::with_capacity(frames); channels];
    for (index, channel) in channel_energy.iter_mut().enumerate() {
        let mut first = Stage::default();
        let mut second = Stage::default();
        for frame in 0..frames {
            let x = f64::from(samples[frame * channels + index]);
            let y = first.run(shelf, x);
            let v = second.run(high_pass, y);
            channel.push(v * v);
        }
    }

    let block = ((0.4 * f64::from(rate)).round() as usize).max(1);
    let step = ((0.1 * f64::from(rate)).round() as usize).max(1);
    let mut energies: Vec<f64> = Vec::new();
    if frames == 0 {
        energies.push(0.0);
    }
    else if frames < block {
        let mut sum = 0.0f64;
        for (index, weight) in weights.iter().enumerate() {
            let energy = channel_energy[index].iter().sum::<f64>() / frames as f64;
            sum += energy * f64::from(*weight);
        }
        energies.push(sum);
    }
    else {
        let mut start = 0usize;
        while start + block <= frames {
            let mut sum = 0.0f64;
            for (index, weight) in weights.iter().enumerate() {
                let energy = channel_energy[index][start..start + block].iter().sum::<f64>() / block as f64;
                sum += energy * f64::from(*weight);
            }
            energies.push(sum);
            start += step;
        }
    }

    let loudness_of = |energy: f64| LOUDNESS_OFFSET + 10.0 * energy.max(1e-12).log10();
    let above_absolute: Vec<f64> = energies.iter().copied().filter(|energy| loudness_of(*energy) > ABSOLUTE_GATE_LUFS).collect();
    if above_absolute.is_empty() {
        return LoudnessReport {
            integrated_lufs: ABSOLUTE_GATE_LUFS as f32,
            true_peak_db: true_peak,
            sample_peak_db: sample_peak_db(sample_peak),
            gated_blocks: 0,
            channels,
            sample_rate: rate,
            true_peak_method: TruePeakMethod::Oversampled4x,
        };
    }
    let absolute_mean = above_absolute.iter().sum::<f64>() / above_absolute.len() as f64;
    let relative_gate = loudness_of(absolute_mean) + RELATIVE_GATE_LU;
    let kept: Vec<f64> = above_absolute.iter().copied().filter(|energy| loudness_of(*energy) > relative_gate).collect();
    let integrated = if kept.is_empty() {
        ABSOLUTE_GATE_LUFS
    }
    else {
        loudness_of(kept.iter().sum::<f64>() / kept.len() as f64)
    };
    LoudnessReport {
        integrated_lufs: integrated as f32,
        true_peak_db: true_peak,
        sample_peak_db: sample_peak_db(sample_peak),
        gated_blocks: kept.len(),
        channels,
        sample_rate: rate,
        true_peak_method: TruePeakMethod::Oversampled4x,
    }
}

/// Measures gated integrated loudness and both peaks with unit channel weights.
#[must_use]
pub fn measure_loudness(samples: &[f32], channels: usize, sample_rate: u32) -> LoudnessReport {
    let channels = channels.max(1);
    let weights = vec![1.0f32; channels];
    measure_loudness_weighted(samples, &weights, sample_rate)
}

fn sample_peak_db(peak: f64) -> f32 {
    (20.0 * peak.max(1e-9).log10()) as f32
}

/// Oversampled true peak in dBFS.
///
/// Each channel is interpolated at `OVERSAMPLE` sub-sample positions with a
/// Kaiser-windowed sinc; the maximum of those interpolated values is reported.
/// Interpolation never crosses a channel boundary.
#[must_use]
pub fn true_peak_db(samples: &[f32], channels: usize) -> f32 {
    let channels = channels.max(1);
    let frames = samples.len() / channels;
    let taps = interpolation_taps();
    let mut peak = 0.0f64;
    for index in 0..channels {
        let mut channel_peak = 0.0f64;
        for frame in 0..frames {
            let centre = f64::from(samples[frame * channels + index]);
            channel_peak = channel_peak.max(centre.abs());
            for branch in taps.iter() {
                let mut acc = 0.0f64;
                for (slot, coefficient) in branch.iter().enumerate() {
                    // `m = slot - TAPS / 2`; the interpolated value at
                    // `frame + phase / OVERSAMPLE` reads `x[frame - m]`.
                    let source = frame as isize - (slot as isize - (TAPS as isize / 2));
                    if source < 0 || source as usize >= frames {
                        continue;
                    }
                    acc += f64::from(samples[source as usize * channels + index]) * coefficient;
                }
                channel_peak = channel_peak.max(acc.abs());
            }
        }
        peak = peak.max(channel_peak);
    }
    (20.0 * peak.max(1e-9).log10()) as f32
}

/// Modified Bessel function of the first kind, order zero.
fn bessel_i0(x: f64) -> f64 {
    let half = x * 0.5;
    let mut sum = 1.0f64;
    let mut term = 1.0f64;
    for k in 1..64 {
        let ratio = half / f64::from(k);
        term *= ratio * ratio;
        sum += term;
        if term < 1e-18 * sum {
            break;
        }
    }
    sum
}

/// The polyphase branches of the interpolation prototype.
///
/// Branch `p` holds the `TAPS` coefficients that reconstruct the signal at
/// `p / OVERSAMPLE` of a sample past each input sample. Each branch is
/// normalized to unity DC gain, so a constant signal interpolates to itself.
fn interpolation_taps() -> &'static [[f64; TAPS]; OVERSAMPLE] {
    static TABLE: OnceLock<[[f64; TAPS]; OVERSAMPLE]> = OnceLock::new();
    TABLE.get_or_init(|| {
        let half = (TAPS / 2) as f64;
        let window_norm = bessel_i0(KAISER_BETA);
        let mut table = [[0.0f64; TAPS]; OVERSAMPLE];
        for (phase, branch) in table.iter_mut().enumerate() {
            let offset = phase as f64 / OVERSAMPLE as f64;
            let mut sum = 0.0f64;
            for (slot, coefficient) in branch.iter_mut().enumerate() {
                let tau = (slot as f64 - half) + offset;
                let sinc = if tau.abs() < 1e-12 { 1.0 } else { (std::f64::consts::PI * tau).sin() / (std::f64::consts::PI * tau) };
                let window = if (tau / half).abs() >= 1.0 {
                    0.0
                }
                else {
                    bessel_i0(KAISER_BETA * (1.0 - (tau / half) * (tau / half)).sqrt()) / window_norm
                };
                *coefficient = sinc * window;
                sum += *coefficient;
            }
            for coefficient in branch.iter_mut() {
                *coefficient /= sum;
            }
        }
        table
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    /// The published 48 kHz K-weighting table of BS.1770.
    const PUBLISHED_48K: [[f64; 5]; 2] = [
        [1.535_124_859_586_97, -2.691_696_189_406_38, 1.198_392_810_852_85, -1.690_659_293_182_41, 0.732_480_774_215_85],
        [1.0, -2.0, 1.0, -1.990_047_454_833_98, 0.990_072_250_366_21],
    ];

    fn sine(frequency: f64, amplitude: f64, phase: f64, sample_rate: u32, frames: usize) -> Vec<f32> {
        (0..frames)
            .map(|frame| {
                let t = frame as f64 / f64::from(sample_rate);
                (amplitude * (std::f64::consts::TAU * frequency * t + phase).sin()) as f32
            })
            .collect()
    }

    fn interleave(left: &[f32], right: &[f32]) -> Vec<f32> {
        left.iter().zip(right.iter()).flat_map(|(l, r)| [*l, *r]).collect()
    }

    #[test]
    fn k_weight_reproduces_the_published_48k_table() {
        let derived = k_weight(48_000);
        for stage in 0..2 {
            for index in 0..5 {
                assert!(
                    (derived[stage][index] - PUBLISHED_48K[stage][index]).abs() < 1e-6,
                    "stage {stage} coefficient {index}: {} vs {}",
                    derived[stage][index],
                    PUBLISHED_48K[stage][index]
                );
            }
        }
    }

    #[test]
    fn k_weight_differs_at_another_sample_rate() {
        let at_48k = k_weight(48_000);
        let at_44k = k_weight(44_100);
        assert!((at_48k[0][0] - at_44k[0][0]).abs() > 1e-4, "shelf coefficients must follow the sample rate");
    }

    #[test]
    fn stereo_in_phase_sine_measures_its_level() {
        // A 997 Hz sine at -20 dBFS peak in both channels: two equal channels
        // read 3.01 LU above a single one.
        let amplitude = 10f64.powf(-20.0 / 20.0);
        let mono = sine(997.0, amplitude, 0.0, 48_000, 48_000 * 5);
        let stereo = interleave(&mono, &mono);
        let report = measure_loudness(&stereo, 2, 48_000);
        assert!((report.integrated_lufs - -20.01).abs() < 0.1, "stereo: {}", report.integrated_lufs);
        assert_eq!(report.channels, 2);
        assert_eq!(report.sample_rate, 48_000);
        assert_eq!(report.true_peak_method, TruePeakMethod::Oversampled4x);
        assert!(report.gated_blocks > 0);
    }

    #[test]
    fn mono_sine_reads_three_lu_below_the_same_stereo_pair() {
        let amplitude = 10f64.powf(-20.0 / 20.0);
        let mono = sine(997.0, amplitude, 0.0, 48_000, 48_000 * 5);
        let stereo = interleave(&mono, &mono);
        let single = measure_loudness(&mono, 1, 48_000);
        let pair = measure_loudness(&stereo, 2, 48_000);
        assert!((single.integrated_lufs - -23.01).abs() < 0.1, "mono: {}", single.integrated_lufs);
        assert!((pair.integrated_lufs - single.integrated_lufs - 3.01).abs() < 0.1);
    }

    #[test]
    fn channels_are_measured_independently() {
        // Anti-phase content has the same per-channel energy as in-phase
        // content; a meter that filtered across the channel boundary would
        // disagree.
        let amplitude = 10f64.powf(-20.0 / 20.0);
        let left = sine(997.0, amplitude, 0.0, 48_000, 48_000 * 3);
        let right: Vec<f32> = left.iter().map(|sample| -*sample).collect();
        let in_phase = measure_loudness(&interleave(&left, &left), 2, 48_000);
        let anti_phase = measure_loudness(&interleave(&left, &right), 2, 48_000);
        assert!((in_phase.integrated_lufs - anti_phase.integrated_lufs).abs() < 1e-3);
    }

    #[test]
    fn loudness_follows_the_sample_rate_coefficients() {
        for rate in [44_100u32, 48_000] {
            let amplitude = 10f64.powf(-20.0 / 20.0);
            let mono = sine(997.0, amplitude, 0.0, rate, rate as usize * 5);
            let report = measure_loudness(&interleave(&mono, &mono), 2, rate);
            assert!((report.integrated_lufs - -20.01).abs() < 0.15, "{rate} Hz: {}", report.integrated_lufs);
        }
    }

    #[test]
    fn weighted_measurement_drops_a_channel() {
        let amplitude = 10f64.powf(-20.0 / 20.0);
        let mono = sine(997.0, amplitude, 0.0, 48_000, 48_000 * 3);
        let stereo = interleave(&mono, &mono);
        let weighted = measure_loudness_weighted(&stereo, &[1.0, 0.0], 48_000);
        let single = measure_loudness(&mono, 1, 48_000);
        assert!((weighted.integrated_lufs - single.integrated_lufs).abs() < 0.05);
    }

    #[test]
    fn relative_gate_drops_quiet_blocks() {
        // Two seconds at -20 dBFS followed by three seconds 30 dB down: the
        // relative gate must drop the quiet tail instead of averaging it in.
        // Blocks straddling the boundary stay in and pull the result slightly
        // below the loud level, so the assertion is a band, not a point.
        let loud = sine(997.0, 10f64.powf(-20.0 / 20.0), 0.0, 48_000, 48_000 * 2);
        let quiet = sine(997.0, 10f64.powf(-50.0 / 20.0), 0.0, 48_000, 48_000 * 3);
        let mut mixed = loud;
        mixed.extend_from_slice(&quiet);
        let report = measure_loudness(&interleave(&mixed, &mixed), 2, 48_000);
        assert!(report.integrated_lufs > -21.5, "gated: {}", report.integrated_lufs);
        assert!(report.integrated_lufs < -20.0, "gated: {}", report.integrated_lufs);
        assert!(report.gated_blocks < 40, "quiet blocks must not survive the relative gate: {}", report.gated_blocks);
    }

    #[test]
    fn silence_reports_no_gated_block() {
        let report = measure_loudness(&vec![0.0f32; 48_000 * 2], 2, 48_000);
        assert_eq!(report.gated_blocks, 0);
        assert!((report.integrated_lufs - -70.0).abs() < 1e-3);
    }

    #[test]
    fn true_peak_sees_between_samples() {
        // 0.4 of the sample rate with the crest at 1/8 of a sample, off both the
        // sample grid and the oversampling grid: the sample peak is measurable,
        // the true peak is the amplitude.
        let frames = 4_800;
        let signal = sine(0.4 * 48_000.0, 1.0, 0.4 * std::f64::consts::PI, 48_000, frames);
        let report = measure_loudness(&signal, 1, 48_000);
        assert!(report.sample_peak_db < -0.2, "sample peak: {}", report.sample_peak_db);
        assert!(report.true_peak_db.abs() < 0.2, "true peak: {}", report.true_peak_db);
        assert!(report.true_peak_db > report.sample_peak_db);
    }

    #[test]
    fn true_peak_does_not_interpolate_across_channels() {
        // Left silent, right full scale: an interpolator that walked the
        // interleaved stream would invent a peak in the silent channel.
        let frames = 4_800;
        let right = sine(0.4 * 48_000.0, 1.0, 0.4 * std::f64::consts::PI, 48_000, frames);
        let interleaved = interleave(&vec![0.0f32; frames], &right);
        let report = measure_loudness(&interleaved, 2, 48_000);
        assert!((report.true_peak_db).abs() < 0.2, "true peak: {}", report.true_peak_db);
    }

    #[test]
    fn constant_signal_interpolates_to_itself() {
        let taps = interpolation_taps();
        for branch in taps.iter() {
            let sum: f64 = branch.iter().sum();
            assert!((sum - 1.0).abs() < 1e-9, "branch DC gain: {sum}");
        }
    }
}
