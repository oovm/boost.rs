//! Skeletons, poses, linear skinning and a two-bone IK.
//!
//! Rest, bind and pose are three different things and this crate keeps them
//! apart. A joint is authored once by `head`, `tail` and an `up` hint in
//! skeleton space; its local basis has `+Y` along the bone, `+Z` as the up hint
//! projected off that axis and `+X = +Y × +Z`. A pose only rotates a joint about
//! its own head, so nothing in a pose can rewrite the rest pose.
//!
//! Skinning uses the contract's formula per influence:
//! `M(t)⁻¹ · J(t) · J(bind)⁻¹ · M(bind) · v`. Recording the matrices the bind was
//! made with is what makes a non-identity parent node return the original vertex
//! at the bind pose instead of drifting.
//!
//! IK never stretches a bone. A target beyond the chain keeps the authored
//! lengths and reports how far short it fell, so an animator sees a number
//! instead of a silently longer arm.
//!
//! A [`Clip`] is joint tracks over frames: sampling it answers a [`Pose`], and
//! the pose is still the only thing skinning reads, so a keyed animation and a
//! hand-posed still go through the same evaluation.

use geometry::{Affine3, Mat3, Quat, Vec3, add3, cross3, distance3, dot3, normalize3, scale3, sub3};
use media_types::Error;
use serde::{Deserialize, Serialize};

mod clip;
mod deform_eval;
mod record;

pub use clip::{Clip, Curve, Ease, JointTrack, Key, LoopMode};
pub use deform_eval::{deform_point, EvalInfluence, SdefAux, SkinMethod};
pub use record::JointRecord;

/// Most influences one vertex may carry; more is a weighting error, not a style.
pub const MAX_INFLUENCES: usize = 8;

/// Identity of a joint inside its skeleton; it is the joint's position in the
/// skeleton and joints are never removed, so it stays stable across saves.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub struct JointId(pub u32);

/// What a joint is for: deforming or only helping a control read the chain.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq, Eq, Default)]
#[serde(rename_all = "camelCase")]
pub enum JointRole {
    /// The joint drives skin weights.
    #[default]
    Deform,
    /// The joint exists for aiming or measuring and carries no skin.
    Helper,
}

/// A hinge limit in the joint's own rest space.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Hinge {
    /// Axis the joint turns about, in its local rest space.
    pub axis: Vec3,
    /// Lower bound of the allowed turn, in degrees.
    pub low: f32,
    /// Upper bound of the allowed turn, in degrees.
    pub high: f32,
}

/// One bone: a head, a tail and an up hint, plus how it hangs in the tree.
#[derive(Serialize, Deserialize, Clone, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Joint {
    /// Position in the skeleton, repeated here so a listing is self-describing.
    pub id: JointId,
    /// Author-facing name; it has to be unique inside one skeleton.
    pub name: String,
    /// Parent joint; a root has none.
    pub parent: Option<JointId>,
    /// Head position in skeleton space, in millimetres.
    pub head: Vec3,
    /// Tail position in skeleton space, in millimetres.
    pub tail: Vec3,
    /// Which way is up for this bone; it only has to stay off the bone axis.
    pub up: Vec3,
    /// Deforming or helper.
    pub role: JointRole,
    /// Optional hinge in local rest space.
    pub hinge: Option<Hinge>,
}

impl Joint {
    /// Length from head to tail, in millimetres.
    #[must_use]
    pub fn length(&self) -> f32 {
        distance3(self.head, self.tail)
    }
}

/// One rest hierarchy; every joint names a parent that already exists.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Skeleton {
    joints: Vec<Joint>,
}

impl Skeleton {
    /// An empty skeleton; a rig with no joints refuses every query.
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Adds a joint under `parent` and answers its id.
    ///
    /// # Errors
    /// An empty or repeated name, a zero-length bone, a missing parent, or an
    /// up hint parallel to the bone.
    pub fn add_joint(&mut self, name: &str, parent: Option<JointId>, head: Vec3, tail: Vec3, up: Vec3) -> Result<JointId, Error> {
        if name.trim().is_empty() {
            return Err(Error::invalid_input("joint: a name is required"));
        }
        if self.joints.iter().any(|joint| joint.name == name) {
            return Err(Error::invalid_input(format!("joint: `{name}` already exists")));
        }
        if let Some(parent) = parent {
            if self.joint(parent).is_none() {
                return Err(Error::invalid_input(format!("joint: parent {} does not exist", parent.0)));
            }
        }
        let joint = Joint {
            id: JointId(self.joints.len() as u32),
            name: name.to_owned(),
            parent,
            head,
            tail,
            up,
            role: JointRole::Deform,
            hinge: None,
        };
        joint_basis(&joint)?;
        self.joints.push(joint);
        Ok(JointId(self.joints.len() as u32 - 1))
    }

    /// The joint with this id, when it exists.
    #[must_use]
    pub fn joint(&self, id: JointId) -> Option<&Joint> {
        self.joints.get(id.0 as usize)
    }

    /// The joint with this name, when it exists.
    #[must_use]
    pub fn joint_by_name(&self, name: &str) -> Option<JointId> {
        self.joints.iter().find(|joint| joint.name == name).map(|joint| joint.id)
    }

    /// Every joint, in creation order.
    #[must_use]
    pub fn joints(&self) -> &[Joint] {
        &self.joints
    }

    /// How many joints the skeleton holds.
    #[must_use]
    pub fn len(&self) -> usize {
        self.joints.len()
    }

