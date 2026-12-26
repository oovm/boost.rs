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

const TICKS_PER_SECOND: f64 = 46_186_158_000.0;

pub(crate) fn scalar(value: &FbxValue) -> Option<f64> {
    if let FbxValue::F64(n) = value { Some(*n) } else { value.as_i64().map(|n| n as f64) }
}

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

pub(crate) fn object_id(node: &FbxNode) -> i64 {
    node.properties.first().and_then(FbxValue::as_i64).unwrap_or(-1)
}

pub(crate) fn subtype(node: &FbxNode) -> &str {
    node.properties.get(2).and_then(FbxValue::as_str).unwrap_or_default()
}

pub(crate) fn object_name(node: &FbxNode) -> String {
    node.properties.get(1).and_then(FbxValue::as_str).unwrap_or_default().split('\0').next().unwrap_or_default().to_string()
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

pub(crate) fn p_record<'a>(node: &'a FbxNode, name: &str) -> Option<&'a FbxNode> {
    let direct = node.children_named("P").find(|p| p.properties.first().and_then(FbxValue::as_str) == Some(name));
    if direct.is_some() {
        return direct;
    }
    // ASCII keeps the P records under a `Properties70` child.
    node.child("Properties70")
        .and_then(|props| props.children_named("P").find(|p| p.properties.first().and_then(FbxValue::as_str) == Some(name)))
}

pub(crate) fn p_value(p: &FbxNode) -> Option<FbxValue> {
    p.properties.iter().rev().find(|v| matches!(v, FbxValue::F64(_) | FbxValue::I32(_) | FbxValue::I64(_) | FbxValue::Bool(_))).cloned()
}

