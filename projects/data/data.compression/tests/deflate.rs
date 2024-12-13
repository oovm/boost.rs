//! DEFLATE smoke: one round trip, one independent write fact, two rejects.
//!
//! The detailed success-vector matrix (every level, shrinking, long inputs,
//! dynamic-block selection, reproducibility, fixed and dynamic decoding,
//! trailing input and the block/step/ratio budgets) now lives with the product
//! that decodes real payloads: OpenCTF `ctf-formats/tests/projections.rs`
//! exercises the same fixed vectors through `BinaryView::inflate`. This file
//! keeps a self-contained in-memory check that never touches disk.

use data_compression::{CodecError, CodecLimits, Deflate, deflate::DeflateLevel};

/// Fixed-Huffman raw Deflate of `Hello` (RFC 1951 section 3.2.6).
const FIXED_HELLO: &[u8] = &[0xf3, 0x48, 0xcd, 0xc9, 0xc9, 0x07, 0x00];

#[test]
fn deflate_stored_block_round_trip() {
    let payload = b"data-compression";
    let compressed = Deflate::encode(payload, DeflateLevel::Store);
    let limits = CodecLimits::new().with_max_output_bytes(1024);
    let facts = Deflate::decode(&compressed, limits).expect("decode");
    assert_eq!(facts.value, payload);
    assert!(facts.fully_consumed(compressed.len()));
}

#[test]
fn deflate_fixed_encoder_matches_the_reference_bytes() {
    // Same bytes as the reference fixed-Huffman encoder for `Hello`.
    let compressed = Deflate::encode(b"Hello", DeflateLevel::Fast);
    assert_eq!(compressed, FIXED_HELLO.to_vec());
}

#[test]
fn deflate_fixed_huffman_round_trip() {
    let limits = CodecLimits::new().with_max_output_bytes(1024);
    let facts = Deflate::decode(FIXED_HELLO, limits).expect("decode fixed Huffman");
    assert_eq!(facts.value, b"Hello");
}

#[test]
fn deflate_rejects_truncated_input() {
    let truncated = &FIXED_HELLO[..FIXED_HELLO.len() - 1];
    let error = Deflate::decode(truncated, CodecLimits::new()).expect_err("truncated");
    assert!(matches!(error, CodecError::InputExhausted { .. }));
}

#[test]
fn deflate_decode_enforces_output_limit() {
    let compressed = Deflate::encode(b"too-large", DeflateLevel::Store);
    let limits = CodecLimits::new().with_max_output_bytes(2);
    let err = Deflate::decode(&compressed, limits).expect_err("limit");
    assert!(matches!(err, CodecError::OutputLimitExceeded { .. }));
}