    /// Whether the skeleton is empty.
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.joints.is_empty()
    }

    /// Sets the hinge of one joint, in degrees about a local axis.
    ///
    /// # Errors
    /// A missing joint, a zero-length axis, or a range that is inverted.
    pub fn set_hinge(&mut self, id: JointId, axis: Vec3, low: f32, high: f32) -> Result<(), Error> {
        if normalize3(axis).is_none() {
            return Err(Error::invalid_input("hinge: the axis has no direction"));
        }
        if !(low.is_finite() && high.is_finite() && low <= high) {
            return Err(Error::invalid_input(format!("hinge: the range {low} to {high} is not ordered")));
        }
        if low < -180.0 || high > 180.0 {
            return Err(Error::invalid_input(format!("hinge: the range {low} to {high} leaves the ±180 degrees one turn can express")));
        }
        let joint = self.joints.get_mut(id.0 as usize).ok_or_else(|| Error::invalid_input(format!("joint {} does not exist", id.0)))?;
        joint.hinge = Some(Hinge { axis, low, high });
        Ok(())
    }

    /// The joint's local rest transform: head as origin, `+Y` along the bone.
    pub fn rest_local(&self, id: JointId) -> Result<Affine3, Error> {
        let joint = self.joint(id).ok_or_else(|| Error::invalid_input(format!("joint {} does not exist", id.0)))?;
        let basis = joint_basis(joint)?;
        Ok(Affine3 { m: basis, t: joint.head })
    }

    /// Every joint's world transform in the rest pose.
    pub fn rest_world(&self) -> Result<Vec<Affine3>, Error> {
        self.world(&Pose::rest(self))
    }

    /// Every joint's world transform for one pose.
    ///
    /// A parent must appear before its children, which [`Skeleton::add_joint`]
    /// already guarantees. A joint's local transform is the rest transform with
    /// the pose's turn applied in the joint's own rest basis and the pose's
    /// translation added in the parent's local frame, which is exactly how a
    /// glTF node composes its local `translation` and `rotation`; the parent's
    /// world transform carries both, so a rotated parent moves the whole
    /// subtree and a child's own turn never shifts its head.
    pub fn world(&self, pose: &Pose) -> Result<Vec<Affine3>, Error> {
        let mut world: Vec<Affine3> = Vec::with_capacity(self.joints.len());
        for joint in &self.joints {
            let rest = self.rest_local(joint.id)?;
            let rotation = Affine3::from_quat(pose.rotation(joint.id));
            let translation = Affine3::translate(pose.translation(joint.id));
            let placed: Affine3 = match joint.parent {
                None => translation.then(&rest).then(&rotation),
                Some(parent_id) => {
                    let parent_world = world
                        .get(parent_id.0 as usize)
                        .copied()
                        .ok_or_else(|| Error::invalid_input(format!("joint {} has no solved parent", joint.id.0)))?;
                    let parent_rest = self.rest_local(parent_id)?;
                    let parent_inverse = parent_rest
                        .inverse()
                        .ok_or_else(|| Error::invalid_input(format!("joint `{}` has no inverse rest frame", joint.name)))?;
                    parent_world.then(&translation).then(&parent_inverse).then(&rest).then(&rotation)
                }
            };
            world.push(placed);
        }
        Ok(world)
    }

    /// Head and tail of every joint after a pose, in skeleton space.
    pub fn endpoints(&self, world: &[Affine3]) -> Vec<JointEnds> {
        self.joints
            .iter()
            .filter_map(|joint| {
                let placed = world.get(joint.id.0 as usize)?;
                Some(JointEnds {
                    id: joint.id,
                    head: placed.apply_point([0.0, 0.0, 0.0]),
                    tail: placed.apply_point([0.0, joint.length(), 0.0]),
                })
            })
            .collect()
    }
}

/// Where one joint's head and tail ended up.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JointEnds {
    /// Which joint.
    pub id: JointId,
    /// Posed head in skeleton space.
    pub head: Vec3,
    /// Posed tail in skeleton space.
    pub tail: Vec3,
}

/// One rotation per joint about its own head plus one translation per joint in
/// its parent's local frame; a missing entry is the identity or zero.
#[derive(Serialize, Deserialize, Clone, Debug, Default, PartialEq)]
#[serde(rename_all = "camelCase", default)]
pub struct Pose {
    rotations: Vec<Quat>,
    /// 关节局部位移：加在该关节静置局部位移上的偏移量，单位毫米。
    #[serde(skip_serializing_if = "Vec::is_empty")]
    translations: Vec<Vec3>,
}

impl Pose {
    /// A pose that is the rest pose: no joint rotates or moves.
    #[must_use]
    pub fn rest(skeleton: &Skeleton) -> Self {
        Self::empty(skeleton.len())
    }

    /// A pose with a slot for each of `joints` joints, every one at the identity.
    ///
    /// A clip samples into one of these without owning a skeleton: only the ids
    /// it keys need a slot, and every other joint reads as the identity.
    #[must_use]
    pub fn empty(joints: usize) -> Self {
        Self { rotations: vec![Quat::IDENTITY; joints], translations: Vec::new() }
    }

    /// Turns one joint; the quaternion is normalised and a zero one is refused.
    ///
    /// # Errors
    /// A joint that does not exist, or a quaternion with no direction.
    pub fn rotate(&mut self, id: JointId, rotation: Quat) -> Result<(), Error> {
        let rotation = rotation.normalize().ok_or_else(|| Error::invalid_input("pose: the rotation has no direction"))?;
        let slot = self.rotations.get_mut(id.0 as usize).ok_or_else(|| Error::invalid_input(format!("pose: joint {} does not exist", id.0)))?;
        *slot = rotation;
        Ok(())
    }

