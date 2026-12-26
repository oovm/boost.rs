//! Persisted native source motion for a linear FBX rig.
use std::collections::BTreeSet;

use data_binary_fbx::motion::{self, AnimatedNode};
use geometry::Affine3;
use media_skeletal_animation::Skeleton;
use media_types::Error;
use serde::{Deserialize, Serialize};

/// One explicitly paired source node and destination joint.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FbxJointBinding {
    /// Authored target joint name.
    pub joint: String,
    /// Compiled source node index. Absent for a static, disconnected marker.
    pub node: Option<usize>,
    /// Expected target parent, for rejecting different skeletons and reparenting.
    pub parent: Option<String>,
    /// Target authoring rest frame used when this clip was bound.
    pub rest: Affine3,
    /// Inverse source cluster bind (or helper rest) in source space.
    pub inverse_bind: Affine3,
}

/// A versioned FBX clip carrying original scalar curves and affine bind data.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", deny_unknown_fields)]
pub struct FbxMotion {
    /// Stored motion schema; currently 1.
    pub version: u32,
    /// Source stack frames per second.
    pub source_fps: f64,
    /// Authored stack start and end in seconds. Keys can lie outside the stack.
    pub interval: [f64; 2],
    /// Coordinate conversion from source space to project millimetres.
    pub basis: Affine3,
    /// Authored source transform graph and scalar curves.
    pub nodes: Vec<AnimatedNode>,
    /// Target bindings covering every joint in order.
    pub bindings: Vec<FbxJointBinding>,
}

fn invalid(detail: &str) -> Error {
    Error::invalid_input(format!("fbx clip: {detail}"))
}

fn finite(matrix: &Affine3) -> bool {
    matrix.basis().into_iter().chain([matrix.t]).flatten().all(f32::is_finite)
}

fn invertible(matrix: &Affine3) -> bool {
    finite(matrix) && matrix.inverse().is_some_and(|inverse| finite(&inverse))
}

fn near(a: &Affine3, b: &Affine3) -> bool {
    a.basis()
        .into_iter()
        .chain([a.t])
        .flatten()
        .zip(b.basis().into_iter().chain([b.t]).flatten())
        .all(|(x, y)| (x - y).abs() <= 2e-6 * (1.0 + x.abs().max(y.abs())))
}

impl FbxMotion {
    /// The integer timeline extent containing the whole authored source stack.
    pub fn frame_extent(&self) -> Result<i32, Error> {
        let frames = (self.interval[1] - self.interval[0]) * self.source_fps;
        if !self.interval.into_iter().all(f64::is_finite)
            || !(self.source_fps.is_finite() && self.source_fps > 0.0)
            || !(frames.is_finite() && frames > 0.0 && frames <= f64::from(i32::MAX))
        {
            return Err(invalid("invalid source clock"));
        }
        // FBX tick-to-second conversion can leave an integer frame a few ULPs high.
        let integer = frames.round();
        Ok(if (frames - integer).abs() < 1e-8 { integer } else { frames.ceil() }.max(1.0) as i32)
    }

    pub(crate) fn validate(&self, length: i32) -> Result<(), Error> {
        if self.version != 1 || self.frame_extent()? != length || !invertible(&self.basis) || self.bindings.is_empty() {
            return Err(invalid("invalid motion version, extent, basis or bindings"));
        }
        motion::validate(&self.nodes).map_err(Error::from)?;
        let mut seen = BTreeSet::new();
        for link in &self.bindings {
            if !invertible(&link.rest) || !invertible(&link.inverse_bind) {
                return Err(invalid("invalid bind matrix"));
            }
            let Some(index) = link.node
            else {
                if link.parent.is_some() {
                    return Err(invalid("unbound marker must be an independent root"));
                }
                continue;
            };
            let node = self.nodes.get(index).ok_or_else(|| invalid("missing source node"))?;
            let parent = node.parent.map(|i| self.nodes[i].name.as_str());
            if !seen.insert(index) || node.name != link.joint || parent != link.parent.as_deref() {
                return Err(invalid("invalid or ambiguous source binding"));
            }
        }
        Ok(())
    }

    pub(crate) fn check_skeleton(&self, skeleton: Option<&Skeleton>) -> Result<(), Error> {
        self.target_frames(skeleton).map(|_| ())
    }

    fn target_frames(&self, skeleton: Option<&Skeleton>) -> Result<Vec<Affine3>, Error> {
        let skeleton = skeleton.ok_or_else(|| invalid("no target skeleton"))?;
        if skeleton.len() != self.bindings.len() {
            return Err(invalid("target joint count changed"));
        }
        let rest = skeleton.rest_world()?;
        for ((joint, frame), link) in skeleton.joints().iter().zip(&rest).zip(&self.bindings) {
            let parent = joint.parent.and_then(|id| skeleton.joint(id)).map(|parent| &parent.name);
            if joint.name != link.joint || parent != link.parent.as_ref() || !near(frame, &link.rest) {
                return Err(Error::invalid_input(format!("fbx clip: target joint {:?} changed since binding", joint.name)));
            }
            if link.node.is_none()
                && (joint.role != media_skeletal_animation::JointRole::Helper
                    || skeleton.joints().iter().any(|child| child.parent == Some(joint.id)))
            {
                return Err(invalid("unbound marker cannot drive skin or descendants"));
            }
        }
        Ok(rest)
    }

    pub(crate) fn sample(&self, skeleton: Option<&Skeleton>, frame: f32, fps: Option<f32>) -> Result<Vec<Affine3>, Error> {
        let rest = self.target_frames(skeleton)?;
        let fps = fps.map_or(self.source_fps, f64::from);
        if !(fps.is_finite() && fps > 0.0 && frame.is_finite()) {
            return Err(invalid("invalid sample clock"));
        }
        let time = (self.interval[0] + f64::from(frame) / fps).clamp(self.interval[0], self.interval[1]);
        let source = motion::world(&self.nodes, time).map_err(Error::from)?;
        let from_project = self.basis.inverse().ok_or_else(|| invalid("singular source basis"))?;
        self.bindings
            .iter()
            .zip(rest)
            .map(|(link, rest)| {
                let Some(node) = link.node
                else {
                    return Ok(rest);
                };
                let posed = source.get(node).ok_or_else(|| invalid("missing source node"))?;
                // Skinning subsequently applies rest^-1. Retain the full source deformation
                // C * W * B^-1 * C^-1, including shear and signed scale.
                let result = self.basis.then(posed).then(&link.inverse_bind).then(&from_project).then(&rest);
                if !invertible(&result) {
                    return Err(invalid("singular or invalid posed joint"));
                }
                Ok(result)
            })
            .collect()
    }
}
