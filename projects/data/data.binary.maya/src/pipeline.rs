//! Maya carrier probe and ASCII scene import.
//!
//! The ASCII reader extracts the node graph, parent/name records, attribute
//! connections and file-texture paths. Mesh vertex arrays, skin weights, joints
//! and animation curves are deferred and listed in the loss report. The binary
//! `.mb` reverse format is recognized but rejected with a deterministic
//! unsupported-version diagnostic; it is never fake-parsed.

use data_binary_asset::{AssetCode, AssetError, AxisFrame, BuildMode, LossReport, SourceMapping, UnevaluatedSection, normalize_uri};

use crate::ascii::{split_statements, tokenize};
use crate::model::{MayaConnection, MayaDocument, MayaKind, MayaNode, MayaTexture};

const PREFIX: &str = "maya";

/// Probe the carrier without parsing the scene graph.
pub fn probe(bytes: &[u8]) -> Result<MayaKind, AssetError> {
    let Ok(text) = std::str::from_utf8(bytes) else {
        return probe_binary(bytes);
    };
    let trimmed = text.trim_start();
    if trimmed.starts_with("//Maya ASCII") {
        return Ok(MayaKind::Ascii);
    }
    if text.chars().any(|c| c == '\0') {
        return probe_binary(bytes);
    }
    Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "bytes are neither a Maya ASCII scene nor a Maya binary file").at_offset(0))
}

fn probe_binary(bytes: &[u8]) -> Result<MayaKind, AssetError> {
    // Maya `.mb` is a proprietary reverse-engineered binary container. This
    // stage only identifies the binary carrier; structure/version evaluation
    // is deferred and must not be faked.
    let has_nul = bytes.contains(&0);
    if has_nul || bytes.len() > 4 {
        Ok(MayaKind::Binary)
    } else {
        Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "bytes are not a recognizable Maya carrier").at_offset(0))
    }
}

fn parse_version(text: &str) -> String {
    let header = text.lines().find(|line| line.contains("Maya ASCII")).unwrap_or_default();
    header.chars().filter(|c| c.is_ascii_digit()).collect()
}

/// Import one Maya scene from in-memory bytes.
///
/// Returns a deterministic `UnsupportedVersion` diagnostic for a `.mb` binary;
/// only the ASCII carrier is parsed into a document.
pub fn import_maya(bytes: &[u8], mode: BuildMode) -> Result<MayaDocument, AssetError> {
    let kind = probe(bytes)?;
    match kind {
        MayaKind::Binary => Err(AssetError::fatal(PREFIX, AssetCode::UnsupportedVersion, "Maya `.mb` binary reverse format is not evaluable in this stage; deterministic diagnostic only")
            .at_segment("carrier")),
        MayaKind::Ascii => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| AssetError::fatal(PREFIX, AssetCode::EncodingInvalid, "ASCII scene is not valid UTF-8").at_offset(0))?;
            parse_ascii(text, mode)
        }
    }
}

fn parse_ascii(text: &str, _mode: BuildMode) -> Result<MayaDocument, AssetError> {
    let version = parse_version(text);
    let mut nodes: Vec<MayaNode> = Vec::new();
    let mut textures: Vec<MayaTexture> = Vec::new();
    let mut connections: Vec<MayaConnection> = Vec::new();

    for statement in split_statements(text) {
        let tokens = tokenize(statement);
        if tokens.is_empty() {
            continue;
        }
        match tokens[0].as_str() {
            "createNode" => {
                let index = nodes.len() as i64;
                nodes.push(parse_create_node(&tokens, index));
            }
            "connectAttr" => {
                if tokens.len() >= 3 {
                    connections.push(MayaConnection { source: tokens[1].clone(), destination: tokens[2].clone() });
                }
            }
            "file" => {
                if let Some(path) = flag_value(&tokens, "-name") {
                    let normalized = normalize_uri(PREFIX, &path)?;
                    textures.push(MayaTexture { index: textures.len() as i64, stored_path: path, normalized_uri: normalized });
                }
            }
            _ => {}
        }
    }

    let mut mesh_nodes = Vec::new();
    let mut material_nodes = Vec::new();
    for node in &nodes {
        match node.kind.as_str() {
            "mesh" => mesh_nodes.push(node.index),
            "shadingEngine" | "lambert" | "blinn" | "phong" => material_nodes.push(node.index),
            _ => {}
        }
    }

    let unevaluated = vec![
        UnevaluatedSection {
            name: "mesh-vertices".to_string(),
            declared_count: mesh_nodes.len() as i64,
            reason: "mesh vertex/normal/UV arrays carried by `setAttr` point/vertices attributes are not field-level extracted in this stage".to_string(),
        },
        UnevaluatedSection {
            name: "skeleton".to_string(),
            declared_count: -1,
            reason: "joints, IK handles and bind poses are not evaluated in this static stage".to_string(),
        },
        UnevaluatedSection {
            name: "skin".to_string(),
            declared_count: -1,
            reason: "skinCluster bindings and weights are not evaluated in this static stage".to_string(),
        },
        UnevaluatedSection {
            name: "animation".to_string(),
            declared_count: -1,
            reason: "animation curves and time-based playback are not evaluated in this static stage".to_string(),
        },
    ];

    let losses = LossReport {
        soft_entries: Vec::new(),
        fatal_entries: Vec::new(),
        unevaluated,
        undecodable_formats: Vec::new(),
    };

    let mapping = SourceMapping {
        objects: nodes.iter().map(|n| n.index).collect(),
        meshes: mesh_nodes,
        materials: material_nodes,
        textures: textures.iter().map(|t| t.index).collect(),
        bones: Vec::new(),
    };

    Ok(MayaDocument {
        kind: MayaKind::Ascii,
        version,
        nodes,
        textures,
        connections,
        mapping,
        axis: AxisFrame {
            source_note: "单位与坐标轴由 Maya 场景单位设置与节点声明；本阶段不做二次换算".to_string(),
            ..AxisFrame::default()
        },
        losses,
    })
}

fn parse_create_node(tokens: &[String], index: i64) -> MayaNode {
    let kind = tokens.get(1).cloned().unwrap_or_default();
    let mut name = String::new();
    let mut parent: Option<String> = None;
    let mut cursor = 2;
    while cursor < tokens.len() {
        match tokens[cursor].as_str() {
            "-name" | "-n" => {
                name = tokens.get(cursor + 1).cloned().unwrap_or_default();
                cursor += 2;
            }
            "-parent" | "-p" => {
                parent = tokens.get(cursor + 1).cloned();
                cursor += 2;
            }
            _ => cursor += 1,
        }
    }
    MayaNode { index, kind, name, parent }
}

fn flag_value(tokens: &[String], flag: &str) -> Option<String> {
    let position = tokens.iter().position(|token| token == flag)?;
    tokens.get(position + 1).cloned()
}
