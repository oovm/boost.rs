//! The staged VMD companion import pipeline.
//!
//! 1. [`probe`] — signature, version tag and header recognition.
//! 2. [`import_vmd`] — read bone, expression and camera keyframes, retain the
//!    interpolation curves, and publish the companion document only after every
//!    bound and budget check has passed.

use std::collections::BTreeSet;

use data_binary_core::BudgetTracker;
use data_binary_pmx::{BuildMode, LossEntry, LossReport};

use crate::error::{ErrorDisposition, VmdError, VmdErrorCode};
use crate::model::{
    BoneKeyframe, CameraKeyframe, ExpressionKeyframe, VmdDocument, VmdHeader, VmdMapping,
    unevaluated_sections,
};
use crate::reader::{NeverCancel, Reader};

const SIGNATURE_LEN: usize = 30;
const NAME_LEN: usize = 20;
const BONE_NAME_LEN: usize = 15;
const EXPRESSION_NAME_LEN: usize = 15;
const BONE_INTERP_LEN: usize = 64;
const CAMERA_INTERP_LEN: usize = 24;

fn version_tag(bytes: &[u8]) -> Option<&'static str> {
    match &bytes[21..25] {
        b"0001" => Some("0001"),
        b"0002" => Some("0002"),
        _ => None,
    }
}

/// Stage 1: recognize the signature, version tag and header.
pub fn probe(bytes: &[u8]) -> Result<VmdHeader, VmdError> {
    if bytes.len() < SIGNATURE_LEN + NAME_LEN {
        return Err(VmdError::fatal(VmdErrorCode::Truncated, "source is shorter than the VMD header").at_offset(0));
    }
    let signature = &bytes[..SIGNATURE_LEN];
    if &signature[..21] != b"Vocaloid Motion Data " {
        return Err(VmdError::fatal(VmdErrorCode::MagicMismatch, "leading bytes are not a VMD signature").at_offset(0));
    }
    let tag = version_tag(signature)
        .ok_or_else(|| VmdError::fatal(VmdErrorCode::UnsupportedVersion, "unrecognized VMD version tag").at_offset(21))?;
    let model_name = String::from_utf8_lossy(trim_nul(&bytes[SIGNATURE_LEN..SIGNATURE_LEN + NAME_LEN])).into_owned();
    Ok(VmdHeader { version_tag: tag.to_string(), model_name })
}

fn trim_nul(bytes: &[u8]) -> &[u8] {
    match bytes.iter().position(|&byte| byte == 0) {
        Some(end) => &bytes[..end],
        None => bytes,
    }
}

