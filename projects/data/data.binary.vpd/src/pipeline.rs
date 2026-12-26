//! The staged VPD companion import pipeline.
//!
//! 1. [`probe`] recognizes the `Vocaloid Pose Data file` signature line.
//! 2. [`import_vpd`] reads the bone and expression poses, retaining them as
//!    standalone source data, and publishes the companion document only after
//!    every layout and bound check has passed.

use std::collections::BTreeSet;

use data_binary_pmx::{BuildMode, LossEntry, LossReport};

use crate::error::{ErrorDisposition, VpdError, VpdErrorCode};
use crate::model::{
    BonePose, ExpressionPose, VpdDocument, VpdHeader, VpdMapping, unevaluated_sections,
};

const SIGNATURE: &str = "Vocaloid Pose Data file";

fn source_text(bytes: &[u8]) -> Result<std::borrow::Cow<'_, str>, VpdError> {
    let bytes = bytes.strip_prefix(b"\xef\xbb\xbf").unwrap_or(bytes);
    if let Ok(text) = std::str::from_utf8(bytes) { return Ok(text.into()); }
    encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(bytes)
        .ok_or_else(|| VpdError::fatal(VpdErrorCode::MalformedSegment, "VPD is neither UTF-8 nor Shift JIS"))
}

fn content_lines(text: &str) -> impl Iterator<Item = &str> {
    text.lines().map(|line| line.split_once("//").map_or(line, |(code, _)| code).trim()).filter(|line| !line.is_empty())
}

fn split_lines(text: &str) -> Vec<&str> {
    text.split('\n').map(|line| line.trim_end_matches('\r')).collect()
}

/// Stage 1: recognize the signature line.
pub fn probe(bytes: &[u8]) -> Result<VpdHeader, VpdError> {
    let text = source_text(bytes)?;
    let lines = split_lines(&text);
    let Some(first) = lines.first() else {
        return Err(VpdError::fatal(VpdErrorCode::Truncated, "source has no lines").at_line(1));
    };
    if first.trim() != SIGNATURE {
        return Err(VpdError::fatal(VpdErrorCode::MagicMismatch, "leading line is not the VPD signature").at_line(1));
    }
    let model_name = lines
        .get(1)
        .map(|line| line.trim().to_string())
        .unwrap_or_default();
    Ok(VpdHeader { model_names: vec![model_name] })
}

fn parse_float(token: &str, line: u32, segment: &str) -> Result<f32, VpdError> {
    token
        .trim()
        .parse::<f32>()
        .map_err(|_| VpdError::fatal(VpdErrorCode::MalformedSegment, "numeric field is not a valid float")
            .at_segment(segment)
            .at_line(line)
            .with_context("token", token.trim().to_string()))
}

