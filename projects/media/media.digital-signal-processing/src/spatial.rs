//! 移动声源的分层空间化：直达、早期反射与尾音是三个独立声层。
//!
//! 与 [`crate::space::Room`] 的分立：Room 是混音台的共享发送，这里描述
//! “一个声源在轨迹上的物理表现”。三层分开产出，宿主可以逐层静音、
//! 逐层测量——直达声不该混进反射，反射不该混进尾音，否则“远近感”
//! 无法单独验收，也无法回答“廉价感来自哪一层”。
//!
//! 距离合同（distance 以 1 为近场参考）：
//! - 直达增益按平方反比近似衰减；
//! - 空气吸收随距离把直达声压暗（一极低通，截止频率随距离下降）；
//! - 早期反射与尾音的相对电平随距离上升——远处听感“更混更闷”正是
//!   直达退后、扩散声占主导的结果；
//! - 声像用等功率 pan，左右反射取非相关延时，保证单声道折叠不抵消。

/// 空间化输入合同的轻量错误。本 crate 零依赖，不借用上层错误类型。
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SpatialError(pub String);

impl std::fmt::Display for SpatialError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for SpatialError {}

/// 轨迹上的一个位置键。`at` 是事件内秒，`pan` ∈ -1..=1，`distance` ≥ 0.2。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PositionKey {
    pub at: f32,
    pub pan: f32,
    pub distance: f32,
}

/// 一帧的三层输出。每层都是独立立体声，未叠加。
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct SpatialFrame {
    /// 直达声（含距离衰减与空气吸收）。
    pub direct: [f32; 2],
    /// 离散早期反射（非相关双抽头）。
    pub early: [f32; 2],
    /// 扩散尾音（连续衰减的梳状混响层）。
    pub tail: [f32; 2],
}

/// 环形延时线（整数采样，写入即回绕）。
struct Line {
    buffer: Vec<f32>,
    cursor: usize,
}

impl Line {
    fn new(rate: u32, seconds: f32) -> Self {
        let n = ((rate as f32 * seconds).round() as usize).clamp(1, rate as usize * 2);
        Self { buffer: vec![0.0; n], cursor: 0 }
    }

    fn push(&mut self, input: f32) -> f32 {
        self.buffer[self.cursor] = input;
        self.cursor = (self.cursor + 1) % self.buffer.len();
        self.buffer[self.cursor]
    }

    fn read(&self, delay: usize) -> f32 {
        let n = self.buffer.len();
        self.buffer[(self.cursor + n - delay.min(n - 1)) % n]
    }
}

/// 一个声源的分层空间化状态。单遍前向，可跨事件复用（轨迹重置即可）。
pub struct Spatializer {
    rate: u32,
    path: Vec<PositionKey>,
    cursor: usize,
    /// 当前插值出的位置。
    pan: f32,
    distance: f32,
    /// 空气吸收一极状态。
    absorbed: f32,
    /// 早期反射双抽头（左右非相关）。
    early_line: Line,
    early_left: usize,
    early_right: usize,
    /// 尾音梳状线 + 阻尼反馈。
    tail_line: Line,
    tail_damped: f32,
    tail_feedback: f32,
    tail_level: f32,
}

