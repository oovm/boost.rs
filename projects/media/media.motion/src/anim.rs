//! The authoring shape for node motion and its evaluated result.

use serde::{Deserialize, Serialize};

use crate::track::Track;

/// A path a node travels along.
///
/// The travelled position comes from the node's independent `travel` track;
/// `progress` remains the item's own content-reveal clock.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Follow {
    /// Control points in normalized frame coordinates.
    pub points: Vec<[f32; 2]>,
    /// Treat the points as a smooth curve instead of a polyline.
    #[serde(default)]
    pub smooth: bool,
    /// Close the path before sampling.
    #[serde(default)]
    pub closed: bool,
}

/// Motion authored on one node.
///
/// Every property is optional: a node that declares nothing keeps the values its
/// item carries. Tracks are in the node's local frames, which is the same clock
/// as the item's `at`/`dur`.
///
/// The properties fall into three groups that must not be confused:
///
/// - **Object transform** — `x`, `y`, `scale`, `rotate`, `blur`, `opacity`: how
///   the node itself sits in the frame.
/// - **Content progress** — `progress`: how much of the item's own content has
///   been revealed. A line drawing itself is not the node moving.
/// - **Visible window** — `at`/`dur`/`fade` on the item, plus an unclamped
///   track: when the node exists at all.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
#[serde(deny_unknown_fields)]
pub struct Animated {
    /// Horizontal position, normalized frame coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub x: Option<Track<f32>>,
    /// Vertical position, normalized frame coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub y: Option<Track<f32>>,
    /// Opacity multiplier, 0..=1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub opacity: Option<Track<f32>>,
    /// Uniform scale around the node's anchor; 1.0 is the authored size.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scale: Option<Track<f32>>,
    /// Rotation around the node's anchor, in degrees.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub rotate: Option<Track<f32>>,
    /// Blur radius as a fraction of the frame's shorter side, 0..=1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub blur: Option<Track<f32>>,
    /// Left edge of a media source crop in normalized source coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_x: Option<Track<f32>>,
    /// Top edge of a media source crop in normalized source coordinates.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crop_y: Option<Track<f32>>,
    /// Item progress (a line drawing itself, a path being traced), 0..=1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub progress: Option<Track<f32>>,
    /// Distance travelled along `follow`, 0..=1, independent of content progress.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub travel: Option<Track<f32>>,
    /// Path used by the `travel` track.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub follow: Option<Follow>,
}

/// One node's motion at one local frame.
///
/// Plain values, no tracks: the renderer evaluates once per node and then paints
/// exactly as it would for a fully static item.
#[derive(Clone, Copy, Debug)]
pub struct Motion {
    pub x: Option<f32>,
    pub y: Option<f32>,
    pub opacity: f32,
    /// Uniform scale around the node's anchor; `None` is the authored size.
    pub scale: Option<f32>,
    /// Rotation around the node's anchor in degrees.
    pub rotate: Option<f32>,
    /// Blur radius as a fraction of the frame's shorter side.
    pub blur: Option<f32>,
    /// Animated source-crop origin for image/video reframing.
    pub crop_x: Option<f32>,
    pub crop_y: Option<f32>,
    pub progress: Option<f32>,
    /// Distance travelled along [`Follow`], independent of content progress.
    pub travel: Option<f32>,
    /// Position along [`Follow`], when the node follows one.
    pub follow: Option<[f32; 2]>,
    /// Whether the node exists at this frame.
    ///
    /// An unclamped track is the authored statement "this node is only here
    /// between these keys"; outside that range the node is absent, not frozen at
    /// an end value.
    pub present: bool,
}

impl Default for Motion {
    fn default() -> Self {
        Self {
            x: None,
            y: None,
            opacity: 1.0,
            scale: None,
            rotate: None,
            blur: None,
            crop_x: None,
            crop_y: None,
            progress: None,
            travel: None,
            follow: None,
            present: true,
        }
    }
}

