//! Keyframed property tracks.
//!
//! A track owns one property over time: its keys, the easing between them and
//! what happens outside the keyed range. Evaluation never mutates the track, so
//! seek, loop and offline sampling are all the same call.

use geometry::Quat;
use serde::{Deserialize, Serialize};

use crate::Ease;

/// A value that can be interpolated between two keys.
pub trait Lerp: Clone {
    /// Interpolates from `a` at `t = 0` to `b` at `t = 1`.
    fn lerp(a: &Self, b: &Self, t: f32) -> Self;
}

impl Lerp for f32 {
    fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        a + (b - a) * t
    }
}

impl Lerp for f64 {
    fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        a + (b - a) * f64::from(t)
    }
}

impl Lerp for [f32; 2] {
    fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        [f32::lerp(&a[0], &b[0], t), f32::lerp(&a[1], &b[1], t)]
    }
}

impl Lerp for [f32; 3] {
    fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        [f32::lerp(&a[0], &b[0], t), f32::lerp(&a[1], &b[1], t), f32::lerp(&a[2], &b[2], t)]
    }
}

impl Lerp for [f32; 4] {
    fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        [f32::lerp(&a[0], &b[0], t), f32::lerp(&a[1], &b[1], t), f32::lerp(&a[2], &b[2], t), f32::lerp(&a[3], &b[3], t)]
    }
}

impl Lerp for Quat {
    /// 旋转按最短弧线插值：半个进度就是半程的角度，结果仍是单位四元数。
    ///
    /// 四元数逐分量插值不是旋转：半途给不出单位数，靠近对跖点时还会先慢后快。
    /// 这里走球面插值，`q` 与 `-q` 表达同一个旋转这一点也由最短弧处理，所以
    /// 一条从 0° 到 90° 的轨道不会绕远路转 270°。
    fn lerp(a: &Self, b: &Self, t: f32) -> Self {
        Self::slerp(*a, *b, t)
    }
}

/// 一段可编辑的三次贝塞尔缓动。
///
/// 横轴是时间进度，纵轴是数值进度，与 CSS 的 `cubic-bezier(x1, y1, x2, y2)`
/// 同一套语义：两个控制点的 x 必须落在 0..=1，y 可以超出，于是曲线能表达
/// 预判、冲过头再回落这类速度变化。命名曲线覆盖不到的加速度都由这里给出。
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Copy, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Curve {
    pub x1: f32,
    pub y1: f32,
    pub x2: f32,
    pub y2: f32,
}

/// 三次贝塞尔在参数 `t` 上的一维取值。
fn bezier(t: f32, p1: f32, p2: f32) -> f32 {
    let u = 1.0 - t;
    3.0 * u * u * t * p1 + 3.0 * u * t * t * p2 + t * t * t
}

impl Curve {
    /// 控制点是否落在合同内：x 在 0..=1，四个分量都是有限数。
    #[must_use]
    pub fn is_valid(&self) -> bool {
        [self.x1, self.y1, self.x2, self.y2].iter().all(|value| value.is_finite())
            && (0.0..=1.0).contains(&self.x1)
            && (0.0..=1.0).contains(&self.x2)
    }

    /// 把时间进度 `0..=1` 映射成数值进度。
    ///
    /// 先解 `x(t) = progress` 再取 `y(t)`：x 控制点都在 0..=1 内，曲线在时间
    /// 轴单调，牛顿迭代失败时二分一定收敛。端点严格返回 0 与 1，动画不会
    /// 因为迭代精度停在中途。
    #[must_use]
    pub fn sample(&self, progress: f32) -> f32 {
        let progress = progress.clamp(0.0, 1.0);
        if progress <= 0.0 {
            return 0.0;
        }
        if progress >= 1.0 {
            return 1.0;
        }
        let mut t = progress;
        for _ in 0..8 {
            let x = bezier(t, self.x1, self.x2) - progress;
            if x.abs() < 1e-6 {
                return bezier(t, self.y1, self.y2);
            }
            let u = 1.0 - t;
            let slope = 3.0 * u * u * self.x1 + 6.0 * u * t * (self.x2 - self.x1) + 3.0 * t * t * (1.0 - self.x2);
            if slope.abs() < 1e-6 {
                break;
            }
            let next = t - x / slope;
            if !(0.0..=1.0).contains(&next) {
                break;
            }
            t = next;
        }
        let (mut low, mut high) = (0.0f32, 1.0f32);
        for _ in 0..24 {
            let mid = (low + high) / 2.0;
            if bezier(mid, self.x1, self.x2) < progress {
                low = mid;
            }
            else {
                high = mid;
            }
        }
        bezier((low + high) / 2.0, self.y1, self.y2)
    }
}

/// One key: a value at a local frame, with the curve that leads into it.
///
/// `at` is signed: a negative key is a position on the same clock, reached
/// before the node's own window opens. That is how a node enters the frame
/// already in motion — it is the same clock, not a second one.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct Key<T> {
    /// Local frame this key lands on; negative means before the window opens.
    pub at: i32,
    pub value: T,
    /// Curve used from the previous key to this one.
    #[serde(default)]
    pub ease: Ease,
    /// 覆盖 `ease` 的自定义贝塞尔曲线；缺省时用命名曲线。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub curve: Option<Curve>,
}

impl<T> Key<T> {
    /// Builds a key on the default (`linear`) curve.
    pub fn linear(at: i32, value: T) -> Self {
        Self { at, value, ease: Ease::Linear, curve: None }
    }

