//! gzip smoke: one stored member and one truncated header field.
//!
//! The detailed success-vector matrix (member writer reproducibility, stream
//! chunks, CRC-32 facts, FHCRC validation, unterminated names, multi-member
//! trailing input) now lives with the product that decodes real payloads:
//! OpenCTF `ctf-formats/tests/projections.rs` exercises the same fixed vectors
//! through `BinaryView::inflate`. This file keeps a self-contained in-memory
//! check that never touches disk.

use data_compression::{CodecError, CodecLimits, Gzip, deflate::DeflateLevel};

#[test]
fn gzip_stored_round_trip() {
    let payload = b"data-compression gzip";
    let compressed = Gzip::encode(payload, DeflateLevel::Store);
    let limits = CodecLimits::new().with_max_output_bytes(1024);
    let facts = Gzip::decode(&compressed, limits).expect("decode");
    assert_eq!(facts.value, payload);
    assert!(facts.fully_consumed(compressed.len()));
}

fn member_header(flags: u8) -> Vec<u8> {
    vec![0x1F, 0x8B, 0x08, flags, 0, 0, 0, 0, 0, 0xFF]
}

#[test]
fn gzip_rejects_a_truncated_extra_field() {
    let mut input = member_header(0x04);
    input.extend_from_slice(&64u16.to_le_bytes());
    input.extend_from_slice(&[0u8; 4]);
    let error = Gzip::decode(&input, CodecLimits::new()).expect_err("truncated extra");
    assert!(matches!(error, CodecError::InputExhausted { .. }));
}
