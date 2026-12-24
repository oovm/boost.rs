//! Parent-child motion relationships: a child bound to an addressable anchor on
//! a parent node, with a time lag, follow-curve tangent, contact relocation and a
//! carried local deformation factor.
//!
//! The evaluation is pure: one frame number plus the authored data determines
//! every result. A preview seeking to frame 137, an offline export rendering
//! frame 137 and a scrub-back review therefore reach the same `BoundMotion`
//! without a second code path or cached per-frame state.
//!
//! Layering:
//! - [`Anchor`] names a local slot on the parent and its offset from that slot.
//! - [`Binding`] says which parent, which anchor, how the child offset sits in
//!   the parent's local space, how many frames the child lags by, whether the
//!   parent path tangent is carried through, and the local deformation factor.
//! - [`Rig`] resolves every binding against the evaluated parent motions at the
//!   requested frame, applying any local override layer.

use serde::{Deserialize, Serialize};
use std::collections::BTreeMap;

use crate::id::NodeId;
use crate::Motion;

/// An addressable local slot on a parent node.
///
/// The slot name is authored on the parent (for example `"tail"`, `"bow"` or
/// `"contact"`) and referenced by the binding instead of by "the third node".
/// `offset` is the local offset from that slot in normalized frame units.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(deny_unknown_fields)]
pub struct Anchor {
    /// Slot name declared on the parent.
    pub slot: String,
    /// Local offset from the parent's slot, in normalized frame coordinates.
    #[serde(default)]
    pub offset: [f32; 2],
}

impl Anchor {
    /// Builds a slot with no local offset.
    pub fn new(slot: impl Into<String>) -> Self {
        Self { slot: slot.into(), offset: [0.0, 0.0] }
    }

    /// Adds a local offset in the parent's frame.
    pub fn at(mut self, offset: [f32; 2]) -> Self {
        self.offset = offset;
        self
    }
}

/// How a child follows its parent.
#[derive(Serialize, Deserialize, Clone, Debug)]
#[serde(deny_unknown_fields)]
pub struct Binding {
    /// Parent node this child follows.
    pub parent: NodeId,
    /// Addressable slot on the parent the child anchors to.
    pub anchor: Anchor,
    /// Child offset added in the parent's local space after the anchor resolves.
    #[serde(default)]
    pub offset: [f32; 2],
    /// Lag in frames: the child samples the parent's motion at `frame - lag`.
    ///
    /// Positive means the child trails the parent; negative means it leads;
    /// zero means synchronous. The lag crosses keyframes and the window start
    /// exactly like any other sample — no separate lead clock is involved.
    #[serde(default)]
    pub lag: f32,
    /// Whether the child carries the parent follow-curve tangent for orientation.
    #[serde(default)]
    pub tangent: bool,
    /// Local deformation factor carried through, `0..=1`.
    #[serde(default)]
    pub deform: f32,
}

impl Binding {
    /// Builds a binding to `parent`'s `anchor` slot, synchronous and without a
    /// carried tangent or deformation.
    pub fn new(parent: NodeId, anchor: Anchor) -> Self {
        Self { parent, anchor, offset: [0.0, 0.0], lag: 0.0, tangent: false, deform: 0.0 }
    }

    /// Adds a child offset in the parent's local space.
    pub fn offset(mut self, offset: [f32; 2]) -> Self {
        self.offset = offset;
        self
    }

    /// Sets the parent lag in frames.
    pub fn lag(mut self, lag: f32) -> Self {
        self.lag = lag;
        self
    }

    /// Enables carrying the parent follow-curve tangent.
    pub fn with_tangent(mut self) -> Self {
        self.tangent = true;
        self
    }

    /// Sets the carried local deformation factor.
    pub fn deform(mut self, deform: f32) -> Self {
        self.deform = deform.clamp(0.0, 1.0);
        self
    }
}

/// One child's resolved motion at one frame.
///
/// Plain values, no tracks: the caller paints exactly as it would for a fully
/// static item after the anchor chain has been composed once.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoundMotion {
    /// World-space anchor point the child sits on.
    pub point: [f32; 2],
    /// Parent follow-curve tangent at the resolved anchor, when the binding
    /// requests one and the parent travels a path.
    pub tangent: Option<[f32; 2]>,
    /// Carried local deformation factor, `0..=1`.
    pub deform: f32,
    /// Whether the parent exists at the sampled (lag-shifted) frame.
    pub present: bool,
}

/// A local override of one child's resolved point.
///
/// An override is a per-child editorial value layered on top of the authored
/// base evaluation. It can be switched off without dropping the recorded values,
/// and the recorded values can be cleared to restore the latest authored base.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct OverrideLayer {
    /// Whether the override values are applied. When `false` the base
    /// evaluation is used even though values are still recorded.
    pub enabled: bool,
    /// Override point per child node, in normalized frame coordinates.
    #[serde(default)]
    pub values: BTreeMap<NodeId, [f32; 2]>,
}

