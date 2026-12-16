//! 已有演唱素材的音色转换：只搬动声道包络，谐波位置不动。
//!
//! 转换在短时谱上完成，不在时域上重滤波。每一帧先用线性预测得到一条声道包络，
//! 再把这条包络的频率轴按 `formant_scale` 全通弯折，取两者的比值作为逐频点增益
//! 加回原频谱。谐波的位置来自素材本身，相位也照搬，所以音高、时值、停顿与颤音
//! 都不变，改变的只是共振峰在频率轴上的位置。用比值而不是直接换包络，是为了让
//! 增益在帧内和帧间都平滑，避免出现合成滤波器那种瞬态振铃。
//!
//! 三条合同：
//!
//! - **`formant_scale = 1` 是恒等变换**：弯折系数为零时两条包络完全相同，逐频点
//!   增益恒为 1，重叠相加严格还原输入（只剩浮点误差）。
//! - **有界增益**：比值再大也截到 `1/32..=32`（约 ±30 dB），任何一帧都不会因为
//!   包络比值而炸开。
//! - **电平保持**：输出按输入的 RMS 归一；`breath` 往频谱里掺入与目标包络同形的
//!   噪声，噪声量按该帧包络定标。

use media_dsp::Rng;
use media_types::Error;
use serde::{Deserialize, Serialize};

/// 一帧的窗长按这个秒数向上取到 2 的幂，跳距是四分之一帧。
const WINDOW_SECONDS: f32 = 0.02;
/// 素材长度上限（秒），避免一次调用吃掉不可控的算力。
const MAX_TAKE_SECONDS: f32 = 60.0;
/// 逐频点增益的上限（倍数）：约 ±30 dB。
const MAX_GAIN: f32 = 32.0;
/// 转换作用的上限频率：更高的频段原样通过。
///
/// 声道包络只在几 kHz 内成形；再往上素材里多是气声与噪声底，按包络比值放大会
/// 把噪声底抬起来，听起来更亮却更脏。超过这条线就不动。
const BAND_LIMIT_HZ: f32 = 8_000.0;
/// 气声噪声的种子：同参数同结果。
const BREATH_SEED: u32 = 1;

fn unit() -> f32 {
    1.0
}

fn default_order() -> u16 {
    16
}

/// 一次音色转换的参数。
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ConvertSpec {
    /// 共振峰缩放，`1` 为原样，`0.5..=2.0`；大于 `1` 更亮更「细」，小于 `1` 更暗更「厚」。
    #[serde(default = "unit")]
    pub formant_scale: f32,
    /// 气声量 `0..=1`，缺省 `0`；噪声按目标包络成形。
    #[serde(default)]
    pub breath: f32,
    /// 线性预测阶数 `8..=24`，缺省 `16`。
    #[serde(default = "default_order")]
    pub order: u16,
}

impl Default for ConvertSpec {
    fn default() -> Self {
        Self { formant_scale: 1.0, breath: 0.0, order: default_order() }
    }
}

impl ConvertSpec {
    /// 校验取值范围；非有限值一律拒绝，不做截断。
    pub fn validate(&self) -> Result<(), Error> {
        if !self.formant_scale.is_finite() || !(0.5..=2.0).contains(&self.formant_scale) {
            return Err(Error::invalid_input(format!("convert formant scale {} must be within 0.5..=2.0", self.formant_scale)));
        }
        if !self.breath.is_finite() || !(0.0..=1.0).contains(&self.breath) {
            return Err(Error::invalid_input(format!("convert breath {} must be within 0..=1", self.breath)));
        }
        if !(8..=24).contains(&self.order) {
            return Err(Error::invalid_input(format!("convert order {} must be within 8..=24", self.order)));
        }
        Ok(())
    }
}

