//! 动作片段：给关节按帧打点，采样成一个姿势。
//!
//! 时间轴沿用 `media-motion` 的帧数，一条轨道就是 `Track<Quat>`，所以缓动、
//! 自定义曲线和范围外行为与其他属性轨道是同一套语义，旋转按最短弧线插值。
//! 每个关键帧可以自带命名缓动或自定义贝塞尔曲线，于是「抬得快一点」是数据，
//! 不是另一条求值路径。片段只读：采样既不改骨架也不改静置姿势，同一帧永远得到
//! 同一个姿势。
//!
//! 循环片段在末帧之后回到首帧：末关键帧到片段结尾之间按球面插值收回首关键帧，
//! 因此首帧与 `length` 帧是同一个姿势，循环接缝不会跳。

use geometry::Quat;
use media_motion::Track;
use media_types::Error;

use crate::{JointId, Pose};

/// 关键帧、缓动、自定义曲线与循环方式都由片段转出来：调用方只依赖
/// `media-skeletal-animation` 就能打点。
pub use media_motion::{Curve, Ease, Key, LoopMode};

/// 一条关节轨道：一个关节的旋转随帧变化。
#[derive(Clone, Debug)]
pub struct JointTrack {
    joint: JointId,
    track: Track<Quat>,
}

impl JointTrack {
    /// 一个关节的轨道；关键帧由调用方按升序给出。
    ///
    /// 关键帧顺序不在构造时检查，[`Clip::add_key`] 才负责保持升序。
    #[must_use]
    pub fn new(joint: JointId, keys: Vec<Key<Quat>>) -> Self {
        Self { joint, track: Track::new(keys) }
    }

    /// 这条轨道驱动的关节。
    #[must_use]
    pub fn joint(&self) -> JointId {
        self.joint
    }

    /// 轨道本身，缓动与曲线都按它的语义求值。
    #[must_use]
    pub fn track(&self) -> &Track<Quat> {
        &self.track
    }

    /// 关键帧，按帧升序。
    #[must_use]
    pub fn keys(&self) -> &[Key<Quat>] {
        &self.track.keys
    }

    /// 在一条轨道上放一帧；这一帧已经有键、或曲线不合格就拒绝。
    ///
    /// 缓动与自定义曲线跟着关键帧走：它们决定的是从前一帧到这一帧的进度，
    /// 所以「抬得快一点」是数据，不是换一条求值路径。
    fn insert(&mut self, key: Key<Quat>, length: i32) -> Result<(), Error> {
        let at = key.at;
        if at < 0 || at > length {
            return Err(Error::invalid_input(format!("clip: the key at frame {at} is outside 0..={length}")));
        }
        if key.curve.is_some_and(|curve| !curve.is_valid()) {
            return Err(Error::invalid_input(format!(
                "clip: the curve at frame {at} needs finite parts and x control points within 0..=1"
            )));
        }
        let index = self.track.keys.partition_point(|existing| existing.at < at);
        if self.track.keys.get(index).is_some_and(|existing| existing.at == at) {
            return Err(Error::invalid_input(format!(
                "clip: joint {} already has a key at frame {at}",
                self.joint.0
            )));
        }
        self.track.keys.insert(index, key);
        Ok(())
    }
}

/// 一个动作片段：若干关节轨道，按同一帧求值。
#[derive(Clone, Debug)]
pub struct Clip {
    name: String,
    /// 片段长度，单位帧。
    length: i32,
    /// 片段播放一遍之后怎么办：停住、重播还是原路退回。
    loop_mode: LoopMode,
    tracks: Vec<JointTrack>,
}

impl Clip {
    /// 一个新片段；长度为零的片段没有一帧可采，直接拒绝。
    ///
    /// # Errors
    /// 名字为空或长度不是正数。
    pub fn new(name: &str, length: i32) -> Result<Self, Error> {
        if name.trim().is_empty() {
            return Err(Error::invalid_input("clip: a name is required"));
        }
        if length <= 0 {
            return Err(Error::invalid_input(format!("clip: length {length} must be positive")));
        }
        Ok(Self { name: name.to_owned(), length, loop_mode: LoopMode::Once, tracks: Vec::new() })
    }

    /// 作者面名字。
    #[must_use]
    pub fn name(&self) -> &str {
        &self.name
    }

