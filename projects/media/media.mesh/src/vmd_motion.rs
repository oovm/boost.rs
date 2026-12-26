//! VMD position channels are evaluated in source coordinates before rebasing.

use geometry::Vec3;
use media_skeletal_animation::{Curve, Pose, Skeleton};
use media_types::Error;
use serde::{Deserialize, Serialize};
use std::collections::BTreeSet;

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmdMotion {
    pub translations: Vec<VmdTranslationTrack>,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmdTranslationTrack {
    pub joint: String,
    pub keys: Vec<VmdTranslationKey>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct VmdTranslationKey {
    pub at: i32,
    pub offset: Vec3,
    pub curves: [Curve; 3],
}

impl VmdMotion {
    pub const FPS: f32 = 30.0;

    pub(crate) fn validate(&self, length: i32) -> Result<(), Error> {
        let mut names = BTreeSet::new();
        for track in &self.translations {
            if track.joint.trim().is_empty() || !names.insert(&track.joint) || track.keys.is_empty()
                || track.keys.windows(2).any(|keys| keys[0].at >= keys[1].at)
                || track.keys.iter().any(|k| !(0..=length).contains(&k.at)
                    || k.offset.iter().any(|p| !p.is_finite())
                    || k.curves.iter().any(|c| !c.is_valid() || !(0.0..=1.0).contains(&c.y1) || !(0.0..=1.0).contains(&c.y2)))
            {
                return Err(Error::invalid_input(format!("VMD invalid translation track {:?}", track.joint)));
            }
        }
        Ok(())
    }

    pub(crate) fn check_skeleton(&self, skeleton: Option<&Skeleton>) -> Result<(), Error> {
        for track in &self.translations {
            if skeleton.and_then(|s| s.joint_by_name(&track.joint)).is_none() {
                return Err(Error::invalid_input(format!("VMD missing target joint {:?}", track.joint)));
            }
        }
        Ok(())
    }

    pub(crate) fn sample(&self, skeleton: &Skeleton, frame: f32, pose: &mut Pose) -> Result<(), Error> {
        for track in &self.translations {
            let joint = skeleton.joint_by_name(&track.joint).and_then(|id| skeleton.joint(id))
                .ok_or_else(|| Error::invalid_input(format!("VMD missing joint {:?}", track.joint)))?;
            let i = track.keys.partition_point(|k| k.at as f32 <= frame);
            let keys = &track.keys;
            let offset = match (i.checked_sub(1).and_then(|i| keys.get(i)), keys.get(i)) {
                (None, Some(right)) => right.offset,
                (Some(left), None) => left.offset,
                (Some(left), Some(right)) => {
                    let t = (frame - left.at as f32) / (right.at - left.at) as f32;
                    std::array::from_fn(|axis| {
                        let u = right.curves[axis].sample(t);
                        left.offset[axis] * (1.0 - u) + right.offset[axis] * u
                    })
                }
                _ => return Err(Error::invalid_input("VMD empty translation track")),
            };
            let offset = if let Some(parent) = joint.parent {
                skeleton.rest_local(parent)?.inverse().ok_or_else(|| Error::invalid_input("VMD singular parent rest basis"))?.apply_vector(offset)
            } else { offset };
            pose.translate(joint.id, offset)?;
        }
        Ok(())
    }
}