impl Spatializer {
    /// 校验轨迹并构造。`tail_level` 是尾音层的发送电平 0..=1。
    ///
    /// # Errors
    /// 空轨迹、非有限值、pan 越界、负时间或乱序键返回说明原因的 [`SpatialError`]。
    pub fn new(rate: u32, path: &[PositionKey], tail_level: f32) -> Result<Self, SpatialError> {
        if rate == 0 {
            return Err(SpatialError("spatial sample rate must be positive".into()));
        }
        if path.is_empty() {
            return Err(SpatialError("a spatial path needs at least one position key".into()));
        }
        if !tail_level.is_finite() || !(0.0..=1.0).contains(&tail_level) {
            return Err(SpatialError(format!("spatial tail level {tail_level} must be within 0..=1")));
        }
        let mut previous_at = f32::MIN;
        for (index, key) in path.iter().enumerate() {
            if !key.at.is_finite() || key.at < 0.0 || !key.pan.is_finite() || !(-1.0..=1.0).contains(&key.pan) || !key.distance.is_finite() || key.distance < 0.2
            {
                return Err(SpatialError(format!("position key {index} has an invalid time, pan or distance")));
            }
            if key.at < previous_at {
                return Err(SpatialError(format!("position key {index} is out of order")));
            }
            previous_at = key.at;
        }
        let tail_seconds = 0.19;
        Ok(Self {
            rate,
            path: path.to_vec(),
            cursor: 0,
            pan: path[0].pan,
            distance: path[0].distance,
            absorbed: 0.0,
            early_line: Line::new(rate, 0.05),
            early_left: (rate as f32 * 0.013).round() as usize,
            early_right: (rate as f32 * 0.021).round() as usize,
            tail_line: Line::new(rate, tail_seconds),
            tail_damped: 0.0,
            tail_feedback: 0.72,
            tail_level,
        })
    }

    /// 当前插值出的距离（供宿主记录远近轨迹）。
    #[must_use]
    pub fn distance(&self) -> f32 {
        self.distance
    }

    /// 当前插值出的声像。
    #[must_use]
    pub fn pan(&self) -> f32 {
        self.pan
    }

    /// 推进一帧：输入单声道激励，返回三层独立输出。
    pub fn process(&mut self, input: f32, seconds: f32) -> SpatialFrame {
        self.track_position(seconds);
        let range = (self.distance - 1.0).max(0.0);
        let direct_gain = 1.0 / (1.0 + range * 0.9).sqrt();
        // 空气吸收：距离越远，直达越闷。
        let cutoff = 16_000.0_f32.max(1_400.0 + 14_000.0 / (1.0 + 0.62 * range));
        let k = 1.0 - (-std::f32::consts::TAU * cutoff / self.rate as f32).exp();
        self.absorbed += k * (input - self.absorbed);
        let darkened = input + (self.absorbed - input) * (range * 0.34).min(0.9);
        let (left, right) = crate::pan_gains(self.pan);
        let direct = [darkened * direct_gain * left, darkened * direct_gain * right];
        // 早期反射：直达的延迟副本，电平随距离上升（直达退后才显形）。
        let echo = self.early_line.push(darkened * direct_gain);
        let early_level = (0.10 + range * 0.09).min(0.5) * self.tail_level.max(0.2);
        let early = [self.early_line.read(self.early_left) * early_level, self.early_line.read(self.early_right) * early_level * 0.82];
        // 尾音：Schroeder 阻尼梳状反馈——读最旧值、阻尼后回喂，
        // 输入停止后仍能自持衰减，这才是“尾音”而不是单次回声。
        let oldest = self.tail_line.buffer.len() - 1;
        let echoed = self.tail_line.read(oldest);
        self.tail_damped += 0.35 * (echoed - self.tail_damped);
        let tail_in = darkened * (0.16 + range * 0.12) * self.tail_level;
        let tail_out = self.tail_line.push(tail_in + self.tail_damped * self.tail_feedback);
        let tail = [tail_out * 0.9, self.tail_line.read(oldest / 2) * 0.9];
        SpatialFrame { direct, early, tail }
    }

    /// 推进轨迹游标并线性插值 pan/distance。键间隙内保持匀速。
    fn track_position(&mut self, seconds: f32) {
        while self.cursor + 1 < self.path.len() && seconds >= self.path[self.cursor + 1].at {
            self.cursor += 1;
        }
        let from = self.path[self.cursor];
        match self.path.get(self.cursor + 1) {
            Some(to) if to.at > from.at => {
                let u = ((seconds - from.at) / (to.at - from.at)).clamp(0.0, 1.0);
                self.pan = from.pan + (to.pan - from.pan) * u;
                self.distance = from.distance + (to.distance - from.distance) * u;
            }
            _ => {
                self.pan = from.pan;
                self.distance = from.distance;
            }
        }
    }

