//! In-memory synthetic FBX fixtures: a tiny binary node encoder, a zlib
//! compressed array fixture and a minimal ASCII fixture. No reference model,
//! external process or host codec is touched.

use std::collections::BTreeMap;

use data_binary_fbx::*;
use data_compression::{DeflateLevel, Zlib};

const MAGIC: &[u8] = b"Kaydara FBX Binary  \x00\x1a\x00";

fn w32(v: u32) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn w64(v: u64) -> Vec<u8> {
    v.to_le_bytes().to_vec()
}

fn word_bytes(word: usize, v: u64) -> Vec<u8> {
    if word == 8 { w64(v) } else { w32(v as u32) }
}

fn prop_i64(v: i64) -> Vec<u8> {
    let mut b = vec![b'L'];
    b.extend(v.to_le_bytes());
    b
}

fn prop_i32(v: i32) -> Vec<u8> {
    let mut b = vec![b'I'];
    b.extend(v.to_le_bytes());
    b
}

fn prop_f64(v: f64) -> Vec<u8> {
    let mut b = vec![b'D'];
    b.extend(v.to_le_bytes());
    b
}

fn prop_bool(v: bool) -> Vec<u8> {
    vec![b'C', v as u8]
}

fn prop_str(s: &str) -> Vec<u8> {
    let mut b = vec![b'S'];
    b.extend(w32(s.len() as u32));
    b.extend(s.as_bytes());
    b
}

fn prop_raw(bytes: &[u8]) -> Vec<u8> {
    let mut b = vec![b'R'];
    b.extend(w32(bytes.len() as u32));
    b.extend(bytes);
    b
}

fn prop_array_d(values: &[f64], compressed: bool) -> Vec<u8> {
    let payload: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    array_payload(b'd', &payload, 8, compressed)
}

fn prop_array_i(values: &[i32], compressed: bool) -> Vec<u8> {
    let payload: Vec<u8> = values.iter().flat_map(|v| v.to_le_bytes()).collect();
    array_payload(b'i', &payload, 4, compressed)
}

fn array_payload(type_byte: u8, payload: &[u8], elem_size: usize, compressed: bool) -> Vec<u8> {
    let count = (payload.len() / elem_size) as u32;
    let mut b = vec![type_byte];
    b.extend(w32(count));
    if compressed {
        let zipped = Zlib::encode(&payload, DeflateLevel::Default);
        b.extend(w32(1));
        b.extend(w32(zipped.len() as u32));
        b.extend(zipped);
    } else {
        b.extend(w32(0));
        b.extend(w32(payload.len() as u32));
        b.extend(payload);
    }
    b
}

fn node(width: usize, name: &str, props: &[Vec<u8>], children: &[Vec<u8>]) -> Vec<u8> {
    let prop_bytes: Vec<u8> = props.concat();
    let children_bytes: Vec<u8> = children.concat();
    let name_b = name.as_bytes();
    let body_len = name_b.len() + prop_bytes.len() + children_bytes.len();
    let sentinel_len = if width == 8 { 25 } else { 13 };
    let mut out = Vec::new();
    out.extend(word_bytes(width, (body_len + sentinel_len) as u64));
    out.extend(word_bytes(width, props.len() as u64));
    out.extend(word_bytes(width, prop_bytes.len() as u64));
    out.push(name_b.len() as u8);
    out.extend(name_b);
    out.extend(prop_bytes);
    out.extend(children_bytes);
    if !children.is_empty() {
        out.extend(vec![0u8; sentinel_len]);
        let total = word_bytes(width, out.len() as u64);
        out[..width].copy_from_slice(&total);
    }
    out
}

// Rebase local node lengths to absolute file offsets, including nested records.
fn append_nodes(bytes: &mut Vec<u8>, nodes: Vec<u8>) {
    fn relocate(bytes: &mut [u8], mut start: usize, end: usize, width: usize) {
        let read = |s: &[u8]| s.iter().rev().fold(0usize, |n, &b| n * 256 + b as usize);
        while start < end {
            let head = &bytes[start..start + 3 * width + 1];
            let len = read(&head[..width]);
            if len == 0 { break; }
            let children = start + head.len() + head[3 * width] as usize + read(&head[2 * width..3 * width]);
            let next = start + len;
            bytes[start..start + width].copy_from_slice(&word_bytes(width, next as u64));
            relocate(bytes, children, next, width);
            start = next;
        }
    }
    let offset = bytes.len();
    bytes.extend(nodes);
    let end = bytes.len();
    let version = u32::from_le_bytes(bytes[MAGIC.len()..MAGIC.len()+4].try_into().unwrap());
    relocate(bytes, offset, end, if version >= 7500 { 8 } else { 4 });
}