/// The parent-child bindings of one scene, plus an optional local override layer.
///
/// Bindings are keyed by the child node id. The registry does not evaluate the
/// parent's own tracks; the caller supplies the already evaluated parent
/// [`Motion`] so the rig stays independent of how the authoring layer clocks a
/// node.
#[derive(Serialize, Deserialize, Clone, Debug, Default)]
pub struct Rig {
    #[serde(default)]
    bindings: BTreeMap<NodeId, Binding>,
    #[serde(default)]
    overrides: Option<OverrideLayer>,
}

impl Rig {
    /// Registers a child binding. Re-registering the same child replaces the
    /// previous binding; a child binds to exactly one parent.
    pub fn bind(&mut self, child: NodeId, binding: Binding) {
        self.bindings.insert(child, binding);
    }

    /// Registers a local override point for a child and enables the layer.
    pub fn set_override(&mut self, child: NodeId, point: [f32; 2]) {
        let layer = self.overrides.get_or_insert_with(OverrideLayer::default);
        layer.enabled = true;
        layer.values.insert(child, point);
    }

    /// Switches the override layer off without clearing recorded values.
    ///
    /// The next [`Rig::resolve`] returns the authored base evaluation for every
    /// child; the recorded values stay in place until [`Rig::restore_base`].
    pub fn disable_override(&mut self) {
        if let Some(layer) = self.overrides.as_mut() {
            layer.enabled = false;
        }
    }

    /// Clears all recorded override points and switches the layer off.
    ///
    /// After this the rig reports the latest authored base for every child.
    pub fn restore_base(&mut self) {
        self.overrides = None;
    }

    /// Whether an override is currently applied to `child`.
    #[must_use]
    pub fn overrides(&self, child: &NodeId) -> bool {
        match &self.overrides {
            Some(layer) => layer.enabled && layer.values.contains_key(child),
            None => false,
        }
    }

    /// Resolves every binding at `frame` through a parent provider.
    ///
    /// `parent_of(id, sampled_frame)` returns the parent's evaluated [`Motion`]
    /// at the lag-shifted frame, or `None` when the parent is absent there. The
    /// rig applies [`Binding::lag`] itself, so the provider does not re-clock a
    /// node per binding. A parent missing or absent at the sampled frame makes
    /// the child absent too rather than freezing it at the last known anchor.
    pub fn resolve<F>(
        &self,
        frame: f32,
        parent_of: &F,
        follows: &BTreeMap<NodeId, &crate::Follow>,
    ) -> BTreeMap<NodeId, BoundMotion>
    where
        F: Fn(&NodeId, f32) -> Option<Motion>,
    {
        let mut out = BTreeMap::new();
        let layer_active = self.overrides.as_ref().is_some_and(|layer| layer.enabled);
        for (child, binding) in &self.bindings {
            let sampled = frame - binding.lag;
            let Some(parent) = parent_of(&binding.parent, sampled) else {
                continue;
            };
            if !parent.present {
                continue;
            }
            let Some(parent_point) = parent.anchor_point() else {
                continue;
            };
            let anchor = [
                parent_point[0] + binding.anchor.offset[0] + binding.offset[0],
                parent_point[1] + binding.anchor.offset[1] + binding.offset[1],
            ];
            let tangent = match (binding.tangent, follows.get(&binding.parent)) {
                (true, Some(follow)) => follow.tangent_at(travel_progress(&parent)),
                _ => None,
            };
            let point = match layer_active.then(|| self.overrides.as_ref()?.values.get(child)).flatten() {
                Some(override_point) => *override_point,
                None => anchor,
            };
            out.insert(
                child.clone(),
                BoundMotion { point, tangent, deform: binding.deform.clamp(0.0, 1.0), present: true },
            );
        }
        out
    }
}

/// Travel progress carried on a parent motion, defaulting to the path midpoint
/// when the parent has no track.
fn travel_progress(parent: &Motion) -> f32 {
    parent.travel.unwrap_or(0.5).clamp(0.0, 1.0)
}

