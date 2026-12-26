//! 文档里的动作片段：按名字点关节、按定义与形态名点形态目标的打点数据。
//!
//! 片段是文档的一部分，所以它必须能在保存重开后原样回来：关节用名字而不是
//! 编号，形态用「定义 + 名字」，这样一个换了骨架编号的文档不会把轨道指到别的
//! 骨头上。时间窗（[`TimeWindow`]）说明片段占项目的哪一段帧；窗口长度与片段
//! 长度必须相等，两处只留一个真相。
//!
//! 这里只存数据与校验，不负责求值：采样要把名字换成编号，那是消费方拿着骨架
//! 做的事。

use geometry::Vec3;
use media_motion::TimeWindow;
use media_types::Error;
use media_skeletal_animation::{Curve, Ease, LoopMode};
use serde::{Deserialize, Serialize};

/// 一个关节的一次转身关键帧：绕自身静置空间的轴转多少度。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RotationKey {
    /// 关键帧落在片段的哪一帧。
    pub at: i32,
    /// 轴，在关节自己的静置空间里。
    pub axis: Vec3,
    /// 角度，单位度。
    pub degrees: f32,
    /// 从上一帧到这一帧的缓动；缺省是线性。
    #[serde(default)]
    pub ease: Ease,
    /// 覆盖 `ease` 的自定义贝塞尔曲线。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
}

/// 一个关节的转身轨道。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct RotationTrack {
    /// 关节名；骨架里的名字，不是编号。
    pub joint: String,
    pub keys: Vec<RotationKey>,
}

/// 一个关节的位移关键帧：相对静置局部位移的偏移量，单位毫米。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranslationKey {
    pub at: i32,
    pub offset: Vec3,
    #[serde(default)]
    pub ease: Ease,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
}

/// 一个关节的位移轨道。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TranslationTrack {
    pub joint: String,
    pub keys: Vec<TranslationKey>,
}

/// 一个形态权重的关键帧，权重在 `0..=1`。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct WeightKey {
    pub at: i32,
    pub weight: f32,
    #[serde(default)]
    pub ease: Ease,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
}

/// 一个形态目标的权重轨道。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MorphTrack {
    /// 形态所属定义。
    pub definition: u32,
    /// 形态名。
    pub morph: String,
    pub keys: Vec<WeightKey>,
}

/// 一个摆放的位移关键帧：相对静置局部位移的偏移量，单位毫米。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectKey {
    pub at: i32,
    pub offset: Vec3,
    #[serde(default)]
    pub ease: Ease,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
}

/// 一个摆放的位移轨道；摆放按名字点名。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ObjectTrack {
    pub object: String,
    pub keys: Vec<ObjectKey>,
}

/// 文档里的一个动作片段。
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct ClipRecord {
    /// Native FBX linear-skin motion, with its source clock and full affine bind correction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fbx_motion: Option<crate::FbxMotion>,
    /// VMD source-clock data, with independent translation curves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vmd_motion: Option<crate::VmdMotion>,
    /// Bound motion whose keys retain source seconds.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub timed_motion: Option<crate::TimedMotion>,
    /// VRM preset switches from zero to one at half weight when used in an action.
    #[serde(default, skip_serializing_if = "is_false")]
    pub binary_expression: bool,
    /// Source VRM override rules. Absent in older documents and ordinary clips.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub expression_overrides: Option<data_text_vrm::ExpressionOverrides>,
    /// Full-weight overrides selected with a single-frame clip.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub material_poses: Vec<MaterialPose>,
    /// 作者面名字，文档内唯一。
    pub name: String,
    /// 片段长度，单位帧。
    pub length: i32,
    /// 播放一遍之后怎么办；缺省是停住。
    #[serde(default)]
    pub loop_mode: LoopMode,
    /// 片段占项目帧的位置；缺省表示从第零帧起、按片段自己的长度播放。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window: Option<TimeWindow>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tracks: Vec<RotationTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub translations: Vec<TranslationTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub objects: Vec<ObjectTrack>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub morphs: Vec<MorphTrack>,
}

