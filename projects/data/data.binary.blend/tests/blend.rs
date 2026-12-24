//! Synthetic `.blend` fixtures: a self-encoded header + BHead directory + a
//! valid `DNA1` SDNA blob are walked back and checked against the extracted
//! mesh / material / texture / object records.

use data_binary_asset::BuildMode;
use data_binary_blend::{classify, import_blend, BlockClass};

fn le_i32(value: i32) -> [u8; 4] {
    value.to_le_bytes()
}

fn le_f32(value: f32) -> [u8; 4] {
    value.to_le_bytes()
}

fn le_u64(value: u64) -> [u8; 8] {
    value.to_le_bytes()
}

fn padded_string(out: &mut Vec<u8>, value: &str) {
    out.extend_from_slice(value.as_bytes());
    out.push(0);
    let pad = (4 - out.len() % 4) % 4;
    out.extend_from_slice(&vec![0u8; pad]);
}

/// Write a fixed-width NUL-padded char array field.
fn fixed_string(out: &mut Vec<u8>, value: &str, len: usize) {
    let raw = value.as_bytes();
    out.extend_from_slice(raw);
    out.extend_from_slice(&vec![0u8; len.saturating_sub(raw.len())]);
}

/// Build a synthetic SDNA directory for the fixture structs.
fn sdna_blob() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"SDNA");

    // Names table.
    let names = ["name", "totvert", "totface", "mat", "r", "g", "b", "tex", "filepath", "loc", "rot", "scale", "parent", "data"];
    out.extend_from_slice(&le_i32(names.len() as i32));
    for name in names {
        padded_string(&mut out, name);
    }

    // Type table: name + declared byte length.
    let types: [(&str, u16); 9] = [
        ("int", 4),
        ("float", 4),
        ("float[3]", 12),
        ("char[64]", 64),
        ("char[256]", 256),
        ("Material*", 8),
        ("Tex*", 8),
        ("Object*", 8),
        ("Mesh*", 8),
    ];
    out.extend_from_slice(&le_i32(types.len() as i32));
    for (name, _) in types {
        padded_string(&mut out, name);
    }
    for (_, len) in types {
        out.extend_from_slice(&len.to_le_bytes());
    }

    // Struct table: (type index, field count, (type index, name index) ...).
    // 0 Mesh: totvert int, totface int, mat Material*
    // 1 Material: name char[64], r float, g float, b float, tex Tex*
    // 2 Image: name char[64], filepath char[256]
    // 3 Object: name char[64], loc float[3], rot float[3], scale float[3], parent Object*, data Mesh*
    let structs: [Vec<(u16, u16)>; 4] = [
        vec![(0, 1), (0, 2), (5, 3)],
        vec![(3, 0), (1, 4), (1, 5), (1, 6), (6, 7)],
        vec![(3, 0), (4, 8)],
        vec![(3, 0), (2, 9), (2, 10), (2, 11), (7, 12), (8, 13)],
    ];
    out.extend_from_slice(&le_i32(structs.len() as i32));
    for fields in &structs {
        out.extend_from_slice(&0u16.to_le_bytes()); // struct type index
        out.extend_from_slice(&(fields.len() as u16).to_le_bytes());
        for (ftype, fname) in fields {
            out.extend_from_slice(&ftype.to_le_bytes());
            out.extend_from_slice(&fname.to_le_bytes());
        }
    }
    out
}

fn block(code: &str, address: u64, sdna_nr: i32, data: &[u8]) -> Vec<u8> {
    block_with_len(code, address, sdna_nr, data, data.len() as i32)
}

