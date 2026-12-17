//! Stateless stereo sample-rate conversion on an absolute output clock.

use std::{f64::consts::PI, ops::Range};

const PHASES: usize = 256;

/// A windowed sinc filter bank. Edges repeat the first and last samples.
pub struct StereoResampler {
    input_rate: u32,
    output_rate: u32,
    radius: usize,
    kernels: Vec<f64>,
}

impl StereoResampler {
    /// Prepare a filter bank for positive rates with output/input at least 1/8.
    pub fn new(input_rate: u32, output_rate: u32) -> Option<Self> {
        if input_rate == 0 || output_rate == 0 || u64::from(output_rate) * 8 < u64::from(input_rate) {
            return None;
        }
        let cutoff = 0.94 * (f64::from(output_rate) / f64::from(input_rate)).min(1.0);
        let radius = (32.0 / cutoff).ceil() as usize;
        let mut kernels = Vec::with_capacity((PHASES + 1) * radius * 2);
        for phase in 0..=PHASES {
            let start = kernels.len();
            let fraction = phase as f64 / PHASES as f64;
            for tap in 0..radius * 2 {
                let x = tap as f64 + 1.0 - radius as f64 - fraction;
                let a = PI * x / radius as f64;
                let window = 0.42 + 0.5 * a.cos() + 0.08 * (2.0 * a).cos();
                let y = PI * cutoff * x;
                kernels.push(window * if y == 0.0 { cutoff } else { cutoff * y.sin() / y });
            }
            let sum: f64 = kernels[start..].iter().sum();
            for weight in &mut kernels[start..] {
                *weight /= sum;
            }
        }
        Some(Self { input_rate, output_rate, radius, kernels })
    }

    /// Total converted frame count, rounding the source duration up.
    pub fn output_frames(&self, input_frames: usize) -> Option<usize> {
        usize::try_from((input_frames as u128 * u128::from(self.output_rate)).div_ceil(u128::from(self.input_rate))).ok()
    }

    fn position(&self, output: usize) -> (usize, usize, f64) {
        let numerator = output as u128 * u128::from(self.input_rate);
        let rate = u128::from(self.output_rate);
        let phase = (numerator % rate) * PHASES as u128;
        ((numerator / rate) as usize, (phase / rate) as usize, (phase % rate) as f64 / rate as f64)
    }

    /// In-bounds span covering the taps for this absolute output range.
    pub fn input_range(&self, input_frames: usize, output: Range<usize>) -> Option<Range<usize>> {
        if output.start > output.end || output.end > self.output_frames(input_frames)? {
            return None;
        }
        if output.is_empty() {
            return Some(0..0);
        }
        let start = self.position(output.start).0.saturating_sub(self.radius - 1);
        let end = self.position(output.end - 1).0.saturating_add(self.radius + 1).min(input_frames);
        Some(start..end)
    }

    /// Convert a window using the exact source span returned by input_range.
    pub fn convert(&self, input_frames: usize, output: Range<usize>, input: &[[f32; 2]], dst: &mut [[f32; 2]]) -> Option<()> {
        let span = self.input_range(input_frames, output.clone())?;
        if input.len() != span.len() || dst.len() != output.len() {
            return None;
        }
        let taps = self.radius * 2;
        for (at, frame) in output.zip(dst) {
            let (center, phase, fraction) = self.position(at);
            let base = phase * taps;
            let mut sum = [0.0; 2];
            for tap in 0..taps {
                let index = if tap < self.radius - 1 {
                    center.saturating_sub(self.radius - 1 - tap)
                } else {
                    center.saturating_add(tap - (self.radius - 1)).min(input_frames - 1)
                };
                let sample = input[index - span.start];
                let lo = self.kernels[base + tap];
                let weight = lo + fraction * (self.kernels[base + tap + taps] - lo);
                sum[0] += f64::from(sample[0]) * weight;
                sum[1] += f64::from(sample[1]) * weight;
            }
            *frame = [sum[0] as f32, sum[1] as f32];
        }
        Some(())
    }
}
