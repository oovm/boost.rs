//! zlib smoke: one stored round trip and one envelope rejection.
//!
//! The detailed success-vector matrix (default level, stream chunks, broken
//! trailer, window declaration, Adler-32 facts, raw-DEFLATE facts) now lives
//! with the product that decodes real payloads: OpenCTF
//! `ctf-formats/tests/projections.rs` exercises the same fixed vectors through
//! `BinaryView::inflate`. This file keeps a self-contained in-memory check that
//! never touches disk.

use data_compression::{CodecError, CodecLimits, Zlib, deflate::DeflateLevel};

#[test]
fn zlib_stored_round_trip() {
    let payload = b"data-compression zlib";
    let compressed = Zlib::encode(payload, DeflateLevel::Store);
    let limits = CodecLimits::new().with_max_output_bytes(1024);
    let facts = Zlib::decode(&compressed, limits).expect("decode");
    assert_eq!(facts.value, payload);
    assert!(facts.fully_consumed(compressed.len()));
}

#[test]
fn zlib_rejects_a_preset_dictionary() {
    // CMF 0x78 needs FLG ≡ 1 (mod 31); 0x20 sets FDICT and keeps the header check valid.
    let input = [0x78u8, 0x20, 0, 0, 0, 0];
    let error = Zlib::decode(&input, CodecLimits::new()).expect_err("preset dictionary");
    assert!(matches!(error, CodecError::UnsupportedFeature { .. }));
}
