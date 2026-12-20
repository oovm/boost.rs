//! 像素动画：同一调色板与画布上的有序帧，按停留时长播放。
//!
//! 工程是「一张画」的落盘形态，动画是它在时间上的扩展：每帧仍是一份
//! `PixelProject`，只是所有帧共用画布尺寸与调色板，播放时按累计停留时长
//! 选帧。合同：
//!
//! - 每帧的 `hold` 必须有限且大于零，否则帧无法被播放到；
//! - `loop` 为真时时间对总时长取模，为假时播完停在最后一帧；
//! - 选帧之前先整体校验所有帧（索引串、不透明度、调色板），所以坏帧不会
//!   等到播到它才失败；
//! - 同一时刻重复求值得到同一张画。

use data_model::{FromData, ToData};
use media_image::Bitmap;
use media_types::Error;

use crate::{
    palette::Palette,
    project::{PixelLayer, PixelProject},
};

/// 一段动画允许的最大帧数。
pub const MAX_ANIMATION_FRAMES: usize = 4096;

fn default_hold() -> f32 {
    0.1
}

fn default_looping() -> bool {
    true
}

/// 一帧：从下到上的图层，加一个停留时长（秒）。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct AnimationFrame {
    /// 这一帧停留的秒数，必须大于零；缺省 0.1。
    #[serde(default = "default_hold")]
    pub hold: f32,
    /// 从下到上的图层。
    #[serde(default)]
    pub layers: Vec<PixelLayer>,
}

/// 一段像素动画。
#[derive(Clone, Debug, PartialEq, data_model::ToData, data_model::FromData)]
#[serde(deny_unknown_fields)]
pub struct PixelAnimation {
    /// 画布宽（索引像素）。
    pub width: u32,
    /// 画布高（索引像素）。
    pub height: u32,
    /// 调色板 hex；空表示默认十六色，所有帧共用。
    #[serde(default)]
    pub palette: Vec<String>,
    /// 是否循环播放；缺省为是。
    #[serde(default = "default_looping", rename = "loop")]
    pub looping: bool,
    /// 按播放顺序排列的帧。
    #[serde(default)]
    pub frames: Vec<AnimationFrame>,
}

impl PixelAnimation {
    /// 总时长（秒），即所有帧停留时长之和；空动画为零。
    #[must_use]
    pub fn duration(&self) -> f32 {
        self.frames.iter().map(|frame| frame.hold).sum()
    }

    /// 第 `index` 帧作为一份工程；越界是显式错误。
    ///
    /// # Errors
    /// 帧号越界是 `invalid_input`。
    pub fn project(&self, index: usize) -> Result<PixelProject, Error> {
        let frame = self.frames.get(index).ok_or_else(|| {
            Error::invalid_input(format!("animation frame {index} is out of the {} frame range", self.frames.len()))
        })?;
        Ok(self.project_of(frame))
    }

    /// `seconds` 时刻播到哪一帧：返回帧号与该帧对应的工程。
    ///
    /// 时间正好落在帧边界时属于后一帧；循环动画对总时长取模，不循环的动画
    /// 在总时长之后停在最后一帧。
    ///
    /// # Errors
    /// 时间非有限/为负、没有帧、帧数超预算、任一帧的停留时长或内容非法，
    /// 都是 `invalid_input`。
    pub fn frame_at(&self, seconds: f32) -> Result<(usize, PixelProject), Error> {
        if !seconds.is_finite() || seconds < 0.0 {
            return Err(Error::invalid_input(format!("animation time {seconds} must be finite and non-negative")));
        }
        if self.frames.is_empty() {
            return Err(Error::invalid_input("animation has no frames to play"));
        }
        if self.frames.len() > MAX_ANIMATION_FRAMES {
            return Err(Error::invalid_input(format!(
                "animation has {} frames, above the {MAX_ANIMATION_FRAMES} frame budget",
                self.frames.len()
            )));
        }
        self.validate()?;
        let duration = self.duration();
        let time = if self.looping { seconds % duration } else { seconds.min(duration) };
        let mut start = 0.0_f32;
        for (index, frame) in self.frames.iter().enumerate() {
            start += frame.hold;
            // 不循环且已经播完：停在最后一帧；边界归后一帧，所以用 > 比较。
            if time < start || index + 1 == self.frames.len() {
                return Ok((index, self.project_of(frame)));
            }
        }
        unreachable!("a non-empty animation always returns inside the loop")
    }

