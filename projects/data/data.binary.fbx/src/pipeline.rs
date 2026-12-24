//! The staged import pipeline:
//!
//! 1. [`probe`] — signature, version and header recognition.
//! 2. [`build_manifest`] — dependency list and declared counts.
//! 3. [`resolve_plan`] — resolve resources against the resolver.
//! 4. [`build_loss`] — loss and unevaluated report.
//! 5. [`build_document`] — construct the neutral document, published only on
//!    full success.

use std::collections::{BTreeMap, BTreeSet};

use data_binary_core::BudgetTracker;

use crate::ascii::{parse_ascii_tree, probe_ascii};
use crate::binary::{probe_binary, BinaryReader, BINARY_MAGIC, VERSION_OFFSET, FbxNode, FbxValue, NeverCancel};
use crate::error::{FbxError, FbxErrorCode};
use crate::model::*;
use crate::resolve::{find_cycle, normalize_uri, resolve_disambiguated, MemoryResolver, ResourceResolver};

/// Binary FBX versions this static stage can evaluate.
const SUPPORTED_BINARY_VERSIONS: [u32; 6] = [7000, 7100, 7200, 7300, 7400, 7500];

/// Stage 1: recognize the signature and read the validated version.
pub fn probe(bytes: &[u8]) -> Result<Probe, FbxError> {
    if bytes.len() < 4 {
        return Err(FbxError::fatal(FbxErrorCode::Truncated, "source is shorter than any FBX header").at_offset(0));
    }
    if bytes.len() < BINARY_MAGIC.len() {
        return Err(FbxError::fatal(FbxErrorCode::Truncated, "source is shorter than the FBX binary header").at_offset(0));
    }
    if &bytes[..BINARY_MAGIC.len()] == BINARY_MAGIC {
        let version = probe_binary(bytes)?;
        if !SUPPORTED_BINARY_VERSIONS.contains(&version) {
            return Err(FbxError::fatal(FbxErrorCode::UnsupportedVersion, format!("unsupported FBX binary version {version}")).at_offset(VERSION_OFFSET as u64));
        }
        Ok(Probe {
            kind: FormatKind::Binary,
            version,
            version_partial: false,
            header_note: format!("Kaydara FBX Binary {version}"),
        })
    } else {
        let text = std::str::from_utf8(bytes)
            .map_err(|_| FbxError::fatal(FbxErrorCode::EncodingInvalid, "ASCII FBX source is not valid UTF-8").at_offset(0))?;
        let version = probe_ascii(text)?;
        let major = version / 1000;
        if major != 7 {
            return Err(FbxError::fatal(FbxErrorCode::UnsupportedVersion, format!("unsupported FBX ASCII version {version}")).at_offset(0));
        }
        Ok(Probe {
            kind: FormatKind::Ascii,
            version,
            version_partial: version == 0,
            header_note: if version == 0 { "FBX ASCII (version header absent)".to_string() } else { format!("FBX ASCII {version}") },
        })
    }
}

fn load_tree(
    bytes: &[u8],
    probe: &Probe,
    budget: BudgetTracker,
    cancel: &dyn crate::binary::Cancellation,
) -> Result<Vec<FbxNode>, FbxError> {
    match probe.kind {
        FormatKind::Binary => {
            let mut reader = BinaryReader::new(bytes, probe.version, budget, cancel);
            reader.parse_tree()
        }
        FormatKind::Ascii => {
            let text = std::str::from_utf8(bytes)
                .map_err(|_| FbxError::fatal(FbxErrorCode::EncodingInvalid, "ASCII FBX source is not valid UTF-8").at_offset(0))?;
            parse_ascii_tree(text)
        }
    }
}

fn object_id(node: &FbxNode) -> i64 {
    node.properties.first().and_then(FbxValue::as_i64).unwrap_or(-1)
}

fn object_name(node: &FbxNode) -> String {
    node.properties.get(1).and_then(FbxValue::as_str).unwrap_or_default().to_string()
}

