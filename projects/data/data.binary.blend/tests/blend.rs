//! Synthetic `.blend` fixtures: a self-encoded header + BHead directory is
//! walked back and checked against the source block-code mapping.

use data_binary_asset::BuildMode;
use data_binary_blend::{classify, import_blend, BlockClass};

fn i32_le(value: i32) -> [u8; 4] {
    value.to_le_bytes()
}

fn block(code: &str, len: i32, sdna_nr: i32, count: i32, data: &[u8]) -> Vec<u8> {
    let mut raw = [0u8; 4];
    raw[..code.len()].copy_from_slice(code.as_bytes());
    let mut out = Vec::new();
    out.extend_from_slice(&raw);
    out.extend_from_slice(&i32_le(len));
    out.extend_from_slice(&[0u8; 8]); // old_addr (64-bit)
    out.extend_from_slice(&i32_le(sdna_nr));
    out.extend_from_slice(&i32_le(count));
    out.extend_from_slice(data);
    out
}

fn endb() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"ENDB");
    out.extend_from_slice(&i32_le(0));
    out.extend_from_slice(&[0u8; 8]);
    out.extend_from_slice(&i32_le(0));
    out.extend_from_slice(&i32_le(0));
    out
}

fn encoded() -> Vec<u8> {
    let mut out = Vec::new();
    out.extend_from_slice(b"BLENDER");
    out.push(b'2'); // 64-bit
    out.push(b'v'); // little-endian
    out.extend_from_slice(b"280");
    out.extend_from_slice(&block("ME", 12, 1, 1, b"mesh-data-01"));
    out.extend_from_slice(&block("MA", 10, 2, 1, b"material-0"));
    out.extend_from_slice(&block("TE", 8, 3, 1, b"texture-"));
    out.extend_from_slice(&block("OB", 8, 4, 1, b"object-0"));
    out.extend_from_slice(&block("IM", 8, 5, 1, b"image-00"));
    out.extend_from_slice(&block("DNA1", 4, 0, 0, b"dna0"));
    out.extend_from_slice(&endb());
    out
}

#[test]
fn block_directory_walks_and_classifies() {
    let bytes = encoded();
    let doc = import_blend(&bytes, BuildMode::Soft).expect("synthetic blend");
    assert_eq!(doc.probe.version, "280");
    assert!(doc.dna_present);
    assert_eq!(doc.blocks.len(), 6);

    assert_eq!(doc.mapping.meshes, vec![0]);
    assert_eq!(doc.mapping.materials, vec![1]);
    assert_eq!(doc.mapping.textures, vec![2, 4]);
    assert_eq!(doc.mapping.objects, vec![3]);

    // Mesh/material/texture/object field extraction is deferred, not claimed.
    let names: Vec<&str> = doc.losses.unevaluated.iter().map(|s| s.name.as_str()).collect();
    assert!(names.contains(&"mesh"));
    assert!(names.contains(&"material"));
    assert!(names.contains(&"texture"));
    assert!(names.contains(&"object"));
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
    let mut out = Vec::new();
    out.extend_from_slice(b"BLENDER");
    out.push(b'2');
    out.push(b'v');
    out.extend_from_slice(b"280");
    out.extend_from_slice(&block("ME", 999, 1, 1, b"short"));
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
