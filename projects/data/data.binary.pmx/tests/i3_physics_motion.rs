//! I3 neutral contract tests: retained physics records and companion motion /
//! pose name binding conflicts.
//!
//! Every value is a tiny synthetic number; no reference model, real motion or
//! external process is read. Hand-computed truth is checked directly.

use data_binary_pmx::*;

// ---------- motion / pose binding ----------

#[test]
fn names_match_exactly_and_missing_target_is_a_conflict() {
    let targets = vec!["spine".to_string(), "hand".to_string(), "face".to_string()];
    let sources = vec!["spine".to_string(), "toe".to_string(), "hand".to_string()];
    let report = bind_by_name(MotionRole::Bone, &sources, &targets);

    assert_eq!(report.matched, vec![(0, 0), (2, 1)], "exact matches bind in source order");
    assert_eq!(report.conflicts.len(), 1);
    let conflict = &report.conflicts[0];
    assert_eq!(conflict.code, "motion.missing-target");
    assert_eq!(conflict.source_name, "toe");
}

#[test]
fn a_duplicate_source_name_is_a_conflict_and_does_not_bind_twice() {
    let targets = vec!["hand".to_string()];
    let sources = vec!["hand".to_string(), "hand".to_string()];
    let report = bind_by_name(MotionRole::Bone, &sources, &targets);
    assert_eq!(report.matched.len(), 1, "one target is bound once");
    assert_eq!(report.conflicts.len(), 1);
    assert_eq!(report.conflicts[0].code, "motion.duplicate-name");
}

#[test]
fn an_already_bound_target_is_not_overwritten() {
    // Two source names resolve to the same target by identity in an inconsistent
    // target table; the second must not overwrite the first.
    let targets = vec!["hand".to_string(), "hand".to_string()];
    let sources = vec!["hand".to_string(), "hand".to_string()];
    let report = bind_by_name(MotionRole::Bone, &sources, &targets);
    assert_eq!(report.matched.len(), 1);
    assert!(report.conflicts.iter().any(|c| c.code == "motion.duplicate-name"));
}

#[test]
fn motion_header_keeps_its_frame_rate_and_track_counts() {
    let header = MotionHeader { frames_per_second: 30.0, bone_tracks: 4, morph_tracks: 2, camera_tracks: 1 };
    assert_eq!(header.frames_per_second, 30.0);
    assert_eq!(header.bone_tracks, 4);
    assert_eq!(header.morph_tracks, 2);
    assert_eq!(header.camera_tracks, 1);
}

// ---------- retained physics ----------

fn rigid(source_index: u32, mass: f32, bone: i64) -> RigidBodyRecord {
    RigidBodyRecord {
        source_index,
        name_local: format!("rigid-{source_index}"),
        name_universal: format!("rigid-u-{source_index}"),
        bone,
        shape: RigidShape::Box,
        size: [10.0, 10.0, 10.0],
        mass,
        collision_group: 1,
        collision_mask: 0xffff,
        follow: RigidFollowMode::Physics,
        position: [0.0; 3],
        rotation: [0.0; 3],
        move_attenuation: 0.0,
        rotation_damping: 0.0,
        repulsion: 0.0,
        friction: 0.0,
    }
}

fn joint(source_index: u32, a: i64, b: i64, limits: JointLimits) -> JointRecord {
    JointRecord {
        source_index,
        name_local: format!("joint-{source_index}"),
        name_universal: format!("joint-u-{source_index}"),
        joint_type: JointType::SpringSixDof,
        rigid_a: a,
        rigid_b: b,
        position: [0.0; 3],
        rotation: [0.0; 3],
        limits,
        spring: Spring { translate: [0.0; 3], rotate: [0.0; 3] },
    }
}

fn ordered_limits() -> JointLimits {
    JointLimits {
        translate_low: [-10.0, -10.0, -10.0],
        translate_high: [10.0, 10.0, 10.0],
        rotate_low: [-0.5, -0.5, -0.5],
        rotate_high: [0.5, 0.5, 0.5],
    }
}

#[test]
fn a_joint_between_two_rigids_validates_and_out_of_range_is_rejected() {
    let rigids = vec![rigid(0, 1.0, -1), rigid(1, 1.0, -1)];
    let joints = vec![joint(0, 0, 1, ordered_limits())];
    validate_physics(&rigids, &joints, 2).expect("a valid joint is accepted");

    let broken_joint = joint(0, 0, 5, ordered_limits());
    let error = validate_physics(&rigids, &[broken_joint], 2).expect_err("a missing rigid body");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
}

#[test]
fn a_negative_mass_and_an_inverted_limit_are_rejected() {
    let heavy = rigid(0, -1.0, -1);
    let error = validate_physics(&[heavy], &[], 1).expect_err("a negative mass");
    assert_eq!(error.code, PmxErrorCode::MalformedSegment);

    let inverted = JointLimits {
        translate_low: [10.0, 0.0, 0.0],
        translate_high: [-10.0, 0.0, 0.0],
        rotate_low: [0.0; 3],
        rotate_high: [0.0; 3],
    };
    let joints = vec![joint(0, 0, 0, inverted)];
    let rigids = vec![rigid(0, 1.0, -1)];
    let error = validate_physics(&rigids, &joints, 1).expect_err("an inverted limit");
    assert_eq!(error.code, PmxErrorCode::MalformedSegment);
}