/// 转换一段素材的音色，输出与输入等长。
///
/// `take` 是单声道浮点样本，`sample_rate` 决定窗长与上限。空素材、过短素材、越界
/// 采样率与越界参数都是 `invalid_input`。
pub fn convert_take(take: &[f32], sample_rate: f32, spec: &ConvertSpec) -> Result<Vec<f32>, Error> {
    spec.validate()?;
    if !sample_rate.is_finite() || !(8_000.0..=192_000.0).contains(&sample_rate) {
        return Err(Error::invalid_input(format!("convert sample rate {sample_rate} must be within 8000..=192000")));
    }
    let window = (sample_rate * WINDOW_SECONDS).ceil().max(256.0) as usize;
    let window = window.next_power_of_two();
    let hop = window / 4;
    if take.is_empty() {
        return Err(Error::invalid_input("convert needs a non-empty take"));
    }
    if take.len() < hop {
        return Err(Error::invalid_input(format!("convert needs at least {hop} samples, got {}", take.len())));
    }
    let limit = (sample_rate * MAX_TAKE_SECONDS) as usize;
    if take.len() > limit {
        return Err(Error::invalid_input(format!("convert take has {} samples, the limit is {limit}", take.len())));
    }

    let order = usize::from(spec.order);
    let alpha = (1.0 - spec.formant_scale) / (1.0 + spec.formant_scale);
    let hann: Vec<f32> = (0..window).map(|index| 0.5 * (1.0 - (std::f32::consts::TAU * index as f32 / window as f32).cos())).collect();
    let mut out = vec![0.0_f32; take.len()];
    let mut weight = vec![0.0_f32; take.len()];
    let mut real = vec![0.0_f32; window];
    let mut imag = vec![0.0_f32; window];
    let mut rng = Rng::new(BREATH_SEED);
    // 帧从负偏移起步，让首尾样本也拿到满权重；窗口之外按零补齐。
    let length = take.len() as isize;
    let mut frame = -(window as isize - hop as isize);
    while frame < length {
        for (offset, slot) in real.iter_mut().enumerate() {
            let index = frame + offset as isize;
            *slot = if index >= 0 && index < length { take[index as usize] * hann[offset] } else { 0.0 };
        }
        imag.fill(0.0);
        let coefficients = analyse(&real, order, alpha);
        fft(&mut real, &mut imag, false);
        if let Some((prediction, feedforward, feedback)) = &coefficients {
            let magnitudes =
                [polynomial_magnitude(prediction, window), polynomial_magnitude(feedback, window), polynomial_magnitude(feedforward, window)];
            gain_spectrum(&mut real, &mut imag, &magnitudes, spec.breath, sample_rate, &mut rng);
        }
        fft(&mut real, &mut imag, true);
        for (offset, value) in real.iter().enumerate() {
            let index = frame + offset as isize;
            if index >= 0 && index < length {
                let taper = hann[offset];
                out[index as usize] += value * taper;
                weight[index as usize] += taper * taper;
            }
        }
        frame += hop as isize;
    }
    for (index, sample) in out.iter_mut().enumerate() {
        let divisor = weight[index];
        *sample = if divisor > 1e-6 { *sample / divisor } else { 0.0 };
    }
    match_rms(&mut out, rms(take));
    Ok(out)
}

/// 逐频点的包络比值增益，必要时叠加同形气声。
///
/// `magnitudes` 是三条多项式在原频率上的模：原始预测 `A`、弯折后的分母 `P` 与分子
/// `D^p`。原始包络是 `1 / |A|`，目标包络是 `|D|^p / |P|`，所以增益是
/// `|A| · |D|^p / |P|`；`formant_scale = 1` 时 `P` 就是 `A`、`D` 恒为 1，增益恒等于 1。
fn gain_spectrum(real: &mut [f32], imag: &mut [f32], magnitudes: &[Vec<f32>; 3], breath: f32, sample_rate: f32, rng: &mut Rng) {
    let bins = real.len();
    let limit = ((BAND_LIMIT_HZ / sample_rate) * bins as f32).round() as usize;
    let edge = limit.min(bins / 2);
    let scale = magnitudes[2].iter().zip(magnitudes[1].iter()).map(|(top, bottom)| top / bottom.max(1e-9)).fold(0.0_f32, f32::max);
    for bin in 0..bins {
        // 频段之外只保留共轭镜像的一半判断，增益一律为 1。
        let inside = bin <= edge || bin >= bins - edge;
        if !inside {
            continue;
        }
        let inverse_envelope = magnitudes[0][bin].max(1e-9);
        let envelope = (magnitudes[2][bin] / magnitudes[1][bin].max(1e-9)).max(1e-9);
        let gain = (inverse_envelope * envelope).clamp(1.0 / MAX_GAIN, MAX_GAIN);
        real[bin] *= gain;
        imag[bin] *= gain;
        if breath > 0.0 && bin > 0 && bin < bins / 2 {
            // 噪声按目标包络定标，并保持共轭对称：镜像频点写共轭。
            let amount = breath * 0.25 * scale * envelope * 0.5;
            let (noise_re, noise_im) = (rng.bipolar() * amount, rng.bipolar() * amount);
            real[bin] += noise_re;
            imag[bin] += noise_im;
            real[bins - bin] += noise_re;
            imag[bins - bin] -= noise_im;
        }
    }
}

