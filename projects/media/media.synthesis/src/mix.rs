//! 音效叠层：把多个独立音效按时间偏移叠成一条结果。
//!
//! 一次设计的音效常由几层合成——风声加撞击再加一点闪光。每一层的参数、
//! 声像、路径与房间都已经由 [`SfxSpec`] 描述，这里只负责“放在第几秒”与
//! “叠起来”。轨道、总线、侧链与房间返回属于成品混音，归 `media.audio`
//! 的调音台，这里不重复实现。
//!
//! 叠加以声明顺序逐个累加、最后统一钳到 ±1：同一份声明永远得到同一段
//! 样本，宿主不需要自己排序或归一化。顺序本身也是合同——f32 加法不满足
//! 结合律，调换声明次序会在最低位上改变结果。
//!
//! 声明了 [`SfxMaster`] 的叠层在叠加之后再走一遍交付母带：先按整条总线的
//! 综合响度拉到目标，再按真峰值上限限幅，并回报实测值。这只是交付级的两步，
//! 压缩、均衡与总线动态仍在 `media.audio` 的调音台。

use media_digital_signal_processing::{limit_interleaved, measure_loudness, true_peak_db};
use media_types::Error;
use data_model::{FromData, ToData};
use data_text_json::data::{parse_data, to_json_string};

use crate::{
    spec::SfxSpec,
    voices::{render, render_frame_count},
};

/// 一条叠层里最多的事件数。
pub const MAX_EVENTS: usize = 256;
/// 一条叠层允许的最长时长（秒），避免一次声明占满内存。
pub const MAX_SECONDS: f32 = 600.0;
/// 母带目标响度的允许区间（LUFS）。
pub const MASTER_LOUDNESS_RANGE: (f32, f32) = (-40.0, 0.0);
/// 母带峰值上限的允许区间（dBTP）。
pub const MASTER_PEAK_RANGE: (f32, f32) = (-6.0, 0.0);
/// 限幅器释放时间的允许区间（毫秒）。
pub const MASTER_RELEASE_RANGE: (f32, f32) = (1.0, 1000.0);
/// 归一最多提升或压低的电平（dB），避免把近乎无声的总线放大成底噪。
pub const MAX_MASTER_GAIN_DB: f32 = 24.0;
/// 低于绝对门限的总线不做归一，只回报实测值。
const SILENT_LUFS: f32 = -70.0;

fn default_loudness() -> f32 {
    -16.0
}

fn default_peak() -> f32 {
    -1.0
}

fn default_release() -> f32 {
    80.0
}

/// 叠层里的一个音效：偏移加完整的音效声明。
///
/// 字段平铺，所以 JSON 里 `at` 与 `family` 同级：
/// `{"at": 0.35, "family": "impact", "duration": 0.4}`。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, PartialEq)]
pub struct SfxEvent {
    /// 相对叠层起点的偏移（秒），缺省为零。
    #[serde(default)]
    pub at: f32,
    /// 这一层的完整音效声明。
    #[serde(flatten)]
    pub spec: SfxSpec,
}

/// 交付母带：按目标响度归一，再按真峰值上限限幅。
///
/// 这是交付级的两步，不是压缩器或均衡器。响应时间与增益都由 [`media_digital_signal_processing`]
/// 的 BS.1770 测量与限幅器给出，同一份声明与非零采样率永远得到同一段样本。
#[derive(data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct SfxMaster {
    /// 目标综合响度（LUFS），−40..=0。
    #[serde(default = "default_loudness")]
    pub loudness: f32,
    /// 真峰值上限（dBTP），−6..=0。
    #[serde(default = "default_peak")]
    pub peak: f32,
    /// 限幅器释放时间（毫秒），1..=1000。
    #[serde(default = "default_release")]
    pub release: f32,
}

impl Default for SfxMaster {
    fn default() -> Self {
        Self { loudness: default_loudness(), peak: default_peak(), release: default_release() }
    }
}