fn array_d3(node: &FbxNode, child: &str) -> Option<[f64; 3]> {
    let values = node.child(child)?.properties.first()?.as_array_d()?;
    if values.len() >= 3 {
        Some([values[0], values[1], values[2]])
    } else {
        None
    }
}

fn array_d1(node: &FbxNode, child: &str) -> Option<f64> {
    let values = node.child(child)?.properties.first()?.as_array_d()?;
    values.first().copied()
}

fn p_record<'a>(node: &'a FbxNode, name: &str) -> Option<&'a FbxNode> {
    node.children_named("P").find(|p| p.properties.first().and_then(FbxValue::as_str) == Some(name))
}

fn p_value(p: &FbxNode) -> Option<FbxValue> {
    p.properties.iter().rev().find(|v| matches!(v, FbxValue::F64(_) | FbxValue::I32(_) | FbxValue::I64(_) | FbxValue::Bool(_))).cloned()
}

/// Deferred section classes observed in the object graph.
fn unevaluated_sections(objects: &[&FbxNode]) -> Vec<UnevaluatedSection> {
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    for node in objects {
        *counts.entry(node.name.as_str()).or_default() += 1;
    }
    let known: [(&str, &str); 10] = [
        ("LimbNode", "skeleton bone hierarchy is evaluated in the FBX skeleton/skin card"),
        ("Bone", "skeleton bone hierarchy is evaluated in the FBX skeleton/skin card"),
        ("Cluster", "skin cluster binding and weights are evaluated in the FBX skeleton/skin card"),
        ("Skin", "skin deformable binding is evaluated in the FBX skeleton/skin card"),
        ("BlendShape", "morph/deformer targets are evaluated in the deformer card"),
        ("Shape", "shape deformer targets are evaluated in the deformer card"),
        ("Constraint", "object constraints are evaluated in the constraint card"),
        ("RigidBody", "physics rigid bodies are evaluated in the physics card"),
        ("Camera", "cameras are not consumed by the static mesh stage"),
        ("Light", "lights are not consumed by the static mesh stage"),
    ];
    let mut sections = Vec::new();
    for (class, reason) in known {
        if let Some(&count) = counts.get(class) {
            sections.push(UnevaluatedSection { name: class.to_string(), declared_count: count, reason: reason.to_string() });
        }
    }
    // Animation takes are not object nodes; they are counted under the root `Takes`/`AnimationStack` records.
    sections
}

/// Collect the object and connection nodes from the generic tree.
fn split_objects<'a>(root: &'a [FbxNode]) -> (Vec<&'a FbxNode>, Vec<&'a FbxNode>, Option<&'a FbxNode>) {
    let mut objects = Vec::new();
    let mut connections = Vec::new();
    let mut global = None;
    for node in root {
        match node.name.as_str() {
            "Objects" => objects.extend(node.children.iter()),
            "Connections" => connections.extend(node.children.iter()),
            "GlobalSettings" => global = Some(node),
            _ => {}
        }
    }
    (objects, connections, global)
}

fn parse_connections(nodes: &[&FbxNode]) -> Vec<ConnectionRecord> {
    let mut edges = Vec::new();
    for node in nodes {
        if node.name != "C" {
            continue;
        }
        let link_type = node.properties.first().and_then(FbxValue::as_str).unwrap_or_default().to_string();
        let source = node.properties.get(1).and_then(FbxValue::as_i64).unwrap_or(-1);
        let destination = node.properties.get(2).and_then(FbxValue::as_i64).unwrap_or(-1);
        let property = node.properties.get(3).and_then(FbxValue::as_str).unwrap_or_default().to_string();
        edges.push(ConnectionRecord { link_type, source, destination, property });
    }
    edges
}