fn header(version: u32) -> Vec<u8> {
    let mut b = Vec::from(MAGIC);
    b.extend(version.to_le_bytes());
    b
}

fn sample_fbx() -> Vec<u8> {
    let mut root: Vec<Vec<u8>> = Vec::new();

    // GlobalSettings > Properties70 > P records.
    let p_unit = node(4, "P", &[prop_str("UnitScaleFactor"), prop_str("Number"), prop_str(""), prop_f64(1.0)], &[]);
    let p_up = node(4, "P", &[prop_str("UpAxis"), prop_str("Integer"), prop_str(""), prop_i32(1)], &[]);
    let p_up_sign = node(4, "P", &[prop_str("UpAxisSign"), prop_str("Integer"), prop_str(""), prop_i32(1)], &[]);
    let p_front = node(4, "P", &[prop_str("FrontAxis"), prop_str("Integer"), prop_str(""), prop_i32(2)], &[]);
    let p_coord = node(4, "P", &[prop_str("CoordAxis"), prop_str("Integer"), prop_str(""), prop_i32(0)], &[]);
    let settings = node(4, "GlobalSettings", &[], &[node(4, "Properties70", &[], &[p_unit, p_up, p_up_sign, p_front, p_coord])]);
    root.push(settings);

    // Geometry: 4 vertices, one triangle, normal/UV/material layers.
    let vertices = node(4, "Vertices", &[prop_array_d(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0], false)], &[]);
    // Triangle 0,1,2; the last corner carries the complemented index.
    let poly = node(4, "PolygonVertexIndex", &[prop_array_i(&[0, 1, -3], false)], &[]);
    let normal = node(4, "LayerElementNormal", &[], &[
        node(4, "Normals", &[prop_array_d(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0, 0.0, 0.0, 1.0], false)], &[]),
        node(4, "MappingInformationType", &[prop_str("ByPolygonVertex")], &[]),
        node(4, "ReferenceInformationType", &[prop_str("Direct")], &[]),
    ]);
    let uv = node(4, "LayerElementUV", &[], &[
        node(4, "UV", &[prop_array_d(&[0.0, 0.0, 1.0, 0.0, 0.0, 1.0], false)], &[]),
        node(4, "UVIndex", &[prop_array_i(&[0, 1, 2], false)], &[]),
    ]);
    let mat_layer = node(4, "LayerElementMaterial", &[], &[
        node(4, "Materials", &[prop_array_i(&[0], false)], &[]),
        node(4, "MappingInformationType", &[prop_str("AllSame")], &[]),
    ]);
    let geometry = node(4, "Geometry", &[prop_i64(200), prop_str("Box"), prop_str("")], &[vertices, poly, normal, uv, mat_layer]);

    // Models.
    let root_model = node(4, "Model", &[prop_i64(100), prop_str("Root"), prop_str("")], &[
        node(4, "Lcl Translation", &[prop_array_d(&[0.0, 0.0, 0.0], false)], &[]),
        node(4, "Lcl Scaling", &[prop_array_d(&[1.0, 1.0, 1.0], false)], &[]),
    ]);
    let child_model = node(4, "Model", &[prop_i64(101), prop_str("Child"), prop_str("")], &[
        node(4, "Lcl Translation", &[prop_array_d(&[1.0, 2.0, 3.0], false)], &[]),
    ]);

    // Material.
    let material = node(4, "Material", &[prop_i64(300), prop_str("Mat"), prop_str("")], &[
        node(4, "Diffuse", &[prop_array_d(&[0.8, 0.2, 0.1], false)], &[]),
        node(4, "Ambient", &[prop_array_d(&[0.1, 0.1, 0.1], false)], &[]),
        node(4, "Specular", &[prop_array_d(&[0.5, 0.5, 0.5], false)], &[]),
        node(4, "Shininess", &[prop_array_d(&[25.0], false)], &[]),
        node(4, "Opacity", &[prop_array_d(&[1.0], false)], &[]),
        node(4, "DoubleSided", &[prop_bool(true)], &[]),
    ]);

    // Texture (external reference) and Video (embedded).
    let texture = node(4, "Texture", &[prop_i64(400), prop_str("DiffuseTex"), prop_str("")], &[
        node(4, "RelativeFilename", &[prop_str("textures/head.png")], &[]),
    ]);
    let video = node(4, "Video", &[prop_i64(500), prop_str("HeadVideo"), prop_str("")], &[
        node(4, "RelativeFilename", &[prop_str("textures/head.png")], &[]),
        node(4, "Content", &[prop_raw(b"\x89PNG\r\n\x1a\n")], &[]),
    ]);

    let objects = node(4, "Objects", &[], &[root_model, child_model, geometry, material, texture, video]);
    root.push(objects);

    // Connections.
    let c_parent = node(4, "C", &[prop_str("OO"), prop_i64(101), prop_i64(100), prop_str("")], &[]);
    let c_mesh = node(4, "C", &[prop_str("OO"), prop_i64(200), prop_i64(101), prop_str("")], &[]);
    let c_mat = node(4, "C", &[prop_str("OO"), prop_i64(300), prop_i64(200), prop_str("")], &[]);
    let c_tex = node(4, "C", &[prop_str("OP"), prop_i64(400), prop_i64(300), prop_str("DiffuseColor")], &[]);
    let c_video = node(4, "C", &[prop_str("OO"), prop_i64(500), prop_i64(400), prop_str("")], &[]);
    let connections = node(4, "Connections", &[], &[c_parent, c_mesh, c_mat, c_tex, c_video]);
    root.push(connections);

    let mut bytes = header(7300);
    append_nodes(&mut bytes, root.concat());
    bytes
}