/// 一次母带处理之后的实测事实。
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct MasterReport {
    /// 归一之前的综合响度（LUFS）。
    pub before_lufs: f32,
    /// 归一之后的综合响度（LUFS）。
    pub after_lufs: f32,
    /// 实际应用的增益（dB），静音总线为零。
    pub gain_db: f32,
    /// 限幅之后、静态补偿之前的真峰值（dBTP）。
    pub peak_before_db: f32,
    /// 限幅与静态补偿之后输出总线的真峰值（dBTP），不超过声明上限。
    pub peak_db: f32,
    /// 为压住采样间峰值叠加的静态增益（dB，负或零）。
    pub trim_db: f32,
    /// 限幅器最深压下的电平（dB，负或零）。
    pub reduction_db: f32,
    /// 被限幅的样本数。
    pub limited: usize,
}

impl SfxMaster {
    /// 校验母带三个参数都在合同域内。
    ///
    /// # Errors
    /// 非有限或越界的目标响度、峰值上限与释放时间，都是 `invalid_input`。
    pub fn validate(&self) -> Result<(), Error> {
        let (low, high) = MASTER_LOUDNESS_RANGE;
        if !self.loudness.is_finite() || !(low..=high).contains(&self.loudness) {
            return Err(Error::invalid_input(format!("sfx master loudness {} must be within {low}..={high} LUFS", self.loudness)));
        }
        let (low, high) = MASTER_PEAK_RANGE;
        if !self.peak.is_finite() || !(low..=high).contains(&self.peak) {
            return Err(Error::invalid_input(format!("sfx master peak {} must be within {low}..={high} dBTP", self.peak)));
        }
        let (low, high) = MASTER_RELEASE_RANGE;
        if !self.release.is_finite() || !(low..=high).contains(&self.release) {
            return Err(Error::invalid_input(format!("sfx master release {} must be within {low}..={high} ms", self.release)));
        }
        Ok(())
    }

    /// 把整条总线拉到目标响度，再限到峰值上限，返回实测报告。
    ///
    /// 静音或低于绝对门限的总线不放大：增益保持 0 dB，只回报实测值。归一
    /// 增益本身限制在 ±[`MAX_MASTER_GAIN_DB`] 以内，避免把几乎无声的底噪
    /// 抬成主体。
    pub fn apply(&self, samples: &mut [[f32; 2]], sample_rate: f32) -> MasterReport {
        let rate = sample_rate.round().max(1.0) as u32;
        let mut flat: Vec<f32> = samples.iter().flat_map(|frame| [frame[0], frame[1]]).collect();
        let before = if flat.is_empty() { -f32::INFINITY } else { measure_loudness(&flat, 2, rate).integrated_lufs };
        let gain_db = if before.is_finite() && before > SILENT_LUFS {
            (self.loudness - before).clamp(-MAX_MASTER_GAIN_DB, MAX_MASTER_GAIN_DB)
        }
        else {
            0.0
        };
        if gain_db != 0.0 {
            let gain = 10.0_f32.powf(gain_db / 20.0);
            for sample in &mut flat {
                *sample *= gain;
            }
        }
        let peak_before_db = true_peak_db(&flat, 2);
        let limiter = limit_interleaved(&mut flat, self.peak, self.release, rate as f32);
        // 采样峰值限幅管不住采样间峰值：限幅之后再按真峰值测一次，差多少就
        // 静态补多少。真峰值随整条信号线性缩放，所以一次补足即可。
        let overshoot = true_peak_db(&flat, 2);
        let trim_db = if overshoot > self.peak { self.peak - overshoot } else { 0.0 };
        if trim_db != 0.0 {
            let trim = 10.0_f32.powf(trim_db / 20.0);
            for sample in &mut flat {
                *sample *= trim;
            }
        }
        let peak_db = true_peak_db(&flat, 2);
        let after = if flat.is_empty() { -f32::INFINITY } else { measure_loudness(&flat, 2, rate).integrated_lufs };
        for (frame, pair) in samples.iter_mut().zip(flat.chunks_exact(2)) {
            frame[0] = pair[0];
            frame[1] = pair[1];
        }
        MasterReport {
            before_lufs: before,
            after_lufs: after,
            gain_db,
            peak_before_db,
            peak_db,
            trim_db,
            reduction_db: limiter.max_reduction_db,
            limited: limiter.limited,
        }
    }
}