/// One-shot: read the full VPD snapshot and publish the neutral companion
/// document. The document never overwrites a target model; it only carries the
/// retained poses as standalone source data.
pub fn import_vpd(bytes: &[u8], mode: BuildMode) -> Result<VpdDocument, VpdError> {
    let _probe = probe(bytes)?;
    let text = source_text(bytes)?;
    // MMD writes a model name and declared bone count followed by BoneN blocks.
    let normalized = if content_lines(&text).nth(2).is_some_and(|line| line.ends_with(';')) {
        Some(normalize_mmd_blocks(&text)?)
    } else { None };
    let lines = split_lines(normalized.as_deref().unwrap_or(&text));

    let mut diagnostics: Vec<VpdError> = Vec::new();
    let mut seen_bones: BTreeSet<String> = BTreeSet::new();
    let mut duplicate_bone_names: Vec<String> = Vec::new();

    let mut model_names: Vec<String> = Vec::new();
    let mut bone_poses: Vec<BonePose> = Vec::new();
    let mut expression_poses: Vec<ExpressionPose> = Vec::new();

    let mut line_index = 0usize;
    let mut source_file = 0u32;
    while line_index < lines.len() {
        let line = lines[line_index].trim();
        if line.is_empty() {
            line_index += 1;
            continue;
        }
        if line != SIGNATURE {
            return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "expected a VPD signature line")
                .at_segment("header")
                .at_line((line_index + 1) as u32));
        }
        line_index += 1;
        let Some(name_line) = lines.get(line_index) else {
            return Err(VpdError::fatal(VpdErrorCode::Truncated, "segment ends before the model name")
                .at_segment("header")
                .at_line((line_index + 1) as u32));
        };
        model_names.push(name_line.trim().to_string());
        line_index += 1;

        while line_index < lines.len() {
            let name_line = lines[line_index].trim();
            if name_line.is_empty() {
                line_index += 1;
                continue;
            }
            if name_line == SIGNATURE {
                break;
            }
            let Some(value_line) = lines.get(line_index + 1) else {
                return Err(VpdError::fatal(VpdErrorCode::Truncated, "pose record ends before its value line")
                    .at_segment("pose")
                    .at_line((line_index + 1) as u32));
            };
            if value_line.trim().is_empty() {
                return Err(VpdError::fatal(VpdErrorCode::Truncated, "pose record has an empty value line")
                    .at_segment("pose")
                    .at_line((line_index + 2) as u32));
            }
            let values: Result<Vec<f32>, VpdError> = value_line
                .split(',')
                .map(|token| parse_float(token, (line_index + 2) as u32, "pose"))
                .collect();
            let values = values?;
            match values.len() {
                7 => {
                    let position = [values[0], values[1], values[2]];
                    let rotation = [values[3], values[4], values[5], values[6]];
                    if !seen_bones.insert(name_line.to_string()) {
                        duplicate_bone_names.push(name_line.to_string());
                        diagnostics.push(
                            VpdError::soft(VpdErrorCode::DuplicateName, "bone name reused by another pose")
                                .at_segment("pose")
                                .at_index(bone_poses.len() as i64)
                                .with_context("name", name_line.to_string()),
                        );
                    }
                    bone_poses.push(BonePose {
                        source_index: bone_poses.len() as u32,
                        source_file,
                        name: name_line.to_string(),
                        position,
                        rotation,
                    });
                }
                1 => {
                    let weight = values[0];
                    if !(0.0..=1.0).contains(&weight) {
                        return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "expression weight outside 0..=1")
                            .at_segment("pose")
                            .at_index(expression_poses.len() as i64));
                    }
                    expression_poses.push(ExpressionPose {
                        source_index: expression_poses.len() as u32,
                        source_file,
                        name: name_line.to_string(),
                        weight,
                    });
                }
                other => {
                    return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, format!("pose value line carries {other} fields; expected 7 (bone) or 1 (expression)"))
                        .at_segment("pose")
                        .at_line((line_index + 2) as u32));
                }
            }
            line_index += 2;
        }
        source_file += 1;
    }

    let loss = build_loss(&diagnostics);
    if mode == BuildMode::Strict && (!loss.fatal_entries.is_empty() || !loss.soft_entries.is_empty()) {
        return Err(VpdError::fatal(VpdErrorCode::StrictRejected, "strict mode rejects a document with duplicate or unsupported poses"));
    }

    let mapping = VpdMapping {
        bone_poses: bone_poses.iter().map(|pose| pose.source_index).collect(),
        expression_poses: expression_poses.iter().map(|pose| pose.source_index).collect(),
    };
    let complete = mode == BuildMode::Strict || loss.soft_entries.is_empty();

    Ok(VpdDocument {
        header: VpdHeader { model_names },
        bone_poses,
        expression_poses,
        duplicate_bone_names,
        mapping,
        losses: loss,
        complete,
    })
}

fn build_loss(diagnostics: &[VpdError]) -> LossReport {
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
        unevaluated: unevaluated_sections(),
        undecodable_formats: Vec::new(),
    }
}

fn normalize_mmd_blocks(text: &str) -> Result<String, VpdError> {
    let mut lines = content_lines(text);
    let signature = lines.next().unwrap_or_default();
    let model = lines.next().unwrap_or_default().trim_end_matches(';').trim();
    let count = lines.next().and_then(|line| line.strip_suffix(';')).and_then(|line| line.trim().parse::<usize>().ok())
        .ok_or_else(|| VpdError::fatal(VpdErrorCode::MalformedSegment, "invalid VPD bone count"))?;
    let mut normalized = format!("{signature}\n{model}\n");
    let mut bones = 0;
    while let Some(header) = lines.next() {
        let Some((tag, name)) = header.split_once('{') else {
            return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "expected a VPD pose block"));
        };
        let valid_tag = |prefix| tag.trim().strip_prefix(prefix).is_some_and(|index| !index.is_empty() && index.bytes().all(|byte| byte.is_ascii_digit()));
        let bone = valid_tag("Bone");
        if (!bone && !valid_tag("Morph")) || name.trim().is_empty() {
            return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "VPD block needs a bone or morph index and name"));
        }
        let first = lines.next().and_then(|line| line.strip_suffix(';')).ok_or_else(|| VpdError::fatal(VpdErrorCode::Truncated, "VPD block has no terminated value"))?;
        normalized.push_str(name.trim());
        normalized.push('\n');
        normalized.push_str(first);
        if bone {
            bones += 1;
            if first.split(',').count() != 3 { return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "VPD position needs three values")); }
            let rotation = lines.next().and_then(|line| line.strip_suffix(';')).ok_or_else(|| VpdError::fatal(VpdErrorCode::Truncated, "VPD bone block has no terminated rotation"))?;
            if rotation.split(',').count() != 4 { return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "VPD rotation needs four values")); }
            normalized.push(',');
            normalized.push_str(rotation);
        } else if first.split(',').count() != 1 {
            return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "VPD morph weight needs one value"));
        }
        normalized.push('\n');
        if lines.next() != Some("}") { return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "VPD block has no closing brace")); }
    }
    if bones != count { return Err(VpdError::fatal(VpdErrorCode::MalformedSegment, "VPD bone count does not match its blocks")); }
    Ok(normalized)
}