/// Deferred section classes observed in the object graph.
///
/// Bone, cluster, skin and animation records are retained as source records by
/// this stage; composing their world transforms, bind pose and evaluated skin
/// remains deferred to the skeleton/skin and animation stages.
fn unevaluated_sections(objects: &[&FbxNode], stacks: i64) -> Vec<UnevaluatedSection> {
    let mut counts: BTreeMap<&str, i64> = BTreeMap::new();
    for node in objects {
        let kind = match node.name.as_str() {
            "Geometry" | "Deformer" | "Model" => subtype(node),
            other => other,
        };
        *counts.entry(kind).or_default() += 1;
    }
    let known: [(&str, &str); 10] = [
        ("LimbNode", "bone hierarchy retained as records; world transform and bind pose are composed in the skeleton stage"),
        ("Bone", "bone hierarchy retained as records; world transform and bind pose are composed in the skeleton stage"),
        ("Cluster", "cluster weights and bind matrices retained; evaluated skinning is deferred to the skin stage"),
        ("Skin", "skin cluster grouping retained; evaluated skinning is deferred to the skin stage"),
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
    if stacks > 0 {
        sections.push(UnevaluatedSection {
            name: "AnimationStack".to_string(),
            declared_count: stacks,
            reason: "animation curve times and values retained; interpolation and evaluated motion are deferred to the animation stage".to_string(),
        });
    }
    sections
}

/// Collect the object, connection, global-settings and takes nodes from the generic tree.
fn split_objects<'a>(root: &'a [FbxNode]) -> (Vec<&'a FbxNode>, Vec<&'a FbxNode>, Option<&'a FbxNode>, Option<&'a FbxNode>) {
    let mut objects = Vec::new();
    let mut connections = Vec::new();
    let mut global = None;
    let mut takes = None;
    for node in root {
        match node.name.as_str() {
            "Objects" => objects.extend(node.children.iter()),
            "Connections" => connections.extend(node.children.iter()),
            "GlobalSettings" => global = Some(node),
            "Takes" => takes = Some(node),
            _ => {}
        }
    }
    (objects, connections, global, takes)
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
    let (objects, connections, _global, takes) = split_objects(&root);

    let mut model_count = 0i64;
    let mut mesh_count = 0i64;
    let mut material_count = 0i64;
    let mut texture_count = 0i64;
    let mut video_count = 0i64;
    let mut skin_count = 0i64;
    let mut cluster_count = 0i64;
    let mut textures: Vec<String> = Vec::new();

    for node in &objects {
        match node.name.as_str() {
            "Model" | "LimbNode" | "Bone" => model_count += 1,
            "Geometry" if subtype(node) != "Shape" => mesh_count += 1,
            "Material" => material_count += 1,
            "Texture" => {
                texture_count += 1;
                if let Some(uri) = texture_uri(node) {
                    textures.push(uri.replace('\\', "/"));
                }
            }
            "Video" => video_count += 1,
            "Deformer" if subtype(node) == "Skin" => skin_count += 1,
            "Deformer" if subtype(node) == "Cluster" => cluster_count += 1,
            "Skin" => skin_count += 1,
            "Cluster" => cluster_count += 1,
            _ => {}
        }
    }
    let stack_count = objects.iter().filter(|n| n.name == "AnimationStack").count() as i64 + takes.map(|t| t.children.iter().filter(|c| c.name == "AnimationStack").count()).unwrap_or(0) as i64;
    let unevaluated = unevaluated_sections(&objects, stack_count);
    let _ = connections;

    Ok(DependencyManifest {
        textures,
        model_count,
        mesh_count,
        material_count,
        texture_count,
        video_count,
        skin_count,
        cluster_count,
        stack_count,
        unevaluated,
    })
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
        let canonical = match resolver.reference_uri(uri) {
            Ok(path) => path,
            Err(error) => {
                diagnostics.push(FbxError::soft(FbxErrorCode::ResourceUnavailable, error.to_string()).at_index(index as i64).with_uri(uri));
                resources.push(ResolvedResource { uri: uri.clone(), format: format_hint(uri, None), resolved: false, decodable: false });
                continue;
            }
        };
        let resolved = resolve_disambiguated(resolver, &canonical).map_err(|error| error.at_index(index as i64))?;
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
        resources.push(ResolvedResource { uri: canonical, format, resolved: resolved_flag, decodable });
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
    clusters: Vec<ClusterRecord>,
    skins: Vec<SkinRecord>,
    animation_tracks: Vec<AnimationTrackRecord>,
    connections: Vec<ConnectionRecord>,
}