#[test]
fn probe_recognizes_binary_and_rejects_bad_header() {
    let bytes = sample_fbx();
    let p = probe(&bytes).expect("sample should probe");
    assert_eq!(p.kind, FormatKind::Binary);
    assert_eq!(p.version, 7300);

    let bad = probe(b"not an fbx at all, just text padding");
    assert!(matches!(bad, Err(FbxError { code: FbxErrorCode::MagicMismatch, .. })));

    let mut bad_version = header(6000);
    bad_version.extend(vec![0u8; 32]);
    assert!(matches!(probe(&bad_version), Err(FbxError { code: FbxErrorCode::UnsupportedVersion, .. })));

    let truncated = probe(&bytes[..10]);
    assert!(matches!(truncated, Err(FbxError { code: FbxErrorCode::Truncated, .. })));
}

#[test]
fn binary_static_document_extracts_geometry_material_texture_and_axis() {
    let bytes = sample_fbx();
    let mut map = BTreeMap::new();
    map.insert("textures/head.png".to_string(), b"\x89PNG\r\n\x1a\n".to_vec());
    let resolver = MemoryResolver::from_map(map).expect("resolver builds");
    let doc = import_fbx(&bytes, &resolver, BuildMode::Soft).expect("sample should import");

    assert_eq!(doc.models.len(), 2);
    let root = &doc.models[0];
    let child = &doc.models[1];
    assert_eq!(root.source_id, 100);
    assert_eq!(root.parent_model, -1);
    assert_eq!(child.source_id, 101);
    assert_eq!(child.parent_model, 100);
    assert_eq!(child.translation, Some([1.0, 2.0, 3.0]));

    assert_eq!(doc.meshes.len(), 1);
    let mesh = &doc.meshes[0];
    assert_eq!(mesh.source_id, 200);
    assert_eq!(mesh.vertices.len(), 4);
    assert_eq!(mesh.vertices[0], [0.0, 0.0, 0.0]);
    assert_eq!(mesh.polygons.len(), 1);
    assert_eq!(mesh.polygons[0], vec![0u32, 1, 2]);
    let normals = mesh.normals.as_ref().expect("normal layer present");
    assert_eq!(normals.normals.len(), 3);
    let uv = mesh.uvs.as_ref().expect("uv layer present");
    assert_eq!(uv.uv.len(), 3);
    assert_eq!(mesh.materials.as_ref().expect("material layer present").materials, vec![0]);

    assert_eq!(doc.materials.len(), 1);
    let material = &doc.materials[0];
    assert_eq!(material.diffuse, Some([0.8, 0.2, 0.1]));
    assert_eq!(material.opacity, Some(1.0));
    assert_eq!(material.double_sided, Some(true));
    assert_eq!(material.texture_ids, vec![400]);

    assert_eq!(doc.textures.len(), 2);
    let texture = &doc.textures[0];
    assert_eq!(texture.source_id, 400);
    match &texture.source {
        TextureSource::External { stored_path, normalized_uri } => {
            assert_eq!(stored_path, "textures/head.png");
            assert_eq!(normalized_uri, "textures/head.png");
        }
        other => panic!("expected external texture, got {other:?}"),
    }
    let video = &doc.textures[1];
    assert_eq!(video.source_id, 500);
    match &video.source {
        TextureSource::Embedded(bytes) => assert_eq!(bytes, b"\x89PNG\r\n\x1a\n"),
        other => panic!("expected embedded video, got {other:?}"),
    }

    assert_eq!(doc.axis.unit_scale_factor, 1.0);
    assert_eq!(doc.axis.up_axis, Some(1));
    assert_eq!(doc.axis.front_axis, Some(2));
    assert_eq!(doc.axis.coord_axis, Some(0));

    assert_eq!(doc.mapping.meshes, vec![200]);
    assert_eq!(doc.mapping.materials, vec![300]);
    assert_eq!(doc.connections.len(), 5);
}