/// A full-weight pose on a material slot. Unspecified channels stay at rest.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct MaterialPose {
    pub slot: u16,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub base_color: Option<[f32; 4]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub emission_color: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub shade_color: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rim_color: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub matcap_color: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub outline_color: Option<[f32; 3]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub uv_transform: Option<crate::MaterialUvTransform>,
}

impl MaterialPose {
    pub(crate) fn has_mtoon_channels(self) -> bool {
        self.shade_color.is_some() || self.rim_color.is_some() || self.matcap_color.is_some() || self.outline_color.is_some()
    }

    pub(crate) fn validate(self) -> Result<(), Error> {
        if (self.base_color.is_none() && self.emission_color.is_none() && !self.has_mtoon_channels() && self.uv_transform.is_none())
            || self.base_color.into_iter().flatten()
                .chain(self.outline_color.into_iter().flatten())
                .chain(self.shade_color.into_iter().flatten())
                .chain(self.rim_color.into_iter().flatten())
                .chain(self.matcap_color.into_iter().flatten())
                .any(|value| !(0.0..=1.0).contains(&value))
            || self.emission_color.is_some_and(|rgb| rgb.into_iter().any(|v| !v.is_finite() || v < 0.0))
            || self.uv_transform.is_some_and(|value| !value.is_finite())
        {
            return Err(Error::invalid_input(format!("invalid material pose on slot {}", self.slot)));
        }
        Ok(())
    }
}

fn is_false(value: &bool) -> bool { !*value }

impl ClipRecord {
    /// Source clock for imported actions; ordinary author clips use the project clock.
    pub fn source_fps(&self) -> Option<f32> {
        self.fbx_motion.as_ref().map(|motion| motion.source_fps as f32)
            .or_else(|| self.vmd_motion.as_ref().map(|_| crate::VmdMotion::FPS))
            .or_else(|| self.timed_motion.as_ref().map(|_| crate::TimedMotion::FPS))
    }