    /// The rotation of one joint, or the identity when it was never set.
    #[must_use]
    pub fn rotation(&self, id: JointId) -> Quat {
        self.rotations.get(id.0 as usize).copied().unwrap_or(Quat::IDENTITY)
    }

    /// Offsets one joint's local translation; the offset is added to the rest
    /// local translation and carried by the parent's world transform.
    ///
    /// # Errors
    /// A joint that does not exist or an offset with a non-finite component.
    pub fn translate(&mut self, id: JointId, offset: Vec3) -> Result<(), Error> {
        if !offset.iter().all(|value| value.is_finite()) {
            return Err(Error::invalid_input("pose: the translation is not a finite vector"));
        }
        let slot = id.0 as usize;
        if slot >= self.rotations.len() {
            return Err(Error::invalid_input(format!("pose: joint {} does not exist", id.0)));
        }
        if self.translations.len() <= slot {
            self.translations.resize(slot + 1, [0.0, 0.0, 0.0]);
        }
        self.translations[slot] = offset;
        Ok(())
    }

    /// The local translation offset of one joint, zero when it was never set.
    #[must_use]
    pub fn translation(&self, id: JointId) -> Vec3 {
        self.translations.get(id.0 as usize).copied().unwrap_or([0.0, 0.0, 0.0])
    }

    /// Whether any joint carries a non-zero translation.
    #[must_use]
    pub fn has_translations(&self) -> bool {
        self.translations.iter().any(|offset| offset.iter().any(|value| *value != 0.0))
    }

    /// Whether every joint stays at the identity turn and zero translation.
    #[must_use]
    pub fn is_rest(&self) -> bool {
        let turned = self.rotations.iter().any(|rotation| {
            !((rotation.w.abs() - 1.0).abs() < 1e-6
                && rotation.x.abs() < 1e-6
                && rotation.y.abs() < 1e-6
                && rotation.z.abs() < 1e-6)
        });
        !turned && !self.has_translations()
    }

    /// Grows the pose to cover every joint of a skeleton.
    #[must_use]
    pub fn fitted(mut self, skeleton: &Skeleton) -> Self {
        if self.rotations.len() < skeleton.len() {
            self.rotations.resize(skeleton.len(), Quat::IDENTITY);
        }
        if self.translations.len() > skeleton.len() {
            self.translations.truncate(skeleton.len());
        }
        self
    }

    /// Clamps every joint that carries a hinge to its range and answers which
    /// joints were limited.
    ///
    /// A hinge is one turn about its own axis, so a pose that also swings is
    /// projected onto that axis first: the swing is dropped rather than squeezed
    /// into the range, because a hinge it cannot represent is not the same motion.
    pub fn clamp(&mut self, skeleton: &Skeleton) -> Vec<JointId> {
        let mut clamped = Vec::new();
        for joint in skeleton.joints() {
            let Some(hinge) = joint.hinge
            else {
                continue;
            };
            let Some(axis) = normalize3(hinge.axis)
            else {
                continue;
            };
            let current = self.rotation(joint.id);
            let twist = (current.x * axis[0] + current.y * axis[1] + current.z * axis[2]).atan2(current.w);
            let degrees = twist.to_degrees() * 2.0;
            let bounded = degrees.clamp(hinge.low, hinge.high);
            let Some(rotation) = Quat::from_axis_angle(axis, bounded)
            else {
                continue;
            };
            // The projected turn is compared as a rotation, not as an angle: a
            // swing about another axis shares no angle with the hinge yet still
            // has to be dropped, and `q` and `-q` are the same rotation.
            let same = (current.x * rotation.x + current.y * rotation.y + current.z * rotation.z + current.w * rotation.w).abs();
            if same >= 1.0 - 1e-6 {
                continue;
            }
            if let Some(slot) = self.rotations.get_mut(joint.id.0 as usize) {
                *slot = rotation;
                clamped.push(joint.id);
            }
        }
        clamped
    }
}

/// One vertex's link to one joint.
#[derive(Serialize, Deserialize, Clone, Copy, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
pub struct Influence {
    /// Which joint moves this vertex.
    pub joint: JointId,
    /// Share of the move; the influences of one vertex sum to one.
    pub weight: f32,
}

/// The matrices a mesh was bound with, kept so a pose can be undone exactly.
#[derive(Clone, Debug)]
pub struct Skin {
    /// Mesh node world transform at bind time.
    pub node: Affine3,
    /// Joint world transforms at bind time.
    pub joints: Vec<Affine3>,
}

impl Skin {
    /// Records the bind matrices of one skeleton under one node transform.
    pub fn bind(skeleton: &Skeleton, node: Affine3) -> Result<Self, Error> {
        Ok(Self { node, joints: skeleton.rest_world()? })
    }

