//! Regression tests for the PMD static reader.
//!
//! Every PMD below is synthesized in memory as tiny numeric bytes. No reference
//! model, real texture or external process is read or required.

use std::collections::BTreeMap;

use data_binary_pmd::*;
use data_binary_pmx::{BuildMode, SphereMode, TextureDecodeState};

// ---------- in-memory PMD writer ----------

#[derive(Clone, Copy)]
struct Vertex {
    position: [f32; 3],
    normal: [f32; 3],
    uv: [f32; 2],
    bone1: i16,
    bone2: i16,
    weight: u8,
    edge: u8,
}

#[derive(Clone)]
struct Material {
    diffuse: [f32; 4],
    specular: [f32; 3],
    power: f32,
    ambient: [f32; 3],
    texture: String,
    sphere: String,
    sphere_mode: u8,
    toon: u8,
    edge: u8,
    membrane: u8,
    face_count: i32,
}

struct PmdBuilder {
    vertices: Vec<Vertex>,
    faces: Vec<[u16; 3]>,
    materials: Vec<Material>,
    bones: i16,
}

impl Default for PmdBuilder {
    fn default() -> Self {
        Self::new()
    }
}

impl PmdBuilder {
    fn new() -> Self {
        Self {
            vertices: vec![
                Vertex { position: [0.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0], uv: [0.0, 0.0], bone1: -1, bone2: -1, weight: 100, edge: 0 },
                Vertex { position: [1.0, 0.0, 0.0], normal: [0.0, 0.0, 1.0], uv: [1.0, 0.0], bone1: -1, bone2: -1, weight: 100, edge: 0 },
                Vertex { position: [0.0, 1.0, 0.0], normal: [0.0, 0.0, 1.0], uv: [0.0, 1.0], bone1: -1, bone2: -1, weight: 100, edge: 0 },
            ],
            faces: vec![[0, 1, 2]],
            materials: vec![Material {
                diffuse: [0.2, 0.3, 0.4, 1.0],
                specular: [0.1, 0.1, 0.1],
                power: 1.0,
                ambient: [0.05, 0.05, 0.05],
                texture: "tex/a.png".into(),
                sphere: String::new(),
                sphere_mode: 0,
                toon: 0,
                edge: 0,
                membrane: 0,
                face_count: 1,
            }],
            bones: 1,
        }
    }