/// One-shot: read the full VMD snapshot and publish the neutral companion
/// document. The document never overwrites a target model; it only carries the
/// retained tracks as standalone source data.
pub fn import_vmd(bytes: &[u8], mode: BuildMode) -> Result<VmdDocument, VmdError> {
    let header = probe(bytes)?;
    let budget = BudgetTracker::default();
    let mut reader = Reader::new(bytes, budget, &NeverCancel);
    reader.skip(SIGNATURE_LEN)?;
    reader.skip(NAME_LEN)?;

    let mut diagnostics: Vec<VmdError> = Vec::new();
    let mut seen_bones = BTreeSet::new();
    let mut duplicate_bone_names: Vec<String> = Vec::new();
    let mut seen_expressions = BTreeSet::new();
    let mut duplicate_expression_names: Vec<String> = Vec::new();

    // Bone motion block.
    let bone_count = reader.i32()?;
    if bone_count < 0 || bone_count as usize > reader.remaining() / 111 {
        return Err(VmdError::fatal(VmdErrorCode::MalformedSegment, "bone keyframe count exceeds input").at_segment("bone"));
    }
    let mut bone_keyframes = Vec::with_capacity(bone_count as usize);
    for source in 0..bone_count {
        let name = reader.fixed_string(BONE_NAME_LEN)?;
        let frame = reader.i32()?;
        if frame < 0 {
            return Err(VmdError::fatal(VmdErrorCode::MalformedSegment, "negative frame number")
                .at_segment("bone")
                .at_index(source as i64));
        }
        let position = reader.vec3()?;
        let rotation = reader.vec4()?;
        let interpolation = reader.fixed_bytes::<BONE_INTERP_LEN>()?;
        if !seen_bones.insert((name.clone(), frame)) {
            if !duplicate_bone_names.contains(&name) { duplicate_bone_names.push(name.clone()); }
            diagnostics.push(
                VmdError::soft(VmdErrorCode::DuplicateName, "two bone keys use the same name and frame")
                    .at_segment("bone")
                    .at_index(source as i64)
                    .with_context("name", name.clone()),
            );
        }
        bone_keyframes.push(BoneKeyframe {
            source_index: source as u32,
            name,
            frame,
            position,
            rotation,
            interpolation,
        });
    }

    // Expression motion block.
    let expression_count = reader.i32()?;
    if expression_count < 0 || expression_count as usize > reader.remaining() / 23 {
        return Err(VmdError::fatal(VmdErrorCode::MalformedSegment, "expression keyframe count exceeds input").at_segment("expression"));
    }
    let mut expression_keyframes = Vec::with_capacity(expression_count as usize);
    for source in 0..expression_count {
        let name = reader.fixed_string(EXPRESSION_NAME_LEN)?;
        let frame = reader.i32()?;
        if frame < 0 {
            return Err(VmdError::fatal(VmdErrorCode::MalformedSegment, "negative frame number")
                .at_segment("expression")
                .at_index(source as i64));
        }
        let weight = reader.f32()?;
        if !(0.0..=1.0).contains(&weight) {
            return Err(VmdError::fatal(VmdErrorCode::MalformedSegment, "expression weight outside 0..=1")
                .at_segment("expression")
                .at_index(source as i64));
        }
        if !seen_expressions.insert((name.clone(), frame)) {
            if !duplicate_expression_names.contains(&name) { duplicate_expression_names.push(name.clone()); }
            diagnostics.push(
                VmdError::soft(VmdErrorCode::DuplicateName, "two expression keys use the same name and frame")
                    .at_segment("expression")
                    .at_index(source as i64)
                    .with_context("name", name.clone()),
            );
        }
        expression_keyframes.push(ExpressionKeyframe { source_index: source as u32, name, frame, weight });
    }

    // Camera motion block.
    let camera_count = reader.i32()?;
    if camera_count < 0 || camera_count as usize > reader.remaining() / 61 {
        return Err(VmdError::fatal(VmdErrorCode::MalformedSegment, "camera keyframe count exceeds input").at_segment("camera"));
    }
    let mut camera_keyframes = Vec::with_capacity(camera_count as usize);
    for source in 0..camera_count {
        let frame = reader.i32()?;
        if frame < 0 {
            return Err(VmdError::fatal(VmdErrorCode::MalformedSegment, "negative frame number")
                .at_segment("camera")
                .at_index(source as i64));
        }
        let position = reader.vec3()?;
        let rotation = reader.vec3()?;
        let distance = reader.f32()?;
        let fov = reader.f32()?;
        let perspective = reader.u8()? != 0;
        let interpolation = reader.fixed_bytes::<CAMERA_INTERP_LEN>()?;
        camera_keyframes.push(CameraKeyframe {
            source_index: source as u32,
            frame,
            position,
            rotation,
            distance,
            fov,
            perspective,
            interpolation,
        });
    }

    let trailing_bytes = reader.remaining() as u64;
    let loss = build_loss(&diagnostics, trailing_bytes);
    if mode == BuildMode::Strict && (!loss.fatal_entries.is_empty() || !loss.soft_entries.is_empty()) {
        return Err(VmdError::fatal(VmdErrorCode::StrictRejected, "strict mode rejects a document with duplicate or unsupported tracks"));
    }

    let mapping = VmdMapping {
        bone_keyframes: bone_keyframes.iter().map(|k| k.source_index).collect(),
        expression_keyframes: expression_keyframes.iter().map(|k| k.source_index).collect(),
        camera_keyframes: camera_keyframes.iter().map(|k| k.source_index).collect(),
    };
    let complete = mode == BuildMode::Strict || loss.soft_entries.is_empty();

    Ok(VmdDocument {
        header,
        bone_keyframes,
        expression_keyframes,
        camera_keyframes,
        duplicate_bone_names,
        duplicate_expression_names,
        mapping,
        losses: loss,
        complete,
        trailing_bytes,
    })
}

fn build_loss(diagnostics: &[VmdError], trailing_bytes: u64) -> LossReport {
    let mut soft_entries: Vec<LossEntry> = Vec::new();
    let mut fatal_entries: Vec<LossEntry> = Vec::new();
    for diagnostic in diagnostics {
        let entry = LossEntry {
            code: diagnostic.code.as_str().to_string(),
            message: diagnostic.message.clone(),
            segment: diagnostic.segment.clone(),
            resource_uri: None,
            soft: diagnostic.disposition == ErrorDisposition::Soft,
        };
        if entry.soft {
            soft_entries.push(entry);
        } else {
            fatal_entries.push(entry);
        }
    }

    LossReport {
        soft_entries,
        fatal_entries,
        unevaluated: unevaluated_sections(trailing_bytes),
        undecodable_formats: Vec::new(),
    }
}