impl Motion {
    /// The node's own anchor point in normalized frame coordinates.
    ///
    /// A follow path owns the position; an explicit `x`/`y` track is the
    /// fallback, matching the renderer's composition order.
    #[must_use]
    pub fn anchor_point(&self) -> Option<[f32; 2]> {
        self.follow.or(match (self.x, self.y) {
            (Some(x), Some(y)) => Some([x, y]),
            _ => None,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::track::{Key, Track};

    fn linear_track(from: i32, from_value: f32, to: i32, to_value: f32) -> Track<f32> {
        Track { keys: vec![Key::linear(from, from_value), Key::linear(to, to_value)], clamp: true }
    }

    fn static_motion(x: f32, y: f32) -> Motion {
        Motion { x: Some(x), y: Some(y), follow: None, travel: None, present: true, ..Motion::default() }
    }

    /// Provider that evaluates one x track and one y track per node at the
    /// sampled frame, so the rig's own lag clocks the parent.
    struct TrackedParents {
        x: BTreeMap<NodeId, Track<f32>>,
        y: BTreeMap<NodeId, Track<f32>>,
    }

    impl TrackedParents {
        fn motion(&self, id: &NodeId, frame: f32) -> Option<Motion> {
            let x = self.x.get(id)?.at(frame);
            let y = self.y.get(id)?.at(frame);
            Some(Motion { x, y, present: true, ..Motion::default() })
        }
    }

    #[test]
    fn tail_lags_behind_the_parent_by_the_declared_frames() {
        // Parent travels 0 -> 1 over frames 0..=10. The tail trails by 2 frames,
        // so at frame 6 it sits on the parent's frame-4 position, not frame 6.
        let parents = TrackedParents {
            x: BTreeMap::from([(NodeId::new("whale").unwrap(), linear_track(0, 0.0, 10, 1.0))]),
            y: BTreeMap::from([(NodeId::new("whale").unwrap(), linear_track(0, 0.5, 10, 0.5))]),
        };
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("tail").unwrap(),
            Binding::new(NodeId::new("whale").unwrap(), Anchor::new("tail")).lag(2.0),
        );

        let resolved = rig.resolve(6.0, &|id, frame| parents.motion(id, frame), &BTreeMap::new());
        let tail = resolved.get(&NodeId::new("tail").unwrap()).expect("tail bound");
        // Hand-computed truth: parent x at frame 4 = 4/10 = 0.4.
        assert!((tail.point[0] - 0.4).abs() < 1e-6, "tail x = {}", tail.point[0]);
        assert!(tail.present);
    }

    #[test]
    fn boat_bobs_with_the_wave_at_the_same_clock() {
        // Wave y rises 0 -> 0.2 over frames 0..=10; the boat rides the wave
        // with zero lag and a small offset, so its y follows the wave surface.
        let parents = TrackedParents {
            x: BTreeMap::from([(NodeId::new("wave").unwrap(), linear_track(0, 0.5, 10, 0.5))]),
            y: BTreeMap::from([(NodeId::new("wave").unwrap(), linear_track(0, 0.0, 10, 0.2))]),
        };
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("boat").unwrap(),
            Binding::new(NodeId::new("wave").unwrap(), Anchor::new("surface")).offset([0.0, 0.02]),
        );

        let resolved = rig.resolve(7.0, &|id, frame| parents.motion(id, frame), &BTreeMap::new());
        let boat = resolved.get(&NodeId::new("boat").unwrap()).expect("boat bound");
        // Hand-computed: wave y = 7/10 * 0.2 = 0.14, boat offset +0.02 = 0.16.
        assert!((boat.point[1] - 0.16).abs() < 1e-6, "boat y = {}", boat.point[1]);
    }

    #[test]
    fn spray_relocates_to_the_contact_anchor_on_the_water() {
        // The water surface carries the contact x; the spray child is bound to
        // the "contact" slot so its point follows the relocated contact instead
        // of keeping an authored static position.
        let water = static_motion(0.63, 0.8);
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("spray").unwrap(),
            Binding::new(NodeId::new("water").unwrap(), Anchor::new("contact").at([0.0, -0.03])),
        );

        let resolved = rig.resolve(4.0, &|_, _| Some(water), &BTreeMap::new());
        let spray = resolved.get(&NodeId::new("spray").unwrap()).expect("spray bound");
        assert!((spray.point[0] - 0.63).abs() < 1e-6, "spray x = {}", spray.point[0]);
        assert!((spray.point[1] - 0.77).abs() < 1e-6, "spray y = {}", spray.point[1]);
    }