fn extract_objects(
    objects: &[&FbxNode],
    edges: &[ConnectionRecord],
    takes: Option<&FbxNode>,
    resolved: &BTreeMap<String, String>,
) -> Result<Extracted, FbxError> {
    let mut models: Vec<ModelRecord> = Vec::new();
    let mut meshes: Vec<MeshRecord> = Vec::new();
    let mut materials: Vec<MaterialRecord> = Vec::new();
    let mut textures: Vec<TextureRecord> = Vec::new();
    let mut clusters: Vec<ClusterRecord> = Vec::new();
    let mut skins: Vec<SkinRecord> = Vec::new();
    let mut videos: BTreeMap<i64, VideoInfo> = BTreeMap::new();

    for node in objects {
        let id = object_id(node);
        let name = object_name(node);
        match node.name.as_str() {
            "Model" | "LimbNode" | "Bone" => {
                let class = ModelClass::from_name(if node.name == "Model" { subtype(node) } else { &node.name });
                let translation = array_d3(node, "Lcl Translation").or_else(|| p_array3(node, "Lcl Translation"));
                let rotation = array_d3(node, "Lcl Rotation").or_else(|| p_array3(node, "Lcl Rotation"));
                let scaling = array_d3(node, "Lcl Scaling").or_else(|| p_array3(node, "Lcl Scaling"));
                let pre_rotation = array_d3(node, "PreRotation").or_else(|| p_array3(node, "PreRotation"));
                let rotation_offset = array_d3(node, "RotationOffset").or_else(|| p_array3(node, "RotationOffset"));
                let rotation_pivot = array_d3(node, "RotationPivot").or_else(|| p_array3(node, "RotationPivot"));
                let scaling_offset = array_d3(node, "ScalingOffset").or_else(|| p_array3(node, "ScalingOffset"));
                let scaling_pivot = array_d3(node, "ScalingPivot").or_else(|| p_array3(node, "ScalingPivot"));
                let geometric_translation = array_d3(node, "GeometricTranslation").or_else(|| p_array3(node, "GeometricTranslation"));
                let geometric_rotation = array_d3(node, "GeometricRotation").or_else(|| p_array3(node, "GeometricRotation"));
                let geometric_scaling = array_d3(node, "GeometricScaling").or_else(|| p_array3(node, "GeometricScaling"));
                models.push(ModelRecord {
                    source_id: id,
                    name,
                    class,
                    parent_model: -1,
                    translation,
                    rotation,
                    scaling,
                    pre_rotation,
                    post_rotation: p_array3(node, "PostRotation"),
                    rotation_order: p_record(node, "RotationOrder").and_then(p_value).and_then(|v| v.as_i64()),
                    rotation_active: p_record(node, "RotationActive").and_then(p_value).and_then(|v| match v { FbxValue::Bool(flag) => Some(flag), _ => v.as_i64().map(|n| n != 0) }),
                    inherit_type: p_record(node, "InheritType").and_then(p_value).and_then(|v| v.as_i64()),
                    rotation_offset,
                    rotation_pivot,
                    scaling_offset,
                    scaling_pivot,
                    geometric_translation,
                    geometric_rotation,
                    geometric_scaling,
                });
            }
            "Geometry" if subtype(node) != "Shape" => meshes.push(extract_mesh(node, id, name)?),
            "Material" => materials.push(extract_material(node, id, name)?),
            "Cluster" => clusters.push(extract_cluster(node, id, name)?),
            "Deformer" if subtype(node) == "Cluster" => clusters.push(extract_cluster(node, id, name)?),
            "Skin" => skins.push(extract_skin(node, id, name)),
            "Deformer" if subtype(node) == "Skin" => skins.push(extract_skin(node, id, name)),
            "Texture" => {
                let stored = texture_uri(node);
                let embedded = node.child("EmbeddedContent").and_then(|n| n.properties.first()).and_then(FbxValue::raw_bytes).map(<[_]>::to_vec);
                let source = match (&stored, embedded) {
                    (Some(path), None) => resolved.get(&path.replace('\\', "/")).map_or(TextureSource::Missing, |uri| {
                        TextureSource::External { stored_path: path.clone(), normalized_uri: uri.clone() }
                    }),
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
    let mut parent_edges: Vec<(i64, i64)> = Vec::new();
    for edge in edges {
        if model_ids.contains(&edge.destination) && model_ids.contains(&edge.source) && edge.link_type == "OO" {
            if let Some(model) = models.iter_mut().find(|m| m.source_id == edge.source) {
                model.parent_model = edge.destination;
            }
            parent_edges.push((edge.source, edge.destination));
        }
    }
    detect_model_cycle(&models, &parent_edges)?;

    // Wire cluster → bone and cluster → geometry; skin → geometry and skin → cluster.
    let mesh_ids: BTreeSet<i64> = meshes.iter().map(|m| m.source_id).collect();
    let cluster_ids: BTreeSet<i64> = clusters.iter().map(|c| c.source_id).collect();
    for edge in edges {
        if cluster_ids.contains(&edge.source) && edge.link_type == "OO" {
            if model_ids.contains(&edge.destination) {
                if let Some(cluster) = clusters.iter_mut().find(|c| c.source_id == edge.source) {
                    cluster.bone_id = edge.destination;
                }
            } else if mesh_ids.contains(&edge.destination) {
                if let Some(cluster) = clusters.iter_mut().find(|c| c.source_id == edge.source) {
                    cluster.geometry_id = edge.destination;
                }
            }
        }
        if skins.iter().any(|s| s.source_id == edge.source) && edge.link_type == "OO" {
            if mesh_ids.contains(&edge.destination) {
                if let Some(skin) = skins.iter_mut().find(|s| s.source_id == edge.source) {
                    skin.geometry_id = edge.destination;
                }
            } else if cluster_ids.contains(&edge.destination) {
                if let Some(skin) = skins.iter_mut().find(|s| s.source_id == edge.source) {
                    if !skin.cluster_ids.contains(&edge.destination) {
                        skin.cluster_ids.push(edge.destination);
                    }
                }
            }
        }
    }

    // Native 7.x links are bone → cluster → skin → geometry. Some older
    // producers and fixtures link the cluster directly to a bone or mesh.
    for edge in edges.iter().filter(|edge| edge.link_type == "OO") {
        if model_ids.contains(&edge.source) {
            if let Some(cluster) = clusters.iter_mut().find(|cluster| cluster.source_id == edge.destination) {
                cluster.bone_id = edge.source;
            }
        }
        if let Some(cluster) = clusters.iter().find(|cluster| cluster.source_id == edge.source) {
            if let Some(skin) = skins.iter_mut().find(|skin| skin.source_id == edge.destination) {
                if !skin.cluster_ids.contains(&cluster.source_id) { skin.cluster_ids.push(cluster.source_id); }
            }
        }
    }
    for skin in &skins {
        if skin.geometry_id == -1 { continue; }
        for cluster in clusters.iter_mut().filter(|cluster| skin.cluster_ids.contains(&cluster.source_id)) {
            if cluster.geometry_id != -1 && cluster.geometry_id != skin.geometry_id {
                return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "cluster is linked to inconsistent geometry").at_segment("skin").at_index(cluster.source_id));
            }
            cluster.geometry_id = skin.geometry_id;
        }
    }

    // Wire texture ↔ video and material ↔ texture.
    let material_ids: BTreeSet<i64> = materials.iter().map(|m| m.source_id).collect();
    let texture_ids: BTreeSet<i64> = textures.iter().map(|t| t.source_id).collect();
    for edge in edges {
        if let Some(video) = videos.get(&edge.source) {
            if let Some(texture) = textures.iter_mut().find(|t| t.source_id == edge.destination) {
                // Preserve the independent video record when a package already
                // supplied an exact external resource for this texture.
                if matches!(texture.source, TextureSource::External { .. }) {
                    if video.embedded.as_ref().is_none_or(Vec::is_empty) { texture.video_id = edge.source; }
                    continue;
                }
                texture.video_id = edge.source;
                if let Some(bytes) = video.embedded.as_ref().filter(|b| !b.is_empty()) {
                    texture.source = TextureSource::Embedded(bytes.clone());
                    texture.format_hint = format_hint(&video.stored_path, Some(bytes));
                }
            }
        }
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

    validate_cluster_bounds(&clusters, &meshes)?;

    let animation_tracks = extract_animations(objects, takes, edges, &model_ids)?;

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

    Ok(Extracted {
        axis: AxisSettings::default(),
        models,
        meshes,
        materials,
        textures,
        clusters,
        skins,
        animation_tracks,
        connections: edges.to_vec(),
    })
}

/// Detect a cycle in the model parent graph. A bone cannot be its own ancestor;
/// such a reference is a deterministic fatal error and publishes no document.
fn detect_model_cycle(models: &[ModelRecord], edges: &[(i64, i64)]) -> Result<(), FbxError> {
    let index: BTreeMap<i64, usize> = models.iter().enumerate().map(|(i, m)| (m.source_id, i)).collect();
    let mut adjacency: Vec<Vec<usize>> = vec![Vec::new(); models.len()];
    for &(child, parent) in edges {
        if let (Some(&c), Some(&p)) = (index.get(&child), index.get(&parent)) {
            adjacency[c].push(p);
        }
    }
    #[derive(Clone, Copy, PartialEq, Eq)]
    enum Visit { Unvisited, InStack, Done }
    let mut state = vec![Visit::Unvisited; models.len()];
    let mut stack: Vec<usize> = Vec::new();

    fn dfs(
        node: usize,
        adjacency: &[Vec<usize>],
        state: &mut [Visit],
        stack: &mut Vec<usize>,
    ) -> Result<(), Vec<usize>> {
        state[node] = Visit::InStack;
        stack.push(node);
        for &next in &adjacency[node] {
            match state[next] {
                Visit::Unvisited => dfs(next, adjacency, state, stack)?,
                Visit::InStack => {
                    let start = stack.iter().position(|&v| v == next).unwrap_or(0);
                    return Err(stack[start..].to_vec());
                }
                Visit::Done => {}
            }
        }
        stack.pop();
        state[node] = Visit::Done;
        Ok(())
    }

    for node in 0..models.len() {
        if state[node] == Visit::Unvisited {
            dfs(node, &adjacency, &mut state, &mut stack).map_err(|cycle| {
                let chain: Vec<String> = cycle.iter().map(|&i| models[i].source_id.to_string()).collect();
                FbxError::fatal(FbxErrorCode::ReferenceCycle, format!("model parent cycle: {}", chain.join(" → ")))
                    .at_segment("model")
            })?;
        }
    }
    Ok(())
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

/// Read a 16-entry column-major matrix from a numeric array child node.
fn array_d16(node: &FbxNode, child: &str) -> Option<[f64; 16]> {
    let values = node.child(child)?.properties.first()?.as_array_num()?;
    if values.len() >= 16 {
        let mut out = [0.0; 16];
        out.copy_from_slice(&values[..16]);
        Some(out)
    } else {
        None
    }
}

fn extract_skin(node: &FbxNode, source_id: i64, name: String) -> SkinRecord {
    let skinning_type = node.child("SkinningType").and_then(|n| n.properties.first()?.as_str()).map(str::to_owned);
    let weights = node.child("BlendWeights").and_then(|n| n.properties.first()?.as_array_num());
    let indices = node.child("Indexes").and_then(|n| n.properties.first()?.as_array_i());
    let blend_linear_only = indices.zip(weights).is_some_and(|(indices, weights)| {
        !weights.is_empty() && indices.len() == weights.len() && weights.iter().all(|&weight| weight == 0.0)
    });
    SkinRecord { source_id, name, geometry_id: -1, cluster_ids: Vec::new(), skinning_type, blend_linear_only }
}

fn extract_cluster(node: &FbxNode, id: i64, name: String) -> Result<ClusterRecord, FbxError> {
    let indices = node.child("Indexes").or_else(|| node.child("WeightIndexArray"))
        .and_then(|n| n.properties.first().and_then(FbxValue::as_array_i)).map(<[i32]>::to_vec).unwrap_or_default();
    let weights = node.child("Weights").or_else(|| node.child("WeightArray"))
        .and_then(|n| n.properties.first().and_then(FbxValue::as_array_num)).unwrap_or_default();
    if indices.len() != weights.len() {
        return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "cluster index and weight counts differ").at_index(id));
    }
    let pairs: Vec<(i32, f64)> = indices.into_iter().zip(weights).collect();
    let transform = array_d16(node, "Transform");
    let transform_link = array_d16(node, "TransformLink");
    Ok(ClusterRecord {
        source_id: id,
        name,
        bone_id: -1,
        geometry_id: -1,
        weights: pairs,
        transform,
        transform_link,
        link_mode: node.child("Mode").and_then(|n| n.properties.first()?.as_str()).map(str::to_owned),
        has_associate_model: node.child("TransformAssociateModel").is_some(),
    })
}

/// After cluster ↔ geometry wiring, every cluster weight index must name a
/// vertex in its connected geometry. An out-of-range index is a fatal bound
/// violation; no document is published.
fn validate_cluster_bounds(clusters: &[ClusterRecord], meshes: &[MeshRecord]) -> Result<(), FbxError> {
    for cluster in clusters {
        let Some(mesh) = meshes.iter().find(|m| m.source_id == cluster.geometry_id) else {
            continue;
        };
        for (vertex, weight) in &cluster.weights {
            if *vertex as usize >= mesh.vertices.len() {
                return Err(FbxError::fatal(
                    FbxErrorCode::IndexOutOfRange,
                    "cluster weight index exceeds the connected geometry vertex table",
                )
                .at_segment("cluster")
                .at_index(cluster.source_id)
                .with_context("vertex", vertex.to_string())
                .with_context("weight", weight.to_string()));
            }
        }
    }
    Ok(())
}

/// Follow the object links of FBX 7.x; also accept legacy nested take records.
///
/// `AnimationStack → AnimationLayer → AnimationCurveNode → AnimationCurve`.
/// Curve edges: `AnimationCurve → AnimationCurveNode`, `AnimationCurveNode →
/// Model/property`. The tree carries the stack and layer names; edges carry the
/// target model and property.
fn extract_animations(
    objects: &[&FbxNode],
    takes: Option<&FbxNode>,
    edges: &[ConnectionRecord],
    model_ids: &BTreeSet<i64>,
) -> Result<Vec<AnimationTrackRecord>, FbxError> {
    let mut tracks: Vec<AnimationTrackRecord> = Vec::new();

    // Map animation object ids to their parent ids via the tree order.
    let mut curve_node_target: BTreeMap<i64, (i64, String)> = BTreeMap::new();
    for edge in edges {
        if model_ids.contains(&edge.destination) && !edge.property.is_empty() {
            curve_node_target.insert(edge.source, (edge.destination, edge.property.clone()));
        }
    }

    let by_id: BTreeMap<_, _> = objects.iter().map(|&node| (object_id(node), node)).collect();
    let mut incoming: BTreeMap<i64, Vec<&ConnectionRecord>> = BTreeMap::new();
    for edge in edges { incoming.entry(edge.destination).or_default().push(edge); }
    let linked = |id, class| incoming.get(&id).into_iter().flatten().filter_map(|edge| {
        let node = *by_id.get(&edge.source)?;
        (node.name == class).then_some((node, edge.property.as_str()))
    }).collect::<Vec<_>>();
    for stack in objects.iter().copied().filter(|node| node.name == "AnimationStack") {
        let stack_id = object_id(stack);
        let stack_name = object_name(stack);
        for (layer, _) in linked(stack_id, "AnimationLayer") {
            let layer_name = object_name(layer);
            for (curve_node, _) in linked(object_id(layer), "AnimationCurveNode") {
                let node_id = object_id(curve_node);
                let (target, property) = curve_node_target.get(&node_id).cloned().unwrap_or((-1, String::new()));
                for (curve, component) in linked(node_id, "AnimationCurve") {
                    let (times, values) = animation_keys(curve)?;
                    tracks.push(AnimationTrackRecord {
                        stack_id, stack_name: stack_name.clone(), layer_name: layer_name.clone(),
                        node_id: target, property: property.clone(), component: (!component.is_empty()).then(|| component.to_owned()),
                        times, values, interpolation: None,
                        key_flags: animation_attr(curve, "KeyAttrFlags"),
                        key_flag_runs: animation_attr(curve, "KeyAttrRefCount"),
                        key_attr_data: animation_numbers(curve, "KeyAttrDataFloat").unwrap_or_default(),
                        default_value: p_record(curve_node, component).and_then(p_value).as_ref().and_then(scalar)
                            .or_else(|| curve.child("Default").and_then(|n| scalar(n.properties.first()?))),
                    });
                }
            }
        }
    }

    let Some(takes) = takes else { return Ok(tracks) };
    for stack in takes.children_named("AnimationStack").filter(|stack| !by_id.contains_key(&object_id(stack))) {
        let stack_id = object_id(stack);
        let stack_name = object_name(stack);
        for layer in stack.children_named("AnimationLayer") {
            let layer_name = object_name(layer);
            for curve_node in layer.children_named("AnimationCurveNode") {
                let node_id = object_id(curve_node);
                let (target, property) = curve_node_target.get(&node_id).cloned().unwrap_or((-1, String::new()));
                for curve in curve_node.children_named("AnimationCurve") {
                    let (times, values) = animation_keys(curve)?;
                    let interpolation = p_record(curve_node, "Interpolation")
                        .or_else(|| p_record(curve, "Interpolation"))
                        .and_then(p_value)
                        .and_then(|v| v.as_i64());
                    tracks.push(AnimationTrackRecord {
                        stack_id,
                        stack_name: stack_name.clone(),
                        layer_name: layer_name.clone(),
                        node_id: target,
                        property: property.clone(),
                        component: None,
                        times,
                        values,
                        interpolation,
                        key_flags: animation_attr(curve, "KeyAttrFlags"),
                        key_flag_runs: animation_attr(curve, "KeyAttrRefCount"),
                        key_attr_data: animation_numbers(curve, "KeyAttrDataFloat").unwrap_or_default(),
                        default_value: None,
                    });
                }
            }
        }
    }
    Ok(tracks)
}

fn animation_attr(curve: &FbxNode, field: &str) -> Vec<i32> {
    curve.child(field).and_then(|n| n.properties.first()?.as_array_i()).map(<[i32]>::to_vec).unwrap_or_default()
}

fn animation_numbers(curve: &FbxNode, field: &str) -> Option<Vec<f64>> {
    curve.child(field)?.properties.first()?.as_array_num()
}

fn animation_keys(curve: &FbxNode) -> Result<(Vec<f64>, Vec<f64>), FbxError> {
    let numbers = |field| animation_numbers(curve, field);
    let times: Vec<_> = if let Some(ticks) = numbers("KeyTime") {
        ticks.into_iter().map(|tick| tick / TICKS_PER_SECOND).collect()
    } else {
        numbers("KeyValueTime").unwrap_or_default()
    };
    let values = numbers("KeyValueFloat").unwrap_or_default();
    if times.len() != values.len() || times.iter().chain(&values).any(|v| !v.is_finite())
        || times.windows(2).any(|pair| pair[0] >= pair[1]) {
        return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "animation curve has invalid or unordered keys")
            .at_segment("animation").at_index(object_id(curve)));
    }
    Ok((times, values))
}