    /// 离线渲染：返回三层独立的立体声缓冲。
    ///
    /// # Errors
    /// 同 [`Spatializer::new`]。
    pub fn render(rate: u32, path: &[PositionKey], input: &[f32], tail_level: f32) -> Result<(Vec<[f32; 2]>, Vec<[f32; 2]>, Vec<[f32; 2]>), SpatialError> {
        let mut spatial = Self::new(rate, path, tail_level)?;
        let mut direct = Vec::with_capacity(input.len());
        let mut early = Vec::with_capacity(input.len());
        let mut tail = Vec::with_capacity(input.len());
        for (index, &sample) in input.iter().enumerate() {
            let frame = spatial.process(sample, index as f32 / rate as f32);
            direct.push(frame.direct);
            early.push(frame.early);
            tail.push(frame.tail);
        }
        Ok((direct, early, tail))
    }
}

/// 分层按权重折叠为立体声。权重即静音开关（0.0 = 静音该层）。
#[must_use]
pub fn fold_layers(layers: &[(f32, &[[f32; 2]])]) -> Vec<[f32; 2]> {
    let len = layers.iter().map(|(_, frames)| frames.len()).max().unwrap_or(0);
    let mut out = vec![[0.0_f32; 2]; len];
    for (weight, frames) in layers {
        for (slot, frame) in frames.iter().enumerate() {
            out[slot][0] += frame[0] * weight;
            out[slot][1] += frame[1] * weight;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(seconds: f32, rate: u32) -> Vec<f32> {
        (0..(seconds * rate as f32) as usize)
            .map(|i| (std::f32::consts::TAU * 220.0 * i as f32 / rate as f32).sin() * (-(i as f32 / rate as f32 * 2.0)).exp())
            .collect()
    }

    fn rms(frames: &[[f32; 2]]) -> f32 {
        (frames.iter().map(|f| f[0] * f[0] + f[1] * f[1]).sum::<f32>() / frames.len().max(1) as f32).sqrt()
    }

    /// 亮度：一阶差分 RMS 与信号 RMS 之比（单调随截止频率上升）。
    fn brightness(frames: &[[f32; 2]]) -> f32 {
        let hi = frames.windows(2).map(|w| (w[1][0] - w[0][0]) * (w[1][0] - w[0][0])).sum::<f32>();
        let lo = frames.iter().map(|f| f[0] * f[0]).sum::<f32>();
        (hi / lo.max(1e-9)).sqrt()
    }

    #[test]
    fn layers_are_independent_and_muting_one_leaves_the_others() {
        let rate = 48000;
        let path = [PositionKey { at: 0.0, pan: 0.0, distance: 1.0 }, PositionKey { at: 1.0, pan: 0.6, distance: 6.0 }];
        let input = tone(1.0, rate);
        let (direct_a, early_a, tail_a) = Spatializer::render(rate, &path, &input, 0.6).unwrap();
        let (direct_b, early_b, tail_b) = Spatializer::render(rate, &path, &input, 0.6).unwrap();
        assert_eq!(direct_a, direct_b, "deterministic");
        assert_eq!(early_a, early_b);
        assert_eq!(tail_a, tail_b);
        // 三层各自非空且互不相同——它们不是同一信号的复制。
        assert!(rms(&direct_a) > 0.0 && rms(&early_a) > 0.0 && rms(&tail_a) > 0.0);
        assert_ne!(direct_a, early_a);
        // 折叠的独立性：静音任一层，其余层样本不变。
        let full = fold_layers(&[(1.0, &direct_a), (1.0, &early_a), (1.0, &tail_a)]);
        let no_tail = fold_layers(&[(1.0, &direct_a), (1.0, &early_a), (0.0, &tail_a)]);
        let differs = |slot: usize, threshold: f32| full.iter().zip(&no_tail).any(|(a, b)| (a[slot] - b[slot]).abs() > threshold);
        assert!(differs(0, 1e-4), "muting the tail must change the mix");
        let direct_only = fold_layers(&[(1.0, &direct_a), (0.0, &early_a), (0.0, &tail_a)]);
        assert!(direct_only.iter().zip(&direct_a).all(|(mixed, single)| (mixed[0] - single[0]).abs() < 1e-6));
    }

    #[test]
    fn distance_darkens_and_recedes_the_direct_layer() {
        let rate = 48000;
        let input = tone(0.8, rate);
        let near = Spatializer::render(rate, &[PositionKey { at: 0.0, pan: 0.0, distance: 1.0 }], &input, 0.6).unwrap();
        let far = Spatializer::render(rate, &[PositionKey { at: 0.0, pan: 0.0, distance: 9.0 }], &input, 0.6).unwrap();
        assert!(rms(&far.0) < rms(&near.0) * 0.75, "the direct layer must recede with distance");
        assert!(brightness(&far.0) < brightness(&near.0), "air absorption must darken the direct layer");
        // 远处反射与尾音相对直达更占主导。
        let near_balance = rms(&near.1) / rms(&near.0);
        let far_balance = rms(&far.1) / rms(&far.0);
        assert!(far_balance > near_balance * 1.5, "early reflections must rise relative to direct sound when far");
    }

    #[test]
    fn tail_keeps_decaying_after_the_input_stops() {
        let rate = 48000;
        let mut input = tone(0.3, rate);
        input.extend(vec![0.0; (0.5 * rate as f32) as usize]);
        let (_, _, tail) = Spatializer::render(rate, &[PositionKey { at: 0.0, pan: 0.0, distance: 4.0 }], &input, 0.8).unwrap();
        let end = rms(&tail[tail.len() - 4800..]);
        let mid = rms(&tail[(tail.len() - 9600)..(tail.len() - 4800)]);
        assert!(end > 0.0, "the tail must survive the input");
        assert!(end < mid, "and it must keep decaying");
    }

    #[test]
    fn mono_fold_down_survives_a_center_crossing_seam() {
        let rate = 48000;
        let input = tone(1.2, rate);
        // 轨迹从左扫到右穿过中心，同时距离拉近再推远。
        let path = [
            PositionKey { at: 0.0, pan: -0.9, distance: 6.0 },
            PositionKey { at: 0.4, pan: 0.0, distance: 1.2 },
            PositionKey { at: 0.8, pan: 0.9, distance: 6.0 },
        ];
        let (direct, early, tail) = Spatializer::render(rate, &path, &input, 0.6).unwrap();
        let mix = fold_layers(&[(1.0, &direct), (1.0, &early), (1.0, &tail)]);
        let mono: Vec<f32> = mix.iter().map(|f| (f[0] + f[1]) * 0.5).collect();
        // 折叠后不许出现整体空洞（中心穿越抵消的经典症状）。
        let quiet = mono.chunks(2400).map(|w| rms(&w.iter().map(|&x| [x, x]).collect::<Vec<_>>())).fold(f32::MAX, f32::min);
        assert!(quiet > 0.02, "mono fold-down must not null out at the center seam");
        // 轨迹接缝：相邻样本差有界，键切换不许跳变。
        let mut jump = 0.0_f32;
        for pair in mix.windows(2) {
            jump = jump.max((pair[1][0] - pair[0][0]).abs());
        }
        assert!(jump < 0.3, "trajectory seams must stay smooth, worst jump {jump}");
    }

    #[test]
    fn invalid_paths_are_rejected() {
        assert!(Spatializer::new(48000, &[], 0.5).is_err());
        assert!(Spatializer::new(0, &[PositionKey { at: 0.0, pan: 0.0, distance: 1.0 }], 0.5).is_err());
        assert!(Spatializer::new(48000, &[PositionKey { at: 0.5, pan: 0.0, distance: 1.0 }, PositionKey { at: 0.2, pan: 0.0, distance: 1.0 }], 0.5).is_err());
        assert!(Spatializer::new(48000, &[PositionKey { at: 0.0, pan: 1.4, distance: 1.0 }], 0.5).is_err());
        assert!(Spatializer::new(48000, &[PositionKey { at: 0.0, pan: 0.0, distance: 0.05 }], 0.5).is_err());
        assert!(Spatializer::new(48000, &[PositionKey { at: 0.0, pan: 0.0, distance: 1.0 }], 1.4).is_err());
    }
}