/// 一帧的线性预测与弯折，返回原始预测（包络基准）与弯折后的分子分母多项式。
///
/// 窗内没有能量（静音）或者递推遇到不稳定反射系数时返回 `None`，该帧频谱原样通过。
fn analyse(window: &[f32], order: usize, alpha: f32) -> Option<(Vec<f32>, Vec<f32>, Vec<f32>)> {
    let correlation = autocorrelation(window, order);
    if correlation[0] <= 1e-9 {
        return None;
    }
    let (prediction, _) = levinson(&correlation, order)?;
    let (feedforward, feedback) = warp(&prediction, alpha);
    Some((prediction, feedforward, feedback))
}

/// 有偏自相关 `r[lag]`，`lag` 取到阶数。
fn autocorrelation(frame: &[f32], order: usize) -> Vec<f32> {
    let mut correlation = vec![0.0_f32; order + 1];
    for (lag, slot) in correlation.iter_mut().enumerate() {
        let mut sum = 0.0_f64;
        for index in lag..frame.len() {
            sum += f64::from(frame[index]) * f64::from(frame[index - lag]);
        }
        *slot = sum as f32;
    }
    // 白噪声校正：避免自相关矩阵接近奇异时递推发散（LPC 的常规做法）。
    correlation[0] *= 1.0001;
    correlation
}

/// Levinson-Durbin：由自相关求 `1 + Σ a[k] z^-k` 的系数与预测误差。
///
/// 正规方程是 `Σ a[k] r[|i−k|] = −r[i]`，所以首个反射系数就是 `−r[1]/r[0]`；
/// 反射系数绝对值不小于 1 说明这一帧不适合全极点建模，返回 `None` 而不是给出
/// 一条不可信的包络。
fn levinson(correlation: &[f32], order: usize) -> Option<(Vec<f32>, f32)> {
    let mut a = vec![0.0_f32; order + 1];
    a[0] = 1.0;
    let mut scratch = vec![0.0_f32; order + 1];
    let mut error = correlation[0];
    for index in 1..=order {
        let mut acc = correlation[index];
        for j in 1..index {
            acc += a[j] * correlation[index - j];
        }
        let reflection = -acc / error;
        if !reflection.is_finite() || reflection.abs() >= 1.0 {
            return None;
        }
        scratch[..=index].copy_from_slice(&a[..=index]);
        a[index] = reflection;
        for j in 1..index {
            a[j] = scratch[j] + reflection * scratch[index - j];
        }
        error *= 1.0 - reflection * reflection;
        if error <= 1e-12 {
            break;
        }
    }
    Some((a, error))
}

/// 把预测多项式沿全通映射弯折，返回直接 I 型的前馈与反馈系数。
///
/// 映射取 `w = (w' − α) / (1 − α w')`。代入 `A(w)` 后乘上 `(1 − α w')^p` 清分母，
/// 得到 `A(w) = P(w') / D(w')^p`，于是目标包络 `1 / A(w) = D(w')^p / P(w')`。
/// `α = 0` 时 `D = 1`、`P = A`，目标包络与原始包络相同。
fn warp(prediction: &[f32], alpha: f32) -> (Vec<f32>, Vec<f32>) {
    let order = prediction.len() - 1;
    let mut unit = vec![0.0_f32; order + 1];
    unit[0] = 1.0;
    if alpha == 0.0 {
        return (unit, prediction.to_vec());
    }
    let numerator = [-alpha, 1.0];
    let denominator = [1.0, -alpha];
    let mut polynomial = vec![0.0_f32; order + 1];
    let mut power = vec![1.0_f32];
    for (index, coefficient) in prediction.iter().enumerate() {
        let rest = poly_pow(&denominator, order - index, order);
        let term = poly_mul(&power, &rest, order);
        for (slot, value) in polynomial.iter_mut().zip(term.iter()) {
            *slot += coefficient * value;
        }
        power = poly_mul(&power, &numerator, order);
    }
    if !polynomial[0].is_finite() || polynomial[0].abs() < 1e-12 {
        // 这组系数在当前映射下不可用；退回恒等，绝不让比值失去意义。
        return (unit, prediction.to_vec());
    }
    (poly_pow(&denominator, order, order), polynomial)
}

