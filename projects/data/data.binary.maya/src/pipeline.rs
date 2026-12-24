//! Maya carrier probe and ASCII scene import.
//!
//! The ASCII reader extracts the node graph, parent/name records, attribute
//! connections and file-texture paths. Mesh vertex arrays, skin weights, joints
//! and animation curves are deferred and listed in the loss report. The binary
//! `.mb` reverse format is recognized but rejected with a deterministic
//! unsupported-version diagnostic; it is never fake-parsed.

use data_binary_asset::{AssetCode, AssetError, AxisFrame, BuildMode, LossEntry, LossReport, SourceMapping, UnevaluatedSection, normalize_uri};

use crate::ascii::{split_statements, tokenize};
use crate::model::{MayaConnection, MayaDocument, MayaKind, MayaMeshRecord, MayaNode, MayaTexture, MayaTransform};

const PREFIX: &str = "maya";

/// Probe the carrier without parsing the scene graph.
pub fn probe(bytes: &[u8]) -> Result<MayaKind, AssetError> {
    // The ASCII carrier begins with a fixed plain-ASCII header; match it on the
    // raw bytes first so a later non-UTF8 name/path cannot push the whole scene
    // into the binary branch.
    const ASCII_PREFIX: &[u8] = b"//Maya ASCII";
    if bytes.starts_with(ASCII_PREFIX) {
        return Ok(MayaKind::Ascii);
    }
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

/// Drop full-line `//` comments so a comment header cannot glue onto the
/// following statement when the header line has no statement separator.
fn strip_comment_lines(text: &str) -> String {
    text.lines()
        .filter(|line| !line.trim_start().starts_with("//"))
        .collect::<Vec<_>>()
        .join("\n")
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

fn parse_ascii(text: &str, mode: BuildMode) -> Result<MayaDocument, AssetError> {
    let version = parse_version(text);
    let cleaned = strip_comment_lines(text);
    let statements = split_statements(&cleaned);
    let mut nodes: Vec<MayaNode> = Vec::new();
    let mut textures: Vec<MayaTexture> = Vec::new();
    let mut connections: Vec<MayaConnection> = Vec::new();
    let mut soft: Vec<LossEntry> = Vec::new();

    // First pass: node graph, connections and file textures.
    for statement in &statements {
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

    let name_index: std::collections::BTreeMap<String, usize> =
        nodes.iter().map(|node| (node.name.clone(), node.index as usize)).collect();

    // Second pass: attribute assignments on the nodes resolved above.
    for statement in &statements {
        let tokens = tokenize(statement);
        if tokens.first().map(String::as_str) != Some("setAttr") {
            continue;
        }
        let Some(target) = tokens.get(1).map(|t| strip_quotes(t)) else {
            continue;
        };
        let Some((node_name, attr)) = target.rsplit_once('.') else {
            soft.push(LossEntry {
                code: AssetCode::MalformedSegment.tail().to_string(),
                message: "setAttr target has no `node.attribute` shape".to_string(),
                segment: Some("setAttr".to_string()),
                resource_uri: Some(target),
                soft: true,
            });
            continue;
        };
        let Some(&node_idx) = name_index.get(node_name) else {
            soft.push(LossEntry {
                code: AssetCode::UnknownSegment.tail().to_string(),
                message: format!("setAttr references unknown node `{node_name}`"),
                segment: Some("setAttr".to_string()),
                resource_uri: Some(node_name.to_string()),
                soft: true,
            });
            continue;
        };
        let numbers = numeric_values(&tokens[2..]);
        apply_attr(&mut nodes[node_idx], attr, &numbers, mode, &mut soft)?;
    }

    // Resolve material references through shading connections.
    let material_nodes: Vec<usize> = nodes
        .iter()
        .filter(|node| matches!(node.kind.as_str(), "shadingEngine" | "lambert" | "blinn" | "phong"))
        .map(|node| node.index as usize)
        .collect();
    let mesh_nodes: Vec<usize> = nodes.iter().filter(|node| node.kind == "mesh").map(|node| node.index as usize).collect();
    for connection in &connections {
        let Some((source_name, _)) = connection.source.rsplit_once('.') else { continue };
        let Some((dest_name, _)) = connection.destination.rsplit_once('.') else { continue };
        let Some(&src) = name_index.get(source_name) else { continue };
        let Some(&dst) = name_index.get(dest_name) else { continue };
        if material_nodes.contains(&src) && mesh_nodes.contains(&dst) {
            nodes[dst].material_refs.push(src as i64);
        }
    }

    let mut unevaluated = vec![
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
        UnevaluatedSection {
            name: "material-shading".to_string(),
            declared_count: material_nodes.len() as i64,
            reason: "shader node trees and texture mixes are not evaluated in this stage".to_string(),
        },
    ];
    let mesh_count = nodes.iter().filter(|node| node.mesh.is_some()).count();
    if mesh_count == 0 {
        unevaluated.push(UnevaluatedSection {
            name: "mesh-vertices".to_string(),
            declared_count: mesh_nodes.len() as i64,
            reason: "mesh vertex/face arrays carried by setAttr were not present in this scene".to_string(),
        });
    }

    let losses = LossReport { soft_entries: soft, fatal_entries: Vec::new(), unevaluated, undecodable_formats: Vec::new() };

    if mode == BuildMode::Strict && !losses.soft_entries.is_empty() {
        return Err(AssetError::fatal(PREFIX, AssetCode::StrictRejected, "strict mode rejects a scene with unresolved setAttr targets"));
    }

    let mapping = SourceMapping {
        objects: nodes.iter().map(|n| n.index).collect(),
        meshes: mesh_nodes.iter().map(|&x| x as i64).collect(),
        materials: material_nodes.iter().map(|&x| x as i64).collect(),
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

fn strip_quotes(token: &str) -> String {
    token.trim_matches('"').to_string()
}

/// Collect numeric attribute values, skipping `-type`/`-size` flags and their arguments.
fn numeric_values(tokens: &[String]) -> Vec<f32> {
    let mut values = Vec::new();
    let mut skip = false;
    for token in tokens {
        if skip {
            skip = false;
            continue;
        }
        if token == "-type" || token == "-size" {
            skip = true;
            continue;
        }
        if let Ok(value) = token.parse::<f32>() {
            values.push(value);
        }
    }
    values
}

fn apply_attr(
    node: &mut MayaNode,
    attr: &str,
    numbers: &[f32],
    mode: BuildMode,
    soft: &mut Vec<LossEntry>,
) -> Result<(), AssetError> {
    match attr {
        "vrts" | "v" | "pointPositions" | "points" => {
            if numbers.len() % 3 != 0 {
                return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("vertex attribute `{attr}` carries {} numbers, not a multiple of three", numbers.len()))
                    .at_segment("mesh"));
            }
            let vertices: Vec<[f32; 3]> = numbers.chunks(3).map(|c| [c[0], c[1], c[2]]).collect();
            let mesh = node.mesh.get_or_insert_with(MayaMeshRecord::default);
            mesh.vertices = vertices;
        }
        "f" | "faces" | "fc" | "face" => {
            let vertex_count = node.mesh.as_ref().map(|m| m.vertices.len()).unwrap_or(0);
            let indices: Vec<i64> = numbers.iter().map(|n| *n as i64).collect();
            let mut faces = Vec::new();
            for chunk in indices.chunks(4) {
                for &idx in chunk {
                    if idx < 0 || idx as usize >= vertex_count {
                        return Err(AssetError::fatal(PREFIX, AssetCode::IndexOutOfRange, format!("face vertex index {idx} is outside the vertex table ({vertex_count})"))
                            .at_segment("mesh"));
                    }
                }
                faces.push(chunk.to_vec());
            }
            let mesh = node.mesh.get_or_insert_with(MayaMeshRecord::default);
            mesh.faces = faces;
        }
        "translate" | "translation" | "translateX" => {
            let transform = node.transform.get_or_insert_with(MayaTransform::default);
            transform.translation = vec3(numbers);
        }
        "rotate" | "rotation" => {
            let transform = node.transform.get_or_insert_with(MayaTransform::default);
            transform.rotation = vec3(numbers);
        }
        "scale" => {
            let transform = node.transform.get_or_insert_with(MayaTransform::default);
            transform.scale = vec3(numbers);
        }
        other => {
            soft.push(LossEntry {
                code: AssetCode::UnknownSegment.tail().to_string(),
                message: format!("setAttr attribute `{other}` is not evaluated in this stage"),
                segment: Some("setAttr".to_string()),
                resource_uri: Some(other.to_string()),
                soft: true,
            });
            let _ = mode;
        }
    }
    Ok(())
}

fn vec3(numbers: &[f32]) -> Option<[f32; 3]> {
    if numbers.len() >= 3 { Some([numbers[0], numbers[1], numbers[2]]) } else { None }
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
    MayaNode { index, kind, name, parent, ..MayaNode::default() }
}

fn flag_value(tokens: &[String], flag: &str) -> Option<String> {
    let position = tokens.iter().position(|token| token == flag)?;
    tokens.get(position + 1).cloned()
}