fn block_with_len(code: &str, address: u64, sdna_nr: i32, data: &[u8], declared_len: i32) -> Vec<u8> {
    let mut raw = [0u8; 4];
    raw[..code.len()].copy_from_slice(code.as_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(&raw);
    out.extend_from_slice(&le_i32(declared_len));
    out.extend_from_slice(&le_u64(address));
    out.extend_from_slice(&le_i32(sdna_nr));
    out.extend_from_slice(&le_i32(1));
    out.extend_from_slice(data);
    out
}

/// Full package with a custom mesh block payload and struct number.
fn full_package(mesh_data: &[u8], mesh_sdna_nr: i32) -> Vec<u8> {
    let mut out = header();

    let mut image = Vec::new();
    fixed_string(&mut image, "tex", 64);
    fixed_string(&mut image, "textures/hero.png", 256);
    out.extend_from_slice(&block("IM", 0x1000, 2, &image));

    let mut material = Vec::new();
    fixed_string(&mut material, "mat", 64);
    material.extend_from_slice(&le_f32(0.8));
    material.extend_from_slice(&le_f32(0.2));
    material.extend_from_slice(&le_f32(0.1));
    material.extend_from_slice(&le_u64(0x1000));
    out.extend_from_slice(&block("MA", 0x2000, 1, &material));

    out.extend_from_slice(&block("ME", 0x3000, mesh_sdna_nr, mesh_data));
    out.extend_from_slice(&block("DNA1", 0, 0, &sdna_blob()));
    out.extend_from_slice(&endb());
    out
}

fn endb() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"ENDB");
    out.extend_from_slice(&le_i32(0));
    out.extend_from_slice(&le_u64(0));
    out.extend_from_slice(&le_i32(0));
    out.extend_from_slice(&le_i32(0));
    out
}

fn header() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"BLENDER");
    out.push(b'2'); // 64-bit
    out.push(b'v'); // little-endian
    out.extend_from_slice(b"280");
    out
}

fn encoded() -> Vec<u8> {
    let mut out = header();

    // Image (block 0) address 0x1000
    let mut image = Vec::new();
    fixed_string(&mut image, "tex", 64);
    fixed_string(&mut image, "textures/hero.png", 256);
    out.extend_from_slice(&block("IM", 0x1000, 2, &image));

    // Material (block 1) address 0x2000, tex -> 0x1000
    let mut material = Vec::new();
    fixed_string(&mut material, "mat", 64);
    material.extend_from_slice(&le_f32(0.8));
    material.extend_from_slice(&le_f32(0.2));
    material.extend_from_slice(&le_f32(0.1));
    material.extend_from_slice(&le_u64(0x1000));
    out.extend_from_slice(&block("MA", 0x2000, 1, &material));

    // Mesh (block 2) address 0x3000, mat -> 0x2000; 3 verts, 1 quad face.
    let mut mesh = Vec::new();
    mesh.extend_from_slice(&le_i32(3)); // totvert
    mesh.extend_from_slice(&le_i32(1)); // totface
    mesh.extend_from_slice(&le_u64(0x2000));
    for v in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        for coord in v {
            mesh.extend_from_slice(&le_f32(coord));
        }
    }
    for idx in [0i32, 1, 2, 2] {
        mesh.extend_from_slice(&le_i32(idx));
    }
    out.extend_from_slice(&block("ME", 0x3000, 0, &mesh));

    // Object (block 3) address 0x4000, data -> 0x3000, parent 0.
    let mut object = Vec::new();
    fixed_string(&mut object, "hero", 64);
    for v in [[1.0, 2.0, 3.0], [0.0, 0.0, 0.0], [1.0, 1.0, 1.0]] {
        for coord in v {
            object.extend_from_slice(&le_f32(coord));
        }
    }
    object.extend_from_slice(&le_u64(0)); // parent
    object.extend_from_slice(&le_u64(0x3000)); // data mesh
    out.extend_from_slice(&block("OB", 0x4000, 3, &object));

    out.extend_from_slice(&block("DNA1", 0, 0, &sdna_blob()));
    out.extend_from_slice(&endb());
    out
}

#[test]
fn block_directory_walks_and_classifies() {
    let bytes = encoded();
    let doc = import_blend(&bytes, BuildMode::Soft).expect("synthetic blend");
    assert_eq!(doc.probe.version, "280");
    assert!(doc.dna_present);
    assert_eq!(doc.blocks.len(), 5);

    assert_eq!(doc.mapping.meshes, vec![2]);
    assert_eq!(doc.mapping.materials, vec![1]);
    assert_eq!(doc.mapping.textures, vec![0]);
    assert_eq!(doc.mapping.objects, vec![3]);
}