/// 两个多项式相乘，结果截到 `limit` 次。
fn poly_mul(left: &[f32], right: &[f32], limit: usize) -> Vec<f32> {
    let mut out = vec![0.0_f32; (left.len() + right.len() - 1).min(limit + 1)];
    for (i, a) in left.iter().enumerate() {
        for (j, b) in right.iter().enumerate() {
            if i + j < out.len() {
                out[i + j] += a * b;
            }
        }
    }
    out
}

/// 多项式幂，结果截到 `limit` 次。
fn poly_pow(base: &[f32], exponent: usize, limit: usize) -> Vec<f32> {
    let mut out = vec![1.0_f32];
    for _ in 0..exponent {
        out = poly_mul(&out, base, limit);
    }
    out
}

/// 多项式在单位圆各个 FFT 频点上的模（只取前 `bins` 个）。
fn polynomial_magnitude(coefficients: &[f32], bins: usize) -> Vec<f32> {
    let mut out = Vec::with_capacity(bins);
    for bin in 0..bins {
        let theta = std::f32::consts::TAU * bin as f32 / bins as f32;
        let (sin, cos) = theta.sin_cos();
        // e^{-jθ} 逐次自乘，避免每个系数都算一次三角函数。
        let (mut step_re, mut step_im) = (1.0_f32, 0.0_f32);
        let (mut sum_re, mut sum_im) = (0.0_f32, 0.0_f32);
        for coefficient in coefficients {
            sum_re += coefficient * step_re;
            sum_im += coefficient * step_im;
            let re = step_re * cos + step_im * sin;
            let im = step_im * cos - step_re * sin;
            step_re = re;
            step_im = im;
        }
        out.push((sum_re * sum_re + sum_im * sum_im).sqrt());
    }
    out
}

/// 原地基 2 快速傅里叶变换（长度必须是 2 的幂）。
fn fft(real: &mut [f32], imag: &mut [f32], inverse: bool) {
    let length = real.len();
    debug_assert!(length.is_power_of_two() && imag.len() == length);
    let mut j = 0;
    for i in 1..length {
        let mut bit = length >> 1;
        while j & bit != 0 {
            j ^= bit;
            bit >>= 1;
        }
        j |= bit;
        if i < j {
            real.swap(i, j);
            imag.swap(i, j);
        }
    }
    let mut size = 2;
    while size <= length {
        let angle = std::f32::consts::TAU / size as f32 * if inverse { 1.0 } else { -1.0 };
        let (sin, cos) = angle.sin_cos();
        let half = size / 2;
        let mut base = 0;
        while base < length {
            let (mut step_re, mut step_im) = (1.0_f32, 0.0_f32);
            for offset in 0..half {
                let (left, right) = (base + offset, base + offset + half);
                let t_re = real[right] * step_re - imag[right] * step_im;
                let t_im = real[right] * step_im + imag[right] * step_re;
                real[right] = real[left] - t_re;
                imag[right] = imag[left] - t_im;
                real[left] += t_re;
                imag[left] += t_im;
                let re = step_re * cos - step_im * sin;
                let im = step_re * sin + step_im * cos;
                step_re = re;
                step_im = im;
            }
            base += size;
        }
        size <<= 1;
    }
    if inverse {
        let scale = 1.0 / length as f32;
        for value in real.iter_mut() {
            *value *= scale;
        }
        for value in imag.iter_mut() {
            *value *= scale;
        }
    }
}

/// 整段 RMS。
fn rms(samples: &[f32]) -> f32 {
    if samples.is_empty() {
        return 0.0;
    }
    let sum: f64 = samples.iter().map(|sample| f64::from(*sample) * f64::from(*sample)).sum();
    (sum / samples.len() as f64).sqrt() as f32
}

/// 按目标 RMS 缩放输出，换音色不改响度。
fn match_rms(samples: &mut [f32], target: f32) {
    let source = rms(samples);
    if source <= 1e-9 || target <= 1e-9 {
        return;
    }
    let gain = target / source;
    for sample in samples.iter_mut() {
        *sample *= gain;
    }
}

#[cfg(test)]
mod convert_tests {
    use super::*;

    const RATE: f32 = 48_000.0;

    /// 一段确定性「元音」：150 Hz 基频的谐波按 700/1220/2600 Hz 三条共振峰加权。
    fn take(seconds: f32) -> Vec<f32> {
        let count = (RATE * seconds) as usize;
        let mut samples = Vec::with_capacity(count);
        for index in 0..count {
            let t = index as f32 / RATE;
            let mut value = 0.0_f32;
            for harmonic in 1..=40 {
                let frequency = 150.0 * harmonic as f32;
                if frequency >= RATE * 0.45 {
                    break;
                }
                let weight = 1.0
                    + 6.0 * gaussian(frequency, 700.0, 90.0)
                    + 4.0 * gaussian(frequency, 1220.0, 110.0)
                    + 2.5 * gaussian(frequency, 2600.0, 160.0);
                value += weight / harmonic as f32 * (std::f32::consts::TAU * frequency * t).sin();
            }
            samples.push(value * 0.2);
        }
        samples
    }