    /// 名字、长度、关键帧顺序与时间窗的自洽检查。
    ///
    /// # Errors
    /// 名字为空、长度不是正数、关键帧越界或乱序、曲线不合格、时间窗长度与片段
    /// 长度不一致。
    pub fn validate(&self) -> Result<(), Error> {
        if self.name.trim().is_empty() {
            return Err(Error::invalid_input("clip: a name is required"));
        }
        if self.length <= 0 {
            return Err(Error::invalid_input(format!("clip `{}`: length {} must be positive", self.name, self.length)));
        }
        if let Some(window) = &self.window {
            if window.len == 0 {
                return Err(Error::invalid_input(format!("clip `{}`: time window length must be positive", self.name)));
            }
            if window.len as i32 != self.length {
                return Err(Error::invalid_input(format!(
                    "clip `{}`: time window is {} frames but the clip is {}",
                    self.name, window.len, self.length
                )));
            }
        }
        if let Some(motion) = &self.fbx_motion {
            if !(self.tracks.is_empty() && self.translations.is_empty()) || self.window.is_some() || self.loop_mode != LoopMode::Once {
                return Err(Error::invalid_input("FBX motion requires its source clock and exclusive joint channels"));
            }
            motion.validate(self.length)?;
        }
        if let Some(motion) = &self.vmd_motion {
            if self.fbx_motion.is_some() || !self.translations.is_empty() || self.window.is_some() || self.loop_mode != LoopMode::Once {
                return Err(Error::invalid_input("VMD motion requires its source clock and exclusive translation channels"));
            }
            motion.validate(self.length)?;
        }
        if let Some(motion) = &self.timed_motion {
            if self.fbx_motion.is_some() || self.vmd_motion.is_some() || self.window.is_some() || self.loop_mode != LoopMode::Once
                || !self.tracks.is_empty() || !self.translations.is_empty() || !self.morphs.is_empty() || !self.objects.is_empty()
                || !self.material_poses.is_empty() || self.binary_expression || self.expression_overrides.is_some()
            { return Err(Error::invalid_input("timed motion requires exclusive channels and the source clock")); }
            motion.validate(self.length)?;
        }
        if (self.binary_expression || self.expression_overrides.is_some()) && self.length != 1 {
            return Err(Error::invalid_input("an expression needs a single-frame preset"));
        }
        if !self.material_poses.is_empty() && (self.length != 1 || self.fbx_motion.is_some() || self.vmd_motion.is_some()) {
            return Err(Error::invalid_input("a material pose requires a one-frame clip with no external motion clock"));
        }
        let mut slots = std::collections::BTreeSet::new();
        for &pose in &self.material_poses {
            pose.validate()?;
            if !slots.insert(pose.slot) {
                return Err(Error::invalid_input(format!("clip {} repeats material slot {}", self.name, pose.slot)));
            }
        }
        if self.fbx_motion.is_none() && self.timed_motion.is_none() && self.tracks.is_empty() && self.translations.is_empty() && self.objects.is_empty()
            && self.morphs.is_empty() && self.material_poses.is_empty()
            && !self.expression_overrides.is_some_and(|rules| rules != Default::default()) {
            return Err(Error::invalid_input(format!("clip `{}` has no tracks", self.name)));
        }
        for track in &self.tracks {
            if track.joint.trim().is_empty() {
                return Err(Error::invalid_input(format!("clip `{}`: a rotation track needs a joint", self.name)));
            }
            check_keys(&self.name, &track.joint, &track.keys, self.length, |key| (key.at, key.ease, key.curve))?;
        }
        for track in &self.translations {
            if track.joint.trim().is_empty() {
                return Err(Error::invalid_input(format!("clip `{}`: a translation track needs a joint", self.name)));
            }
            check_keys(&self.name, &track.joint, &track.keys, self.length, |key| (key.at, key.ease, key.curve))?;
        }
        for track in &self.morphs {
            if track.morph.trim().is_empty() {
                return Err(Error::invalid_input(format!("clip `{}`: a morph track needs a morph name", self.name)));
            }
            check_keys(&self.name, &track.morph, &track.keys, self.length, |key| (key.at, key.ease, key.curve))?;
        }
        for track in &self.objects {
            if track.object.trim().is_empty() {
                return Err(Error::invalid_input(format!("clip `{}`: an object track needs a placement name", self.name)));
            }
            check_keys(&self.name, &track.object, &track.keys, self.length, |key| (key.at, key.ease, key.curve))?;
        }
        Ok(())
    }
}

/// 一条轨道的关键帧检查：落在片段内、严格升序、缓动曲线合格。
fn check_keys<T>(
    clip: &str,
    track: &str,
    keys: &[T],
    length: i32,
    read: impl Fn(&T) -> (i32, Ease, Option<Curve>),
) -> Result<(), Error> {
    if keys.is_empty() {
        return Err(Error::invalid_input(format!("clip `{clip}`: the track `{track}` has no keys")));
    }
    let mut previous: Option<i32> = None;
    for key in keys {
        let (at, _, curve) = read(key);
        if at < 0 || at > length {
            return Err(Error::invalid_input(format!("clip `{clip}`: the key at frame {at} of `{track}` is outside 0..={length}")));
        }
        if previous.is_some_and(|previous| previous >= at) {
            return Err(Error::invalid_input(format!("clip `{clip}`: the keys of `{track}` must ascend")));
        }
        if curve.is_some_and(|curve| !curve.is_valid()) {
            return Err(Error::invalid_input(format!(
                "clip `{clip}`: the curve at frame {at} of `{track}` needs finite parts and x control points within 0..=1"
            )));
        }
        previous = Some(at);
    }
    Ok(())
}