#[test]
fn compressed_array_decodes_through_zlib() {
    let vertices = [0.0f64, 0.0, 0.0, 1.0, 2.0, 3.0];
    let vert_node = node(4, "Vertices", &[prop_array_d(&vertices, true)], &[]);
    let poly = node(4, "PolygonVertexIndex", &[prop_array_i(&[0, -2], false)], &[]);
    let geometry = node(4, "Geometry", &[prop_i64(200), prop_str("Box"), prop_str("")], &[vert_node, poly]);
    let objects = node(4, "Objects", &[], &[geometry]);
    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);

    let doc = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect("compressed sample imports");
    let mesh = &doc.meshes[0];
    assert_eq!(mesh.vertices.len(), 2);
    assert_eq!(mesh.vertices[1], [1.0, 2.0, 3.0]);
}

#[test]
fn bad_polygon_index_reports_index_out_of_range() {
    let vert = node(4, "Vertices", &[prop_array_d(&[0.0, 0.0, 0.0], false)], &[]);
    let poly = node(4, "PolygonVertexIndex", &[prop_array_i(&[99, -2], false)], &[]);
    let geometry = node(4, "Geometry", &[prop_i64(200), prop_str("Box"), prop_str("")], &[vert, poly]);
    let objects = node(4, "Objects", &[], &[geometry]);
    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);

    let err = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect_err("out-of-range index must fail");
    assert_eq!(err.code, FbxErrorCode::IndexOutOfRange);
}

#[test]
fn compressed_array_length_mismatch_reports_array_compression() {
    // Announce 3 f64 elements but hand a raw 1-element payload as if compressed.
    let mut payload = Vec::new();
    payload.extend(0.0f64.to_le_bytes());
    let mut bad = vec![b'd'];
    bad.extend(w32(3));
    bad.extend(w32(0));
    bad.extend(w32(payload.len() as u32));
    bad.extend(payload);
    let vert = node(4, "Vertices", &[bad], &[]);
    let geometry = node(4, "Geometry", &[prop_i64(200), prop_str("Box"), prop_str("")], &[vert]);
    let objects = node(4, "Objects", &[], &[geometry]);
    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);

    let err = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect_err("length mismatch must fail");
    assert_eq!(err.code, FbxErrorCode::ArrayCompression);
}

#[test]
fn truncated_node_stream_reports_sentinel_or_truncated() {
    let mut bytes = header(7300);
    append_nodes(&mut bytes, node(4, "Objects", &[prop_i64(1)], &[]));
    bytes.truncate(bytes.len() - 5);
    let err = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect_err("truncated stream must fail");
    assert!(matches!(err.code, FbxErrorCode::Truncated | FbxErrorCode::SentinelMissing | FbxErrorCode::OffsetOutOfRange));
}

#[test]
fn missing_external_texture_is_soft_diagnostic() {
    let texture = node(4, "Texture", &[prop_i64(400), prop_str("Lost"), prop_str("")], &[
        node(4, "RelativeFilename", &[prop_str("missing.png")], &[]),
    ]);
    let objects = node(4, "Objects", &[], &[texture]);
    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);

    let doc = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect("soft mode keeps the document");
    let texture = &doc.textures[0];
    assert!(matches!(texture.source, TextureSource::Missing));
    assert!(doc.losses.soft_entries.iter().any(|e| e.code == FbxErrorCode::ResourceUnavailable.as_str()));
}

#[test]
fn ascii_sample_imports_geometry_and_connections() {
    let text = "; FBX 7.3.0 project file\nFBXHeaderExtension:  {\n}\nObjects:  {\n    Geometry: 200, \"Box\", \"\" {\n        Vertices: * { a: 0.0, 0.0, 0.0, 1.0, 0.0, 0.0 }\n        PolygonVertexIndex: * { a: 0, 1 }\n    }\n}\nConnections:  {\n    C: \"OO\", 200, 100, \"\" {\n    }\n}\n";
    let p = probe(text.as_bytes()).expect("ascii header recognized");
    assert_eq!(p.kind, FormatKind::Ascii);
    assert_eq!(p.version, 7300);

    let doc = import_fbx(text.as_bytes(), &MemoryResolver::new(), BuildMode::Soft).expect("ascii sample imports");
    assert_eq!(doc.meshes.len(), 1);
    assert_eq!(doc.meshes[0].vertices.len(), 2);
    assert_eq!(doc.connections.len(), 1);
}