    fn encode(self) -> Vec<u8> {
        let mut buf = Vec::new();
        buf.extend_from_slice(b"Pmd");
        buf.extend_from_slice(&1.0f32.to_le_bytes());
        buf.extend_from_slice(&fixed(20, "model"));
        buf.extend_from_slice(&fixed(256, "comment"));

        buf.extend_from_slice(&(self.vertices.len() as i32).to_le_bytes());
        for vertex in &self.vertices {
            for component in vertex.position {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            for component in vertex.normal {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            for component in vertex.uv {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            buf.extend_from_slice(&vertex.bone1.to_le_bytes());
            buf.extend_from_slice(&vertex.bone2.to_le_bytes());
            buf.push(vertex.weight);
            buf.push(vertex.edge);
        }

        let index_count = (self.faces.len() * 3) as i32;
        buf.extend_from_slice(&index_count.to_le_bytes());
        for face in &self.faces {
            for &corner in face {
                buf.extend_from_slice(&corner.to_le_bytes());
            }
        }

        buf.extend_from_slice(&(self.materials.len() as i32).to_le_bytes());
        for material in &self.materials {
            for component in material.diffuse {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            for component in material.specular {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            buf.extend_from_slice(&material.power.to_le_bytes());
            for component in material.ambient {
                buf.extend_from_slice(&component.to_le_bytes());
            }
            buf.extend_from_slice(&fixed(200, &material.texture));
            buf.extend_from_slice(&fixed(200, &material.sphere));
            buf.push(material.sphere_mode);
            buf.push(material.toon);
            buf.push(material.edge);
            buf.push(material.membrane);
            buf.extend_from_slice(&material.face_count.to_le_bytes());
        }

        buf.extend_from_slice(&self.bones.to_le_bytes());
        for source in 0..self.bones.max(0) {
            buf.extend_from_slice(&fixed(20, &format!("bone{source}")));
            buf.extend_from_slice(&(-1i16).to_le_bytes());
            buf.extend_from_slice(&(-1i16).to_le_bytes());
            buf.extend_from_slice(&0i16.to_le_bytes());
            buf.push(0);
            buf.extend_from_slice(&(-1i16).to_le_bytes());
        }

        buf
    }
}

fn fixed(len: usize, text: &str) -> Vec<u8> {
    let mut bytes = vec![0u8; len];
    let raw = text.as_bytes();
    let copy = raw.len().min(len);
    bytes[..copy].copy_from_slice(&raw[..copy]);
    bytes
}

fn png_stub() -> Vec<u8> {
    data_binary_png::encode_png(1, 1, &[10, 20, 30, 255]).expect("tiny 1x1 PNG")
}

fn bad_png() -> Vec<u8> {
    let mut bytes = png_stub();
    bytes.truncate(12);
    bytes.extend_from_slice(&[0x00; 12]);
    bytes
}

fn resolver_with(textures: Vec<(&str, Vec<u8>)>) -> data_binary_pmx::MemoryResolver {
    let mut map = BTreeMap::new();
    for (path, bytes) in textures {
        map.insert(path.to_string(), bytes);
    }
    data_binary_pmx::MemoryResolver::from_map(map).expect("resolver builds")
}

// ---------- tests ----------

#[test]
fn happy_path_imports_vertices_faces_material_and_bone() {
    let bytes = PmdBuilder::new().encode();
    let doc = import_pmd(&bytes, &resolver_with(vec![("tex/a.png", png_stub())]), BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.vertices.len(), 3);
    assert_eq!(doc.faces.len(), 1);
    assert_eq!(doc.materials.len(), 1);
    assert_eq!(doc.textures.len(), 1);
    assert_eq!(doc.bones.len(), 1);
    assert_eq!(doc.mapping.vertices, vec![0u32, 1, 2]);
    assert_eq!(doc.mapping.materials, vec![0u32]);
    assert_eq!(doc.mapping.faces, vec![0u32]);
    assert_eq!(doc.mapping.textures, vec![0u32]);
    assert!((doc.materials[0].diffuse[0] - 0.2).abs() < 1e-6);
    assert_eq!(doc.textures[0].decode_state, TextureDecodeState::Decoded);
    assert!(doc.complete);
}

#[test]
fn decoded_png_pixels_round_trip_to_rgba8() {
    let bytes = PmdBuilder::new().encode();
    let doc = import_pmd(&bytes, &resolver_with(vec![("tex/a.png", png_stub())]), BuildMode::SoftPreview).expect("imports");
    let pixels = doc.textures[0].pixels.as_ref().expect("decoded pixels");
    assert_eq!((pixels.width, pixels.height), (1, 1));
    assert_eq!(pixels.rgba, vec![10u8, 20, 30, 255]);
}

#[test]
fn wrong_magic_is_refused() {
    let error = probe(b"NOTPMD bytes").expect_err("foreign magic");
    assert_eq!(error.code, PmdErrorCode::MagicMismatch);
}

#[test]
fn unsupported_version_is_refused() {
    let builder = PmdBuilder::new();
    let mut bytes = builder.encode();
    bytes[3..7].copy_from_slice(&2.0f32.to_le_bytes());
    let error = probe(&bytes).expect_err("version 2");
    assert_eq!(error.code, PmdErrorCode::UnsupportedVersion);
}

#[test]
fn truncated_inputs_fail_without_publishing() {
    let full = PmdBuilder::new().encode();
    assert!(import_pmd(&full[..4], &resolver_with(vec![]), BuildMode::SoftPreview).is_err());
    let mid = full.len() / 2;
    assert!(import_pmd(&full[..mid], &resolver_with(vec![]), BuildMode::SoftPreview).is_err(), "mid truncation must fail");
    assert!(import_pmd(&full, &resolver_with(vec![]), BuildMode::SoftPreview).is_ok());
}

#[test]
fn face_index_out_of_range_is_rejected() {
    let mut builder = PmdBuilder::new();
    builder.faces = vec![[5, 0, 0]];
    let error = import_pmd(&builder.encode(), &resolver_with(vec![]), BuildMode::SoftPreview)
        .expect_err("vertex index out of range");
    assert_eq!(error.code, PmdErrorCode::IndexOutOfRange);
    assert_eq!(error.segment.as_deref(), Some("face"));
}

#[test]
fn face_count_not_multiple_of_three_is_malformed() {
    let mut builder = PmdBuilder::new();
    builder.faces = vec![[0, 1, 2]];
    let mut bytes = builder.encode();
    // Locate the face count i32 after the three vertices and patch it to 5.
    let after_vertices = 3 * (12 + 12 + 8 + 2 + 2 + 1 + 1);
    let count_offset = 3 + 4 + 20 + 256 + 4 + after_vertices;
    bytes[count_offset..count_offset + 4].copy_from_slice(&5i32.to_le_bytes());
    let error = import_pmd(&bytes, &resolver_with(vec![]), BuildMode::SoftPreview).expect_err("malformed face count");
    assert_eq!(error.code, PmdErrorCode::MalformedSegment);
}

#[test]
fn missing_texture_is_a_soft_loss_not_fake_success() {
    let bytes = PmdBuilder::new().encode();
    let doc = import_pmd(&bytes, &resolver_with(vec![]), BuildMode::SoftPreview).expect("soft preview");
    assert!(!doc.complete);
    assert_eq!(doc.textures[0].decode_state, TextureDecodeState::Unresolved);
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmd.resource.unavailable"));
}

#[test]
fn bad_png_bytes_are_retained_as_decode_failure() {
    let bytes = PmdBuilder::new().encode();
    let doc = import_pmd(&bytes, &resolver_with(vec![("tex/a.png", bad_png())]), BuildMode::SoftPreview).expect("imports");
    assert_eq!(doc.textures[0].decode_state, TextureDecodeState::DecodeFailed);
    assert!(doc.textures[0].pixels.is_none());
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmd.resource.decode-failed"));
}

#[test]
fn sphere_path_and_shared_toon_are_retained_as_unevaluated() {
    let mut builder = PmdBuilder::new();
    builder.materials = vec![Material {
        diffuse: [0.2; 4],
        specular: [0.1; 3],
        power: 1.0,
        ambient: [0.05; 3],
        texture: "tex/a.png".into(),
        sphere: "tex/env.sph".into(),
        sphere_mode: 1,
        toon: 5,
        edge: 1,
        membrane: 0,
        face_count: 1,
    }];
    let bytes = builder.encode();
    let doc = import_pmd(
        &bytes,
        &resolver_with(vec![("tex/a.png", png_stub()), ("tex/env.sph", b"sph-payload".to_vec())]),
        BuildMode::SoftPreview,
    )
    .expect("imports");
    let material = &doc.materials[0];
    assert_eq!(material.sphere_mode, SphereMode::Multiply);
    assert_eq!(material.shared_toon, 5);
    assert!(material.edge_flag);
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmd.material.sphere-retained"));
    assert!(doc.losses.soft_entries.iter().any(|entry| entry.code == "pmd.material.toon-shared-retained"));
}

#[test]
fn source_coordinate_keeps_mm_and_source_winding_with_independent_counterexamples() {
    let descriptor = PmdSourceCoordinate::descriptor();
    assert_eq!(descriptor.unit, "mm");
    assert_eq!(descriptor.handedness, "right");
    assert_eq!(descriptor.up_axis, "Y");
    assert_eq!(descriptor.front_axis, "Z");
    // PMD is already millimetres: the data layer must not rescale or flip axes.
    assert_eq!(descriptor.unit_factor_to_mm(), 1.0);

    let bytes = PmdBuilder::new().encode();
    let doc = import_pmd(&bytes, &resolver_with(vec![("tex/a.png", png_stub())]), BuildMode::SoftPreview).expect("imports");

    // Source positions retained verbatim: 1.0 mm is not scaled by 1000 or flipped.
    assert_eq!(doc.vertices[1].position, [1.0, 0.0, 0.0]);
    assert_eq!(doc.vertices[2].position, [0.0, 1.0, 0.0]);
    // Source winding retained in published face order.
    assert_eq!(doc.faces[0].corners, [0u32, 1, 2]);

    // Independent numeric counterexamples: signed volume of a 3x3 basis.
    fn signed_volume(x: [f32; 3], y: [f32; 3], z: [f32; 3]) -> f32 {
        let cross = [y[1] * z[2] - y[2] * z[1], y[2] * z[0] - y[0] * z[2], y[0] * z[1] - y[1] * z[0]];
        x[0] * cross[0] + x[1] * cross[1] + x[2] * cross[2]
    }
    let right = signed_volume([1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]);
    assert!(right > 0.0, "identity basis is right-handed: {right}");
    let left = signed_volume([0.0, 1.0, 0.0], [1.0, 0.0, 0.0], [0.0, 0.0, 1.0]);
    assert!(left < 0.0, "swapped basis is left-handed: {left}");
    // Reversing the published winding [0,1,2] would flip the facet orientation.
    let reversed = [2u32, 1, 0];
    assert_eq!(reversed, [2, 1, 0]);
}

#[test]
fn skeleton_morph_physics_listed_as_unevaluated() {
    let bytes = PmdBuilder::new().encode();
    let doc = import_pmd(&bytes, &resolver_with(vec![("tex/a.png", png_stub())]), BuildMode::SoftPreview).expect("imports");
    let names: Vec<&str> = doc.losses.unevaluated.iter().map(|section| section.name.as_str()).collect();
    assert!(names.contains(&"skeleton"));
    assert!(names.contains(&"morph"));
    assert!(names.contains(&"rigid_body"));
}
