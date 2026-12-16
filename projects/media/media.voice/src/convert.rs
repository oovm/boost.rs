//! 已有演唱素材的音色转换：保住音高与节奏，只换声道包络。
//!
//! 这是「源-滤波」两段式转换，不含任何模型权重，也不假装能换人：逐帧对素材做
//! 线性预测，得到一条声道包络；把包络的频率轴按 `formant_scale` 弯折后重新
//! 滤波同一份激励。激励来自素材本身——用未弯折的预测滤波器对素材做逆滤波，
//! 得到的残差保留原来的基频、相位与辅音结构，所以音高、时值与停顿都不变，
//! 改变的只有共振峰位置。
//!
//! 三条合同：
//!
//! - **`formant_scale = 1` 是恒等变换**：弯折系数为零时前馈只有 `b[0] = 1`，
//!   逆滤波与重滤波严格互逆，输出逐样本等于输入（只剩浮点误差）。这条恒等
//!   性质让「没换音色」可被直接断言，而不是靠听感。
//! - **滤波状态跨帧连续**：系数按帧更新，状态不清零，所以帧边界不会出现空档
//!   或阶跃；全通弯折把单位圆映到单位圆，弯折后的滤波器与原始预测滤波器一样
//!   稳定。
//! - **电平保持**：输出按输入的 RMS 归一，换音色不改响度；`breath` 只是往激励
//!   里掺入与整段 RMS 成比例的气声噪声，不另外加增益。

use media_dsp::Rng;
use media_types::Error;
use serde::{Deserialize, Serialize};

/// 一帧的窗长按这个秒数取整，跳距是四分之一帧。
const WINDOW_SECONDS: f32 = 0.02;
/// 素材长度上限（秒），避免一次调用吃掉不可控的算力。
const MAX_TAKE_SECONDS: f32 = 60.0;
/// 气声噪声的种子：同参数同结果，与歌声渲染共用同一条随机流约定。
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
    /// 气声量 `0..=1`，缺省 `0`。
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
/// `take` 是单声道浮点样本，`sample_rate` 只用来定帧长（20 毫秒取整）与上限。
/// 空素材、过短素材、越界采样率与越界参数都是 `invalid_input`。
pub fn convert_take(take: &[f32], sample_rate: f32, spec: &ConvertSpec) -> Result<Vec<f32>, Error> {
    spec.validate()?;
    if !sample_rate.is_finite() || !(8_000.0..=192_000.0).contains(&sample_rate) {
        return Err(Error::invalid_input(format!("convert sample rate {sample_rate} must be within 8000..=192000")));
    }
    let window = ((sample_rate * WINDOW_SECONDS).round() as usize).max(32);
    let hop = (window / 4).max(1);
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
    let mut analysis = Analysis::new(order);
    let mut synth = Warped::identity(order);
    let mut out = vec![0.0_f32; take.len()];
    let mut rng = Rng::new(BREATH_SEED);
    let noise = spec.breath * rms(take) * 0.35;
    let mut window_buf = vec![0.0_f32; window];
    let mut prediction: Option<Vec<f32>> = None;
    let mut coefficients: Option<(Vec<f32>, Vec<f32>)> = None;
    let mut start = 0;
    while start < take.len() {
        let end = (start + hop).min(take.len());
        // 分析窗从本跳起点开始，右端补零；窗内能量太低时沿用上一帧的系数。
        let span = (take.len() - start).min(window);
        window_buf[..span].copy_from_slice(&take[start..start + span]);
        window_buf[span..].fill(0.0);
        if let Some((frame, feedforward, feedback)) = analyse(&window_buf, order, alpha) {
            prediction = Some(frame);
            coefficients = Some((feedforward, feedback));
        }
        if let Some((feedforward, feedback)) = &coefficients {
            synth.set(feedforward, feedback);
        }
        for index in start..end {
            let residual = analysis.process(prediction.as_deref().unwrap_or(&[]), take[index]);
            let source = if noise > 0.0 { residual + rng.bipolar() * noise } else { residual };
            out[index] = synth.process(source);
        }
        start = end;
    }
    match_rms(&mut out, rms(take));
    Ok(out)
}