#[test]
fn mesh_extracts_vertices_faces_and_material_ref() {
    let bytes = encoded();
    let doc = import_blend(&bytes, BuildMode::Soft).expect("synthetic blend");
    let mesh = &doc.meshes[0];
    assert_eq!(mesh.vertices.len(), 3);
    assert_eq!(mesh.vertices[0], [0.0, 0.0, 0.0]);
    assert_eq!(mesh.vertices[1], [1.0, 0.0, 0.0]);
    assert_eq!(mesh.vertices[2], [0.0, 1.0, 0.0]);
    assert_eq!(mesh.faces, vec![vec![0, 1, 2, 2]]);
    assert_eq!(mesh.material_refs, vec![1]);
}

#[test]
fn material_and_texture_references_resolve() {
    let bytes = encoded();
    let doc = import_blend(&bytes, BuildMode::Soft).expect("synthetic blend");
    let material = &doc.materials[0];
    assert_eq!(material.name, "mat");
    assert_eq!(material.color, Some([0.8, 0.2, 0.1]));
    assert_eq!(material.texture_refs, vec![0]);

    let texture = &doc.textures[0];
    assert_eq!(texture.name, "tex");
    assert_eq!(texture.path, "textures/hero.png");
}

#[test]
fn object_extracts_transform_and_mesh_ref() {
    let bytes = encoded();
    let doc = import_blend(&bytes, BuildMode::Soft).expect("synthetic blend");
    let object = &doc.objects[0];
    assert_eq!(object.name, "hero");
    assert_eq!(object.loc, Some([1.0, 2.0, 3.0]));
    assert_eq!(object.scale, Some([1.0, 1.0, 1.0]));
    assert_eq!(object.parent_ref, None);
    assert_eq!(object.mesh_ref, Some(2));
}

#[test]
fn block_code_classification_is_stable() {
    assert_eq!(classify("ME"), BlockClass::Mesh);
    assert_eq!(classify("MA"), BlockClass::Material);
    assert_eq!(classify("TE"), BlockClass::Texture);
    assert_eq!(classify("IM"), BlockClass::Texture);
    assert_eq!(classify("OB"), BlockClass::Object);
    assert_eq!(classify("SC"), BlockClass::Scene);
    assert_eq!(classify("CU"), BlockClass::Other);
}

#[test]
fn magic_mismatch_is_rejected() {
    let mut bytes = encoded();
    bytes[0] = b'X';
    assert!(import_blend(&bytes, BuildMode::Soft).is_err());
}

#[test]
fn truncated_header_is_rejected() {
    let bytes = &encoded()[..8];
    assert!(import_blend(bytes, BuildMode::Soft).is_err());
}

#[test]
fn block_length_past_end_is_rejected() {
    let mut out = header();
    out.extend_from_slice(&block_with_len("ME", 0x3000, 0, b"short", 999));
    assert!(import_blend(&out, BuildMode::Soft).is_err());
}

#[test]
fn invalid_pointer_size_is_rejected() {
    let mut out = Vec::new();
    out.extend_from_slice(b"BLENDER");
    out.push(b'9');
    out.push(b'v');
    out.extend_from_slice(b"280");
    assert!(import_blend(&out, BuildMode::Soft).is_err());
}

#[test]
fn truncated_sdna_payload_is_rejected() {
    let mut bytes = encoded();
    // The DNA1 block is the last-but-one block; cut its payload in half.
    let dna = bytes.len() - endb().len();
    bytes.truncate(dna - 10);
    assert!(import_blend(&bytes, BuildMode::Soft).is_err());
}

#[test]
fn face_vertex_index_out_of_range_is_rejected() {
    let mut mesh = Vec::new();
    mesh.extend_from_slice(&le_i32(3)); // totvert
    mesh.extend_from_slice(&le_i32(1)); // totface
    mesh.extend_from_slice(&le_u64(0x2000));
    for v in [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]] {
        for coord in v {
            mesh.extend_from_slice(&le_f32(coord));
        }
    }
    for idx in [0i32, 1, 9, 2] {
        mesh.extend_from_slice(&le_i32(idx));
    }

    let err = import_blend(&full_package(&mesh, 0), BuildMode::Soft).expect_err("face index must be rejected");
    assert_eq!(err.code, data_binary_asset::AssetCode::IndexOutOfRange);
}

#[test]
fn unknown_struct_number_is_rejected() {
    let err = import_blend(&full_package(&Vec::new(), 99), BuildMode::Soft).expect_err("unknown struct must be rejected");
    assert_eq!(err.code, data_binary_asset::AssetCode::UnknownSegment);
}
