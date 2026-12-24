//! I2 neutral contract tests: typed skinning, morph weight application and
//! retained skeleton records.
//!
//! Every value is a tiny synthetic number; no reference model or external
//! process is read. Hand-computed truth is checked directly instead of inferred
//! from a reference decode.

use data_binary_pmx::*;

// ---------- typed skinning ----------

#[test]
fn bdef1_bdef2_bdef4_are_linear_evaluable_and_sdef_qdef_are_retained() {
    for kind in [DeformType::Bdef1, DeformType::Bdef2, DeformType::Bdef4] {
        assert!(skin_evaluable(kind), "{kind:?} should be linear evaluable");
        assert_eq!(skin_unevaluated_reason(kind), None);
    }
    for kind in [DeformType::Sdef, DeformType::Qdef] {
        assert!(!skin_evaluable(kind), "{kind:?} must not fall back to linear skinning");
        let reason = skin_unevaluated_reason(kind).expect("an unevaluated reason");
        assert!(reason.contains("retained"), "{reason}");
    }
}

#[test]
fn declared_weight_count_matches_the_pmx_record_layout() {
    assert_eq!(declared_weight_count(DeformType::Bdef1), 0);
    assert_eq!(declared_weight_count(DeformType::Bdef2), 1);
    assert_eq!(declared_weight_count(DeformType::Sdef), 1);
    assert_eq!(declared_weight_count(DeformType::Bdef4), 4);
    assert_eq!(declared_weight_count(DeformType::Qdef), 4);
}

#[test]
fn two_bone_blend_matches_rest_half_and_end_by_hand() {
    // Rest point on the Z axis. Bone A stays at rest; bone B translates 40 mm
    // along X. The blend weight on B is 0, 0.5 and 1.
    let rest = [0.0f32, 0.0, 100.0];
    let after_a = [0.0f32, 0.0, 0.0];
    let after_b = [40.0f32, 0.0, 0.0];

    let at_zero = blend_point(rest, after_a, after_b, 0.0);
    assert_eq!(at_zero, rest, "zero weight on B leaves the rest point");

    let at_one = blend_point(rest, after_a, after_b, 1.0);
    assert_eq!(at_one, [40.0, 0.0, 100.0], "full weight on B ends at its pose");

    let at_half = blend_point(rest, after_a, after_b, 0.5);
    assert_eq!(at_half, [20.0, 0.0, 100.0], "half weight moves 20 mm");
}

// ---------- morphs ----------

fn morph(kind: MorphKind, source_index: u32, children: Vec<i64>, vertex_entries: Vec<VertexMorphEntry>) -> MorphRecord {
    MorphRecord {
        source_index,
        name: format!("morph-{source_index}"),
        kind,
        vertex_entries,
        children,
        base_weight: 0.0,
    }
}

#[test]
fn vertex_morph_offset_scales_with_weight_zero_half_one() {
    let target = morph(
        MorphKind::Vertex,
        0,
        Vec::new(),
        vec![VertexMorphEntry { vertex: 0, offset: [10.0, -6.0, 4.0] }],
    );
    let rest = [Some([0.0f32, 2.0, 0.0])];

    let at_zero = target.evaluate_vertices(0.0, &rest).expect("zero weight");
    assert_eq!(at_zero[0].1, [0.0, 2.0, 0.0], "weight 0 leaves the rest point");

    let at_half = target.evaluate_vertices(0.5, &rest).expect("half weight");
    assert_eq!(at_half[0].1, [5.0, -1.0, 2.0], "half weight adds half the offset");

    let at_one = target.evaluate_vertices(1.0, &rest).expect("full weight");
    assert_eq!(at_one[0].1, [10.0, -4.0, 4.0], "weight 1 adds the full offset");
}

#[test]
fn group_nesting_is_acyclic_and_a_cycle_is_rejected() {
    // morph 0 (group) -> morph 1 (group) -> morph 2 (vertex)
    let acyclic = vec![
        morph(MorphKind::Group, 0, vec![1], Vec::new()),
        morph(MorphKind::Group, 1, vec![2], Vec::new()),
        morph(MorphKind::Vertex, 2, Vec::new(), Vec::new()),
    ];
    validate_group_graph(&acyclic).expect("an acyclic group nesting is accepted");

    // morph 0 -> morph 1 -> morph 0 is a cycle.
    let cyclic = vec![
        morph(MorphKind::Group, 0, vec![1], Vec::new()),
        morph(MorphKind::Group, 1, vec![0], Vec::new()),
    ];
    let error = validate_group_graph(&cyclic).expect_err("a nesting cycle is refused");
    assert_eq!(error.code, PmxErrorCode::ReferenceCycle);
}

#[test]
fn a_group_child_out_of_range_is_rejected() {
    let broken = vec![morph(MorphKind::Group, 0, vec![7], Vec::new())];
    let error = validate_group_graph(&broken).expect_err("an out-of-range child");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
}

#[test]
fn a_morph_targeting_a_missing_vertex_is_rejected_without_writing() {
    let target = morph(MorphKind::Vertex, 0, Vec::new(), vec![VertexMorphEntry { vertex: 9, offset: [1.0; 3] }]);
    let rest = [Some([0.0f32, 0.0, 0.0])];
    let error = target.evaluate_vertices(1.0, &rest).expect_err("missing vertex");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
}

// ---------- retained skeleton ----------

fn bone(source_index: u32, parent: Option<u32>, ik: Option<IkTarget>) -> BoneRecord {
    BoneRecord {
        source_index,
        name: format!("bone-{source_index}"),
        parent,
        position: [0.0, 10.0 * source_index as f32, 0.0],
        local_axis: None,
        inheritance: None,
        additional: None,
        ik,
        display_frame: None,
    }
}

#[test]
fn a_parented_skeleton_validates_and_a_cycle_is_rejected() {
    let root = bone(0, None, None);
    let child = bone(1, Some(0), None);
    validate_skeleton(&[root, child]).expect("an acyclic parent tree is accepted");

    let cycle = [bone(0, Some(1), None), bone(1, Some(0), None)];
    let error = validate_skeleton(&cycle).expect_err("a parent cycle is refused");
    assert_eq!(error.code, PmxErrorCode::ReferenceCycle);
}

#[test]
fn a_bone_parent_out_of_range_is_rejected() {
    let broken = bone(0, Some(9), None);
    let error = validate_skeleton(&[broken]).expect_err("a missing parent bone");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
}

#[test]
fn an_ik_target_and_chain_are_checked_against_the_skeleton() {
    let ik = IkTarget { target_bone: 1, iterations: 32, angle_limit: 0.087, chain: vec![1] };
    let root = bone(0, None, Some(ik));
    let tip = bone(1, Some(0), None);
    validate_skeleton(&[root, tip]).expect("an in-range IK chain is accepted");

    let bad_ik = IkTarget { target_bone: 7, iterations: 1, angle_limit: 0.0, chain: Vec::new() };
    let broken = bone(0, None, Some(bad_ik));
    let error = validate_skeleton(&[broken]).expect_err("an out-of-range IK target");
    assert_eq!(error.code, PmxErrorCode::IndexOutOfRange);
}
