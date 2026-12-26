//! A bound motion on a seconds clock. Channels address the same author data as regular clips.
use std::collections::{BTreeMap, BTreeSet};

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
        let mut morph_slots = BTreeSet::new();
        let mut material_slots = BTreeSet::new();
        for expression in self.expressions.values() {
            expression.weight.validate(self.duration, |v| v.is_finite())?;
            if expression.morphs.is_empty() && expression.materials.is_empty() {
                return Err(invalid("empty expression binding"));
            }
            for (definition, morph, weight) in &expression.morphs {
                if !(0.0..=1.0).contains(weight) || !morph_slots.insert((*definition, morph)) {
                    return Err(invalid("overlapping or invalid expression morph bindings"));
                }
            }
            for &pose in &expression.materials {
                pose.validate()?;
                for (channel, bound) in
                    [pose.base_color.is_some(), pose.emission_color.is_some(), pose.shade_color.is_some(),
                     pose.rim_color.is_some(), pose.matcap_color.is_some(), pose.uv_transform.is_some()]
                        .into_iter()
                        .enumerate()
                {
                    if bound && !material_slots.insert((pose.slot, channel)) {
                        return Err(invalid("overlapping expression material bindings"));
                    }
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
        for expression in self.expressions.values() {
            let raw = expression.weight.sample(at, |a, b, t| a * (1.0 - t) + b * t, |v, w| v.into_iter().zip(w).map(|(x, w)| x * w).sum());
            if !raw.is_finite() {
                return Err(invalid("expression produced a non-finite value"));
            }
            let weight = if expression.binary { if raw > 0.5 { 1.0 } else { 0.0 } } else { raw.clamp(0.0, 1.0) };
            if weight == 0.0 {
                continue;
            }
            for (definition, morph, value) in &expression.morphs {
                state.morph_weights.insert((DefinitionId(*definition), morph.clone()), weight * value);
            }
            for &target in &expression.materials {
                let rest = document.materials().get(usize::from(target.slot)).ok_or_else(|| invalid("expression material is missing"))?;
                let base = rest.linear_base_color();
                let emission = rest.emission.map_or([0.0; 3], |e| e.color);
                let shade = rest.mtoon.map_or([0.0; 3], |m| m.shade_color);
                let rim = rest.mtoon.and_then(|m| m.rim).unwrap_or_default();
                let uv = rest.uv_transform.unwrap_or(MaterialUvTransform::IDENTITY);
                let lerp = |a, b| a * (1.0 - weight) + b * weight;
                state.material_poses.push(MaterialPose {
                    slot: target.slot,
                    base_color: target.base_color.map(|v| std::array::from_fn(|i| lerp(base[i], v[i]))),
                    emission_color: target.emission_color.map(|v| std::array::from_fn(|i| lerp(emission[i], v[i]))),
                    shade_color: target.shade_color.map(|v| std::array::from_fn(|i| lerp(shade[i], v[i]))),
                    rim_color: target.rim_color.map(|v| std::array::from_fn(|i| lerp(rim.color[i], v[i]))),
                    matcap_color: target.matcap_color.map(|v| {
                        let rest = rim.matcap.map_or([1.0; 3], |map| map.factor);
                        std::array::from_fn(|i| lerp(rest[i], v[i]))
                    }),
                    uv_transform: target.uv_transform.map(|v| MaterialUvTransform {
                        scale: std::array::from_fn(|i| lerp(uv.scale[i], v.scale[i])),
                        offset: std::array::from_fn(|i| lerp(uv.offset[i], v.offset[i])),
                    }),
                });
            }
        }
        Ok(())
    }
}