    /// 片段长度，单位帧。
    #[must_use]
    pub fn length(&self) -> i32 {
        self.length
    }

    /// 播放一遍之后的处理方式。
    #[must_use]
    pub fn loop_mode(&self) -> LoopMode {
        self.loop_mode
    }

    /// 设置播放方式；重播片段的首末姿势相同。
    pub fn set_loop_mode(&mut self, mode: LoopMode) {
        self.loop_mode = mode;
    }

    /// 片段里的轨道，按加入顺序。
    #[must_use]
    pub fn tracks(&self) -> &[JointTrack] {
        &self.tracks
    }

    /// 一条关节轨道。
    #[must_use]
    pub fn track(&self, joint: JointId) -> Option<&JointTrack> {
        self.tracks.iter().find(|track| track.joint == joint)
    }

    /// 在 `joint` 的 `at` 帧上放一个旋转，没有轨道就先建一条。
    ///
    /// # Errors
    /// 帧数落在 `0..=length` 之外，或这一帧已经有键。
    pub fn add_key(&mut self, joint: JointId, at: i32, rotation: Quat) -> Result<(), Error> {
        self.insert_key(joint, Key::linear(at, rotation))
    }

    /// 在 `joint` 上放一个带缓动或自定义曲线的关键帧。
    ///
    /// # Errors
    /// 帧数落在 `0..=length` 之外、这一帧已经有键，或曲线不合格。
    pub fn insert_key(&mut self, joint: JointId, key: Key<Quat>) -> Result<(), Error> {
        let index = self.tracks.iter().position(|track| track.joint == joint);
        match index {
            Some(index) => self.tracks[index].insert(key, self.length),
            None => {
                let mut track = JointTrack::new(joint, Vec::new());
                track.insert(key, self.length)?;
                self.tracks.push(track);
                Ok(())
            }
        }
    }

    /// 在 `frame` 处采样出一个姿势。
    ///
    /// # Errors
    /// 帧数不是有限数。
    pub fn sample(&self, frame: f32) -> Result<Pose, Error> {
        if !frame.is_finite() {
            return Err(Error::invalid_input("clip: the sample frame is not a number"));
        }
        let at = self.local_frame(frame);
        let joints = self.tracks.iter().map(|track| track.joint.0 as usize + 1).max().unwrap_or(0);
        let mut pose = Pose::empty(joints);
        for track in &self.tracks {
            if let Some(rotation) = self.evaluate(track, at) {
                pose.rotate(track.joint, rotation)?;
            }
        }
        Ok(pose)
    }

    /// 把调用方的帧映射到片段内。
    ///
    /// 停住是两端夹住，重播是折回片段内，往复是走到尽头再原路退回：三种都在
    /// 这里定，轨道本身只认识片段内的帧。导出器把同一时钟用在位移与形态权重
    /// 轨道上，所以三种播放方式对每条通道含义一致。
    #[must_use]
    pub fn local_frame(&self, frame: f32) -> f32 {
        let length = self.length as f32;
        match self.loop_mode {
            LoopMode::Once => frame.clamp(0.0, length),
            LoopMode::Repeat => frame.rem_euclid(length),
            LoopMode::PingPong => {
                let cycle = frame.rem_euclid(length * 2.0);
                if cycle <= length { cycle } else { length * 2.0 - cycle }
            }
        }
    }