    fn gaussian(value: f32, centre: f32, width: f32) -> f32 {
        ((-(value - centre).powi(2)) / (2.0 * width * width)).exp()
    }

    /// 朴素 DFT 求幅度谱（只用于测试断言）。
    fn spectrum(samples: &[f32]) -> Vec<f32> {
        let size = 2048.min(samples.len());
        let mut out = Vec::with_capacity(size / 2);
        for bin in 1..size / 2 {
            let omega = std::f32::consts::TAU * bin as f32 / size as f32;
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (index, sample) in samples.iter().take(size).enumerate() {
                let phase = f64::from(omega) * index as f64;
                re += f64::from(*sample) * phase.cos();
                im -= f64::from(*sample) * phase.sin();
            }
            out.push(((re * re + im * im).sqrt() / size as f64) as f32);
        }
        out
    }

    /// 谱质心（Hz），衡量亮度。
    fn centroid(samples: &[f32]) -> f32 {
        let magnitudes = spectrum(samples);
        let mut weight = 0.0_f32;
        let mut total = 0.0_f32;
        for (bin, magnitude) in magnitudes.iter().enumerate() {
            let frequency = (bin + 1) as f32 * RATE / 2048.0;
            weight += magnitude * frequency;
            total += magnitude;
        }
        if total <= 0.0 { 0.0 } else { weight / total }
    }

    /// 归一化自相关峰（周期性）与对应延迟；峰越低说明气声/噪声越多。
    fn periodicity(samples: &[f32]) -> (f64, usize) {
        let window = &samples[samples.len() / 4..samples.len() / 4 + 8192.min(samples.len() / 2)];
        let min_lag = (RATE / 1000.0) as usize;
        let max_lag = (RATE / 60.0) as usize;
        let zero: f64 = window.iter().map(|value| f64::from(*value) * f64::from(*value)).sum();
        if zero <= 1e-9 {
            return (0.0, 0);
        }
        let mut best = (0.0_f64, 0);
        for lag in min_lag..=max_lag {
            let mut sum = 0.0_f64;
            for index in lag..window.len() {
                sum += f64::from(window[index]) * f64::from(window[index - lag]);
            }
            let score = sum / zero;
            if score > best.0 {
                best = (score, lag);
            }
        }
        best
    }

    /// 自相关基频估计（Hz），`0` 表示没找到周期。
    fn pitch(samples: &[f32]) -> f32 {
        let (score, lag) = periodicity(samples);
        if lag == 0 || score <= 0.0 { 0.0 } else { RATE / lag as f32 }
    }

    /// 变换往返：`fft` 与逆变换互为逆运算，单频点落在正确的频点上。
    #[test]
    fn the_transform_round_trips_and_puts_a_sine_on_its_bin() {
        let size = 1024;
        let source: Vec<f32> = (0..size).map(|index| (std::f32::consts::TAU * 5.0 * index as f32 / size as f32).sin()).collect();
        let (mut real, mut imag) = (source.clone(), vec![0.0_f32; size]);
        fft(&mut real, &mut imag, false);
        let peak =
            (1..size / 2).max_by(|a, b| (real[*a].powi(2) + imag[*a].powi(2)).total_cmp(&(real[*b].powi(2) + imag[*b].powi(2)))).expect("peak");
        assert_eq!(peak, 5, "the sine sits on bin 5");
        fft(&mut real, &mut imag, true);
        let error = real.iter().zip(source.iter()).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(error < 1e-5, "the round trip drifted by {error}");
    }

    /// 缩放为 1 时是恒等变换：重叠相加重建出输入。
    #[test]
    fn a_unit_scale_reproduces_the_take() {
        let input = take(0.5);
        let output = convert_take(&input, RATE, &ConvertSpec::default()).expect("convert");
        assert_eq!(output.len(), input.len());
        let error = input.iter().zip(output.iter()).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(error < 1e-4, "the identity path drifted by {error}");
    }