/// 一组按偏移叠起来的音效。
#[derive(data_model::ToData, data_model::FromData, Clone, Debug, Default, PartialEq)]
pub struct SfxMix {
    /// 按声明顺序排列的事件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<SfxEvent>,
    /// 可选母带：声明后叠加结果按目标响度归一并按峰值上限限幅。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub master: Option<SfxMaster>,
}

impl SfxEvent {
    /// 把已有音效放在叠层的 `at` 秒处。
    #[must_use]
    pub fn new(at: f32, spec: SfxSpec) -> Self {
        Self { at, spec }
    }
}

impl SfxMix {
    /// 空叠层：渲染出零帧。
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// 追加一层，便于链式声明。
    #[must_use]
    pub fn with(mut self, at: f32, spec: SfxSpec) -> Self {
        self.events.push(SfxEvent::new(at, spec));
        self
    }

    /// 校验整条叠层：事件数、每层偏移、每层音效合同与总时长。
    ///
    /// # Errors
    /// 超预算、偏移非有限或为负、内层音效越界，都是 `invalid_input`，
    /// 内层错误的上下文带 `event` 下标。
    pub fn validate(&self) -> Result<(), Error> {
        if self.events.len() > MAX_EVENTS {
            return Err(Error::invalid_input(format!("sfx mix holds {} events, at most {MAX_EVENTS} are allowed", self.events.len())));
        }
        for (index, event) in self.events.iter().enumerate() {
            if !event.at.is_finite() || event.at < 0.0 {
                return Err(Error::invalid_input(format!("sfx mix event {index} offset {} must be finite and non-negative", event.at)));
            }
            event.spec.validate().map_err(|error| error.with_context("event", index.to_string()))?;
        }
        let total = self.duration_seconds();
        if total > MAX_SECONDS {
            return Err(Error::invalid_input(format!("sfx mix lasts {total} seconds, at most {MAX_SECONDS} are allowed")));
        }
        if let Some(master) = self.master {
            master.validate()?;
        }
        Ok(())
    }

    /// 叠层总时长（秒）：最后一个事件的结束时刻。空叠层为零。
    #[must_use]
    pub fn duration_seconds(&self) -> f32 {
        self.events.iter().fold(0.0_f32, |total, event| total.max(event.at + event.spec.duration))
    }

    /// 校验后用给定采样率算出总帧数，不渲染。
    ///
    /// 偏移落到最近的整数帧，因此帧数是“偏移帧 + 这一层自己的帧数”的最大值，
    /// 不会被截断掉尾巴。
    ///
    /// # Errors
    /// 见 [`Self::validate`]；采样率非有限或非正也是 `invalid_input`。
    pub fn frame_count(&self, sample_rate: f32) -> Result<usize, Error> {
        self.validate()?;
        if !sample_rate.is_finite() || sample_rate <= 0.0 {
            return Err(Error::invalid_input(format!("sfx mix sample rate {sample_rate} must be finite and positive")));
        }
        let mut frames = 0_usize;
        for event in &self.events {
            let start = offset_frames(event.at, sample_rate);
            frames = frames.max(start.saturating_add(render_frame_count(&event.spec, sample_rate)?));
        }
        Ok(frames)
    }

    /// 渲染整条叠层为立体声 f32，末尾统一钳到 ±1；声明了母带时再走一遍
    /// 响度归一与峰值限幅。
    ///
    /// # Errors
    /// 见 [`Self::frame_count`] 与内层 [`render`]。
    pub fn render(&self, sample_rate: f32) -> Result<Vec<[f32; 2]>, Error> {
        Ok(self.render_with_report(sample_rate)?.0)
    }