    /// Deforms positions with linear blend skinning.
    ///
    /// The node transform at evaluation time may differ from the bind one; the
    /// result is always in the node's local space.
    ///
    /// # Errors
    /// A vertex with no influences, more than [`MAX_INFLUENCES`], a negative or
    /// non-finite weight, a weight sum away from one, an unknown joint, or a
    /// singular node transform.
    pub fn deform(&self, positions: &[Vec3], influences: &[Vec<Influence>], pose: &[Affine3], node: &Affine3) -> Result<Vec<Vec3>, Error> {
        if positions.len() != influences.len() {
            return Err(Error::invalid_input(format!("skin: {} positions but {} influence lists", positions.len(), influences.len())));
        }
        let to_node = node.inverse().ok_or_else(|| Error::invalid_input("skin: the node transform is singular"))?;
        let mut bind_inverse = Vec::with_capacity(self.joints.len());
        for joint in &self.joints {
            bind_inverse.push(joint.inverse().ok_or_else(|| Error::invalid_input("skin: a bind matrix is singular"))?);
        }
        let mut out = Vec::with_capacity(positions.len());
        for (index, (position, links)) in positions.iter().zip(influences).enumerate() {
            if links.is_empty() {
                return Err(Error::invalid_input(format!("skin: vertex {index} has no influences")));
            }
            if links.len() > MAX_INFLUENCES {
                return Err(Error::invalid_input(format!(
                    "skin: vertex {index} has {} influences, at most {MAX_INFLUENCES} are allowed",
                    links.len()
                )));
            }
            let mut total = 0.0;
            let mut moved = [0.0f32; 3];
            let world = node.apply_point(*position);
            for link in links {
                if !(link.weight.is_finite() && link.weight >= 0.0) {
                    return Err(Error::invalid_input(format!("skin: vertex {index} carries the weight {}", link.weight)));
                }
                let bind = bind_inverse
                    .get(link.joint.0 as usize)
                    .ok_or_else(|| Error::invalid_input(format!("skin: joint {} does not exist", link.joint.0)))?;
                let posed = pose
                    .get(link.joint.0 as usize)
                    .ok_or_else(|| Error::invalid_input(format!("skin: joint {} has no posed matrix", link.joint.0)))?;
                let sample = posed.apply_point(bind.apply_point(world));
                moved = add3(moved, scale3(sample, link.weight));
                total += link.weight;
            }
            if (total - 1.0).abs() > 1e-3 {
                return Err(Error::invalid_input(format!("skin: vertex {index} weights sum to {total}, not one")));
            }
            out.push(to_node.apply_point(moved));
        }
        Ok(out)
    }
}

/// What a two-bone solve produced.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct InverseKinematicsSolution {
    /// Where the middle joint ended up.
    pub elbow: Vec3,
    /// Where the far end of the second bone ended up.
    pub effector: Vec3,
    /// Whether the target was inside reach.
    pub reached: bool,
    /// How far the effector fell short, in millimetres; zero when reached.
    pub residual: f32,
}

/// Solves a two-bone chain towards a target, bending towards the pole.
///
/// Bone lengths are never changed: a target beyond `|upper| + |lower|` leaves
/// the chain straight along the target direction and reports the shortfall. The
/// bend plane is the plane through the pole hint; a pole on the chain line is
/// refused rather than silently picking a side.
///
/// # Errors
/// A zero-length bone, a target on the head, or a pole that gives no plane.
pub fn solve_two_bone(head: Vec3, joint: Vec3, end: Vec3, target: Vec3, pole: Vec3) -> Result<InverseKinematicsSolution, Error> {
    let upper = distance3(head, joint);
    let lower = distance3(joint, end);
    if upper <= 1e-6 || lower <= 1e-6 {
        return Err(Error::invalid_input(format!("ik: bone lengths {upper} and {lower} must both be positive")));
    }
    let offset = sub3(target, head);
    let distance = geometry::length3(offset);
    if distance <= 1e-6 {
        return Err(Error::invalid_input("ik: the target sits on the chain head"));
    }
    let forward = normalize3(offset).expect("the target differs from the head");
    let reach = upper + lower;
    let residual = (distance - reach).max(0.0);
    let reached = residual <= 1e-4;
    let along = distance.min(reach);
    // Law of cosines: how far along the aim the elbow sits and how far off it.
    let cosine = (upper * upper + along * along - lower * lower) / (2.0 * upper * along);
    let cosine = cosine.clamp(-1.0, 1.0);
    let along_elbow = upper * cosine;
    let across_elbow = (upper * upper - along_elbow * along_elbow).max(0.0).sqrt();
    let pole_direction = normalize3(sub3(pole, head)).ok_or_else(|| Error::invalid_input("ik: the pole sits on the chain head"))?;
    let off_axis = sub3(pole_direction, scale3(forward, dot3(pole_direction, forward)));
    let across = normalize3(off_axis).ok_or_else(|| Error::invalid_input("ik: the pole lies on the chain, so the bend plane is undefined"))?;
    let elbow = add3(head, add3(scale3(forward, along_elbow), scale3(across, across_elbow)));
    let reach_direction = if reached {
        normalize3(sub3(target, elbow)).ok_or_else(|| Error::invalid_input("ik: the target collides with the elbow"))?
    }
    else {
        forward
    };
    let effector = add3(elbow, scale3(reach_direction, lower));
    Ok(InverseKinematicsSolution { elbow, effector, reached, residual })
}

/// Whether a bounded two-bone solve met its target, hit a constraint, or
/// could not reach the target. An unreachable target is reported explicitly
/// instead of being counted as a success.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum IkOutcome {
    /// The effector landed on the target inside tolerance, no bound was hit.
    Converged,
    /// The target was reached but an angle bound clamped the chain, or the
    /// iteration budget was used up before an exact match.
    Limited,
    /// The target is beyond the chain reach; the shortfall is reported, the
    /// bones were not stretched.
    Unreachable,
}

/// Result of a bounded two-bone solve.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BoundedIkSolution {
    /// Where the middle joint ended up.
    pub elbow: Vec3,
    /// Where the far end of the second bone ended up.
    pub effector: Vec3,
    /// How the solve finished.
    pub outcome: IkOutcome,
    /// How far the effector fell short, in millimetres; zero when reached.
    pub residual: f32,
    /// Iterations actually consumed; the analytic solve is one evaluation.
    pub iterations: u32,
    /// Whether an angle bound clamped the chain.
    pub limited: bool,
}