#[test]
fn ascii_bad_syntax_reports_stable_error() {
    let broken = "; FBX 7.3.0 project file\nObjects:  {\n    Geometry: 200, \"Box\" {\n        Vertices: * { a: 0.0\n";
    let err = import_fbx(broken.as_bytes(), &MemoryResolver::new(), BuildMode::Soft).expect_err("broken ascii must fail");
    assert!(matches!(err.code, FbxErrorCode::Truncated | FbxErrorCode::MalformedSegment));
}

fn identity_matrix() -> Vec<f64> {
    vec![1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]
}

/// Binary skeleton + cluster + skin + animation fixture with explicit pivots,
/// pre-rotation and geometric pivot.
fn skeleton_fbx() -> Vec<u8> {
    let vertices = node(4, "Vertices", &[prop_array_d(&[0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0], false)], &[]);
    let poly = node(4, "PolygonVertexIndex", &[prop_array_i(&[0, 1, -3], false)], &[]);
    let geometry = node(4, "Geometry", &[prop_i64(200), prop_str("Box"), prop_str("")], &[vertices, poly]);

    let root_model = node(4, "Model", &[prop_i64(100), prop_str("Root"), prop_str("")], &[
        node(4, "Lcl Translation", &[prop_array_d(&[0.0, 0.0, 0.0], false)], &[]),
    ]);
    let arm = node(4, "LimbNode", &[prop_i64(101), prop_str("Arm"), prop_str("")], &[
        node(4, "Lcl Translation", &[prop_array_d(&[1.0, 0.0, 0.0], false)], &[]),
        node(4, "PreRotation", &[prop_array_d(&[10.0, 20.0, 30.0], false)], &[]),
        node(4, "RotationPivot", &[prop_array_d(&[0.5, 0.0, 0.0], false)], &[]),
        node(4, "GeometricTranslation", &[prop_array_d(&[0.0, 1.0, 0.0], false)], &[]),
    ]);
    let hand = node(4, "Bone", &[prop_i64(102), prop_str("Hand"), prop_str("")], &[
        node(4, "Lcl Translation", &[prop_array_d(&[0.0, 1.0, 0.0], false)], &[]),
    ]);

    let cluster = node(4, "Cluster", &[prop_i64(300), prop_str("ArmCluster"), prop_str("")], &[
        node(4, "WeightIndexArray", &[prop_array_i(&[0, 1], false)], &[]),
        node(4, "WeightArray", &[prop_array_d(&[0.7, 0.3], false)], &[]),
        node(4, "Transform", &[prop_array_d(&identity_matrix(), false)], &[]),
        node(4, "TransformLink", &[prop_array_d(&identity_matrix(), false)], &[]),
    ]);
    let skin = node(4, "Skin", &[prop_i64(400), prop_str("BodySkin"), prop_str("")], &[]);

    let curve = node(4, "AnimationCurve", &[prop_i64(503), prop_str(""), prop_str("")], &[
        node(4, "KeyValueTime", &[prop_array_d(&[0.0, 0.5], false)], &[]),
        node(4, "KeyValueFloat", &[prop_array_d(&[1.0, 2.0], false)], &[]),
    ]);
    let curve_node = node(4, "AnimationCurveNode", &[prop_i64(502), prop_str("Arm"), prop_str("Lcl Translation")], &[curve]);
    let layer = node(4, "AnimationLayer", &[prop_i64(501), prop_str("BaseLayer"), prop_str("")], &[curve_node]);
    let stack = node(4, "AnimationStack", &[prop_i64(500), prop_str("Idle"), prop_str("")], &[layer]);
    let takes = node(4, "Takes", &[], &[stack]);

    let objects = node(4, "Objects", &[], &[root_model, arm, hand, geometry, cluster, skin]);

    let edges = [
        node(4, "C", &[prop_str("OO"), prop_i64(101), prop_i64(100), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(102), prop_i64(101), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(200), prop_i64(101), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(300), prop_i64(101), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(300), prop_i64(200), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(400), prop_i64(200), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(400), prop_i64(300), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(503), prop_i64(502), prop_str("")], &[]),
        node(4, "C", &[prop_str("OP"), prop_i64(502), prop_i64(101), prop_str("Lcl Translation")], &[]),
    ];
    let connections = node(4, "Connections", &[], &edges);

    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);
    append_nodes(&mut bytes, connections);
    append_nodes(&mut bytes, takes);
    bytes
}