impl Animated {
    /// Whether the node declares no motion at all.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.x.is_none()
            && self.y.is_none()
            && self.opacity.is_none()
            && self.scale.is_none()
            && self.rotate.is_none()
            && self.blur.is_none()
            && self.crop_x.is_none()
            && self.crop_y.is_none()
            && self.progress.is_none()
            && self.travel.is_none()
            && self.follow.is_none()
    }

    /// Whether the node declares an object transform beyond position.
    #[must_use]
    pub fn has_transform(&self) -> bool {
        self.scale.is_some() || self.rotate.is_some() || self.blur.is_some()
    }

    /// Evaluates every declared property at local `frame`.
    #[must_use]
    pub fn sample(&self, frame: f32) -> Motion {
        let opacity = self.opacity.as_ref().and_then(|track| track.at(frame)).unwrap_or(1.0).clamp(0.0, 1.0);
        let progress = self.progress.as_ref().and_then(|track| track.at(frame));
        let travel = self.travel.as_ref().and_then(|track| track.at(frame));
        let follow = match (&self.follow, travel) {
            (Some(follow), Some(travel)) => follow.point_at(travel),
            _ => None,
        };
        let present = [
            self.x.as_ref(),
            self.y.as_ref(),
            self.opacity.as_ref(),
            self.scale.as_ref(),
            self.rotate.as_ref(),
            self.blur.as_ref(),
            self.crop_x.as_ref(),
            self.crop_y.as_ref(),
            self.progress.as_ref(),
            self.travel.as_ref(),
        ]
        .into_iter()
        .flatten()
        .all(|track| track.covers(frame));
        Motion {
            x: self.x.as_ref().and_then(|track| track.at(frame)),
            y: self.y.as_ref().and_then(|track| track.at(frame)),
            opacity,
            scale: self.scale.as_ref().and_then(|track| track.at(frame)),
            rotate: self.rotate.as_ref().and_then(|track| track.at(frame)),
            blur: self.blur.as_ref().and_then(|track| track.at(frame)),
            crop_x: self.crop_x.as_ref().and_then(|track| track.at(frame)),
            crop_y: self.crop_y.as_ref().and_then(|track| track.at(frame)),
            progress,
            travel,
            follow,
            present,
        }
    }

    /// Reports motion that cannot be evaluated, with the node it belongs to.
    pub fn validate(&self, where_: &str, problems: &mut Vec<String>) {
        for (name, track) in [
            ("x", self.x.as_ref()),
            ("y", self.y.as_ref()),
            ("opacity", self.opacity.as_ref()),
            ("scale", self.scale.as_ref()),
            ("rotate", self.rotate.as_ref()),
            ("blur", self.blur.as_ref()),
            ("crop_x", self.crop_x.as_ref()),
            ("crop_y", self.crop_y.as_ref()),
            ("progress", self.progress.as_ref()),
            ("travel", self.travel.as_ref()),
        ] {
            if let Some(track) = track {
                if track.keys.is_empty() {
                    problems.push(format!("{where_}: `{name}` track has no keys"));
                }
                if !track.is_sorted() {
                    problems.push(format!("{where_}: `{name}` track keys must be in ascending order"));
                }
                for (index, key) in track.keys.iter().enumerate() {
                    if key.curve.is_some_and(|curve| !curve.is_valid()) {
                        problems.push(format!(
                            "{where_}: `{name}` key {index} curve needs finite parts and x control points within 0..=1"
                        ));
                    }
                }
            }
        }
        if let Some(follow) = &self.follow {
            if follow.points.len() < 2 {
                problems.push(format!("{where_}: a follow path needs at least two points"));
            }
            if self.travel.is_none() {
                problems.push(format!("{where_}: following a path needs a `travel` track to time it"));
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::{Key, Track};

    fn track(keys: &[(i32, f32)], clamp: bool) -> Track<f32> {
        Track { keys: keys.iter().map(|(at, value)| Key::linear(*at, *value)).collect(), clamp }
    }

    #[test]
    fn a_negative_key_places_a_node_already_in_motion() {
        // The track starts before the node's own window: at local frame 0 the
        // node is already partway along, with no second clock involved.
        let animated = Animated { x: Some(track(&[(-30, 0.0), (30, 1.0)], true)), ..Animated::default() };
        let motion = animated.sample(0.0);
        assert!(motion.present);
        assert!((motion.x.unwrap() - 0.5).abs() < 1e-6);
    }

    #[test]
    fn an_unclamped_track_makes_the_node_absent_outside_its_keys() {
        let animated = Animated { y: Some(track(&[(10, 0.2), (40, 0.8)], false)), ..Animated::default() };
        assert!(!animated.sample(5.0).present, "before the first key the node does not exist");
        assert!(animated.sample(20.0).present);
        assert!(!animated.sample(60.0).present, "after the last key the node does not exist");
        assert_eq!(animated.sample(5.0).y, None);
    }

    #[test]
    fn a_clamped_track_keeps_the_node_present_everywhere() {
        let animated = Animated { y: Some(track(&[(10, 0.2), (40, 0.8)], true)), ..Animated::default() };
        assert!(animated.sample(5.0).present);
        assert!(animated.sample(60.0).present);
        assert!((animated.sample(5.0).y.unwrap() - 0.2).abs() < 1e-6);
    }

    #[test]
    fn one_unclamped_track_removes_the_whole_node() {
        // Presence is a property of the node, not of one property: a node whose
        // blur track has ended is gone, not a node with a frozen blur.
        let animated =
            Animated { x: Some(track(&[(0, 0.5), (100, 0.5)], true)), blur: Some(track(&[(0, 0.0), (20, 0.4)], false)), ..Animated::default() };
        assert!(animated.sample(10.0).present);
        assert!(!animated.sample(30.0).present);
    }

    #[test]
    fn transform_tracks_are_evaluated_independently_of_progress() {
        let animated = Animated {
            scale: Some(track(&[(0, 0.25), (30, 1.0)], true)),
            rotate: Some(track(&[(0, -90.0), (30, 0.0)], true)),
            blur: Some(track(&[(0, 0.5), (30, 0.0)], true)),
            progress: Some(track(&[(0, 0.0), (60, 1.0)], true)),
            travel: Some(track(&[(0, 0.0), (60, 1.0)], true)),
            ..Animated::default()
        };
        let motion = animated.sample(15.0);
        assert!((motion.scale.unwrap() - 0.625).abs() < 1e-6);
        assert!((motion.rotate.unwrap() - -45.0).abs() < 1e-6);
        assert!((motion.blur.unwrap() - 0.25).abs() < 1e-6);
        // Content progress and path travel run on separate clocks.
        assert!((motion.progress.unwrap() - 0.25).abs() < 1e-6);
        assert!((motion.travel.unwrap() - 0.25).abs() < 1e-6);
        assert!(animated.has_transform());
    }

    #[test]
    fn a_rectangle_can_follow_without_content_progress() {
        let animated = Animated {
            travel: Some(track(&[(0, 0.0), (30, 1.0)], true)),
            follow: Some(Follow { points: vec![[0.1, 0.5], [0.9, 0.5]], smooth: false, closed: false }),
            ..Animated::default()
        };
        let start = animated.sample(0.0);
        let end = animated.sample(30.0);
        assert_eq!(start.progress, None);
        assert_eq!(start.follow, Some([0.1, 0.5]));
        assert_eq!(end.follow, Some([0.9, 0.5]));
    }

    #[test]
    fn validation_reports_an_unsorted_track() {
        let animated = Animated { x: Some(track(&[(30, 1.0), (0, 0.0)], true)), ..Animated::default() };
        let mut problems = Vec::new();
        animated.validate("node 1", &mut problems);
        assert_eq!(problems.len(), 1);
        assert!(problems[0].contains("ascending order"), "{}", problems[0]);
    }
}

impl Follow {
    /// The sampled polyline the path travels, smoothed or closed as authored.
    fn sampled(&self) -> Vec<[f32; 2]> {
        if self.smooth {
            geometry::smooth_polyline(&self.points, self.closed, 12)
        }
        else if self.closed && !self.points.is_empty() {
            let mut points = self.points.clone();
            points.push(self.points[0]);
            points
        }
        else {
            self.points.clone()
        }
    }

    /// The point at normalized `progress` along the path.
    #[must_use]
    pub fn point_at(&self, progress: f32) -> Option<[f32; 2]> {
        let points = self.sampled();
        if points.len() < 2 {
            return None;
        }
        // Walk by arc length so progress means distance travelled, not "index
        // into the point list": a path with uneven spacing must not race.
        let mut lengths = Vec::with_capacity(points.len() - 1);
        let mut total = 0.0f32;
        for pair in points.windows(2) {
            let dx = pair[1][0] - pair[0][0];
            let dy = pair[1][1] - pair[0][1];
            let length = (dx * dx + dy * dy).sqrt();
            lengths.push(length);
            total += length;
        }
        if total <= f32::EPSILON {
            return Some(points[0]);
        }
        let mut remaining = progress.clamp(0.0, 1.0) * total;
        for (index, length) in lengths.iter().enumerate() {
            if remaining <= *length {
                let t = if *length > 0.0 { remaining / length } else { 0.0 };
                let a = points[index];
                let b = points[index + 1];
                return Some([a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t]);
            }
            remaining -= length;
        }
        points.last().copied()
    }

    /// The normalized tangent at arc-length `progress` along the path.
    ///
    /// The tangent follows the same arc-length parametrization as [`Follow::point_at`],
    /// so it stays meaningful on unevenly spaced keys and across sampled segments.
    /// A zero-length path reports a default +X direction instead of a NaN.
    #[must_use]
    pub fn tangent_at(&self, progress: f32) -> Option<[f32; 2]> {
        let points = self.sampled();
        if points.len() < 2 {
            return None;
        }
        let mut lengths = Vec::with_capacity(points.len() - 1);
        let mut total = 0.0f32;
        for pair in points.windows(2) {
            let dx = pair[1][0] - pair[0][0];
            let dy = pair[1][1] - pair[0][1];
            let length = (dx * dx + dy * dy).sqrt();
            lengths.push(length);
            total += length;
        }
        if total <= f32::EPSILON {
            return Some([1.0, 0.0]);
        }
        let mut remaining = progress.clamp(0.0, 1.0) * total;
        let mut index = 0usize;
        while index + 1 < lengths.len() && remaining > lengths[index] {
            remaining -= lengths[index];
            index += 1;
        }
        let a = points[index];
        let b = points[index + 1];
        let dx = b[0] - a[0];
        let dy = b[1] - a[1];
        let norm = (dx * dx + dy * dy).sqrt();
        if norm <= f32::EPSILON {
            return Some([1.0, 0.0]);
        }
        Some([dx / norm, dy / norm])
    }
}

#[cfg(test)]
mod curve_tests {
    use super::*;
    use crate::track::{Curve, Key};
    use crate::Ease;

    fn eased_track(curve: Curve) -> Track<f32> {
        Track { keys: vec![Key::linear(0, 0.0), Key::on_curve(10, 1.0, curve)], clamp: true }
    }

    #[test]
    fn a_linear_curve_matches_the_linear_ease() {
        let track = eased_track(Curve { x1: 0.0, y1: 0.0, x2: 1.0, y2: 1.0 });
        for frame in [0.0f32, 2.5, 5.0, 7.5, 10.0] {
            let value = track.at(frame).expect("clamped track");
            assert!((value - frame / 10.0).abs() < 1e-3, "frame {frame}: {value}");
        }
    }

    #[test]
    fn a_custom_curve_changes_the_speed_but_not_the_endpoints() {
        // 先慢后快：中点明显低于线性。
        let track = eased_track(Curve { x1: 0.6, y1: 0.05, x2: 0.9, y2: 0.4 });
        assert_eq!(track.at(0.0), Some(0.0));
        assert_eq!(track.at(10.0), Some(1.0));
        let middle = track.at(5.0).expect("clamped track");
        assert!(middle < 0.4, "自定义曲线必须先慢后快，得到 {middle}");
        // 与命名曲线取值不同，说明曲线真的参与了求值而不是被忽略。
        let named = Track { keys: vec![Key::linear(0, 0.0), Key::eased(10, 1.0, Ease::Linear)], clamp: true };
        assert_ne!(Some(middle), named.at(5.0));
    }

    #[test]
    fn an_overshooting_curve_settles_back_on_the_target() {
        let track = eased_track(Curve { x1: 0.3, y1: 1.6, x2: 0.7, y2: 1.0 });
        let peak = (0..=10).map(|frame| track.at(frame as f32).unwrap_or_default()).fold(f32::MIN, f32::max);
        assert!(peak > 1.0, "预判曲线必须冲过目标，得到 {peak}");
        assert_eq!(track.at(10.0), Some(1.0), "终点仍然回到目标");
    }

    #[test]
    fn an_invalid_curve_is_reported_by_validation() {
        let mut animated = Animated { x: Some(eased_track(Curve { x1: 1.2, y1: 0.0, x2: 0.5, y2: 1.0 })), ..Animated::default() };
        let mut problems = Vec::new();
        animated.validate("node a", &mut problems);
        assert!(problems.iter().any(|problem| problem.contains("curve")), "{problems:?}");
        animated.x = Some(eased_track(Curve { x1: 0.2, y1: f32::NAN, x2: 0.5, y2: 1.0 }));
        let mut problems = Vec::new();
        animated.validate("node a", &mut problems);
        assert!(problems.iter().any(|problem| problem.contains("curve")), "{problems:?}");
    }
}