    /// 放大尺度提亮、缩小尺度压暗，谐波位置与基频都不动。
    #[test]
    fn the_formant_scale_moves_the_spectral_envelope_and_keeps_the_pitch() {
        let input = take(0.5);
        let base = centroid(&input);
        let brighter = convert_take(&input, RATE, &ConvertSpec { formant_scale: 1.8, ..ConvertSpec::default() }).expect("brighter");
        let darker = convert_take(&input, RATE, &ConvertSpec { formant_scale: 0.6, ..ConvertSpec::default() }).expect("darker");
        assert!(centroid(&brighter) > base * 1.15, "brighter {} vs base {base}", centroid(&brighter));
        assert!(centroid(&darker) < base * 0.9, "darker {} vs base {base}", centroid(&darker));
        let source = pitch(&input);
        assert!((source - 150.0).abs() < 8.0, "the fixture is 150 Hz, measured {source}");
        for output in [&brighter, &darker] {
            let measured = pitch(output);
            assert!((measured - source).abs() / source < 0.02, "pitch drifted to {measured}");
        }
    }

    /// 气声降低周期性（掺入噪声），不改变长度与电平。
    #[test]
    fn breath_adds_noise_without_changing_the_length_or_level() {
        let input = take(0.5);
        let dry = convert_take(&input, RATE, &ConvertSpec { formant_scale: 1.4, ..ConvertSpec::default() }).expect("dry");
        let breathy = convert_take(&input, RATE, &ConvertSpec { formant_scale: 1.4, breath: 0.8, ..ConvertSpec::default() }).expect("breathy");
        assert_eq!(breathy.len(), input.len());
        let (dry_periodicity, _) = periodicity(&dry);
        let (breathy_periodicity, _) = periodicity(&breathy);
        assert!(breathy_periodicity < dry_periodicity * 0.9, "periodicity {breathy_periodicity} vs {dry_periodicity}");
        assert!((rms(&breathy) - rms(&input)).abs() / rms(&input) < 0.02, "the level moved");
    }

    /// 同参数同结果：确定性转换，没有隐藏的随机种子差异。
    #[test]
    fn the_same_spec_reproduces_the_same_samples() {
        let input = take(0.3);
        let spec = ConvertSpec { formant_scale: 1.5, breath: 0.3, order: 20 };
        let first = convert_take(&input, RATE, &spec).expect("first");
        let second = convert_take(&input, RATE, &spec).expect("second");
        assert_eq!(first, second);
    }

    /// 参数与素材的边界都显式拒绝。
    #[test]
    fn out_of_range_parameters_and_takes_are_rejected() {
        let input = take(0.2);
        let bad = [
            ConvertSpec { formant_scale: 0.4, ..ConvertSpec::default() },
            ConvertSpec { formant_scale: 2.5, ..ConvertSpec::default() },
            ConvertSpec { breath: 1.5, ..ConvertSpec::default() },
            ConvertSpec { order: 4, ..ConvertSpec::default() },
            ConvertSpec { order: 32, ..ConvertSpec::default() },
        ];
        for spec in bad {
            assert_eq!(convert_take(&input, RATE, &spec).expect_err("spec").code(), "invalid_input");
        }
        assert_eq!(convert_take(&input, 4_000.0, &ConvertSpec::default()).expect_err("rate").code(), "invalid_input");
        assert_eq!(convert_take(&[], RATE, &ConvertSpec::default()).expect_err("empty").code(), "invalid_input");
        let short = vec![0.1_f32; 8];
        assert_eq!(convert_take(&short, RATE, &ConvertSpec::default()).expect_err("short").code(), "invalid_input");
    }

    /// 声明按上游拼写往返，绑定层只做 camelCase 映射。
    #[test]
    fn the_spec_round_trips_through_json() {
        let spec = ConvertSpec { formant_scale: 1.25, breath: 0.4, order: 18 };
        let text = serde_json::to_string(&spec).expect("json");
        assert!(text.contains("\"formant_scale\":1.25"), "{text}");
        assert_eq!(serde_json::from_str::<ConvertSpec>(&text).expect("back"), spec);
        let defaults: ConvertSpec = serde_json::from_str("{}").expect("defaults");
        assert_eq!(defaults, ConvertSpec::default());
    }

    /// 静音素材不产生声音，也不报错。
    #[test]
    fn a_silent_take_stays_silent() {
        let input = vec![0.0_f32; 24_000];
        let output = convert_take(&input, RATE, &ConvertSpec { formant_scale: 1.5, ..ConvertSpec::default() }).expect("silent");
        assert!(output.iter().all(|sample| sample.abs() < 1e-6));
    }
}