/// 一帧的线性预测：加汉宁窗、求自相关、Levinson 递推，再弯折成直接 I 型系数。
///
/// 返回未弯折的预测系数（逆滤波用）与弯折后的前馈、反馈（重滤波用）。窗内没有
/// 能量（静音）或者递推遇到不稳定反射系数时返回 `None`，调用方沿用上一帧的
/// 系数——静音帧的残差本来就是零，沿用不会带进任何声音。
fn analyse(window: &[f32], order: usize, alpha: f32) -> Option<(Vec<f32>, Vec<f32>, Vec<f32>)> {
    let mut framed = Vec::with_capacity(window.len());
    let length = window.len();
    for (index, sample) in window.iter().enumerate() {
        let angle = std::f32::consts::PI * index as f32 / (length.max(2) - 1) as f32;
        framed.push(sample * 0.5 * (1.0 - angle.cos()));
    }
    let correlation = autocorrelation(&framed, order);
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
/// 一个可能不稳定的滤波器。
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
/// 得到 `A(w) = P(w') / D(w')^p`，于是重滤波 `1 / A(w) = D(w')^p / P(w')`：前馈是
/// `D^p`、反馈是 `P`，两者都是阶数 `p` 的多项式，与原始预测同阶。`α = 0` 时
/// `D = 1`、`P = A`，重滤波就是原始预测滤波器的逆，恒等成立。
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
    let head = polynomial[0];
    if !head.is_finite() || head.abs() < 1e-12 {
        // 说明这组系数在当前映射下不可用；退回恒等，绝不放一条不稳定的滤波器出去。
        return (unit, prediction.to_vec());
    }
    let feedforward = poly_pow(&denominator, order, order).iter().map(|value| value / head).collect();
    let feedback = polynomial.iter().map(|value| value / head).collect();
    (feedforward, feedback)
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

/// 分析侧：`1 + Σ a[k] z^-k` 的前馈滤波，把素材变成激励。
struct Analysis {
    history: Vec<f32>,
}

impl Analysis {
    fn new(order: usize) -> Self {
        Self { history: vec![0.0; order] }
    }

    /// 单样本逆滤波并推进历史。
    fn process(&mut self, prediction: &[f32], sample: f32) -> f32 {
        let mut residual = sample;
        for (index, coefficient) in prediction.iter().enumerate().skip(1) {
            residual += coefficient * self.history[index - 1];
        }
        for index in (1..self.history.len()).rev() {
            self.history[index] = self.history[index - 1];
        }
        if let Some(first) = self.history.first_mut() {
            *first = sample;
        }
        residual
    }
}

/// 合成侧：直接 I 型 IIR，`b` 前馈、`c` 反馈（`c[0]` 视作 1）。
struct Warped {
    feedforward: Vec<f32>,
    feedback: Vec<f32>,
    inputs: Vec<f32>,
    outputs: Vec<f32>,
}

impl Warped {
    /// 恒等滤波器：激励原样通过，用于还没有可用系数的最初一帧。
    fn identity(order: usize) -> Self {
        let mut feedforward = vec![0.0; order + 1];
        feedforward[0] = 1.0;
        let mut feedback = vec![0.0; order + 1];
        feedback[0] = 1.0;
        Self { feedforward, feedback, inputs: vec![0.0; order], outputs: vec![0.0; order] }
    }

    /// 只换系数，保留状态：帧边界因此是连续的。
    fn set(&mut self, feedforward: &[f32], feedback: &[f32]) {
        if feedforward.len() == self.feedforward.len() && feedback.len() == self.feedback.len() {
            self.feedforward.copy_from_slice(feedforward);
            self.feedback.copy_from_slice(feedback);
        }
    }

    /// 单样本重滤波并推进历史。
    fn process(&mut self, sample: f32) -> f32 {
        let mut out = self.feedforward[0] * sample;
        for index in 1..self.feedforward.len() {
            out += self.feedforward[index] * self.inputs[index - 1];
        }
        for index in 1..self.feedback.len() {
            out -= self.feedback[index] * self.outputs[index - 1];
        }
        for index in (1..self.inputs.len()).rev() {
            self.inputs[index] = self.inputs[index - 1];
        }
        if let Some(first) = self.inputs.first_mut() {
            *first = sample;
        }
        for index in (1..self.outputs.len()).rev() {
            self.outputs[index] = self.outputs[index - 1];
        }
        if let Some(first) = self.outputs.first_mut() {
            *first = out;
        }
        out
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

    /// 自相关基频估计（Hz），`0` 表示没找到周期。
    fn pitch(samples: &[f32]) -> f32 {
        let (score, lag) = periodicity(samples);
        if lag == 0 || score <= 0.0 { 0.0 } else { RATE / lag as f32 }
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

    /// 缩放为 1 时是恒等变换：输出逐样本等于输入。
    #[test]
    fn a_unit_scale_reproduces_the_take() {
        let input = take(0.5);
        let output = convert_take(&input, RATE, &ConvertSpec::default()).expect("convert");
        assert_eq!(output.len(), input.len());
        let error = input.iter().zip(output.iter()).map(|(a, b)| (a - b).abs()).fold(0.0_f32, f32::max);
        assert!(error < 1e-4, "the identity path drifted by {error}");
    }

    /// 放大尺度提亮、缩小尺度压暗，且两者都保留原基频。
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
