//! Minimal deterministic physics step over retained rigid / joint records.
//!
//! This is a conservative retained-records evaluator, not a full rigid-body
//! cloth solver: bodies hold their rest pose, spring joints report their
//! relative offset and limit clamping, and collision pairs are classified by
//! group / mask. A seeded stream makes two runs with the same seed reproduce
//! the same snapshot byte-for-byte. Soft-body cloth vertices are not simulated;
//! the soft body state is carried through explicitly and must not be read as a
//! dynamic pass.

use crate::physics::{JointRecord, RigidBodyRecord, SoftBodyState};

/// Deterministic SplitMix64 stream; the same seed yields the same sequence.
struct SeededRng {
    state: u64,
}

impl SeededRng {
    fn new(seed: u64) -> Self {
        Self { state: seed.wrapping_add(0x9E37_79B9_7F4A_7C15) }
    }

    fn next_u64(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut value = self.state;
        value = (value ^ (value >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        value ^ value >> 31;
        value
    }

    /// Next value in `[0, 1)`.
    fn next_unit(&mut self) -> f32 {
        (self.next_u64() >> 40) as f32 / (1u32 << 24) as f32
    }
}

/// Snapshot of one rigid body after the stepped world.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BodySnapshot {
    /// Original rigid body index.
    pub source_index: u32,
    /// Position after the step, skeleton space.
    pub position: [f32; 3],
    /// Velocity after the step, skeleton space per second.
    pub velocity: [f32; 3],
    /// A zero-mass body is static and holds its rest position.
    pub static_body: bool,
}

/// One evaluated spring joint and its collision classification.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct JointSnapshot {
    /// Original joint index.
    pub source_index: u32,
    /// Offset of body B from body A along the spring translation axes.
    pub relative_offset: [f32; 3],
    /// Whether the two attached bodies are allowed to collide by group/mask.
    pub compatible: bool,
}

/// Result of one deterministic stepped world.
#[derive(Clone, Debug, PartialEq)]
pub struct PhysicsSnapshot {
    /// Step count evaluated.
    pub steps: u32,
    /// Per-step time base, source units.
    pub dt: f32,
    /// Seed the stream was generated from.
    pub seed: u64,
    /// Per-body snapshots, retained order.
    pub bodies: Vec<BodySnapshot>,
    /// Per-joint snapshots, retained order.
    pub joints: Vec<JointSnapshot>,
    /// Soft body state carried through; cloth vertices are not simulated.
    pub soft_body: SoftBodyState,
}

/// Whether two bodies may collide: each group must be allowed by the other's
/// mask. Group and mask are pure retained facts; this classifies a pair, it
/// does not resolve a contact.
#[must_use]
pub fn collision_compatible(a: &RigidBodyRecord, b: &RigidBodyRecord) -> bool {
    let a_allows_b = (b.collision_mask >> a.collision_group) & 1 == 1;
    let b_allows_a = (a.collision_mask >> b.collision_group) & 1 == 1;
    a_allows_b && b_allows_a
}

fn clamp_axis(value: f32, low: f32, high: f32) -> f32 {
    value.clamp(low, high)
}

/// A retained physics table ready to step deterministically.
pub struct PhysicsWorld {
    rigids: Vec<RigidBodyRecord>,
    joints: Vec<JointRecord>,
    soft_body: SoftBodyState,
}

impl PhysicsWorld {
    /// Builds the world from retained records; the records are not modified.
    #[must_use]
    pub fn new(rigids: Vec<RigidBodyRecord>, joints: Vec<JointRecord>, soft_body: SoftBodyState) -> Self {
        Self { rigids, joints, soft_body }
    }