#[test]
fn binary_extracts_skeleton_cluster_skin_and_animation_records() {
    let doc = import_fbx(&skeleton_fbx(), &MemoryResolver::new(), BuildMode::Soft).expect("skeleton fixture imports");

    assert_eq!(doc.models.len(), 3);
    let arm = doc.models.iter().find(|m| m.source_id == 101).expect("arm bone");
    assert_eq!(arm.class, ModelClass::LimbNode);
    assert_eq!(arm.parent_model, 100);
    assert_eq!(arm.translation, Some([1.0, 0.0, 0.0]));
    assert_eq!(arm.pre_rotation, Some([10.0, 20.0, 30.0]));
    assert_eq!(arm.rotation_pivot, Some([0.5, 0.0, 0.0]));
    assert_eq!(arm.geometric_translation, Some([0.0, 1.0, 0.0]));
    let hand = doc.models.iter().find(|m| m.source_id == 102).expect("hand bone");
    assert_eq!(hand.class, ModelClass::Bone);
    assert_eq!(hand.parent_model, 101);

    assert_eq!(doc.clusters.len(), 1);
    let cluster = &doc.clusters[0];
    assert_eq!(cluster.bone_id, 101);
    assert_eq!(cluster.geometry_id, 200);
    assert_eq!(cluster.weights, vec![(0, 0.7), (1, 0.3)]);
    assert!(cluster.transform.as_ref().is_some());
    assert!(cluster.transform_link.as_ref().is_some());

    assert_eq!(doc.skins.len(), 1);
    let skin = &doc.skins[0];
    assert_eq!(skin.geometry_id, 200);
    assert_eq!(skin.cluster_ids, vec![300]);

    assert_eq!(doc.animation_tracks.len(), 1);
    let track = &doc.animation_tracks[0];
    assert_eq!(track.stack_id, 500);
    assert_eq!(track.stack_name, "Idle");
    assert_eq!(track.layer_name, "BaseLayer");
    assert_eq!(track.node_id, 101);
    assert_eq!(track.property, "Lcl Translation");
    assert_eq!(track.times, vec![0.0, 0.5]);
    assert_eq!(track.values, vec![1.0, 2.0]);

    assert_eq!(doc.mapping.clusters, vec![300]);
    assert_eq!(doc.mapping.skins, vec![400]);
}

#[test]
fn model_parent_cycle_is_fatal_and_publishes_no_document() {
    let a = node(4, "Model", &[prop_i64(10), prop_str("A"), prop_str("")], &[]);
    let b = node(4, "Model", &[prop_i64(11), prop_str("B"), prop_str("")], &[]);
    let objects = node(4, "Objects", &[], &[a, b]);
    let edges = [
        node(4, "C", &[prop_str("OO"), prop_i64(10), prop_i64(11), prop_str("")], &[]),
        node(4, "C", &[prop_str("OO"), prop_i64(11), prop_i64(10), prop_str("")], &[]),
    ];
    let connections = node(4, "Connections", &[], &edges);
    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);
    append_nodes(&mut bytes, connections);

    let err = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect_err("parent cycle must fail");
    assert_eq!(err.code, FbxErrorCode::ReferenceCycle);
    assert!(err.message.contains("cycle"));
}

#[test]
fn cluster_weight_index_out_of_range_is_fatal() {
    let vertices = node(4, "Vertices", &[prop_array_d(&[0.0, 0.0, 0.0], false)], &[]);
    let poly = node(4, "PolygonVertexIndex", &[prop_array_i(&[0, -1], false)], &[]);
    let geometry = node(4, "Geometry", &[prop_i64(200), prop_str("Box"), prop_str("")], &[vertices, poly]);
    let cluster = node(4, "Cluster", &[prop_i64(300), prop_str("C"), prop_str("")], &[
        node(4, "WeightIndexArray", &[prop_array_i(&[5], false)], &[]),
        node(4, "WeightArray", &[prop_array_d(&[1.0], false)], &[]),
    ]);
    let objects = node(4, "Objects", &[], &[geometry, cluster]);
    let edges = [
        node(4, "C", &[prop_str("OO"), prop_i64(300), prop_i64(200), prop_str("")], &[]),
    ];
    let connections = node(4, "Connections", &[], &edges);
    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);
    append_nodes(&mut bytes, connections);

    let err = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect_err("out-of-range cluster index must fail");
    assert_eq!(err.code, FbxErrorCode::IndexOutOfRange);
}

