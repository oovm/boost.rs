//! A program that depends on no media crate builds a minimal glTF document,
//! packs it into a GLB and reads it back.
//!
//! The point is the dependency direction: the document model and the container
//! are enough to write a legal file. Accessor ranges, chunk padding and
//! truncation are checked here rather than in a media crate, because they are
//! properties of the formats themselves.

use std::collections::BTreeMap;

use data_text_gltf::buffer_target::ARRAY_BUFFER;
use data_text_gltf::component_type::FLOAT;
use data_text_gltf::{Accessor, AccessorKind, Buffer, BufferView, Document, Mesh, Node, Primitive, Scene};

/// One triangle, twelve bytes per position.
fn positions() -> Vec<u8> {
    let mut binary = Vec::new();
    for value in [0.0f32, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 1.0, 0.0] {
        binary.extend_from_slice(&value.to_le_bytes());
    }
    binary
}

fn minimal() -> Document {
    let binary = positions();
    let mut document = Document::new();
    document.buffers.push(Buffer { byte_length: binary.len(), uri: None });
    document.buffer_views.push(BufferView::embedded(0, binary.len(), Some(ARRAY_BUFFER)));
    document
        .accessors
        .push(Accessor::new(0, FLOAT, 3, AccessorKind::Vec3).with_bounds(vec![0.0, 0.0, 0.0], vec![1.0, 1.0, 0.0]));
    let mut attributes = BTreeMap::new();
    attributes.insert("POSITION".to_owned(), 0);
    document.meshes.push(Mesh {
        name: Some("triangle".to_owned()),
        primitives: vec![Primitive { attributes, ..Primitive::default() }],
        weights: Vec::new(),
    });
    document.nodes.push(Node { name: Some("triangle".to_owned()), mesh: Some(0), ..Node::default() });
    document.scenes.push(Scene { name: None, nodes: vec![0] });
    document.scene = Some(0);
    document
}

#[test]
fn a_minimal_document_packs_into_a_glb_and_reads_back() {
    let document = minimal();
    document.validate().expect("the document is legal");
    let binary = positions();
    let json = document.to_json_bytes().expect("json");
    let file = data_binary_glb::write(&json, &binary).expect("a glb");
    assert_eq!(&file[..4], b"glTF", "magic");
    assert_eq!(u32::from_le_bytes(file[8..12].try_into().unwrap()) as usize, file.len(), "the header states the file length");
    assert_eq!(file.len() % 4, 0, "a GLB is a multiple of four bytes");
    let chunks = data_binary_glb::read(&file).expect("chunks");
    let parsed = Document::from_json_str(chunks.json_text().expect("json text")).expect("a document");
    assert_eq!(parsed, document, "the JSON round trip keeps the document");
    parsed.validate().expect("the parsed document is legal");
    assert_eq!(chunks.binary.map(<[u8]>::len), Some(36), "one triangle of positions");
}

#[test]
fn a_truncated_file_is_refused_by_the_container() {
    let file = data_binary_glb::write(&minimal().to_json_bytes().expect("json"), &positions()).expect("a glb");
    for keep in [0, 8, 12, 20, file.len() - 4] {
        let mut truncated = file.clone();
        truncated.truncate(keep);
        assert!(data_binary_glb::read(&truncated).is_err(), "a file cut at {keep} bytes is not a GLB");
    }
}

#[test]
fn a_document_that_reads_past_its_buffer_is_refused() {
    let mut document = minimal();
    document.accessors[0].count = 4;
    let error = document.validate().expect_err("four positions do not fit 36 bytes");
    assert!(error.to_string().contains("needs 48 bytes"), "{error}");
}