    /// 与 [`Self::render`] 相同，但额外回报母带实测值；未声明母带时报告为
    /// `None`，样本与 [`Self::render`] 逐字节一致。
    ///
    /// # Errors
    /// 见 [`Self::render`]。
    pub fn render_with_report(&self, sample_rate: f32) -> Result<(Vec<[f32; 2]>, Option<MasterReport>), Error> {
        let frames = self.frame_count(sample_rate)?;
        let mut mixed = vec![[0.0_f32; 2]; frames];
        for event in &self.events {
            let start = offset_frames(event.at, sample_rate);
            let samples = render(&event.spec, sample_rate)?;
            for (slot, sample) in mixed.iter_mut().skip(start).zip(&samples) {
                slot[0] += sample[0];
                slot[1] += sample[1];
            }
        }
        for frame in &mut mixed {
            frame[0] = frame[0].clamp(-1.0, 1.0);
            frame[1] = frame[1].clamp(-1.0, 1.0);
        }
        let report = self.master.map(|master| master.apply(&mut mixed, sample_rate));
        Ok((mixed, report))
    }

    /// 写出规范 JSON；空事件表不落字段。
    ///
    /// # Errors
    /// 序列化失败是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        to_json_string(&self.to_data()).map_err(|error| Error::invalid_input(format!("sfx mix json: {error}")))
    }

    /// 读回叠层 JSON，读入即校验。
    ///
    /// # Errors
    /// 形状不符或 [`Self::validate`] 拒绝的任何一条，都是 `invalid_input`。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let value = parse_data(json).map_err(|error| Error::invalid_input(format!("sfx mix json: {error}")))?;
        let mix = Self::from_data(&value).map_err(|error| Error::invalid_input(format!("sfx mix json: {error}")))?;
        mix.validate()?;
        Ok(mix)
    }
}