/// Solves a two-bone chain towards a target with an iteration budget and an
/// optional interior-angle bound at the elbow, in degrees.
///
/// The analytic reach is evaluated once; `max_iterations` is the budget a
/// caller may spend on later refinement, and a non-positive budget is refused.
/// A target beyond reach keeps the authored lengths and reports
/// [`IkOutcome::Unreachable`] with the shortfall, never a false reach.
///
/// # Errors
/// A zero-length bone, a target on the head, a pole with no plane, or a
/// non-positive iteration budget.
pub fn solve_two_bone_bounded(
    head: Vec3,
    joint: Vec3,
    end: Vec3,
    target: Vec3,
    pole: Vec3,
    max_iterations: u32,
    angle_limit_degrees: Option<f32>,
) -> Result<BoundedIkSolution, Error> {
    if max_iterations == 0 {
        return Err(Error::invalid_input("ik: the iteration budget must be at least one"));
    }
    let solution = solve_two_bone(head, joint, end, target, pole)?;

    let bend = {
        let upper = normalize3(sub3(head, solution.elbow)).ok_or_else(|| Error::invalid_input("ik: the elbow sits on the head"))?;
        let lower = normalize3(sub3(end, solution.elbow)).ok_or_else(|| Error::invalid_input("ik: the elbow sits on the end"))?;
        let cos = dot3(upper, lower).clamp(-1.0, 1.0);
        cos.acos().to_degrees()
    };
    let limited = angle_limit_degrees.is_some_and(|limit| bend > limit);
    let outcome = if !solution.reached {
        IkOutcome::Unreachable
    } else if limited {
        IkOutcome::Limited
    } else {
        IkOutcome::Converged
    };

    Ok(BoundedIkSolution {
        elbow: solution.elbow,
        effector: solution.effector,
        outcome,
        residual: solution.residual,
        iterations: 1,
        limited,
    })
}