    /// `seconds` 时刻的画面，直接展开成 RGBA 位图。
    ///
    /// # Errors
    /// 与 [`PixelAnimation::frame_at`] 相同，另加导出倍率与面积预算的检查。
    pub fn bitmap_at(&self, seconds: f32, scale: u32) -> Result<Bitmap, Error> {
        let (_, project) = self.frame_at(seconds)?;
        project.to_bitmap(scale)
    }

    /// 动画 JSON。
    ///
    /// # Errors
    /// 序列化失败（只可能来自宿主注入的非法浮点）是 `invalid_input`。
    pub fn to_json(&self) -> Result<String, Error> {
        data_text_json::data::to_json_string(&self.to_data()).map_err(|error| Error::invalid_input(format!("animation json: {error}")))
    }

    /// 读回动画 JSON；读入即校验全部帧。
    ///
    /// # Errors
    /// 形状不符或任一帧不合法，都是 `invalid_input`。
    pub fn from_json(json: &str) -> Result<Self, Error> {
        let value = data_text_json::data::parse_data(json).map_err(|error| Error::invalid_input(format!("animation json: {error}")))?;
        let animation = Self::from_data(&value).map_err(|error| Error::invalid_input(format!("animation json: {error}")))?;
        animation.validate()?;
        Ok(animation)
    }

    fn project_of(&self, frame: &AnimationFrame) -> PixelProject {
        PixelProject { width: self.width, height: self.height, palette: self.palette.clone(), layers: frame.layers.clone() }
    }

