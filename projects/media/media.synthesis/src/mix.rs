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

use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::spec::SfxSpec;
use crate::voices::{render, render_frame_count};

/// 一条叠层里最多的事件数。
pub const MAX_EVENTS: usize = 256;
/// 一条叠层允许的最长时长（秒），避免一次声明占满内存。
pub const MAX_SECONDS: f32 = 600.0;

/// 叠层里的一个音效：偏移加完整的音效声明。
///
/// 字段平铺，所以 JSON 里 `at` 与 `family` 同级：
/// `{"at": 0.35, "family": "impact", "duration": 0.4}`。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
pub struct SfxEvent {
    /// 相对叠层起点的偏移（秒），缺省为零。
    #[serde(default)]
    pub at: f32,
    /// 这一层的完整音效声明。
    #[serde(flatten)]
    pub spec: SfxSpec,
}

/// 一组按偏移叠起来的音效。
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
pub struct SfxMix {
    /// 按声明顺序排列的事件。
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub events: Vec<SfxEvent>,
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
            return Err(Error::invalid_input(format!(
                "sfx mix holds {} events, at most {MAX_EVENTS} are allowed",
                self.events.len()
            )));
        }
        for (index, event) in self.events.iter().enumerate() {
            if !event.at.is_finite() || event.at < 0.0 {
                return Err(Error::invalid_input(format!(
                    "sfx mix event {index} offset {} must be finite and non-negative",
                    event.at
                )));
            }
            event.spec.validate().map_err(|error| error.with_context("event", index.to_string()))?;
        }
        let total = self.duration_seconds();
        if total > MAX_SECONDS {
            return Err(Error::invalid_input(format!(
                "sfx mix lasts {total} seconds, at most {MAX_SECONDS} are allowed"
            )));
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
            return Err(Error::invalid_input(format!(
                "sfx mix sample rate {sample_rate} must be finite and positive"
            )));
        }
        let mut frames = 0_usize;
        for event in &self.events {
            let start = offset_frames(event.at, sample_rate);
            frames = frames.max(start.saturating_add(render_frame_count(&event.spec, sample_rate)?));
        }
        Ok(frames)
    }

    /// 渲染整条叠层为立体声 f32，末尾统一钳到 ±1。
    ///
    /// # Errors
    /// 见 [`Self::frame_count`] 与内层 [`render`]。
    pub fn render(&self, sample_rate: f32) -> Result<Vec<[f32; 2]>, Error> {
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
        Ok(mixed)
    }

    /// 写出规范 JSON；空事件表不落字段。
    ///
    /// # Errors
    /// 序列化失败是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        serde_json::to_string(self).map_err(|error| Error::invalid_input(format!("sfx mix json: {error}")))
    }

    /// 读回叠层 JSON，读入即校验。
    ///
    /// # Errors
    /// 形状不符或 [`Self::validate`] 拒绝的任何一条，都是 `invalid_input`。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let mix: Self = serde_json::from_str(json).map_err(|error| Error::invalid_input(format!("sfx mix json: {error}")))?;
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