fn read_axis(global: Option<&FbxNode>) -> AxisSettings {
    let mut axis = AxisSettings::default();
    let Some(global) = global else { return axis };
    let Some(properties) = global.child("Properties70") else { return axis };
    let get = |name: &str| -> Option<FbxValue> { p_record(properties, name).and_then(p_value) };
    if let Some(FbxValue::F64(v)) = get("UnitScaleFactor") {
        axis.unit_scale_factor = v;
    }
    if let Some(v) = get("UpAxis") { axis.up_axis = v.as_i64(); }
    if let Some(v) = get("UpAxisSign") { axis.up_axis_sign = v.as_i64(); }
    if let Some(v) = get("FrontAxis") { axis.front_axis = v.as_i64(); }
    if let Some(v) = get("FrontAxisSign") { axis.front_axis_sign = v.as_i64(); }
    if let Some(v) = get("CoordAxis") { axis.coord_axis = v.as_i64(); }
    axis
}

/// Stage 2: walk the tree to collect texture URIs and declared counts.
pub fn build_manifest(
    bytes: &[u8],
    probe: &Probe,
    budget: BudgetTracker,
    cancel: &dyn crate::binary::Cancellation,
) -> Result<DependencyManifest, FbxError> {
    let root = load_tree(bytes, probe, budget, cancel)?;
    let (objects, connections, _global) = split_objects(&root);

    let mut model_count = 0i64;
    let mut mesh_count = 0i64;
    let mut material_count = 0i64;
    let mut texture_count = 0i64;
    let mut video_count = 0i64;
    let mut textures: Vec<String> = Vec::new();

    for node in &objects {
        match node.name.as_str() {
            "Model" => model_count += 1,
            "Geometry" => mesh_count += 1,
            "Material" => material_count += 1,
            "Texture" => {
                texture_count += 1;
                if let Some(uri) = texture_uri(node) {
                    textures.push(uri);
                }
            }
            "Video" => video_count += 1,
            _ => {}
        }
    }
    let unevaluated = unevaluated_sections(&objects);
    let _ = connections;

    Ok(DependencyManifest { textures, model_count, mesh_count, material_count, texture_count, video_count, unevaluated })
}

fn texture_uri(node: &FbxNode) -> Option<String> {
    let stored = node.child("RelativeFilename").and_then(|n| n.properties.first().and_then(FbxValue::as_str))
        .or_else(|| node.child("FileName").and_then(|n| n.properties.first().and_then(FbxValue::as_str)));
    stored.map(str::to_string)
}

/// Detect the image container hint from the stored path or embedded magic bytes.
pub fn format_hint(path: &str, embedded: Option<&[u8]>) -> String {
    if let Some(bytes) = embedded {
        if bytes.len() >= 4 && &bytes[..4] == b"\x89PNG" { return "png".to_string(); }
        if bytes.len() >= 2 && bytes[0] == 0xFF && bytes[1] == 0xD8 { return "jpeg".to_string(); }
        if bytes.len() >= 2 && &bytes[..2] == b"BM" { return "bmp".to_string(); }
        if bytes.len() >= 4 && &bytes[..4] == b"DDS " { return "dds".to_string(); }
        if bytes.len() >= 4 && &bytes[..4] == b"PSD " { return "psd".to_string(); }
    }
    let ext = path.rsplit('.').next().unwrap_or_default().to_lowercase();
    match ext.as_str() {
        "png" | "jpg" | "jpeg" | "bmp" | "tga" | "dds" | "psd" | "exr" | "tiff" | "tif" => ext,
        "" => "unknown".to_string(),
        other => other.to_string(),
    }
}

/// Whether the shared image stage is expected to decode the container hint.
fn is_decodable(hint: &str) -> bool {
    matches!(hint, "png" | "jpeg" | "jpg" | "bmp" | "tga")
}