    /// Evaluates `steps` fixed steps under `seed`. The seed only drives the
    /// deterministic initial velocity jitter; two calls with the same seed,
    /// records and step count reproduce an identical snapshot.
    pub fn step(&self, seed: u64, steps: u32, dt: f32) -> PhysicsSnapshot {
        let mut rng = SeededRng::new(seed);
        let mut positions: Vec<[f32; 3]> = self.rigids.iter().map(|rigid| rigid.position).collect();
        let mut velocities: Vec<[f32; 3]> = self
            .rigids
            .iter()
            .map(|rigid| {
                if rigid.mass <= 0.0 {
                    [0.0; 3]
                } else {
                    // Deterministic initial jitter in [-1, 1] on each axis.
                    [rng.next_unit() * 2.0 - 1.0, rng.next_unit() * 2.0 - 1.0, rng.next_unit() * 2.0 - 1.0]
                }
            })
            .collect();

        for _ in 0..steps {
            for (index, rigid) in self.rigids.iter().enumerate() {
                if rigid.mass <= 0.0 {
                    velocities[index] = [0.0; 3];
                    positions[index] = rigid.position;
                    continue;
                }
                // Damping keeps the minimal step stable; no gravity contact
                // resolution is applied.
                let damping = 1.0 - rigid.rotation_damping.clamp(0.0, 1.0) * dt;
                velocities[index] = velocities[index].map(|velocity| velocity * damping);
                let mut next = positions[index];
                for axis in 0..3 {
                    next[axis] += velocities[index][axis] * dt;
                }
                positions[index] = next;
            }
        }

        let bodies = self
            .rigids
            .iter()
            .enumerate()
            .map(|(index, rigid)| BodySnapshot {
                source_index: rigid.source_index,
                position: positions[index],
                velocity: velocities[index],
                static_body: rigid.mass <= 0.0,
            })
            .collect();

        let joints = self
            .joints
            .iter()
            .map(|joint| {
                let a = joint.rigid_a as usize;
                let b = joint.rigid_b as usize;
                let relative_offset = if let (Some(pa), Some(pb)) = (positions.get(a), positions.get(b)) {
                    [0, 1, 2].map(|axis| clamp_axis(pb[axis] - pa[axis], joint.limits.translate_low[axis], joint.limits.translate_high[axis]))
                } else {
                    [0.0; 3]
                };
                let compatible = match (self.rigids.get(a), self.rigids.get(b)) {
                    (Some(a_body), Some(b_body)) => collision_compatible(a_body, b_body),
                    _ => false,
                };
                JointSnapshot { source_index: joint.source_index, relative_offset, compatible }
            })
            .collect();

        PhysicsSnapshot { steps, dt, seed, bodies, joints, soft_body: self.soft_body }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physics::{JointLimits, Spring};
    use crate::spec::{JointType, RigidFollowMode, RigidShape};

    fn rigid(source_index: u32, mass: f32, group: u8, mask: u16) -> RigidBodyRecord {
        RigidBodyRecord {
            source_index,
            name_local: format!("rigid-{source_index}"),
            name_universal: String::new(),
            bone: -1,
            collision_group: group,
            collision_mask: mask,
            shape: RigidShape::Box,
            size: [10.0, 10.0, 10.0],
            position: [0.0, 0.0, 0.0],
            rotation: [0.0; 3],
            mass,
            move_attenuation: 0.0,
            rotation_damping: 0.1,
            repulsion: 0.0,
            friction: 0.0,
            follow: RigidFollowMode::Physics,
        }
    }

    fn joint(source_index: u32, a: i64, b: i64) -> JointRecord {
        JointRecord {
            source_index,
            name_local: format!("joint-{source_index}"),
            name_universal: String::new(),
            joint_type: JointType::SpringSixDof,
            rigid_a: a,
            rigid_b: b,
            position: [0.0; 3],
            rotation: [0.0; 3],
            limits: JointLimits {
                translate_low: [-10.0, -10.0, -10.0],
                translate_high: [10.0, 10.0, 10.0],
                rotate_low: [-0.5, -0.5, -0.5],
                rotate_high: [0.5, 0.5, 0.5],
            },
            spring: Spring { translate: [1.0; 3], rotate: [0.0; 3] },
        }
    }

    #[test]
    fn same_seed_and_steps_reproduce_the_identical_snapshot() {
        let world = PhysicsWorld::new(vec![rigid(0, 1.0, 1, 0xffff), rigid(1, 1.0, 2, 0xffff)], vec![joint(0, 0, 1)], SoftBodyState::RetainedUnevaluated);
        let first = world.step(42, 5, 0.016);
        let second = world.step(42, 5, 0.016);
        assert_eq!(first, second, "the seeded step is deterministic");
        assert_eq!(first.bodies.len(), 2);
        assert_eq!(first.joints.len(), 1);
    }

    #[test]
    fn a_zero_mass_body_holds_its_rest_position() {
        let mut static_body = rigid(0, 0.0, 1, 0xffff);
        static_body.position = [3.0, -2.0, 5.0];
        let world = PhysicsWorld::new(vec![static_body], vec![], SoftBodyState::NotPresent);
        let snapshot = world.step(7, 10, 0.016);
        assert!(snapshot.bodies[0].static_body);
        assert_eq!(snapshot.bodies[0].position, [3.0, -2.0, 5.0]);
        assert_eq!(snapshot.bodies[0].velocity, [0.0; 3]);
    }

    #[test]
    fn collision_group_and_mask_classify_a_pair_purely() {
        let all = rigid(0, 1.0, 1, 0xffff);
        let excludes_group_1 = rigid(1, 1.0, 2, !(1u16 << 1));
        assert!(collision_compatible(&all, &all));
        assert!(!collision_compatible(&all, &excludes_group_1));
        let world = PhysicsWorld::new(vec![all, excludes_group_1], vec![joint(0, 0, 1)], SoftBodyState::NotPresent);
        let snapshot = world.step(1, 1, 0.016);
        assert!(!snapshot.joints[0].compatible);
    }

    #[test]
    fn joint_offset_stays_within_translation_limits() {
        let world = PhysicsWorld::new(vec![rigid(0, 1.0, 1, 0xffff), rigid(1, 1.0, 1, 0xffff)], vec![joint(0, 0, 1)], SoftBodyState::NotPresent);
        let snapshot = world.step(99, 200, 0.05);
        for offset in snapshot.joints[0].relative_offset {
            assert!(offset >= -10.0 && offset <= 10.0, "offset clamped to limits: {offset}");
        }
        assert!(snapshot.joints[0].compatible);
        assert_eq!(snapshot.soft_body, SoftBodyState::NotPresent);
    }
}
