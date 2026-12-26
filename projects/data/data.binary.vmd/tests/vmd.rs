//! Regression tests for the VMD companion reader.
//!
//! Every VMD below is synthesized in memory as tiny numeric bytes. No reference
//! model, motion file or external process is read or required.

use data_binary_pmx::BuildMode;
use data_binary_vmd::*;

// ---------- in-memory VMD writer ----------

struct BoneFrame {
    name: String,
    frame: i32,
    position: [f32; 3],
    rotation: [f32; 4],
    interpolation: [u8; 64],
}

struct ExpressionFrame {
    name: String,
    frame: i32,
    weight: f32,
}

struct CameraFrame {
    frame: i32,
    position: [f32; 3],
    rotation: [f32; 3],
    distance: f32,
    fov: f32,
    perspective: bool,
    interpolation: [u8; 24],
}

struct VmdBuilder {
    tag: String,
    model_name: String,
    bones: Vec<BoneFrame>,
    expressions: Vec<ExpressionFrame>,
    cameras: Vec<CameraFrame>,
    trailing: Vec<u8>,
}

impl Default for VmdBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl VmdBuilder {
    fn new() -> Self {
        Self {
            tag: "0002".into(),
            model_name: "model".into(),
            bones: vec![BoneFrame {
                name: "bone1".into(),
                frame: 0,
                position: [1.0, 2.0, 3.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                interpolation: [7u8; 64],
            }],
            expressions: vec![ExpressionFrame { name: "eye".into(), frame: 10, weight: 0.5 }],
            cameras: vec![CameraFrame {
                frame: 0,
                position: [5.0, 0.0, 8.0],
                rotation: [0.1, 0.2, 0.3],
                distance: 15.0,
                fov: 45.0,
                perspective: true,
                interpolation: [3u8; 24],
            }],
            trailing: Vec::new(),
        }
    }

    fn encode(self) -> Vec<u8> {
        let mut buf = Vec::new();
        let signature = format!("Vocaloid Motion Data {}", self.tag);
        let mut sig = vec![0u8; 30];
        sig[..signature.len()].copy_from_slice(signature.as_bytes());
        buf.extend_from_slice(&sig);
        let mut name = vec![0u8; 20];
        let raw = self.model_name.as_bytes();
        name[..raw.len().min(20)].copy_from_slice(&raw[..raw.len().min(20)]);
        buf.extend_from_slice(&name);

        buf.extend_from_slice(&(self.bones.len() as i32).to_le_bytes());
        for bone in &self.bones {
            buf.extend_from_slice(&fixed(15, &bone.name));
            buf.extend_from_slice(&bone.frame.to_le_bytes());
            for v in bone.position {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            for v in bone.rotation {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            buf.extend_from_slice(&bone.interpolation);
        }

        buf.extend_from_slice(&(self.expressions.len() as i32).to_le_bytes());
        for expression in &self.expressions {
            buf.extend_from_slice(&fixed(15, &expression.name));
            buf.extend_from_slice(&expression.frame.to_le_bytes());
            buf.extend_from_slice(&expression.weight.to_le_bytes());
        }

        buf.extend_from_slice(&(self.cameras.len() as i32).to_le_bytes());
        for camera in &self.cameras {
            buf.extend_from_slice(&camera.frame.to_le_bytes());
            for v in camera.position {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            for v in camera.rotation {
                buf.extend_from_slice(&v.to_le_bytes());
            }
            buf.extend_from_slice(&camera.distance.to_le_bytes());
            buf.extend_from_slice(&camera.fov.to_le_bytes());
            buf.push(camera.perspective as u8);
            buf.extend_from_slice(&camera.interpolation);
        }

        buf.extend_from_slice(&self.trailing);
        buf
    }
}

fn fixed(len: usize, text: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    let raw = text.as_bytes();
    bytes[..raw.len().min(len)].copy_from_slice(&raw[..raw.len().min(len)]);
    bytes
}

// ---------- tests ----------

#[test]
fn happy_path_reads_bone_expression_and_camera_tracks() {
    let bytes = VmdBuilder::new().encode();
    let doc = import_vmd(&bytes, BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.header.version_tag, "0002");
    assert_eq!(doc.bone_keyframes.len(), 1);
    assert_eq!(doc.expression_keyframes.len(), 1);
    assert_eq!(doc.camera_keyframes.len(), 1);

    let bone = &doc.bone_keyframes[0];
    assert_eq!(bone.name, "bone1");
    assert_eq!(bone.frame, 0);
    assert_eq!(bone.position, [1.0, 2.0, 3.0]);
    assert_eq!(bone.rotation, [0.0, 0.0, 0.0, 1.0]);
    assert_eq!(bone.interpolation, [7u8; 64]);

    let expression = &doc.expression_keyframes[0];
    assert_eq!(expression.name, "eye");
    assert_eq!(expression.frame, 10);
    assert_eq!(expression.weight, 0.5);

    let camera = &doc.camera_keyframes[0];
    assert_eq!(camera.position, [5.0, 0.0, 8.0]);
    assert_eq!(camera.distance, 15.0);
    assert_eq!(camera.fov, 45.0);
    assert!(camera.perspective);
    assert_eq!(camera.interpolation, [3u8; 24]);

    assert_eq!(doc.mapping.bone_keyframes, vec![0u32]);
    assert_eq!(doc.mapping.expression_keyframes, vec![0u32]);
    assert_eq!(doc.mapping.camera_keyframes, vec![0u32]);
    assert!(doc.complete);
}

#[test]
fn wrong_signature_is_refused() {
    let mut foreign = vec![0u8; 50];
    foreign[..8].copy_from_slice(b"NOTAVMD ");
    let error = probe(&foreign).expect_err("foreign magic");
    assert_eq!(error.code, VmdErrorCode::MagicMismatch);
}

#[test]
fn unsupported_version_tag_is_refused() {
    let mut builder = VmdBuilder::new();
    builder.tag = "0003".into();
    let error = probe(&builder.encode()).expect_err("version 3");
    assert_eq!(error.code, VmdErrorCode::UnsupportedVersion);
}

#[test]
fn truncated_inputs_fail_without_publishing() {
    let full = VmdBuilder::new().encode();
    assert!(import_vmd(&full[..4], BuildMode::SoftPreview).is_err());
    let mid = full.len() / 2;
    assert!(import_vmd(&full[..mid], BuildMode::SoftPreview).is_err(), "mid truncation must fail");
    assert!(import_vmd(&full, BuildMode::SoftPreview).is_ok());
}

#[test]
fn duplicate_bone_name_is_a_soft_loss_not_fake_success() {
    let mut builder = VmdBuilder::new();
    let first = builder.bones[0].frame;
    builder.bones.push(BoneFrame {
        name: "bone1".into(),
        frame: first + 1,
        position: [0.0; 3],
        rotation: [0.0, 0.0, 0.0, 1.0],
        interpolation: [0u8; 64],
    });
    let different = builder.encode();
    let doc = import_vmd(&different, BuildMode::Strict).expect("same track, different frame");
    assert_eq!(doc.bind_targets(&["bone1".into()], &[]).bones.matched, [(0, 0)]);
    let mut duplicate = different;
    let second_frame = 30 + 20 + 4 + 111 + 15;
    duplicate[second_frame..second_frame + 4].copy_from_slice(&first.to_le_bytes());
    let doc = import_vmd(&duplicate, BuildMode::SoftPreview).expect("soft preview");
    assert_eq!(doc.duplicate_bone_names, vec!["bone1".to_string()]);
    assert!(!doc.complete);
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "vmd.track.duplicate-name"));
}

#[test]
fn expression_weight_out_of_range_is_malformed() {
    let mut builder = VmdBuilder::new();
    builder.expressions[0].weight = 1.5;
    let error = import_vmd(&builder.encode(), BuildMode::SoftPreview).expect_err("bad weight");
    assert_eq!(error.code, VmdErrorCode::MalformedSegment);
}

#[test]
fn decodes_mmd_names_without_replacing_invalid_bytes() {
    let mut bytes = VmdBuilder::new().encode();
    bytes[54..69].fill(0);
    bytes[54..62].copy_from_slice(&[0x83, 0x5a, 0x83, 0x93, 0x83, 0x5e, 0x81, 0x5b]);
    let doc = import_vmd(&bytes, BuildMode::Strict).unwrap();
    assert_eq!(doc.bone_keyframes[0].name, "センター");
    bytes[55] = 0;
    let err = import_vmd(&bytes, BuildMode::SoftPreview).unwrap_err();
    assert_eq!(err.code, VmdErrorCode::MalformedSegment);
}

#[test]
fn trailing_blocks_are_retained_as_unevaluated() {
    let mut builder = VmdBuilder::new();
    builder.trailing = vec![0xde, 0xad, 0xbe, 0xef];
    let doc = import_vmd(&builder.encode(), BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.trailing_bytes, 4);
    let names: Vec<&str> = doc.losses.unevaluated.iter().map(|section| section.name.as_str()).collect();
    assert!(names.contains(&"companion_extra"));
    assert!(names.contains(&"physics"));
    assert!(names.contains(&"camera_host"));
}

#[test]
fn tracks_bind_to_target_names_without_overwriting_the_target_model() {
    let doc = import_vmd(&VmdBuilder::new().encode(), BuildMode::SoftPreview).expect("imports");

    // Both roles resolve against the synthetic target skeleton/morph names.
    let matched = doc.bind_targets(&["bone1".to_string()], &["eye".to_string()]);
    assert_eq!(matched.bones.matched, vec![(0, 0)]);
    assert_eq!(matched.morphs.matched, vec![(0, 0)]);
    assert!(matched.bones.conflicts.is_empty());
    assert!(matched.morphs.conflicts.is_empty());

    // A missing bone name is a conflict on the bone role; the morph role still
    // binds, and the target model is never overwritten by a fallback match.
    let partial = doc.bind_targets(&["toe".to_string()], &["eye".to_string()]);
    assert!(partial.bones.matched.is_empty());
    assert_eq!(partial.bones.conflicts.len(), 1);
    assert_eq!(partial.bones.conflicts[0].code, "motion.missing-target");
    assert_eq!(partial.morphs.matched, vec![(0, 0)]);
}