/// Stage 3: resolve every texture URI against the resolver and detect formats.
pub fn resolve_plan(
    probe: &Probe,
    manifest: &DependencyManifest,
    resolver: &dyn ResourceResolver,
    mut budget: BudgetTracker,
    cancel: &dyn crate::binary::Cancellation,
) -> Result<ImportPlan, FbxError> {
    let mut resources = Vec::with_capacity(manifest.textures.len());
    let mut diagnostics: Vec<FbxError> = Vec::new();

    for (index, uri) in manifest.textures.iter().enumerate() {
        budget.reserve_container_member().map_err(|_| FbxError::fatal(FbxErrorCode::BudgetExceeded, "container member budget exhausted"))?;
        if cancel.is_cancelled() {
            return Err(FbxError::fatal(FbxErrorCode::Cancelled, "import cancelled by host").at_index(index as i64));
        }
        let resolved = resolve_disambiguated(resolver, uri).map_err(|error| error.at_index(index as i64))?;
        let (format, resolved_flag) = match resolved {
            Some(bytes) => (format_hint(uri, Some(bytes)), true),
            None => {
                diagnostics.push(
                    FbxError::soft(FbxErrorCode::ResourceUnavailable, "texture reference did not resolve")
                        .at_index(index as i64)
                        .with_uri(uri),
                );
                (format_hint(uri, None), false)
            }
        };
        let decodable = is_decodable(&format);
        if resolved_flag && !decodable {
            diagnostics.push(
                FbxError::soft(FbxErrorCode::UnsupportedFormat, format!("texture container `{format}` is not decoded by the shared image stage"))
                    .at_index(index as i64)
                    .with_uri(uri),
            );
        }
        resources.push(ResolvedResource { uri: uri.clone(), format, resolved: resolved_flag, decodable });
    }

    let nodes: Vec<String> = manifest.textures.clone();
    let edges: Vec<(usize, usize)> = Vec::new();
    find_cycle(&nodes, &edges).map_err(|cycle| FbxError::fatal(FbxErrorCode::ReferenceCycle, format!("reference cycle at {cycle:?}")))?;

    Ok(ImportPlan { probe: probe.clone(), manifest: manifest.clone(), resources, diagnostics })
}

/// Convenience resolver for the common in-memory byte map.
pub fn memory_resolver(map: BTreeMap<String, Vec<u8>>) -> Result<MemoryResolver, FbxError> {
    MemoryResolver::from_map(map)
}

/// Stage 4: turn plan diagnostics into the loss report.
pub fn build_loss(plan: &ImportPlan) -> LossReport {
    let mut soft_entries = Vec::new();
    let mut fatal_entries = Vec::new();
    let mut undecodable: Vec<String> = Vec::new();

    for diagnostic in &plan.diagnostics {
        let entry = LossEntry {
            code: diagnostic.code.as_str().to_string(),
            message: diagnostic.message.clone(),
            segment: diagnostic.segment.clone(),
            resource_uri: diagnostic.resource_uri.clone(),
            soft: diagnostic.disposition == crate::error::ErrorDisposition::Soft,
        };
        if entry.soft {
            soft_entries.push(entry);
        } else {
            fatal_entries.push(entry);
        }
    }
    for resource in &plan.resources {
        if resource.resolved && !resource.decodable {
            undecodable.push(format!("{}:{}", resource.uri, resource.format));
        }
    }

    LossReport { soft_entries, fatal_entries, unevaluated: plan.manifest.unevaluated.clone(), undecodable_formats: undecodable }
}

struct VideoInfo {
    name: String,
    stored_path: String,
    embedded: Option<Vec<u8>>,
}

struct Extracted {
    axis: AxisSettings,
    models: Vec<ModelRecord>,
    meshes: Vec<MeshRecord>,
    materials: Vec<MaterialRecord>,
    textures: Vec<TextureRecord>,
    connections: Vec<ConnectionRecord>,
}

