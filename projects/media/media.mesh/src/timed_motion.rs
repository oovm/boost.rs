//! A bound motion on a seconds clock. Channels address the same author data as regular clips.
use std::collections::{BTreeMap, BTreeSet};

use data_text_vrm::{ExpressionOverride, ExpressionOverrides};
use geometry::{Quat, Vec3};
use media_skeletal_animation::{Pose, Skeleton};
use media_types::Error;
use serde::{Deserialize, Serialize};

use crate::{DefinitionId, EvaluatedState, MaterialPose, MaterialUvTransform, MeshDocument};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub enum TimedInterpolation {
    Linear,
    Step,
    CubicSpline,
}

/// Seconds and samples. Cubic samples store the incoming tangent, value and outgoing tangent.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimedTrack<T> {
    pub times: Vec<f32>,
    pub values: Vec<T>,
    pub interpolation: TimedInterpolation,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimedExpression {
    pub weight: TimedTrack<f32>,
    pub binary: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub overrides: Option<ExpressionOverrides>,
    pub morphs: Vec<(u32, String, f32)>,
    pub materials: Vec<MaterialPose>,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct TimedMotion {
    pub rotations: BTreeMap<String, TimedTrack<[f32; 4]>>,
    pub translations: BTreeMap<String, TimedTrack<Vec3>>,
    pub expressions: BTreeMap<String, TimedExpression>,
    /// Duration of the selected source take, including any reported skipped channels.
    pub duration: f32,
}

fn invalid(detail: impl std::fmt::Display) -> Error {
    Error::invalid_input(format!("timed motion: {detail}"))
}

fn quaternion([x, y, z, w]: [f32; 4]) -> Quat {
    Quat { w, x, y, z }
}

impl<T> TimedTrack<T> {
    pub(crate) fn validate(&self, duration: f32, mut finite: impl FnMut(&T) -> bool) -> Result<(), Error> {
        let stride = if self.interpolation == TimedInterpolation::CubicSpline { 3 } else { 1 };
        if self.times.is_empty()
            || self.times.len().checked_mul(stride) != Some(self.values.len())
            || self.times.iter().any(|t| !t.is_finite() || *t < 0.0 || *t > duration)
            || self.times.windows(2).any(|p| p[0] >= p[1])
            || self.values.iter().any(|v| !finite(v))
        {
            return Err(invalid("invalid sample count, values or timestamps"));
        }
        Ok(())
    }

    fn sample(&self, at: f32, linear: impl Fn(&T, &T, f32) -> T, cubic: impl Fn([&T; 4], [f32; 4]) -> T) -> T
    where
        T: Clone,
    {
        let next = self.times.partition_point(|t| *t <= at);
        let a = next.saturating_sub(1);
        let before = next == 0 || next == self.times.len() || self.interpolation == TimedInterpolation::Step;
        let triplets = self.interpolation == TimedInterpolation::CubicSpline;
        if before {
            return self.values[if triplets { 3 * a + 1 } else { a }].clone();
        }
        let dt = self.times[next] - self.times[a];
        let t = (at - self.times[a]) / dt;
        if !triplets {
            return linear(&self.values[a], &self.values[next], t);
        }
        let (t2, t3) = (t * t, t * t * t);
        cubic(
            [&self.values[3 * a + 1], &self.values[3 * a + 2], &self.values[3 * next + 1], &self.values[3 * next]],
            [2.0 * t3 - 3.0 * t2 + 1.0, (t3 - 2.0 * t2 + t) * dt, -2.0 * t3 + 3.0 * t2, (t3 - t2) * dt],
        )
    }
}

fn blend<const N: usize>(values: [&[f32; N]; 4], weights: [f32; 4]) -> [f32; N] {
    std::array::from_fn(|i| values.iter().zip(weights).map(|(v, w)| v[i] * w).sum())
}

impl TimedMotion {
    /// UI clock when a host has not supplied a project frame rate. Source data retain seconds.
    pub const FPS: f32 = 30.0;

    pub(crate) fn validate(&self, length: i32) -> Result<(), Error> {
        if !self.duration.is_finite()
            || !(0.0..=86_400.0).contains(&self.duration)
            || length != ((f64::from(self.duration) * f64::from(Self::FPS)).ceil() as i32).max(1)
            || self.rotations.is_empty() && self.translations.is_empty() && self.expressions.is_empty()
        {
            return Err(invalid("invalid duration or empty motion"));
        }
        for track in self.rotations.values() {
            track.validate(self.duration, |v| v.iter().all(|x| x.is_finite()))?;
            let (start, stride) = if track.interpolation == TimedInterpolation::CubicSpline { (1, 3) } else { (0, 1) };
            if track.values.iter().skip(start).step_by(stride).any(|q| quaternion(*q).normalize().is_none()) {
                return Err(invalid("rotation key has no direction"));
            }
        }
        for track in self.translations.values() {
            track.validate(self.duration, |v| v.iter().all(|x| x.is_finite()))?;
        }
        for expression in self.expressions.values() {
            let mut morph_slots = BTreeSet::new();
            let mut material_slots = BTreeSet::new();
            expression.weight.validate(self.duration, |v| v.is_finite())?;
            if expression.morphs.is_empty() && expression.materials.is_empty()
                && !expression.overrides.is_some_and(|rules| rules != Default::default()) {
                return Err(invalid("empty expression binding"));
            }
            for (definition, morph, weight) in &expression.morphs {
                if !(0.0..=1.0).contains(weight) || !morph_slots.insert((*definition, morph)) {
                    return Err(invalid("overlapping or invalid expression morph bindings"));
                }
            }
            for &pose in &expression.materials {
                pose.validate()?;
                if !material_slots.insert(pose.slot) {
                    return Err(invalid("repeated material slot in one expression"));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn check_skeleton(&self, skeleton: Option<&Skeleton>) -> Result<(), Error> {
        for joint in self.rotations.keys().chain(self.translations.keys()) {
            if skeleton.and_then(|s| s.joint_by_name(joint)).is_none() {
                return Err(invalid(format!("target joint {joint:?} is missing")));
            }
        }
        Ok(())
    }

    pub(crate) fn check_targets(&self, document: &MeshDocument) -> Result<(), Error> {
        self.check_skeleton(document.skeleton())?;
        for expression in self.expressions.values() {
            document.validate_material_pose_slots(&expression.materials)?;
            for (definition, morph, _) in &expression.morphs {
                if !document.definition(DefinitionId(*definition)).is_some_and(|d| d.morphs.iter().any(|m| &m.name == morph)) {
                    return Err(invalid(format!("definition {definition} is missing morph {morph:?}")));
                }
            }
        }
        Ok(())
    }

    pub(crate) fn sample_pose(&self, skeleton: &Skeleton, at: f32, pose: &mut Pose) -> Result<(), Error> {
        self.check_skeleton(Some(skeleton))?;
        for (name, track) in &self.rotations {
            let to_arr = |q: Quat| [q.x, q.y, q.z, q.w];
            let q = track.sample(
                at,
                |a, b, t| to_arr(Quat::slerp(quaternion(*a).normalize().unwrap(), quaternion(*b).normalize().unwrap(), t)),
                blend,
            );
            pose.rotate(skeleton.joint_by_name(name).unwrap(), quaternion(q))?;
        }
        for (name, track) in &self.translations {
            let offset = track.sample(at, |a, b, t| std::array::from_fn(|i| a[i] * (1.0 - t) + b[i] * t), blend);
            pose.translate(skeleton.joint_by_name(name).unwrap(), offset)?;
        }
        Ok(())
    }

    pub(crate) fn sample_expressions(&self, document: &MeshDocument, at: f32, state: &mut EvaluatedState) -> Result<(), Error> {
        let mut active = Vec::with_capacity(self.expressions.len());
        let mut attenuation: [f32; 3] = [0.0; 3];
        for (name, expression) in &self.expressions {
            let raw = expression.weight.sample(at, |a, b, t| a * (1.0 - t) + b * t, |v, w| v.into_iter().zip(w).map(|(x, w)| x * w).sum());
            if !raw.is_finite() { return Err(invalid("expression produced a non-finite value")); }
            let weight = if expression.binary { if raw > 0.5 { 1.0 } else { 0.0 } } else { raw.clamp(0.0, 1.0) };
            if weight == 0.0 { continue; }
            let group = procedural_group(name);
            let rules = expression.overrides.unwrap_or_default();
            // Source strengths are sampled before any group is attenuated.
            for (target, rule) in [rules.blink, rules.mouth, rules.look_at].into_iter().enumerate() {
                if group == Some(target) { continue; }
                attenuation[target] += match rule {
                    ExpressionOverride::None => 0.0,
                    ExpressionOverride::Block => 1.0,
                    ExpressionOverride::Blend => weight,
                };
            }
            active.push((expression, group, weight));
        }
        let mut accumulated = BTreeMap::<u16, MaterialDeltas>::new();
        for (expression, group, mut weight) in active {
            if let Some(amount) = group.map(|i| attenuation[i]) {
                if expression.binary && amount > 0.0 { continue; }
                weight *= 1.0 - amount.min(1.0);
            }
            if weight == 0.0 { continue; }
            for (definition, morph, value) in &expression.morphs {
                *state.morph_weights.entry((DefinitionId(*definition), morph.clone())).or_default() += weight * value;
            }
            for &target in &expression.materials {
                let rest = document.materials().get(usize::from(target.slot)).ok_or_else(|| invalid("expression material is missing"))?;
                accumulated.entry(target.slot).or_default().add(rest, target, weight);
            }
        }
        for (slot, delta) in accumulated {
            let pose = delta.finish(slot, &document.materials()[usize::from(slot)]);
            pose.validate()?;
            state.material_poses.push(pose);
        }
        Ok(())
    }
}

fn procedural_group(name: &str) -> Option<usize> {
    match name {
        "blink" | "blinkLeft" | "blinkRight" => Some(0),
        "aa" | "ih" | "ou" | "ee" | "oh" => Some(1),
        "lookLeft" | "lookRight" | "lookUp" | "lookDown" => Some(2),
        _ => None,
    }
}

type Delta<const N: usize> = Option<[f64; N]>;

#[derive(Default)]
struct MaterialDeltas {
    base: Delta<4>,
    emission: Delta<3>,
    shade: Delta<3>,
    rim: Delta<3>,
    matcap: Delta<3>,
    scale: Delta<2>,
    offset: Delta<2>,
}

impl MaterialDeltas {
    fn add(&mut self, rest: &crate::MaterialSlot, target: MaterialPose, weight: f32) {
        fn channel<const N: usize>(acc: &mut Delta<N>, rest: [f32; N], target: Option<[f32; N]>, weight: f32) {
            if let Some(target) = target {
                let delta = acc.get_or_insert([0.0; N]);
                for i in 0..N {
                    delta[i] += (f64::from(target[i]) - f64::from(rest[i])) * f64::from(weight);
                }
            }
        }
        let rim = rest.mtoon.and_then(|m| m.rim).unwrap_or_default();
        let uv = rest.uv_transform.unwrap_or(MaterialUvTransform::IDENTITY);
        channel(&mut self.base, rest.linear_base_color(), target.base_color, weight);
        channel(&mut self.emission, rest.emission.map_or([0.0; 3], |e| e.color), target.emission_color, weight);
        channel(&mut self.shade, rest.mtoon.map_or([0.0; 3], |m| m.shade_color), target.shade_color, weight);
        channel(&mut self.rim, rim.color, target.rim_color, weight);
        channel(&mut self.matcap, rim.matcap.map_or([1.0; 3], |map| map.factor), target.matcap_color, weight);
        channel(&mut self.scale, uv.scale, target.uv_transform.map(|v| v.scale), weight);
        channel(&mut self.offset, uv.offset, target.uv_transform.map(|v| v.offset), weight);
    }

    fn finish(self, slot: u16, rest: &crate::MaterialSlot) -> MaterialPose {
        fn color<const N: usize>(rest: [f32; N], delta: Delta<N>) -> Option<[f32; N]> {
            delta.map(|d| std::array::from_fn(|i| (f64::from(rest[i]) + d[i]).clamp(0.0, 1.0) as f32))
        }
        let rim = rest.mtoon.and_then(|m| m.rim).unwrap_or_default();
        let uv = rest.uv_transform.unwrap_or(MaterialUvTransform::IDENTITY);
        let uv_map = |base: [f32; 2], delta: [f64; 2]| std::array::from_fn(|i| (f64::from(base[i]) + delta[i]) as f32);
        MaterialPose {
            slot,
            base_color: color(rest.linear_base_color(), self.base),
            emission_color: color(rest.emission.map_or([0.0; 3], |e| e.color), self.emission),
            shade_color: color(rest.mtoon.map_or([0.0; 3], |m| m.shade_color), self.shade),
            rim_color: color(rim.color, self.rim),
            matcap_color: color(rim.matcap.map_or([1.0; 3], |map| map.factor), self.matcap),
            uv_transform: self.scale.zip(self.offset).map(|(scale, offset)| MaterialUvTransform {
                scale: uv_map(uv.scale, scale), offset: uv_map(uv.offset, offset),
            }),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vrm_overrides_use_source_weights_and_sum_shared_deltas_from_rest() {
        let mut doc = MeshDocument::new();
        doc.set_material_base_factor(0, Some([0.2, 0.2, 0.2, 1.0])).unwrap();
        let constant = |weight, binary, rules| TimedExpression {
            weight: TimedTrack { times: vec![0.0], values: vec![weight], interpolation: TimedInterpolation::Step },
            binary, overrides: Some(rules), morphs: Vec::new(), materials: Vec::new(),
        };
        let morph = |name: &str, value| (0, name.to_owned(), value);
        let target = |c| MaterialPose { slot: 0, base_color: Some(c), ..Default::default() };
        let mut happy = constant(0.25, false, ExpressionOverrides { blink: ExpressionOverride::Blend, mouth: ExpressionOverride::Block, ..Default::default() });
        happy.morphs.push(morph("shared", 0.8));
        happy.materials.push(target([1., 0.2, 0.2, 1.]));
        let sad = constant(0.6, false, ExpressionOverrides { blink: ExpressionOverride::Blend, ..Default::default() });
        let mut blink = constant(1.0, false, ExpressionOverrides { blink: ExpressionOverride::Block, ..Default::default() });
        blink.morphs.push(morph("shared", 0.4));
        blink.materials.push(target([0.2, 1., 0.2, 1.]));
        let mut blink_left = constant(0.9, true, Default::default());
        blink_left.morphs.push(morph("left", 1.));
        let mut aa = constant(1., false, Default::default());
        aa.morphs.push(morph("mouth", 1.));
        let mut motion = TimedMotion { expressions: BTreeMap::from([("aa".into(), aa), ("happy".into(), happy),
            ("sad".into(), sad), ("blink".into(), blink), ("blinkLeft".into(), blink_left)]), ..Default::default() };
        motion.validate(1).unwrap();
        let sample = |motion: &TimedMotion| {
            let mut state = EvaluatedState::new();
            motion.sample_expressions(&doc, 0., &mut state).unwrap();
            state
        };
        let close = |a: f32, b: f32| assert!((a-b).abs() < 1e-6, "{a} should be {b}");
        let state = sample(&motion);
        assert_eq!(state.morph_weights.len(), 1);
        close(state.morph_weights[&(DefinitionId(0), "shared".into())], 0.26);
        assert_eq!(state.material_poses.len(), 1);
        for (actual, expected) in state.material_poses[0].base_color.unwrap().into_iter().zip([0.4, 0.32, 0.2, 1.]) {
            close(actual, expected);
        }
        motion.expressions.remove("sad");
        let happy = motion.expressions.get_mut("happy").unwrap();
        happy.binary = true;
        happy.weight.values[0] = 0.5;
        let edge = sample(&motion);
        assert_eq!(edge.morph_weights.len(), 3);
        assert_eq!(edge.morph_weights[&(DefinitionId(0), "left".into())], 1.0);
        motion.expressions.get_mut("happy").unwrap().weight.values[0] = 0.51;
        let above = sample(&motion);
        assert_eq!(above.morph_weights.len(), 1);
        assert_eq!(above.morph_weights[&(DefinitionId(0), "shared".into())], 0.8);
    }
}