    #[test]
    fn seek_order_does_not_change_the_resolved_anchor() {
        let parents = TrackedParents {
            x: BTreeMap::from([(NodeId::new("wave").unwrap(), linear_track(0, 0.5, 10, 0.5))]),
            y: BTreeMap::from([(NodeId::new("wave").unwrap(), linear_track(0, 0.1, 10, 0.3))]),
        };
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("boat").unwrap(),
            Binding::new(NodeId::new("wave").unwrap(), Anchor::new("surface")),
        );
        let frames = [0i32, 3, 7, 2, 9, 5, 10];
        let mut by_seek = BTreeMap::new();
        for &frame in &frames {
            by_seek.insert(frame, rig.resolve(frame as f32, &|id, f| parents.motion(id, f), &BTreeMap::new()));
        }
        // Replay the same frames in reversed order; the resolved anchor per
        // frame must be identical regardless of seek order.
        for &frame in frames.iter().rev() {
            let replay = rig.resolve(frame as f32, &|id, f| parents.motion(id, f), &BTreeMap::new());
            assert_eq!(replay, by_seek[&frame], "frame {frame} differs by seek order");
        }
    }

    #[test]
    fn override_can_be_switched_off_and_the_base_restored() {
        let wave = static_motion(0.5, 0.14);
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("boat").unwrap(),
            Binding::new(NodeId::new("wave").unwrap(), Anchor::new("surface")),
        );

        rig.set_override(NodeId::new("boat").unwrap(), [0.8, 0.9]);
        let applied = rig.resolve(5.0, &|_, _| Some(wave), &BTreeMap::new());
        assert_eq!(applied[&NodeId::new("boat").unwrap()].point, [0.8, 0.9]);

        // Switch the layer off: base evaluation returns without clearing values.
        rig.disable_override();
        let base = rig.resolve(5.0, &|_, _| Some(wave), &BTreeMap::new());
        assert_eq!(base[&NodeId::new("boat").unwrap()].point, [0.5, 0.14]);
        assert!(!rig.overrides(&NodeId::new("boat").unwrap()));

        // Restoring the base drops the recorded override entirely.
        rig.restore_base();
        let restored = rig.resolve(5.0, &|_, _| Some(wave), &BTreeMap::new());
        assert_eq!(restored[&NodeId::new("boat").unwrap()].point, [0.5, 0.14]);
    }

    #[test]
    fn lag_crossing_the_window_start_uses_the_clamped_parent_value() {
        // Parent clamped track starts at frame 0; a 3-frame lag at frame 1
        // samples the parent at -2, which clamps to the first key value.
        let parents = TrackedParents {
            x: BTreeMap::from([(NodeId::new("whale").unwrap(), linear_track(0, 0.4, 10, 0.9))]),
            y: BTreeMap::from([(NodeId::new("whale").unwrap(), linear_track(0, 0.5, 10, 0.5))]),
        };
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("tail").unwrap(),
            Binding::new(NodeId::new("whale").unwrap(), Anchor::new("tail")).lag(3.0),
        );
        let resolved = rig.resolve(1.0, &|id, f| parents.motion(id, f), &BTreeMap::new());
        let tail = &resolved[&NodeId::new("tail").unwrap()];
        assert!((tail.point[0] - 0.4).abs() < 1e-6, "tail x = {}", tail.point[0]);
    }

    #[test]
    fn missing_parent_leaves_the_child_absent() {
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("spray").unwrap(),
            Binding::new(NodeId::new("water").unwrap(), Anchor::new("contact")),
        );
        let resolved = rig.resolve(3.0, &|_, _| None, &BTreeMap::new());
        assert!(resolved.is_empty(), "no parent means no child anchor");
    }

    #[test]
    fn tangent_follows_the_path_segment_on_uneven_spacing() {
        // Unevenly spaced points: a long rising first segment and a short flat
        // second segment. Arc-length progress must pick the right segment.
        let follow = crate::Follow {
            points: vec![[0.0, 0.0], [0.2, 1.0], [1.0, 1.0]],
            smooth: false,
            closed: false,
        };
        let early = follow.tangent_at(0.1).expect("tangent");
        let norm = 0.2_f32.hypot(1.0);
        assert!((early[0] - 0.2 / norm).abs() < 1e-5, "early tangent x = {}", early[0]);
        assert!((early[1] - 1.0 / norm).abs() < 1e-5, "early tangent y = {}", early[1]);
        let late = follow.tangent_at(0.9).expect("tangent");
        assert!((late[0] - 1.0).abs() < 1e-5, "late tangent x = {}", late[0]);
        assert!(late[1].abs() < 1e-5, "late tangent y = {}", late[1]);
    }

    #[test]
    fn binding_carries_the_parent_path_tangent() {
        let follow = crate::Follow { points: vec![[0.0, 0.0], [1.0, 0.0]], smooth: false, closed: false };
        let parent = Motion {
            x: Some(0.3),
            y: Some(0.5),
            follow: Some([0.3, 0.5]),
            travel: Some(0.5),
            present: true,
            ..Motion::default()
        };
        let mut follows = BTreeMap::new();
        follows.insert(NodeId::new("whale").unwrap(), &follow);
        let mut rig = Rig::default();
        rig.bind(
            NodeId::new("tail").unwrap(),
            Binding::new(NodeId::new("whale").unwrap(), Anchor::new("tail")).with_tangent(),
        );
        let resolved = rig.resolve(5.0, &|_, _| Some(parent), &follows);
        let tail = &resolved[&NodeId::new("tail").unwrap()];
        assert_eq!(tail.tangent, Some([1.0, 0.0]));
    }
}