fn extract_objects(objects: &[&FbxNode], edges: &[ConnectionRecord], resolved: &BTreeSet<String>) -> Result<Extracted, FbxError> {
    let mut models: Vec<ModelRecord> = Vec::new();
    let mut meshes: Vec<MeshRecord> = Vec::new();
    let mut materials: Vec<MaterialRecord> = Vec::new();
    let mut textures: Vec<TextureRecord> = Vec::new();
    let mut videos: BTreeMap<i64, VideoInfo> = BTreeMap::new();

    for node in objects {
        let id = object_id(node);
        let name = object_name(node);
        match node.name.as_str() {
            "Model" => {
                let translation = array_d3(node, "Lcl Translation").or_else(|| p_array3(node, "Lcl Translation"));
                let rotation = array_d3(node, "Lcl Rotation").or_else(|| p_array3(node, "Lcl Rotation"));
                let scaling = array_d3(node, "Lcl Scaling").or_else(|| p_array3(node, "Lcl Scaling"));
                models.push(ModelRecord { source_id: id, name, parent_model: -1, translation, rotation, scaling });
            }
            "Geometry" => meshes.push(extract_mesh(node, id, name)?),
            "Material" => materials.push(extract_material(node, id, name)?),
            "Texture" => {
                let stored = texture_uri(node);
                let embedded = node.child("EmbeddedContent").and_then(|n| n.properties.first()).and_then(FbxValue::raw_bytes).map(<[_]>::to_vec);
                let source = match (&stored, embedded) {
                    (Some(path), None) => match normalize_uri(path) {
                        Ok(uri) if resolved.contains(&uri) => TextureSource::External { stored_path: path.clone(), normalized_uri: uri },
                        Ok(_) => TextureSource::Missing,
                        Err(_) => TextureSource::Missing,
                    },
                    (None, Some(bytes)) => TextureSource::Embedded(bytes),
                    (Some(_), Some(bytes)) => TextureSource::Embedded(bytes),
                    (None, None) => TextureSource::Missing,
                };
                let format_hint = format_hint(stored.as_deref().unwrap_or(""), match &source {
                    TextureSource::Embedded(bytes) => Some(bytes.as_slice()),
                    _ => None,
                });
                textures.push(TextureRecord { source_id: id, name, source, video_id: -1, format_hint });
            }
            "Video" => {
                let stored = node.child("RelativeFilename").and_then(|n| n.properties.first().and_then(FbxValue::as_str))
                    .or_else(|| node.child("FileName").and_then(|n| n.properties.first().and_then(FbxValue::as_str)))
                    .unwrap_or_default();
                let embedded = node.child("Content").and_then(|n| n.properties.first()).and_then(FbxValue::raw_bytes).map(<[_]>::to_vec);
                videos.insert(id, VideoInfo { name, stored_path: stored.to_string(), embedded });
            }
            _ => {}
        }
    }

    // Wire model parents: FBX Model→Model edge source is the child, destination the parent.
    let model_ids: BTreeSet<i64> = models.iter().map(|m| m.source_id).collect();
    for edge in edges {
        if model_ids.contains(&edge.destination) && model_ids.contains(&edge.source) && edge.link_type == "OO" {
            if let Some(model) = models.iter_mut().find(|m| m.source_id == edge.source) {
                model.parent_model = edge.destination;
            }
        }
    }

    // Wire texture ↔ video and material ↔ texture.
    let material_ids: BTreeSet<i64> = materials.iter().map(|m| m.source_id).collect();
    let texture_ids: BTreeSet<i64> = textures.iter().map(|t| t.source_id).collect();
    for edge in edges {
        if texture_ids.contains(&edge.source) && videos.contains_key(&edge.destination) {
            if let Some(texture) = textures.iter_mut().find(|t| t.source_id == edge.source) {
                texture.video_id = edge.destination;
            }
        }
        if material_ids.contains(&edge.destination) && texture_ids.contains(&edge.source) {
            if let Some(material) = materials.iter_mut().find(|m| m.source_id == edge.destination) {
                if !material.texture_ids.contains(&edge.source) {
                    material.texture_ids.push(edge.source);
                }
            }
        }
    }

    // Videos without a Texture wrapper are retained as texture records for dependency reporting.
    for (id, video) in videos {
        if textures.iter().any(|t| t.video_id == id) {
            continue;
        }
        let source = match video.embedded {
            Some(bytes) => TextureSource::Embedded(bytes),
            None => match normalize_uri(&video.stored_path) {
                Ok(uri) => TextureSource::External { stored_path: video.stored_path.clone(), normalized_uri: uri },
                Err(_) => TextureSource::Missing,
            },
        };
        let hint = format_hint(&video.stored_path, match &source { TextureSource::Embedded(b) => Some(b.as_slice()), _ => None });
        textures.push(TextureRecord { source_id: id, name: video.name, source, video_id: -1, format_hint: hint });
    }

    Ok(Extracted { axis: AxisSettings::default(), models, meshes, materials, textures, connections: edges.to_vec() })
}