/// 秒偏移对应的起始帧，四舍五入到最近的整数帧。
fn offset_frames(at: f32, sample_rate: f32) -> usize {
    (at * sample_rate).round().max(0.0) as usize
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::spec::{Family, SfxSpec};

    fn tick() -> SfxSpec {
        SfxSpec::new(Family::Tick, 0.1)
    }

    #[test]
    fn an_empty_mix_renders_nothing() {
        let mix = SfxMix::new();
        assert_eq!(mix.duration_seconds(), 0.0);
        assert_eq!(mix.frame_count(44_100.0).unwrap(), 0);
        assert!(mix.render(44_100.0).unwrap().is_empty());
    }

    #[test]
    fn an_event_lands_at_its_own_offset() {
        let rate = 44_100.0;
        let mix = SfxMix::new().with(0.25, tick());
        let samples = mix.render(rate).unwrap();
        let start = (0.25 * rate).round() as usize;
        assert_eq!(samples.len(), start + render_frame_count(&tick(), rate).unwrap());
        // 偏移之前的样本逐帧为零，之后接着是这一层自己的波形。
        assert!(samples[..start].iter().all(|frame| frame == &[0.0, 0.0]));
        let alone = render(&tick(), rate).unwrap();
        assert_eq!(&samples[start..], &alone[..]);
    }

    #[test]
    fn layers_sum_in_declaration_order() {
        let rate = 44_100.0;
        let quiet = |pan: f32| SfxSpec { intensity: 0.4, pan, ..tick() };
        let alone = render(&quiet(0.0), rate).unwrap();
        let doubled = SfxMix::new().with(0.0, quiet(0.0)).with(0.0, quiet(0.0)).render(rate).unwrap();
        assert_eq!(doubled.len(), alone.len());
        for (index, (sum, one)) in doubled.iter().zip(&alone).enumerate() {
            assert_eq!(sum[0], one[0] * 2.0, "frame {index} left");
            assert_eq!(sum[1], one[1] * 2.0, "frame {index} right");
        }
        // 声明次序不同仍是同一条总线，只是加法次序变了。
        let reordered = SfxMix::new().with(0.0, quiet(0.5)).with(0.0, quiet(-0.5)).render(rate).unwrap();
        let reversed = SfxMix::new().with(0.0, quiet(-0.5)).with(0.0, quiet(0.5)).render(rate).unwrap();
        assert_eq!(reordered.len(), reversed.len());
        for (left, right) in reordered.iter().zip(&reversed) {
            assert!((left[0] - right[0]).abs() < 1e-6 && (left[1] - right[1]).abs() < 1e-6);
        }
    }

    #[test]
    fn a_mix_clamps_at_full_scale_instead_of_wrapping() {
        let rate = 44_100.0;
        let loud = || SfxSpec::new(Family::Impact, 0.3);
        let mix = SfxMix::new().with(0.0, loud()).with(0.0, loud()).render(rate).unwrap();
        assert!(mix.iter().all(|frame| frame[0].abs() <= 1.0 && frame[1].abs() <= 1.0));
        // 两层同相叠加一定摸到上限，否则这条测试什么也没证明。
        assert!(mix.iter().any(|frame| frame[0] == 1.0 || frame[1] == 1.0));
    }

    #[test]
    fn a_master_lifts_a_quiet_mix_towards_the_target() {
        let rate = 44_100.0;
        let quiet = SfxSpec { intensity: 0.5, ..SfxSpec::new(Family::Ambience, 1.0) };
        let plain = SfxMix::new().with(0.0, quiet.clone()).render(rate).expect("valid");
        let flat: Vec<f32> = plain.iter().flat_map(|frame| [frame[0], frame[1]]).collect();
        let measured = media_digital_signal_processing::measure_loudness(&flat, 2, 44_100).integrated_lufs;
        let target = (measured + 20.0).min(-1.0);
        assert!(target > -40.0, "测试素材太轻: {measured}");
        let mix = SfxMix { master: Some(SfxMaster { loudness: target, peak: -0.5, ..SfxMaster::default() }), ..SfxMix::new().with(0.0, quiet) };
        let (samples, report) = mix.render_with_report(rate).expect("valid");
        let report = report.expect("声明了母带就有报告");
        assert!(report.gain_db > 0.0, "偏轻的总线要被抬起来: {}", report.gain_db);
        assert!((report.after_lufs - (report.before_lufs + report.gain_db)).abs() < 0.5, "归一后的响度等于原响度加增益");
        if report.limited == 0 {
            assert!((report.after_lufs - target).abs() < 1.0, "未触发限幅时正好落在目标附近: {}", report.after_lufs);
        }
        let plain_peak = plain.iter().fold(0.0_f32, |acc, frame| acc.max(frame[0].abs()));
        let mastered_peak = samples.iter().fold(0.0_f32, |acc, frame| acc.max(frame[0].abs()));
        assert!(mastered_peak > plain_peak, "归一之后更响");
    }

    #[test]
    fn a_loud_mix_is_limited_to_the_peak_ceiling() {
        let rate = 44_100.0;
        let loud = || SfxSpec { intensity: 1.0, ..SfxSpec::new(Family::Impact, 0.5) };
        let mix = SfxMix {
            master: Some(SfxMaster { loudness: -6.0, peak: -1.0, ..SfxMaster::default() }),
            ..SfxMix::new().with(0.0, loud()).with(0.0, loud())
        };
        let (samples, report) = mix.render_with_report(rate).expect("valid");
        let report = report.expect("声明了母带就有报告");
        let flat: Vec<f32> = samples.iter().flat_map(|frame| [frame[0], frame[1]]).collect();
        assert!(media_digital_signal_processing::true_peak_db(&flat, 2) <= -0.9, "限幅后的真峰值必须压在上限之下");
        assert!(report.limited > 0, "过响的总线必须被限幅");
        assert!(report.reduction_db <= 0.0);
        assert!(report.peak_db <= report.peak_before_db);
    }

    #[test]
    fn silence_stays_silent_under_a_master() {
        let rate = 44_100.0;
        let silent = SfxSpec { intensity: 0.0, ..SfxSpec::new(Family::Impact, 0.2) };
        let mix = SfxMix { master: Some(SfxMaster::default()), ..SfxMix::new().with(0.0, silent) };
        let (samples, report) = mix.render_with_report(rate).expect("valid");
        assert!(samples.iter().all(|frame| *frame == [0.0, 0.0]), "静音总线不放大底噪");
        assert_eq!(report.expect("报告").gain_db, 0.0);
    }

    #[test]
    fn master_bounds_are_rejected_and_the_field_round_trips() {
        let base = || SfxMix::new().with(0.0, SfxSpec::new(Family::Tick, 0.1));
        for master in [
            SfxMaster { loudness: 1.0, ..SfxMaster::default() },
            SfxMaster { peak: 3.0, ..SfxMaster::default() },
            SfxMaster { release: 0.0, ..SfxMaster::default() },
            SfxMaster { loudness: f32::NAN, ..SfxMaster::default() },
        ] {
            assert!(SfxMix { master: Some(master), ..base() }.validate().is_err(), "{master:?}");
        }
        let mix = SfxMix { master: Some(SfxMaster { loudness: -14.0, peak: -1.5, release: 120.0 }), ..base() };
        let json = mix.to_json().expect("json");
        assert!(json.contains("\"master\":{\"loudness\":-14.0,\"peak\":-1.5,\"release\":120.0}"), "{json}");
        assert_eq!(SfxMix::from_json(&json).expect("read back"), mix);
        assert!(!base().to_json().expect("json").contains("master"), "缺省母带不落字段");
        let partial = SfxMix::from_json(r#"{"events":[{"family":"tick","duration":0.1}],"master":{"loudness":-14}}"#).expect("partial");
        assert_eq!(partial.master, Some(SfxMaster { loudness: -14.0, ..SfxMaster::default() }));
        assert!(SfxMix::from_json(r#"{"master":{"loudness":-14,"unknown":1}}"#).is_err(), "未知字段拒绝");
    }

    #[test]
    fn budget_and_offset_violations_are_rejected() {
        let rate = 44_100.0;
        assert!(SfxMix::new().with(-0.1, tick()).render(rate).is_err(), "negative offset");
        assert!(SfxMix::new().with(f32::NAN, tick()).render(rate).is_err(), "non-finite offset");
        assert!(SfxMix::new().with(0.0, SfxSpec { duration: 0.0, ..tick() }).render(rate).is_err(), "inner spec");
        assert!(SfxMix::new().with(0.0, tick()).render(0.0).is_err(), "zero sample rate");
        let crowded = (0..=MAX_EVENTS).fold(SfxMix::new(), |mix, _| mix.with(0.0, tick()));
        let error = crowded.validate().unwrap_err();
        assert_eq!(error.code(), "invalid_input");
        assert!(error.to_string().contains("events"), "{error}");
        // 单一事件超出总时长预算。
        let long = SfxMix::new().with(MAX_SECONDS, tick());
        assert!(long.render(rate).is_err());
        // 内层错误带事件下标，宿主能定位到哪一层。
        let broken = SfxMix::new().with(0.0, tick()).with(0.5, SfxSpec { pitch: 0.0, ..tick() });
        let error = broken.validate().unwrap_err();
        assert!(error.context().iter().any(|(key, value)| *key == "event" && value == "1"), "{error:?}");
    }

    #[test]
    fn a_mix_round_trips_through_json() {
        let mix = SfxMix::new().with(0.0, tick()).with(0.35, SfxSpec::new(Family::Impact, 0.4));
        let json = mix.to_json().unwrap();
        assert!(json.contains("\"at\":0.35,\"family\":\"impact\""), "fields are flat: {json}");
        assert_eq!(SfxMix::from_json(&json).unwrap(), mix);
        // 空事件表不落字段，读回仍是空叠层。
        assert_eq!(SfxMix::new().to_json().unwrap(), "{}");
        assert_eq!(SfxMix::from_json("{}").unwrap(), SfxMix::new());
        // 读入即校验：坏偏移与坏内层都不能进内存。
        assert!(SfxMix::from_json(r#"{"events":[{"at":-1,"family":"tick","duration":0.1}]}"#).is_err());
        assert!(SfxMix::from_json(r#"{"events":[{"family":"tick","duration":0}]}"#).is_err());
        assert!(SfxMix::from_json(r#"{"events":[{"family":"tick"}]}"#).is_err(), "duration is required");
    }
}