#[test]
fn connects_native_motion_objects_and_converts_ticks_without_mesh() {
    let record = |class, id, name, children: &[Vec<u8>]| node(4, class, &[prop_i64(id), prop_str(name), prop_str("LimbNode")], children);
    let times: Vec<_> = [0i64, 23_093_079_000].into_iter().flat_map(i64::to_le_bytes).collect();
    let values: Vec<_> = [1.0f32, 4.0].into_iter().flat_map(f32::to_le_bytes).collect();
    let curve = record("AnimationCurve", 5, "", &[
        node(4, "KeyTime", &[array_payload(b'l', &times, 8, true)], &[]),
        node(4, "KeyValueFloat", &[array_payload(b'f', &values, 4, true)], &[]),
        node(4, "KeyAttrFlags", &[prop_array_i(&[4], false)], &[]),
        node(4, "KeyAttrRefCount", &[prop_array_i(&[2], false)], &[]),
    ]);
    let objects = node(4, "Objects", &[], &[
        record("Model", 1, "hip", &[]), record("AnimationStack", 2, "Run", &[]),
        record("AnimationLayer", 3, "Base", &[]), record("AnimationCurveNode", 4, "T", &[]), curve,
    ]);
    let connect = |kind, src, dst, property| node(4, "C", &[prop_str(kind), prop_i64(src), prop_i64(dst), prop_str(property)], &[]);
    let edges = node(4, "Connections", &[], &[
        connect("OO", 3, 2, ""), connect("OO", 4, 3, ""),
        connect("OP", 4, 1, "Lcl Translation"), connect("OP", 5, 4, "d|X"),
    ]);
    let mut bytes = header(7400);
    append_nodes(&mut bytes, objects);
    append_nodes(&mut bytes, edges);
    let asset = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).unwrap();
    assert!(asset.meshes.is_empty());
    let [track] = asset.animation_tracks.as_slice() else { panic!("expected one linked track") };
    assert_eq!((track.node_id, track.stack_name.as_str(), track.property.as_str(), track.component.as_deref()), (1, "Run", "Lcl Translation", Some("d|X")));
    assert_eq!(track.times, [0.0, 0.5]);
    assert_eq!(track.values, [1.0, 4.0]);
    assert_eq!(track.key_flags, [4]);
    assert_eq!(track.key_flag_runs, [2]);
}

#[test]
fn animation_curve_time_value_length_mismatch_is_fatal() {
    let curve = node(4, "AnimationCurve", &[prop_i64(503), prop_str(""), prop_str("")], &[
        node(4, "KeyValueTime", &[prop_array_d(&[0.0, 0.5], false)], &[]),
        node(4, "KeyValueFloat", &[prop_array_d(&[1.0], false)], &[]),
    ]);
    let curve_node = node(4, "AnimationCurveNode", &[prop_i64(502), prop_str("Arm"), prop_str("")], &[curve]);
    let layer = node(4, "AnimationLayer", &[prop_i64(501), prop_str("Base"), prop_str("")], &[curve_node]);
    let stack = node(4, "AnimationStack", &[prop_i64(500), prop_str("Idle"), prop_str("")], &[layer]);
    let takes = node(4, "Takes", &[], &[stack]);
    let objects = node(4, "Objects", &[], &[]);
    let mut bytes = header(7300);
    append_nodes(&mut bytes, objects);
    append_nodes(&mut bytes, takes);

    let err = import_fbx(&bytes, &MemoryResolver::new(), BuildMode::Soft).expect_err("mismatched curve lengths must fail");
    assert_eq!(err.code, FbxErrorCode::MalformedSegment);
}