fn p_array3(node: &FbxNode, name: &str) -> Option<[f64; 3]> {
    let p = p_record(node, name)?;
    let values: Vec<f64> = p.properties.iter().filter_map(|v| match v {
        FbxValue::F64(x) => Some(*x),
        FbxValue::I32(x) => Some(*x as f64),
        FbxValue::I64(x) => Some(*x as f64),
        _ => None,
    }).collect();
    if values.len() >= 3 { Some([values[0], values[1], values[2]]) } else { None }
}

fn extract_mesh(node: &FbxNode, id: i64, name: String) -> Result<MeshRecord, FbxError> {
    let vertices: Vec<[f64; 3]> = node.child("Vertices").and_then(|n| n.properties.first().and_then(FbxValue::as_array_d))
        .map(|v| v.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect())
        .unwrap_or_default();

    let polygon_indices = node.child("PolygonVertexIndex").and_then(|n| n.properties.first().and_then(FbxValue::as_array_i)).unwrap_or(&[]);
    let mut polygons: Vec<Vec<u32>> = Vec::new();
    let mut current: Vec<u32> = Vec::new();
    for raw in polygon_indices {
        let marker = (((*raw) as u32) & 0x8000_0000) != 0;
        let index = (((*raw) as u32) & 0x7FFF_FFFF) as u32;
        if index as usize >= vertices.len() {
            return Err(FbxError::fatal(FbxErrorCode::IndexOutOfRange, "polygon corner index exceeds the vertex table")
                .at_segment("geometry")
                .at_index(id)
                .with_context("vertex", index.to_string()));
        }
        current.push(index);
        if marker {
            polygons.push(std::mem::take(&mut current));
        }
    }
    if !current.is_empty() {
        polygons.push(current);
    }

    let normals = extract_normal_layer(node);
    let uvs = extract_uv_layer(node);
    let materials = node.children_named("LayerElementMaterial").next().map(|layer| LayerMaterial {
        mapping: layer.child("MappingInformationType").and_then(|n| n.properties.first().and_then(FbxValue::as_str)).unwrap_or_default().to_string(),
        materials: layer.child("Materials").and_then(|n| n.properties.first().and_then(FbxValue::as_array_i)).map(|v| v.to_vec()).unwrap_or_default(),
    });

    Ok(MeshRecord { source_id: id, name, vertices, polygons, normals, uvs, materials })
}

fn extract_normal_layer(node: &FbxNode) -> Option<LayerNormal> {
    let layer = node.children_named("LayerElementNormal").next()?;
    let normals = layer.child("Normals").and_then(|n| n.properties.first().and_then(FbxValue::as_array_d))
        .map(|v| v.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect())?;
    let indices = layer.child("NormalIndex").and_then(|n| n.properties.first().and_then(FbxValue::as_array_i)).map(|v| v.to_vec()).unwrap_or_default();
    Some(LayerNormal {
        mapping: layer.child("MappingInformationType").and_then(|n| n.properties.first().and_then(FbxValue::as_str)).unwrap_or_default().to_string(),
        reference: layer.child("ReferenceInformationType").and_then(|n| n.properties.first().and_then(FbxValue::as_str)).unwrap_or_default().to_string(),
        normals,
        indices,
    })
}