    /// Builds a key with an explicit curve.
    pub fn eased(at: i32, value: T, ease: Ease) -> Self {
        Self { at, value, ease, curve: None }
    }

    /// Builds a key on a custom bezier curve.
    pub fn on_curve(at: i32, value: T, curve: Curve) -> Self {
        Self { at, value, ease: Ease::Linear, curve: Some(curve) }
    }
}

/// One property over time.
///
/// Keys must be authored in ascending `at` order; [`Track::is_sorted`] reports
/// a violation so the IR layer can reject it instead of evaluating a track
/// whose meaning depends on read order.
#[derive(Serialize, Deserialize, data_model::ToData, data_model::FromData, Clone, Debug)]
pub struct Track<T> {
    pub keys: Vec<Key<T>>,
    /// Hold the first/last value outside the keyed range. `false` means "only
    /// exists between the first and last key".
    #[serde(default = "crate::track::default_clamp")]
    pub clamp: bool,
}

pub(crate) fn default_clamp() -> bool {
    true
}

impl<T> Track<T> {
    /// Builds a clamped track from keys.
    pub fn new(keys: Vec<Key<T>>) -> Self {
        Self { keys, clamp: true }
    }

    /// Whether the keys are strictly ascending.
    #[must_use]
    pub fn is_sorted(&self) -> bool {
        self.keys.windows(2).all(|pair| pair[0].at < pair[1].at)
    }
}

impl<T: Lerp> Track<T> {
    /// The value at local `frame` (fractional frames allowed for sub-frame
    /// sampling).
    ///
    /// Returns `None` for an empty track, or for a frame outside the keyed
    /// range when `clamp` is off.
    #[must_use]
    pub fn at(&self, frame: f32) -> Option<T> {
        let first = self.keys.first()?;
        let last = self.keys.last()?;
        if frame <= first.at as f32 {
            return self.clamp.then(|| first.value.clone());
        }
        if frame >= last.at as f32 {
            return self.clamp.then(|| last.value.clone());
        }
        let mut index = 0usize;
        while index + 1 < self.keys.len() && self.keys[index + 1].at as f32 <= frame {
            index += 1;
        }
        let left = &self.keys[index];
        let right = &self.keys[index + 1];
        let span = (right.at - left.at) as f32;
        if span <= 0.0 {
            return Some(right.value.clone());
        }
        let t = ((frame - left.at as f32) / span).clamp(0.0, 1.0);
        let progress = match right.curve {
            Some(curve) => curve.sample(t),
            None => geometry::apply(right.ease, t),
        };
        Some(T::lerp(&left.value, &right.value, progress))
    }

    /// Whether `frame` falls inside the keyed range.
    ///
    /// A clamped track exists everywhere; an unclamped one exists only between
    /// its first and last key, and a caller that treats "no value" as "no node"
    /// needs to ask this instead of guessing from a default.
    #[must_use]
    pub fn covers(&self, frame: f32) -> bool {
        if self.clamp {
            return !self.keys.is_empty();
        }
        match (self.keys.first(), self.keys.last()) {
            (Some(first), Some(last)) => frame >= first.at as f32 && frame <= last.at as f32,
            _ => false,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use geometry::Quat;

    fn turn(degrees: f32) -> Quat {
        Quat::from_axis_angle([0.0, 0.0, 1.0], degrees).expect("a turn about +Z")
    }

    /// The angle a unit quaternion turns through, in degrees, read back from `w`.
    fn angle_of(rotation: Quat) -> f32 {
        2.0 * rotation.w.abs().clamp(-1.0, 1.0).acos().to_degrees()
    }

    #[test]
    fn a_rotation_track_turns_through_the_angle_between_its_keys() {
        // 0° 到 90° 两个关键帧：半程是 45°，四分之一处是 22.5°。
        let track = Track::new(vec![Key::linear(0, turn(0.0)), Key::linear(10, turn(90.0))]);
        let half = track.at(5.0).expect("a clamped track");
        assert!((half.length() - 1.0).abs() < 1e-5, "插值结果仍是单位四元数：{half:?}");
        assert!((angle_of(half) - 45.0).abs() < 1e-3, "半程角度：{}", angle_of(half));
        let quarter = track.at(2.5).expect("a clamped track");
        assert!((angle_of(quarter) - 22.5).abs() < 1e-3, "四分之一程角度：{}", angle_of(quarter));
        // 端点精确落在关键帧上，进出关键帧不跳。
        assert_eq!(track.at(0.0), Some(turn(0.0)));
        assert_eq!(track.at(10.0), Some(turn(90.0)));
        // 半程的绕 Z 分量是 sin(22.5°)：逐分量插值在这里给的是 0.3536，不是旋转。
        assert!((half.z - 0.382_683_4).abs() < 1e-4, "半程是 sin(22.5°)：{}", half.z);
    }

    #[test]
    fn a_flipped_quaternion_takes_the_short_way_round() {
        // `-q` 与 `q` 是同一个旋转：一条 0°→90° 的轨道不能被写成转 270°。
        let target = turn(90.0);
        let flipped = Quat { w: -target.w, x: -target.x, y: -target.y, z: -target.z };
        let track = Track::new(vec![Key::linear(0, turn(0.0)), Key::linear(10, flipped)]);
        let half = track.at(5.0).expect("a clamped track");
        assert!((angle_of(half) - 45.0).abs() < 1e-3, "同一个旋转走短弧：{}", angle_of(half));
    }
}

