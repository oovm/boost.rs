//! 可做时间曲线的效果参数。
//!
//! 一个数值参数有两种写法：直接写数字是整段不变的常量；写 `{ keys: [...] }`
//! 是一条按秒排布的关键帧轨道。轨道只属于参数本身，不改效果栈的顺序、也不
//! 引入跨帧状态：任意时刻都能独立求值，所以跳帧预览与逐帧导出读到同一份值。
//!
//! 关键帧合同：
//! - `at` 是相对序列起点的秒，必须有限、非负且严格递增；
//! - `value` 必须有限，并且要落在该参数自己的域里（编译时逐帧校验）；
//! - `ease` 属于止于该关键帧的那一段，与 `media.motion` 的键语义一致，
//!   第一帧的 `ease` 不参与求值；
//! - 时刻落在首帧之前取首帧值、落在末帧之后保持末帧值，不循环也不外推。

use geometry_motion::{Ease, apply as ease_apply};
use media_types::Error;

/// 一个数值参数：常量或关键帧轨道。
///
/// 序列化成裸数字或 `{ keys: [...] }`，所以已有只写常量的声明逐字节不变。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData, PartialEq)]
#[serde(untagged)]
pub enum Param {
    /// 整段不变的数值。
    Constant(f32),
    /// 按秒排布的关键帧轨道。
    Track(ParamTrack),
}

/// 关键帧轨道，`keys` 按 `at` 严格递增。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ParamTrack {
    /// 至少一个关键帧。
    pub keys: Vec<ParamKey>,
}

/// 一个关键帧：时刻（秒）、数值与止于本帧那一段的缓动。
#[derive(Clone, Debug, data_model::ToData, data_model::FromData, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct ParamKey {
    /// 相对序列起点的秒，有限、非负且严格递增。
    pub at: f32,
    /// 该时刻的数值。
    pub value: f32,
    /// 止于本帧那一段的缓动；缺省线性。
    #[serde(default)]
    pub ease: Ease,
}

impl Param {
    /// 常量写法。
    #[must_use]
    pub fn constant(value: f32) -> Self {
        Self::Constant(value)
    }

    /// 轨道写法。
    #[must_use]
    pub fn keys(keys: Vec<ParamKey>) -> Self {
        Self::Track(ParamTrack { keys })
    }

    /// `seconds` 时刻的数值。
    ///
    /// # Errors
    /// 轨道为空、`at` 非有限/为负/不严格递增、`value` 非有限、时刻本身
    /// 非有限，都是 `invalid_input`。
    pub fn sample(&self, seconds: f32) -> Result<f32, Error> {
        match self {
            Self::Constant(value) => Ok(*value),
            Self::Track(track) => track.sample(seconds),
        }
    }

    /// 把 `check` 套到参数会取到的每个数值上。
    ///
    /// 常量只查一次；轨道逐帧检查每个关键帧的值，再让调用方校验采样值。
    /// 关键帧都落在区间内时线性插值也不会越界，所以这一遍就能保证任意时刻
    /// 的采样值合法。
    ///
    /// # Errors
    /// 轨道结构非法（见 [`Param::sample`]），或任数值未通过 `check`。
    pub fn check_keys(&self, check: impl Fn(f32) -> Result<(), Error>) -> Result<(), Error> {
        match self {
            Self::Constant(value) => check(*value),
            Self::Track(track) => {
                track.validate()?;
                for (index, key) in track.keys.iter().enumerate() {
                    check(key.value).map_err(|error| Error::invalid_input(format!("key {index}: {}", error.message)))?;
                }
                Ok(())
            }
        }
    }
}

impl ParamTrack {
    fn validate(&self) -> Result<(), Error> {
        let Some(first) = self.keys.first()
        else {
            return Err(Error::invalid_input("a param track needs at least one key"));
        };
        if !first.at.is_finite() || first.at < 0.0 {
            return Err(Error::invalid_input(format!("param key 0 at {} must be finite and non-negative", first.at)));
        }
        for (index, key) in self.keys.iter().enumerate().skip(1) {
            if !key.at.is_finite() || key.at < 0.0 {
                return Err(Error::invalid_input(format!("param key {index} at {} must be finite and non-negative", key.at)));
            }
            let previous = self.keys[index - 1].at;
            if key.at <= previous {
                return Err(Error::invalid_input(format!("param key {index} at {} must come after the previous key at {previous}", key.at)));
            }
        }
        if let Some(index) = self.keys.iter().position(|key| !key.value.is_finite()) {
            return Err(Error::invalid_input(format!("param key {index} value {} must be finite", self.keys[index].value)));
        }
        Ok(())
    }