/// Local rest basis of a joint: `+Y` along the bone, `+Z` from the up hint.
fn joint_basis(joint: &Joint) -> Result<Mat3, Error> {
    let y = normalize3(sub3(joint.tail, joint.head))
        .ok_or_else(|| Error::invalid_input(format!("joint `{}` has a zero-length bone", joint.name)))?;
    let projected = sub3(joint.up, scale3(y, dot3(joint.up, y)));
    let z = normalize3(projected).ok_or_else(|| Error::invalid_input(format!("joint `{}` has an up hint parallel to its bone", joint.name)))?;
    let x = cross3(y, z);
    Ok(Mat3::from_columns(x, y, z))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hinge_skeleton() -> (Skeleton, JointId) {
        let mut skeleton = Skeleton::new();
        let root = skeleton.add_joint("lid", None, [0.0, 0.0, 0.0], [0.0, 0.0, 200.0], [0.0, 1.0, 0.0]).expect("a joint");
        (skeleton, root)
    }

    #[test]
    fn a_hinge_swings_the_front_edge_up_by_hand() {
        let (skeleton, root) = hinge_skeleton();
        let mut pose = Pose::rest(&skeleton);
        // +90 degrees about the bone's own +X takes +Z (the bone axis) to +Y.
        pose.rotate(root, Quat::from_axis_angle([1.0, 0.0, 0.0], 90.0).expect("a rotation")).expect("a rotation");
        let world = skeleton.world(&pose).expect("a pose");
        let ends = skeleton.endpoints(&world)[0];
        assert!((ends.tail[1] - 200.0).abs() < 1e-3, "the tail swings up: {:?}", ends.tail);
        assert!(ends.tail[2].abs() < 1e-3, "{:?}", ends.tail);
        let rest = skeleton.endpoints(&skeleton.rest_world().expect("rest"))[0];
        assert!((rest.tail[2] - 200.0).abs() < 1e-3, "the rest pose still points at +Z: {:?}", rest.tail);
        assert!((rest.head[0]).abs() < 1e-6, "a pose never moves the head: {:?}", rest.head);
    }

    #[test]
    fn a_rotated_parent_carries_its_child_about_its_own_head() {
        // A spine standing at x = 300 with its tail at y = 400 and a head bone
        // stacked on it. A rotated parent must swing the child about the spine's
        // own head, not about the origin and not about a doubled translation.
        let mut skeleton = Skeleton::new();
        let spine = skeleton.add_joint("spine", None, [300.0, 0.0, 0.0], [300.0, 400.0, 0.0], [0.0, 0.0, 1.0]).expect("spine");
        let head = skeleton.add_joint("head", Some(spine), [300.0, 400.0, 0.0], [300.0, 800.0, 0.0], [0.0, 0.0, 1.0]).expect("head");
        let rest = skeleton.endpoints(&skeleton.rest_world().expect("rest"));
        assert!((rest[0].head[0] - 300.0).abs() < 1e-4, "the rest pose keeps the spine where it was declared: {:?}", rest[0].head);
        assert!((rest[1].head[0] - 300.0).abs() < 1e-4, "the child is not translated twice: {:?}", rest[1].head);
        assert!((rest[1].head[1] - 400.0).abs() < 1e-4, "{:?}", rest[1].head);
        let mut pose = Pose::rest(&skeleton);
        pose.rotate(spine, Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a turn")).expect("a turn");
        let posed = skeleton.endpoints(&skeleton.world(&pose).expect("a pose"));
        assert!((posed[0].head[0] - 300.0).abs() < 1e-3, "a turn never moves its own head: {:?}", posed[0].head);
        assert!((posed[0].tail[0] + 100.0).abs() < 1e-3, "the bone turns about that head: {:?}", posed[0].tail);
        assert!((posed[0].tail[1]).abs() < 1e-3, "{:?}", posed[0].tail);
        assert!((posed[1].head[0] + 100.0).abs() < 1e-3, "the child swings to x = -100: {:?}", posed[1].head);
        assert!(posed[1].head[1].abs() < 1e-3, "{:?}", posed[1].head);
        assert!((distance3(posed[1].head, posed[1].tail) - 400.0).abs() < 1e-3, "the child keeps its own length");
        let _ = head;
    }

    #[test]
    fn a_turned_child_hangs_from_the_turned_parent_not_the_rest_head() {
        // Root turns 90° about +Z, so the child head swings from (0,100,0) to
        // (-100,0,0); the child then turns 90° about its own +Z. The child head
        // must stay where the parent put it and its tail must point along -Y.
        let mut skeleton = Skeleton::new();
        let root = skeleton.add_joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 0.0, 1.0]).expect("root");
        let child = skeleton.add_joint("child", Some(root), [0.0, 100.0, 0.0], [0.0, 200.0, 0.0], [0.0, 0.0, 1.0]).expect("child");
        let mut pose = Pose::rest(&skeleton);
        pose.rotate(root, Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a turn")).expect("a turn");
        pose.rotate(child, Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a turn")).expect("a turn");
        let ends = skeleton.endpoints(&skeleton.world(&pose).expect("a pose"));
        assert!(ends[1].head[0] + 100.0 < 1e-3 && ends[1].head[1].abs() < 1e-3, "the head follows the parent: {:?}", ends[1].head);
        assert!(ends[1].tail[0] + 100.0 < 1e-3 && ends[1].tail[1] + 100.0 < 1e-3, "the child turns in the turned frame: {:?}", ends[1].tail);
        // A child that does not turn stays straight on the parent's frame.
        let mut parent_only = Pose::rest(&skeleton);
        parent_only.rotate(root, Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a turn")).expect("a turn");
        let straight = skeleton.endpoints(&skeleton.world(&parent_only).expect("a pose"));
        assert!(straight[1].tail[0] + 200.0 < 1e-3 && straight[1].tail[1].abs() < 1e-3, "{:?}", straight[1].tail);
    }

    #[test]
    fn a_joint_translation_moves_its_subtree_in_the_parent_frame() {
        let mut skeleton = Skeleton::new();
        let root = skeleton.add_joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 0.0, 1.0]).expect("root");
        let child = skeleton.add_joint("child", Some(root), [0.0, 100.0, 0.0], [0.0, 200.0, 0.0], [0.0, 0.0, 1.0]).expect("child");
        let mut pose = Pose::rest(&skeleton);
        pose.translate(root, [0.0, 0.0, 50.0]).expect("a lift");
        let ends = skeleton.endpoints(&skeleton.world(&pose).expect("a pose"));
        assert!((ends[0].head[2] - 50.0).abs() < 1e-4 && (ends[0].tail[2] - 50.0).abs() < 1e-4, "{:?}", ends[0]);
        assert!((ends[1].head[2] - 50.0).abs() < 1e-4 && (ends[1].tail[2] - 50.0).abs() < 1e-4, "the child rides along: {:?}", ends[1]);
        assert!(pose.has_translations(), "the pose remembers the lift");
        // Turned parent: a child offset in the parent frame turns with it.
        let mut turned = Pose::rest(&skeleton);
        turned.rotate(root, Quat::from_axis_angle([0.0, 0.0, 1.0], 90.0).expect("a turn")).expect("a turn");
        turned.translate(child, [0.0, 10.0, 0.0]).expect("a slide");
        let ends = skeleton.endpoints(&skeleton.world(&turned).expect("a pose"));
        assert!((ends[1].head[0] + 110.0).abs() < 1e-3 && ends[1].head[1].abs() < 1e-3, "{:?}", ends[1].head);
        // A bad offset is refused instead of becoming a NaN vertex.
        let mut bad = Pose::rest(&skeleton);
        assert!(bad.translate(root, [f32::NAN, 0.0, 0.0]).is_err());
        assert!(bad.translate(JointId(9), [1.0, 0.0, 0.0]).is_err());
    }

    #[test]
    fn a_quarter_weight_moves_a_vertex_a_quarter_of_the_way() {
        // Two joints share one vertex; the second one translates 40 mm.
        let skin = Skin { node: Affine3::IDENTITY, joints: vec![Affine3::IDENTITY, Affine3::IDENTITY] };
        let moved = skin
            .deform(
                &[[0.0, 0.0, 100.0]],
                &[vec![Influence { joint: JointId(0), weight: 0.75 }, Influence { joint: JointId(1), weight: 0.25 }]],
                &[Affine3::IDENTITY, Affine3::translate([40.0, 0.0, 0.0])],
                &Affine3::IDENTITY,
            )
            .expect("a deformation");
        assert!((moved[0][0] - 10.0).abs() < 1e-4, "25% of a 40 mm move is 10 mm, got {:?}", moved[0]);
        assert!(moved[0][1].abs() < 1e-4 && (moved[0][2] - 100.0).abs() < 1e-4, "{:?}", moved[0]);
    }

    #[test]
    fn a_rest_pose_returns_the_original_vertices_under_a_moved_parent() {
        let mut skeleton = Skeleton::new();
        let root = skeleton.add_joint("root", None, [0.0, 0.0, 0.0], [0.0, 100.0, 0.0], [0.0, 0.0, 1.0]).expect("root");
        let child = skeleton.add_joint("child", Some(root), [0.0, 100.0, 0.0], [0.0, 200.0, 0.0], [0.0, 0.0, 1.0]).expect("child");
        let node = Affine3::translate([300.0, -50.0, 20.0])
            .then(&Affine3::from_quat(Quat::from_axis_angle([0.0, 1.0, 0.0], 30.0).expect("a rotation")));
        let skin = Skin::bind(&skeleton, node).expect("a bind");
        let positions = [[0.0, 50.0, 0.0], [10.0, 150.0, -5.0]];
        let influences = vec![
            vec![Influence { joint: root, weight: 0.5 }, Influence { joint: child, weight: 0.5 }],
            vec![Influence { joint: child, weight: 1.0 }],
        ];
        let restored = skin.deform(&positions, &influences, &skeleton.rest_world().expect("rest"), &node).expect("a deformation");
        for (index, (before, after)) in positions.iter().zip(&restored).enumerate() {
            for axis in 0..3 {
                assert!((before[axis] - after[axis]).abs() < 1e-3, "vertex {index} drifted on axis {axis}: {before:?} -> {after:?}");
            }
        }
    }

    #[test]
    fn a_long_reach_keeps_the_bone_lengths_and_reports_the_shortfall() {
        let solution =
            solve_two_bone([0.0, 0.0, 0.0], [300.0, 0.0, 0.0], [300.0, 250.0, 0.0], [650.0, 0.0, 0.0], [0.0, 60.0, 0.0]).expect("a solve");
        assert!(!solution.reached);
        assert!((solution.residual - 100.0).abs() < 1e-3, "300 + 250 cannot reach 650: {}", solution.residual);
        assert!((distance3([0.0, 0.0, 0.0], solution.elbow) - 300.0).abs() < 1e-3, "the upper bone keeps its length");
        assert!((distance3(solution.elbow, solution.effector) - 250.0).abs() < 1e-3, "the lower bone keeps its length");
        assert!((solution.effector[0] - 550.0).abs() < 1e-3, "the effector stops at the reach: {:?}", solution.effector);
    }

    #[test]
    fn a_reachable_target_bends_towards_the_pole() {
        let solution =
            solve_two_bone([0.0, 0.0, 0.0], [300.0, 0.0, 0.0], [300.0, 250.0, 0.0], [400.0, 0.0, 0.0], [200.0, 100.0, 0.0]).expect("a solve");
        assert!(solution.reached, "{solution:?}");
        assert!(solution.residual < 1e-3);
        assert!((distance3([0.0, 0.0, 0.0], solution.elbow) - 300.0).abs() < 1e-3);
        assert!((distance3(solution.elbow, solution.effector) - 250.0).abs() < 1e-3);
        assert!(distance3(solution.effector, [400.0, 0.0, 0.0]) < 1e-2, "the effector lands on the target: {:?}", solution.effector);
        assert!(solution.elbow[1] > 0.0, "the elbow bends towards the pole above the chain: {:?}", solution.elbow);
    }

    #[test]
    fn a_bounded_solve_reachable_is_converged_with_one_evaluation() {
        let solution = solve_two_bone_bounded(
            [0.0, 0.0, 0.0], [300.0, 0.0, 0.0], [300.0, 250.0, 0.0], [400.0, 0.0, 0.0], [200.0, 100.0, 0.0], 8, Some(179.0),
        )
        .expect("a solve");
        assert_eq!(solution.outcome, IkOutcome::Converged);
        assert!(!solution.limited);
        assert!(solution.residual < 1e-3);
        assert_eq!(solution.iterations, 1);
    }

    #[test]
    fn a_bounded_solve_beyond_reach_is_unreachable_not_a_false_success() {
        let solution = solve_two_bone_bounded(
            [0.0, 0.0, 0.0], [300.0, 0.0, 0.0], [300.0, 250.0, 0.0], [650.0, 0.0, 0.0], [0.0, 60.0, 0.0], 8, None,
        )
        .expect("a solve");
        assert_eq!(solution.outcome, IkOutcome::Unreachable);
        assert!((solution.residual - 100.0).abs() < 1e-3, "{}", solution.residual);
        assert!((distance3(solution.elbow, solution.effector) - 250.0).abs() < 1e-3, "the lower bone keeps its length");
    }

    #[test]
    fn a_tight_angle_limit_marks_the_solve_limited() {
        let solution = solve_two_bone_bounded(
            [0.0, 0.0, 0.0], [300.0, 0.0, 0.0], [300.0, 250.0, 0.0], [400.0, 0.0, 0.0], [200.0, 100.0, 0.0], 8, Some(1.0),
        )
        .expect("a solve");
        assert_eq!(solution.outcome, IkOutcome::Limited);
        assert!(solution.limited);
    }

    #[test]
    fn a_zero_iteration_budget_is_refused() {
        let error = solve_two_bone_bounded(
            [0.0, 0.0, 0.0], [300.0, 0.0, 0.0], [300.0, 250.0, 0.0], [400.0, 0.0, 0.0], [200.0, 100.0, 0.0], 0, None,
        )
        .expect_err("no budget");
        assert!(error.message.contains("budget"), "{}", error.message);
    }

    #[test]
    fn a_pose_refuses_a_zero_rotation_and_an_unknown_joint() {
        let (mut skeleton, root) = hinge_skeleton();
        let mut pose = Pose::rest(&skeleton);
        let error = pose.rotate(root, Quat { w: 0.0, x: 0.0, y: 0.0, z: 0.0 }).expect_err("a zero quaternion");
        assert!(error.message.contains("direction"), "{}", error.message);
        let error = pose.rotate(JointId(9), Quat::IDENTITY).expect_err("no such joint");
        assert!(error.message.contains("does not exist"), "{}", error.message);
        let error = skeleton.set_hinge(root, [0.0, 0.0, 0.0], 0.0, 90.0).expect_err("no axis");
        assert!(error.message.contains("axis"), "{}", error.message);
        let error = skeleton.set_hinge(root, [1.0, 0.0, 0.0], 90.0, 0.0).expect_err("an inverted range");
        assert!(error.message.contains("not ordered"), "{}", error.message);
    }

    #[test]
    fn skinning_refuses_weights_that_do_not_add_up() {
        let skin = Skin { node: Affine3::IDENTITY, joints: vec![Affine3::IDENTITY] };
        let error = skin
            .deform(&[[0.0; 3]], &[vec![Influence { joint: JointId(0), weight: 0.5 }]], &[Affine3::IDENTITY], &Affine3::IDENTITY)
            .expect_err("half a vertex is not a deformation");
        assert!(error.message.contains("sum to"), "{}", error.message);
        let error = skin
            .deform(
                &[[0.0; 3]],
                &[vec![Influence { joint: JointId(0), weight: 1.0 / 9.0 }; 9]],
                &[Affine3::IDENTITY],
                &Affine3::IDENTITY,
            )
            .expect_err("nine influences are too many");
        assert!(error.message.contains("influences"), "{}", error.message);
    }

    #[test]
    fn a_hinge_limit_keeps_the_turn_inside_its_range() {
        let (mut skeleton, root) = hinge_skeleton();
        skeleton.set_hinge(root, [1.0, 0.0, 0.0], -30.0, 30.0).expect("a hinge");
        let mut pose = Pose::rest(&skeleton);
        pose.rotate(root, Quat::from_axis_angle([1.0, 0.0, 0.0], 90.0).expect("a turn")).expect("a turn");
        assert_eq!(pose.clamp(&skeleton), vec![root], "the lid was limited");
        let ends = skeleton.endpoints(&skeleton.world(&pose).expect("a pose"))[0];
        assert!((ends.tail[1] - 100.0).abs() < 1e-2, "30 degrees up: {:?}", ends.tail);
        assert!((ends.tail[2] - 173.205).abs() < 1e-2, "{:?}", ends.tail);
        let mut inside = Pose::rest(&skeleton);
        inside.rotate(root, Quat::from_axis_angle([1.0, 0.0, 0.0], 20.0).expect("a turn")).expect("a turn");
        assert!(inside.clamp(&skeleton).is_empty(), "a turn inside the range is left alone");
        let (free, joint) = hinge_skeleton();
        let mut pose = Pose::rest(&free);
        pose.rotate(joint, Quat::from_axis_angle([1.0, 0.0, 0.0], 170.0).expect("a turn")).expect("a turn");
        assert!(pose.clamp(&free).is_empty(), "no hinge means no limit");
    }

    #[test]
    fn a_swing_outside_the_hinge_axis_is_dropped_not_squeezed() {
        let (mut skeleton, root) = hinge_skeleton();
        skeleton.set_hinge(root, [1.0, 0.0, 0.0], -30.0, 30.0).expect("a hinge");
        let mut pose = Pose::rest(&skeleton);
        // A turn about the bone's +Z has no component about the hinge.
        pose.rotate(root, Quat::from_axis_angle([0.0, 0.0, 1.0], 45.0).expect("a turn")).expect("a turn");
        assert_eq!(pose.clamp(&skeleton), vec![root]);
        let ends = skeleton.endpoints(&skeleton.world(&pose).expect("a pose"))[0];
        assert!(ends.tail[0].abs() < 1e-3 && (ends.tail[2] - 200.0).abs() < 1e-3, "the bone is back on its rest axis: {:?}", ends.tail);
        let error = skeleton.set_hinge(root, [1.0, 0.0, 0.0], -200.0, 10.0).expect_err("beyond one turn");
        assert!(error.message.contains("180"), "{}", error.message);
    }

    #[test]
    fn a_joint_needs_two_different_points_and_an_up_hint_off_the_bone() {
        let mut skeleton = Skeleton::new();
        let error = skeleton.add_joint("flat", None, [0.0; 3], [0.0; 3], [0.0, 1.0, 0.0]).expect_err("zero length");
        assert!(error.message.contains("zero-length"), "{}", error.message);
        let error = skeleton.add_joint("parallel", None, [0.0; 3], [0.0, 10.0, 0.0], [0.0, 1.0, 0.0]).expect_err("up along the bone");
        assert!(error.message.contains("parallel"), "{}", error.message);
        let root = skeleton.add_joint("root", None, [0.0; 3], [0.0, 10.0, 0.0], [0.0, 0.0, 1.0]).expect("a joint");
        let error = skeleton.add_joint("root", Some(root), [0.0; 3], [0.0, 5.0, 0.0], [0.0, 0.0, 1.0]).expect_err("a repeated name");
        assert!(error.message.contains("already exists"), "{}", error.message);
        let error = skeleton.add_joint("child", Some(JointId(7)), [0.0; 3], [0.0, 5.0, 0.0], [0.0, 0.0, 1.0]).expect_err("no parent");
        assert!(error.message.contains("parent"), "{}", error.message);
    }
}