fn extract_uv_layer(node: &FbxNode) -> Option<LayerUv> {
    let layer = node.children_named("LayerElementUV").next()?;
    let uv = layer.child("UV").and_then(|n| n.properties.first().and_then(FbxValue::as_array_d))
        .map(|v| v.chunks_exact(2).map(|c| [c[0], c[1]]).collect())?;
    let indices = layer.child("UVIndex").and_then(|n| n.properties.first().and_then(FbxValue::as_array_i)).map(|v| v.to_vec()).unwrap_or_default();
    Some(LayerUv {
        mapping: layer.child("MappingInformationType").and_then(|n| n.properties.first().and_then(FbxValue::as_str)).unwrap_or_default().to_string(),
        reference: layer.child("ReferenceInformationType").and_then(|n| n.properties.first().and_then(FbxValue::as_str)).unwrap_or_default().to_string(),
        uv,
        indices,
    })
}

fn extract_material(node: &FbxNode, id: i64, name: String) -> Result<MaterialRecord, FbxError> {
    let diffuse = array_d3(node, "Diffuse");
    let ambient = array_d3(node, "Ambient");
    let specular = array_d3(node, "Specular");
    let transparent = array_d3(node, "TransparentColor");
    let shininess = array_d1(node, "Shininess").or_else(|| array_d1(node, "ShininessExponent"));
    let opacity = array_d1(node, "Opacity");
    let double_sided = node.child("DoubleSided").and_then(|n| n.properties.first()).and_then(FbxValue::as_bool);
    Ok(MaterialRecord { source_id: id, name, diffuse, ambient, specular, shininess, opacity, transparent, double_sided, texture_ids: Vec::new() })
}

/// Stage 5: decode the full neutral document.
///
/// The document is assembled in private locals and is published only after every
/// bound, index and budget check has passed. Any failure returns an error and
/// publishes no partial document.
pub fn build_document(
    bytes: &[u8],
    plan: &ImportPlan,
    mode: BuildMode,
    budget: BudgetTracker,
    cancel: &dyn crate::binary::Cancellation,
) -> Result<ImportedDocument, FbxError> {
    let loss = build_loss(plan);
    if mode == BuildMode::Strict && (!loss.fatal_entries.is_empty() || !loss.soft_entries.is_empty()) {
        return Err(FbxError::fatal(FbxErrorCode::StrictRejected, "strict mode rejects a document with missing or unsupported pieces"));
    }

    let root = load_tree(bytes, &plan.probe, budget, cancel)?;
    let (objects, connection_nodes, global) = split_objects(&root);
    let edges = parse_connections(&connection_nodes);
    let resolved: BTreeSet<String> = plan.resources.iter().filter(|r| r.resolved).map(|r| r.uri.clone()).collect();
    let mut extracted = extract_objects(&objects, &edges, &resolved)?;
    extracted.axis = read_axis(global);

    let mapping = SourceMapping {
        models: extracted.models.iter().map(|m| m.source_id).collect(),
        meshes: extracted.meshes.iter().map(|m| m.source_id).collect(),
        materials: extracted.materials.iter().map(|m| m.source_id).collect(),
        textures: extracted.textures.iter().map(|t| t.source_id).collect(),
    };

    let loss = build_loss(plan);
    let complete = mode == BuildMode::Strict || loss.soft_entries.is_empty();
    Ok(ImportedDocument {
        probe: plan.probe.clone(),
        axis: extracted.axis,
        models: extracted.models,
        meshes: extracted.meshes,
        materials: extracted.materials,
        textures: extracted.textures,
        connections: extracted.connections,
        mapping,
        losses: loss,
        complete,
    })
}

/// Convenience one-shot: run all five stages over in-memory bytes.
pub fn import_fbx(bytes: &[u8], resolver: &dyn ResourceResolver, mode: BuildMode) -> Result<ImportedDocument, FbxError> {
    let probe = probe(bytes)?;
    let budget = BudgetTracker::default();
    let manifest = build_manifest(bytes, &probe, budget, &NeverCancel)?;
    let plan = resolve_plan(&probe, &manifest, resolver, budget, &NeverCancel)?;
    build_document(bytes, &plan, mode, budget, &NeverCancel)
}