    fn sample(&self, seconds: f32) -> Result<f32, Error> {
        self.validate()?;
        if !seconds.is_finite() {
            return Err(Error::invalid_input(format!("param sample time {seconds} must be finite")));
        }
        let first = &self.keys[0];
        let last = &self.keys[self.keys.len() - 1];
        if seconds <= first.at {
            return Ok(first.value);
        }
        if seconds >= last.at {
            return Ok(last.value);
        }
        for pair in self.keys.windows(2) {
            let (from, to) = (&pair[0], &pair[1]);
            if seconds < from.at || seconds >= to.at {
                continue;
            }
            let t = (seconds - from.at) / (to.at - from.at);
            let eased = ease_apply(to.ease, t);
            return Ok(from.value + (to.value - from.value) * eased);
        }
        // 首末两帧的夹逼已经覆盖全部时刻，这里只是把函数写完。
        Ok(last.value)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn key(at: f32, value: f32) -> ParamKey {
        ParamKey { at, value, ease: Ease::Linear }
    }

    #[test]
    fn a_constant_ignores_the_moment() {
        let param = Param::constant(0.25);
        assert_eq!(param.sample(0.0).unwrap(), 0.25);
        assert_eq!(param.sample(9.5).unwrap(), 0.25);
    }

    #[test]
    fn a_track_interpolates_between_keys_and_holds_the_ends() {
        let param = Param::keys(vec![key(1.0, 0.0), key(3.0, 1.0)]);
        assert_eq!(param.sample(0.0).unwrap(), 0.0, "首帧之前保持首值");
        assert_eq!(param.sample(1.0).unwrap(), 0.0);
        assert!((param.sample(2.0).unwrap() - 0.5).abs() < 1e-6, "中点是线性插值");
        assert_eq!(param.sample(3.0).unwrap(), 1.0);
        assert_eq!(param.sample(90.0).unwrap(), 1.0, "末帧之后保持末值");
    }

    #[test]
    fn the_ease_of_the_right_key_shapes_its_segment() {
        let eased = Param::keys(vec![key(0.0, 0.0), ParamKey { at: 1.0, value: 1.0, ease: Ease::OutCubic }]);
        let linear = Param::keys(vec![key(0.0, 0.0), key(1.0, 1.0)]);
        let eased_mid = eased.sample(0.5).unwrap();
        assert!(eased_mid > linear.sample(0.5).unwrap(), "OutCubic 中段更靠前：{eased_mid}");
        assert!((eased.sample(1.0).unwrap() - 1.0).abs() < 1e-6);
    }

    #[test]
    fn a_single_key_holds_everywhere() {
        let param = Param::keys(vec![key(2.0, 0.4)]);
        for seconds in [0.0, 2.0, 5.0] {
            assert_eq!(param.sample(seconds).unwrap(), 0.4);
        }
    }

    #[test]
    fn broken_tracks_are_explicit_errors() {
        assert!(Param::keys(Vec::new()).sample(0.0).err().unwrap().message.contains("at least one key"));
        let backward = Param::keys(vec![key(1.0, 0.0), key(1.0, 1.0)]);
        assert!(backward.sample(0.0).err().unwrap().message.contains("must come after"));
        let negative = Param::keys(vec![key(-1.0, 0.0)]);
        assert!(negative.sample(0.0).err().unwrap().message.contains("non-negative"));
        let nan = Param::keys(vec![key(0.0, f32::NAN)]);
        assert!(nan.sample(0.0).err().unwrap().message.contains("finite"));
        assert!(Param::keys(vec![key(0.0, 0.0)]).sample(f32::NAN).err().unwrap().message.contains("sample time"));
    }

    #[test]
    fn check_keys_covers_every_key_value() {
        let param = Param::keys(vec![key(0.0, 0.2), key(1.0, 3.0)]);
        let bounded = |value: f32| {
            if (0.0..=1.0).contains(&value) { Ok(()) } else { Err(Error::invalid_input(format!("{value} out of range"))) }
        };
        let error = param.check_keys(bounded).unwrap_err();
        assert!(error.message.starts_with("key 1:"), "{error}");
        assert!(Param::constant(0.5).check_keys(bounded).is_ok());
    }

    fn from_json<T: data_model::FromData>(json: &str) -> Result<T, data_model::DataError> {
        let value = data_text_json::data::parse_data(json).map_err(|error| data_model::DataError::new(error.to_string()))?;
        T::from_data(&value)
    }

    #[test]
    fn the_wire_accepts_a_number_and_a_track() {
        let constant: Param = from_json("0.25").unwrap();
        assert_eq!(constant, Param::constant(0.25));
        let track: Param = from_json(r#"{"keys":[{"at":0,"value":0},{"at":2,"value":1,"ease":"out-cubic"}]}"#).unwrap();
        let Param::Track(track) = &track
        else {
            panic!("expected a track")
        };
        assert_eq!(track.keys.len(), 2);
        assert_eq!(track.keys[1].ease, Ease::OutCubic);
        let text = data_text_json::data::to_json_string(&data_model::ToData::to_data(&constant)).unwrap();
        assert_eq!(text, "0.25", "常量仍写成裸数字");
    }
}
