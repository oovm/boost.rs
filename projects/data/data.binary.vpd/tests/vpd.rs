//! Regression tests for the VPD companion reader.
//!
//! Every VPD below is synthesized in memory as tiny text bytes. No reference
//! model, pose file or external process is read or required.

use data_binary_pmx::BuildMode;
use data_binary_vpd::*;

fn vpd(segments: &[(&str, &[(&str, &str)])]) -> Vec<u8> {
    let mut text = String::new();
    for (model_name, poses) in segments {
        text.push_str("Vocaloid Pose Data file\n");
        text.push_str(model_name);
        text.push('\n');
        for (name, values) in *poses {
            text.push_str(name);
            text.push('\n');
            text.push_str(values);
            text.push('\n');
        }
    }
    text.into_bytes()
}

// ---------- tests ----------

#[test]
fn reads_a_shift_jis_mmd_pose_block() {
    let source = "Vocaloid Pose Data file\n\nmodel.pmd;\n1; // bones\nBone0{センター\n  1.0,2.0,3.0;\n  0,0,0,1;\n}\n";
    let (bytes, _, invalid) = encoding_rs::SHIFT_JIS.encode(source);
    assert!(!invalid);
    let document = import_vpd(&bytes, BuildMode::Strict).unwrap();
    assert_eq!(document.bone_poses[0].name, "センター");
    assert_eq!(document.bone_poses[0].position, [1., 2., 3.]);
    assert!(import_vpd(source.replace("1; //", "2; //").as_bytes(), BuildMode::Strict).is_err());
}

#[test]
fn happy_path_reads_bone_and_expression_poses() {
    let bytes = vpd(&[(
        "model",
        &[
            ("bone1", "1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 1.0"),
            ("eye", "0.5"),
        ],
    )]);
    let doc = import_vpd(&bytes, BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.header.model_names, vec!["model".to_string()]);
    assert_eq!(doc.bone_poses.len(), 1);
    assert_eq!(doc.expression_poses.len(), 1);

    let bone = &doc.bone_poses[0];
    assert_eq!(bone.name, "bone1");
    assert_eq!(bone.position, [1.0, 2.0, 3.0]);
    assert_eq!(bone.rotation, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(bone.source_file, 0);

    let expression = &doc.expression_poses[0];
    assert_eq!(expression.name, "eye");
    assert_eq!(expression.weight, 0.5);

    assert_eq!(doc.mapping.bone_poses, vec![0u32]);
    assert_eq!(doc.mapping.expression_poses, vec![0u32]);
    assert!(doc.complete);
}

#[test]
fn wrong_signature_is_refused() {
    let bytes = b"NOTAPOSE DATA\nmodel\nbone1\n1, 2, 3, 0, 0, 0, 1\n";
    let error = probe(bytes).expect_err("foreign magic");
    assert_eq!(error.code, VpdErrorCode::MagicMismatch);
}

#[test]
fn truncated_inputs_fail_without_publishing() {
    let full = vpd(&[("model", &[("bone1", "1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 1.0")])]);
    assert!(import_vpd(&full[..4], BuildMode::SoftPreview).is_err());
    let missing_value = b"Vocaloid Pose Data file\nmodel\nbone1\n";
    let error = import_vpd(missing_value, BuildMode::SoftPreview).expect_err("missing value line");
    assert_eq!(error.code, VpdErrorCode::Truncated);
    assert!(import_vpd(&full, BuildMode::SoftPreview).is_ok());
}

#[test]
fn bad_numeric_field_is_malformed() {
    let bytes = vpd(&[("model", &[("bone1", "abc, 2.0, 3.0, 0.0, 0.0, 0.0, 1.0")])]);
    let error = import_vpd(&bytes, BuildMode::SoftPreview).expect_err("bad float");
    assert_eq!(error.code, VpdErrorCode::MalformedSegment);
}

#[test]
fn duplicate_bone_name_is_a_soft_loss_not_fake_success() {
    let bytes = vpd(&[(
        "model",
        &[
            ("bone1", "1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 1.0"),
            ("bone1", "4.0, 5.0, 6.0, 0.0, 0.0, 0.0, 1.0"),
        ],
    )]);
    let doc = import_vpd(&bytes, BuildMode::SoftPreview).expect("soft preview");
    assert_eq!(doc.duplicate_bone_names, vec!["bone1".to_string()]);
    assert!(!doc.complete);
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "vpd.pose.duplicate-name"));
}

#[test]
fn expression_weight_out_of_range_is_malformed() {
    let bytes = vpd(&[("model", &[("eye", "1.5")])]);
    let error = import_vpd(&bytes, BuildMode::SoftPreview).expect_err("bad weight");
    assert_eq!(error.code, VpdErrorCode::MalformedSegment);
}

#[test]
fn unknown_field_count_is_malformed() {
    let bytes = vpd(&[("model", &[("bone1", "1.0, 2.0, 3.0")])]);
    let error = import_vpd(&bytes, BuildMode::SoftPreview).expect_err("three fields");
    assert_eq!(error.code, VpdErrorCode::MalformedSegment);
}

#[test]
fn concatenated_segments_keep_source_file_ordinal() {
    let bytes = vpd(&[
        ("model-a", &[("bone1", "1.0, 0.0, 0.0, 0.0, 0.0, 0.0, 1.0")]),
        ("model-b", &[("bone2", "0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0")]),
    ]);
    let doc = import_vpd(&bytes, BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.header.model_names, vec!["model-a".to_string(), "model-b".to_string()]);
    assert_eq!(doc.bone_poses[0].source_file, 0);
    assert_eq!(doc.bone_poses[1].source_file, 1);
    let names: Vec<&str> = doc.losses.unevaluated.iter().map(|section| section.name.as_str()).collect();
    assert!(names.contains(&"pose_binding"));
    assert!(names.contains(&"expression_binding"));
}

#[test]
fn poses_bind_to_target_names_without_overwriting_the_target_model() {
    let bytes = vpd(&[(
        "model",
        &[
            ("bone1", "1.0, 2.0, 3.0, 0.0, 0.0, 0.0, 1.0"),
            ("eye", "0.5"),
        ],
    )]);
    let doc = import_vpd(&bytes, BuildMode::SoftPreview).expect("imports");

    let matched = doc.bind_targets(&["bone1".to_string()], &["eye".to_string()]);
    assert_eq!(matched.bones.matched, vec![(0, 0)]);
    assert_eq!(matched.morphs.matched, vec![(0, 0)]);
    assert!(matched.bones.conflicts.is_empty());
    assert!(matched.morphs.conflicts.is_empty());

    let partial = doc.bind_targets(&["toe".to_string()], &["eye".to_string()]);
    assert!(partial.bones.matched.is_empty());
    assert_eq!(partial.bones.conflicts[0].code, "motion.missing-target");
    assert_eq!(partial.morphs.matched, vec![(0, 0)]);
}