fn extract_mesh(node: &FbxNode, id: i64, name: String) -> Result<MeshRecord, FbxError> {
    let vertices: Vec<[f64; 3]> = node.child("Vertices").and_then(|n| n.properties.first().and_then(FbxValue::as_array_d))
        .map(|v| v.chunks_exact(3).map(|c| [c[0], c[1], c[2]]).collect())
        .unwrap_or_default();

    let polygon_indices = node.child("PolygonVertexIndex").and_then(|n| n.properties.first().and_then(FbxValue::as_array_i)).unwrap_or(&[]);
    let mut polygons: Vec<Vec<u32>> = Vec::new();
    let mut current: Vec<u32> = Vec::new();
    for raw in polygon_indices {
        let marker = *raw < 0;
        let index = if marker { !*raw } else { *raw } as u32;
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
    let indices = layer.child("NormalsIndex").or_else(|| layer.child("NormalIndex")).and_then(|n| n.properties.first().and_then(FbxValue::as_array_i)).map(|v| v.to_vec()).unwrap_or_default();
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
    let diffuse = array_d3(node, "Diffuse").or_else(|| p_array3(node, "DiffuseColor"));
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
    let (objects, connection_nodes, global, takes) = split_objects(&root);
    let edges = parse_connections(&connection_nodes);
    let resolved: BTreeMap<String, String> = plan.manifest.textures.iter().zip(&plan.resources)
        .filter(|(_, resource)| resource.resolved).map(|(stored, resource)| (stored.clone(), resource.uri.clone())).collect();
    let mut extracted = extract_objects(&objects, &edges, takes, &resolved)?;
    let shape_channels = crate::shape::extract(&objects, &edges, &extracted.meshes)?;
    extracted.axis = read_axis(global);
    let frames_per_second = global.and_then(|global| {
        let get = |name| p_record(global, name).and_then(p_value);
        match get("TimeMode").as_ref().and_then(FbxValue::as_i64) {
            Some(0 | 6 | 7) | None => Some(30.0),
            Some(1) => Some(120.0), Some(2) => Some(100.0), Some(3) => Some(60.0),
            Some(4) => Some(50.0), Some(5) => Some(48.0), Some(8 | 9) => Some(30_000.0 / 1001.0),
            Some(10) => Some(25.0), Some(11) => Some(24.0), Some(12) => Some(1000.0),
            Some(13) => Some(24_000.0 / 1001.0), Some(14) => get("CustomFrameRate").as_ref().and_then(scalar),
            _ => None,
        }
    }).or_else(|| global.is_none().then_some(30.0)).filter(|fps| fps.is_finite() && *fps > 0.0);
    let animation_stacks = objects.iter().filter(|node| node.name == "AnimationStack").map(|stack| {
        let source_id = object_id(stack);
        let get = |name| p_record(stack, name).and_then(p_value).as_ref().and_then(scalar).map(|t| t / TICKS_PER_SECOND);
        let interval = get("LocalStop").map(|end| [get("LocalStart").unwrap_or(0.0), end]);
        let layers: Vec<_> = objects.iter().filter(|node| node.name == "AnimationLayer" && edges.iter().any(|e| e.link_type == "OO" && e.source == object_id(node) && e.destination == source_id)).collect();
        let single_base_layer = layers.len() == 1 && ["Weight", "Mute", "Solo"].into_iter().all(|name| {
            p_record(layers[0], name).and_then(p_value).is_none_or(|v| match (name, v) {
                ("Weight", v) => scalar(&v) == Some(100.0),
                (_, FbxValue::Bool(b)) => !b,
                (_, v) => v.as_i64() == Some(0),
            })
        });
        AnimationStackRecord { source_id, name: object_name(stack), interval, single_base_layer }
    }).collect();

    let mapping = SourceMapping {
        models: extracted.models.iter().map(|m| m.source_id).collect(),
        meshes: extracted.meshes.iter().map(|m| m.source_id).collect(),
        materials: extracted.materials.iter().map(|m| m.source_id).collect(),
        textures: extracted.textures.iter().map(|t| t.source_id).collect(),
        clusters: extracted.clusters.iter().map(|c| c.source_id).collect(),
        skins: extracted.skins.iter().map(|s| s.source_id).collect(),
        animation_tracks: extracted.animation_tracks.iter().map(|t| t.stack_id).collect(),
    };

    let loss = build_loss(plan);
    let complete = mode == BuildMode::Strict || loss.soft_entries.is_empty();
    let mut bind_pose = BTreeMap::new();
    for pose in objects.iter().filter(|node| node.name == "Pose" && subtype(node) == "BindPose") {
        for node in pose.children_named("PoseNode") {
            let id = node.child("Node").and_then(|n| n.properties.first()?.as_i64());
            let matrix = array_d16(node, "Matrix");
            if let (Some(id), Some(matrix)) = (id, matrix) {
                if bind_pose.insert(id, matrix).is_some_and(|previous| previous != matrix) {
                    return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "conflicting FBX bind poses for one model").at_index(id));
                }
            }
        }
    }
    Ok(ImportedDocument {
        shape_channels,
        probe: plan.probe.clone(),
        axis: extracted.axis,
        bind_pose,
        animation_stacks,
        frames_per_second,
        models: extracted.models,
        meshes: extracted.meshes,
        materials: extracted.materials,
        textures: extracted.textures,
        clusters: extracted.clusters,
        skins: extracted.skins,
        animation_tracks: extracted.animation_tracks,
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