    /// 一条轨道在片段内的帧上取值。
    fn evaluate(&self, track: &JointTrack, frame: f32) -> Option<Quat> {
        let first = track.track.keys.first()?;
        let last = track.track.keys.last()?;
        if self.loop_mode != LoopMode::Repeat {
            return track.track.at(frame);
        }
        if frame <= first.at as f32 {
            return Some(first.value);
        }
        if (last.at as f32) < frame {
            // 末键到片段结尾这一段收回首键，重播的接缝才不会跳。
            let span = (self.length - last.at) as f32;
            if span <= 0.0 {
                return Some(first.value);
            }
            return Some(Quat::slerp(last.value, first.value, (frame - last.at as f32) / span));
        }
        track.track.at(frame)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn turn(degrees: f32) -> Quat {
        Quat::from_axis_angle([0.0, 0.0, 1.0], degrees).expect("a turn about +Z")
    }

    /// The angle a unit quaternion turns through, in degrees, read back from `w`.
    fn angle_of(rotation: Quat) -> f32 {
        2.0 * rotation.w.abs().clamp(-1.0, 1.0).acos().to_degrees()
    }

    fn waving() -> (Clip, JointId) {
        // 十二帧的片段：手臂在第六帧抬到 90°，其余时间静止。
        let mut clip = Clip::new("wave", 12).expect("a clip");
        clip.add_key(JointId(0), 0, turn(0.0)).expect("a key");
        clip.add_key(JointId(0), 6, turn(90.0)).expect("a key");
        (clip, JointId(0))
    }

    #[test]
    fn a_clip_samples_the_angle_between_its_keys() {
        let (clip, arm) = waving();
        let pose = clip.sample(3.0).expect("a pose");
        assert!((angle_of(pose.rotation(arm)) - 45.0).abs() < 1e-3, "半程是四十五度：{}", angle_of(pose.rotation(arm)));
        assert!((angle_of(clip.sample(1.5).expect("a pose").rotation(arm)) - 22.5).abs() < 1e-3);
        // 姿势里存的是归一化过的四元数，端点按角度比较，不按浮点逐位比较。
        assert!(angle_of(clip.sample(0.0).expect("a pose").rotation(arm)).abs() < 1e-4);
        assert!((angle_of(clip.sample(6.0).expect("a pose").rotation(arm)) - 90.0).abs() < 1e-4);
        // 超出片段的一端保持末键，片段不会被拉长。
        assert!((angle_of(clip.sample(40.0).expect("a pose").rotation(arm)) - 90.0).abs() < 1e-3);
    }

    #[test]
    fn a_repeating_clip_returns_to_its_first_pose() {
        let (mut clip, arm) = waving();
        clip.set_loop_mode(LoopMode::Repeat);
        // 第九帧是末键到片段结尾的四分之三处，已经转回首键的一半。
        let closed = angle_of(clip.sample(9.0).expect("a pose").rotation(arm));
        assert!((closed - 45.0).abs() < 1e-3, "重播收回首姿势：{closed}");
        assert!((angle_of(clip.sample(12.0).expect("a pose").rotation(arm))).abs() < 1e-3, "末帧与首帧同姿势");
        assert!((angle_of(clip.sample(24.0).expect("a pose").rotation(arm))).abs() < 1e-3, "第二圈首帧也一样");
        // 负帧折回片段内，重播不会突然停在首键上。
        assert!((closed - angle_of(clip.sample(-3.0).expect("a pose").rotation(arm))).abs() < 1e-3);
    }

    #[test]
    fn a_ping_pong_clip_retraces_instead_of_jumping_back() {
        let (mut clip, arm) = waving();
        clip.set_loop_mode(LoopMode::PingPong);
        // 片段长十二帧，所以第 15、18、21 帧分别折回到第 9、6、3 帧：
        // 往复是原路退回，不是跳回首姿势。
        assert!((angle_of(clip.sample(15.0).expect("a pose").rotation(arm)) - 90.0).abs() < 1e-3);
        assert!((angle_of(clip.sample(18.0).expect("a pose").rotation(arm)) - 90.0).abs() < 1e-3);
        assert!((angle_of(clip.sample(21.0).expect("a pose").rotation(arm)) - 45.0).abs() < 1e-3);
        // 一整个来回之后回到起点。
        assert!(angle_of(clip.sample(24.0).expect("a pose").rotation(arm)).abs() < 1e-3);
        assert!(angle_of(clip.sample(48.0).expect("a pose").rotation(arm)).abs() < 1e-3);
    }

    #[test]
    fn a_clip_that_plays_once_holds_its_last_key() {
        let (clip, arm) = waving();
        assert_eq!(clip.loop_mode(), LoopMode::Once);
        assert!((angle_of(clip.sample(9.0).expect("a pose").rotation(arm)) - 90.0).abs() < 1e-3, "停住在末键上");
        assert!((angle_of(clip.sample(40.0).expect("a pose").rotation(arm)) - 90.0).abs() < 1e-3);
        assert!(angle_of(clip.sample(-5.0).expect("a pose").rotation(arm)).abs() < 1e-3, "片段之前是首键");
    }

    #[test]
    fn an_untouched_joint_stays_at_rest() {
        let (mut clip, _) = waving();
        clip.add_key(JointId(1), 0, turn(30.0)).expect("a key");
        let pose = clip.sample(3.0).expect("a pose");
        assert_eq!(pose.rotation(JointId(2)), Quat::IDENTITY, "第三条轨没有，关节就是恒等");
        assert!((angle_of(pose.rotation(JointId(1))) - 30.0).abs() < 1e-3, "另一条轨道的关节照常采样");
    }

    #[test]
    fn a_key_outside_the_clip_or_on_a_taken_frame_is_refused() {
        let mut clip = Clip::new("wave", 12).expect("a clip");
        clip.add_key(JointId(0), 0, turn(0.0)).expect("a key");
        let late = clip.add_key(JointId(0), 13, turn(90.0)).expect_err("frame 13 is past the end");
        assert!(late.message.contains("outside"), "{}", late.message);
        let behind = clip.add_key(JointId(0), -1, turn(90.0)).expect_err("frame -1 is before the start");
        assert!(behind.message.contains("outside"), "{}", behind.message);
        let twice = clip.add_key(JointId(0), 0, turn(90.0)).expect_err("frame 0 is taken");
        assert!(twice.message.contains("already has a key"), "{}", twice.message);
        let empty = Clip::new(" ", 12).expect_err("a name is required");
        assert!(empty.message.contains("name"), "{}", empty.message);
        let short = Clip::new("wave", 0).expect_err("a clip needs a length");
        assert!(short.message.contains("positive"), "{}", short.message);
    }

    #[test]
    fn a_key_can_carry_an_ease_and_a_curve() {
        // 同一段 0°→90°：out-cubic 在半帧已经走完 87.5%，线性只走一半。
        let mut eased = Clip::new("snap", 6).expect("a clip");
        eased.add_key(JointId(0), 0, turn(0.0)).expect("a key");
        eased.insert_key(JointId(0), Key::eased(6, turn(90.0), Ease::OutCubic)).expect("an eased key");
        let fast = angle_of(eased.sample(3.0).expect("a pose").rotation(JointId(0)));
        assert!((fast - 78.75).abs() < 1e-2, "半帧走完 87.5%：{fast}");
        let mut linear = Clip::new("snap", 6).expect("a clip");
        linear.add_key(JointId(0), 0, turn(0.0)).expect("a key");
        linear.add_key(JointId(0), 6, turn(90.0)).expect("a key");
        assert!((angle_of(linear.sample(3.0).expect("a pose").rotation(JointId(0))) - 45.0).abs() < 1e-3);
        // 自定义曲线：端点不变，快慢由控制点决定。
        let mut curved = Clip::new("snap", 6).expect("a clip");
        curved.add_key(JointId(0), 0, turn(0.0)).expect("a key");
        curved
            .insert_key(JointId(0), Key::on_curve(6, turn(90.0), Curve { x1: 0.6, y1: 0.05, x2: 0.9, y2: 0.4 }))
            .expect("a curved key");
        let slow = angle_of(curved.sample(3.0).expect("a pose").rotation(JointId(0)));
        assert!(slow < 40.0, "先慢后快的曲线在半帧落在后面：{slow}");
        // 不合格的曲线整键拒绝，而不是采到一半才出事。
        let mut broken = Clip::new("snap", 6).expect("a clip");
        broken.add_key(JointId(0), 0, turn(0.0)).expect("a key");
        let error = broken
            .insert_key(JointId(0), Key::on_curve(6, turn(90.0), Curve { x1: 1.2, y1: 0.0, x2: 0.5, y2: 1.0 }))
            .expect_err("x must stay within 0..=1");
        assert!(error.message.contains("curve"), "{}", error.message);
    }

    #[test]
    fn sampling_is_pure_and_a_bad_frame_is_refused() {
        let (clip, arm) = waving();
        let first = clip.sample(4.0).expect("a pose");
        let again = clip.sample(4.0).expect("the same pose");
        assert_eq!(first.rotation(arm), again.rotation(arm), "同一帧永远同一个姿势");
        let error = clip.sample(f32::NAN).expect_err("a frame is a number");
        assert!(error.message.contains("not a number"), "{}", error.message);
    }
}