#[test]
fn ascii_extracts_skeleton_cluster_skin_and_animation_like_binary() {
    let text = r#"; FBX 7.3.0 project file
Objects:  {
    Geometry: 200, "Box", "" {
        Vertices: * { a: 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0 }
        PolygonVertexIndex: * { a: 0, 1, -3 }
    }
    Model: 100, "Root", "" {
        Properties70: {
            P: "Lcl Translation", "Lcl Translation", "A", "", 0.0, 0.0, 0.0
        }
    }
    LimbNode: 101, "Arm", "" {
        Properties70: {
            P: "Lcl Translation", "Lcl Translation", "A", "", 1.0, 0.0, 0.0
            P: "PreRotation", "PreRotation", "A", "", 10.0, 20.0, 30.0
            P: "RotationPivot", "RotationPivot", "A", "", 0.5, 0.0, 0.0
            P: "GeometricTranslation", "GeometricTranslation", "A", "", 0.0, 1.0, 0.0
        }
    }
    Bone: 102, "Hand", "" {
        Properties70: {
            P: "Lcl Translation", "Lcl Translation", "A", "", 0.0, 1.0, 0.0
        }
    }
    Cluster: 300, "ArmCluster", "" {
        WeightIndexArray: * { a: 0, 1 }
        WeightArray: * { a: 0.7, 0.3 }
        Transform: * { a: 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1 }
        TransformLink: * { a: 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1, 0, 0, 0, 0, 1 }
    }
    Skin: 400, "BodySkin", "" {
    }
}
Connections:  {
    C: "OO", 101, 100, "" { }
    C: "OO", 102, 101, "" { }
    C: "OO", 200, 101, "" { }
    C: "OO", 300, 101, "" { }
    C: "OO", 300, 200, "" { }
    C: "OO", 400, 200, "" { }
    C: "OO", 400, 300, "" { }
    C: "OO", 503, 502, "" { }
    C: "OP", 502, 101, "Lcl Translation" { }
}
Takes:  {
    AnimationStack: 500, "Idle", "" {
        AnimationLayer: 501, "BaseLayer", "" {
            AnimationCurveNode: 502, "Arm", "Lcl Translation" {
                AnimationCurve: 503, "", "" {
                    KeyValueTime: * { a: 0.0, 0.5 }
                    KeyValueFloat: * { a: 1.0, 2.0 }
                }
            }
        }
    }
}
"#;
    let doc = import_fbx(text.as_bytes(), &MemoryResolver::new(), BuildMode::Soft).expect("ascii skeleton imports");

    assert_eq!(doc.models.len(), 3);
    let arm = doc.models.iter().find(|m| m.source_id == 101).expect("arm bone");
    assert_eq!(arm.class, ModelClass::LimbNode);
    assert_eq!(arm.parent_model, 100);
    assert_eq!(arm.pre_rotation, Some([10.0, 20.0, 30.0]));
    assert_eq!(arm.rotation_pivot, Some([0.5, 0.0, 0.0]));
    assert_eq!(arm.geometric_translation, Some([0.0, 1.0, 0.0]));
    let hand = doc.models.iter().find(|m| m.source_id == 102).expect("hand bone");
    assert_eq!(hand.class, ModelClass::Bone);
    assert_eq!(hand.parent_model, 101);

    assert_eq!(doc.clusters.len(), 1);
    let cluster = &doc.clusters[0];
    assert_eq!(cluster.bone_id, 101);
    assert_eq!(cluster.geometry_id, 200);
    assert_eq!(cluster.weights, vec![(0, 0.7), (1, 0.3)]);
    assert!(cluster.transform.is_some());
    assert!(cluster.transform_link.is_some());

    assert_eq!(doc.skins.len(), 1);
    assert_eq!(doc.skins[0].geometry_id, 200);
    assert_eq!(doc.skins[0].cluster_ids, vec![300]);

    assert_eq!(doc.animation_tracks.len(), 1);
    let track = &doc.animation_tracks[0];
    assert_eq!(track.stack_name, "Idle");
    assert_eq!(track.layer_name, "BaseLayer");
    assert_eq!(track.node_id, 101);
    assert_eq!(track.property, "Lcl Translation");
    assert_eq!(track.times, vec![0.0, 0.5]);
    assert_eq!(track.values, vec![1.0, 2.0]);
}

#[test]
fn resource_path_normalization_handles_backslash_and_unicode() {
    let map = BTreeMap::new();
    let resolver = MemoryResolver::from_map(map).unwrap();
    let uri = normalize_uri("textures\\head.png").expect("backslash path normalizes");
    assert_eq!(uri, "textures/head.png");
    let _ = resolver;
}

#[test]
fn resource_path_keeps_unicode_and_rejects_traversal() {
    let uri = normalize_uri("贴图/背景.png").expect("unicode path normalizes");
    assert_eq!(uri, "贴图/背景.png");
    assert!(normalize_uri("../evil.png").is_err());
    assert!(normalize_uri("a/../../evil.png").is_err());
}

#[test]
fn resource_resolver_rejects_basename_ambiguity() {
    let mut map = BTreeMap::new();
    map.insert("dir-a/head.png".to_string(), b"png-a".to_vec());
    map.insert("dir-b/head.png".to_string(), b"png-b".to_vec());
    let resolver = MemoryResolver::from_map(map).expect("resolver builds");
    // Full-path lookup still works.
    assert!(resolve_disambiguated(&resolver, "dir-a/head.png").unwrap().is_some());
    // A bare basename match across two directories is an ambiguity, not a guess.
    let err = resolve_disambiguated(&resolver, "head.png").expect_err("ambiguous basename");
    assert_eq!(err.code, FbxErrorCode::AmbiguousResource);
}

#[test]
fn package_entry_resolves_sibling_directories_without_basename_or_escape() {
    use data_binary_fbx::resolve::ResourceResolver;
    let resolver = MemoryResolver::from_map(BTreeMap::from([
        ("Textures/馬.tga".to_owned(), vec![42]),
        ("Other/馬.tga".to_owned(), vec![84]),
    ])).unwrap().with_asset_entry("fbx/馬.fbx").unwrap();
    let uri = resolver.reference_uri(r"..\Textures\馬.tga").unwrap();
    assert_eq!(uri, "Textures/馬.tga");
    assert_eq!(resolver.resolve(&uri), Some([42].as_slice()));
    assert!(resolver.reference_uri("../../Textures/馬.tga").is_err());
    assert!(resolver.reference_uri("C:/Textures/馬.tga").is_err());
}