    /// 整体校验：调色板、每帧停留时长与每层索引。
    fn validate(&self) -> Result<(), Error> {
        if !self.palette.is_empty() {
            Palette::from_hex(&self.palette)?;
        }
        let cells = (self.width.max(1) as usize) * (self.height.max(1) as usize);
        for (index, frame) in self.frames.iter().enumerate() {
            if !frame.hold.is_finite() || frame.hold <= 0.0 {
                return Err(Error::invalid_input(format!("animation frame {index} hold {} must be finite and positive", frame.hold)));
            }
            for (layer, spec) in frame.layers.iter().enumerate() {
                if !spec.opacity.is_finite() || !(0.0..=1.0).contains(&spec.opacity) {
                    return Err(Error::invalid_input(format!(
                        "animation frame {index} layer {layer} opacity {} must be within 0..=1",
                        spec.opacity
                    )));
                }
                let length = spec.indices.len();
                if length != cells * 2 {
                    return Err(Error::invalid_input(format!(
                        "animation frame {index} layer {layer} `{}` has {length} hex characters but the {}x{} canvas needs {}",
                        spec.name,
                        self.width.max(1),
                        self.height.max(1),
                        cells * 2
                    )));
                }
                if !spec.indices.chars().all(|digit| digit.is_ascii_hexdigit()) {
                    return Err(Error::invalid_input(format!(
                        "animation frame {index} layer {layer} `{}` indices are not all hex digits",
                        spec.name
                    )));
                }
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn layer(name: &str, indices: &str) -> PixelLayer {
        PixelLayer { name: name.to_string(), opacity: 1.0, visible: true, indices: indices.to_string() }
    }

    /// 两帧 2×1：第一帧红，第二帧蓝。
    fn animation() -> PixelAnimation {
        PixelAnimation {
            width: 2,
            height: 1,
            palette: vec!["#00000000".to_string(), "#ff0000".to_string(), "#0000ff".to_string()],
            looping: true,
            frames: vec![
                AnimationFrame { hold: 0.25, layers: vec![layer("red", "0101")] },
                AnimationFrame { hold: 0.5, layers: vec![layer("blue", "0202")] },
            ],
        }
    }

    fn pixel(bitmap: &Bitmap, x: u32) -> [u8; 4] {
        let offset = (x as usize) * 4;
        bitmap.rgba[offset..offset + 4].try_into().unwrap()
    }

    #[test]
    fn a_time_picks_the_frame_that_is_playing() {
        let animation = animation();
        assert_eq!(animation.duration(), 0.75);
        assert_eq!(animation.frame_at(0.0).unwrap().0, 0);
        assert_eq!(animation.frame_at(0.25).unwrap().0, 1, "边界归后一帧");
        assert_eq!(animation.frame_at(0.74).unwrap().0, 1);
        assert_eq!(pixel(&animation.bitmap_at(0.1, 1).unwrap(), 0), [255, 0, 0, 255]);
        assert_eq!(pixel(&animation.bitmap_at(0.3, 1).unwrap(), 0), [0, 0, 255, 255]);
    }

    #[test]
    fn looping_wraps_and_a_one_shot_holds_the_last_frame() {
        let mut looping = animation();
        assert_eq!(looping.frame_at(0.8).unwrap().0, 0, "循环回到第一帧");
        looping.looping = false;
        assert_eq!(looping.frame_at(0.8).unwrap().0, 1, "不循环停在最后一帧");
        assert_eq!(looping.frame_at(9.0).unwrap().0, 1);
    }

    #[test]
    fn the_same_time_repeats_byte_for_byte() {
        let animation = animation();
        let first = animation.bitmap_at(0.4, 3).unwrap();
        let second = animation.bitmap_at(0.4, 3).unwrap();
        assert_eq!((first.width, first.height), (6, 3));
        assert_eq!(first.rgba, second.rgba);
    }

    #[test]
    fn a_project_picks_one_frame_with_the_shared_palette() {
        let animation = animation();
        let project = animation.project(1).unwrap();
        assert_eq!(project.layers.len(), 1);
        assert_eq!(project.palette, animation.palette);
        assert!(animation.project(2).unwrap_err().message.contains("out of the 2 frame range"));
    }

    #[test]
    fn broken_animations_are_rejected_before_playback() {
        let mut zero = animation();
        zero.frames[0].hold = 0.0;
        assert!(zero.frame_at(0.0).unwrap_err().message.contains("hold"));
        let mut negative = animation();
        negative.frames[1].hold = -1.0;
        assert!(negative.frame_at(0.0).unwrap_err().message.contains("frame 1 hold"));
        let mut short = animation();
        short.frames[1].layers[0].indices = "02".to_string();
        assert!(short.frame_at(0.0).unwrap_err().message.contains("needs 4"));
        let mut hex = animation();
        hex.frames[0].layers[0].indices = "0z0z".to_string();
        assert!(hex.frame_at(0.0).unwrap_err().message.contains("hex digits"));
        let mut opacity = animation();
        opacity.frames[0].layers[0].opacity = 2.0;
        assert!(opacity.frame_at(0.0).unwrap_err().message.contains("opacity"));
        let mut palette = animation();
        palette.palette = vec!["#nope".to_string()];
        assert!(palette.frame_at(0.0).unwrap_err().message.contains("colour"));
        let empty = PixelAnimation { width: 1, height: 1, palette: Vec::new(), looping: true, frames: Vec::new() };
        assert!(empty.frame_at(0.0).unwrap_err().message.contains("no frames"));
        assert!(animation().frame_at(-0.1).unwrap_err().message.contains("non-negative"));
    }

    #[test]
    fn the_wire_round_trips_with_the_loop_flag() {
        let animation = animation();
        let json = animation.to_json().unwrap();
        assert!(json.contains("\"loop\":true"), "{json}");
        let parsed = PixelAnimation::from_json(&json).unwrap();
        assert_eq!(parsed, animation);
        assert_eq!(parsed.to_json().unwrap(), json);
        let defaults = PixelAnimation::from_json(r##"{"width":1,"height":1,"frames":[{"layers":[]}]}"##).unwrap();
        assert!(defaults.looping, "缺省循环");
        assert!((defaults.frames[0].hold - 0.1).abs() < 1e-6, "缺省停留 0.1 秒");
        assert!(PixelAnimation::from_json(r##"{"width":1,"height":1,"frames":[{"hold":0.0,"layers":[]}]}"##).is_err());
    }
}
