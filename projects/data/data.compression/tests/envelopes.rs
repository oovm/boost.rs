//! Independent envelope vectors: detection and one decode smoke.
//!
//! Every byte string below was produced once with Node.js 24.18.0 from the
//! built-in `zlib` module (`deflateRawSync`, `deflateSync`, `gzipSync` of
//! `Hello, DEFLATE!` at level 9). The test never encodes, so a bug that
//! round-trips through this crate's own encoder cannot hide behind a matching
//! bug in the decoder.
//!
//! The detailed matrix (empty payloads, multi-block streams, corrupt Adler-32
//! and CRC-32, ISIZE mismatch, optional gzip header fields, multi-member
//! trailing input and output-limit prefixes) now lives with the product that
//! decodes real payloads: OpenCTF `ctf-formats/tests/projections.rs` exercises
//! these same vectors through `BinaryView::inflate`.

use data_compression::{CodecLimits, Deflate, Envelope, Gzip, Zlib};

const HELLO: &[u8] = b"Hello, DEFLATE!";

const RAW_HELLO: &str = "f348cdc9c9d751707175f3710c71550400";
const ZLIB_HELLO: &str = "78daf348cdc9c9d751707175f3710c7155040025c40457";
const GZIP_HELLO: &str = "1f8b080000000000020af348cdc9c9d751707175f3710c71550400acccee010f000000";

/// Decodes a hex literal into bytes.
fn unhex(text: &str) -> Vec<u8> {
    assert!(text.len() % 2 == 0, "hex literal has an odd length");
    (0..text.len()).step_by(2).map(|index| u8::from_str_radix(&text[index..index + 2], 16).expect("hex digit")).collect()
}

#[test]
fn raw_reference_vector_decodes_completely() {
    let vector = unhex(RAW_HELLO);
    let decoded = Deflate::decode_bounded(&vector, CodecLimits::new());
    assert_eq!(decoded.output, HELLO);
    assert_eq!(decoded.consumed, vector.len());
    assert_eq!(decoded.trailing_input, 0);
    assert!(decoded.is_complete());
}

#[test]
fn envelope_detection_picks_the_reference_envelopes() {
    assert_eq!(Envelope::detect(&unhex(GZIP_HELLO)), Envelope::Gzip);
    assert_eq!(Envelope::detect(&unhex(ZLIB_HELLO)), Envelope::Zlib);
    assert_eq!(Envelope::detect(&unhex(RAW_HELLO)), Envelope::Raw);
    assert_eq!(Envelope::detect(&[]), Envelope::Raw);

    for (envelope, vector) in [(Envelope::Raw, RAW_HELLO), (Envelope::Zlib, ZLIB_HELLO), (Envelope::Gzip, GZIP_HELLO)] {
        let decoded = envelope.decode(&unhex(vector), CodecLimits::new());
        assert_eq!(decoded.output, HELLO, "{} dispatch", envelope.as_str());
        assert!(decoded.is_complete(), "{} dispatch", envelope.as_str());
    }
}

#[test]
fn zlib_and_gzip_reference_vectors_decode_completely() {
    let zlib = Zlib::decode_bounded(&unhex(ZLIB_HELLO), CodecLimits::new());
    assert_eq!(zlib.output, HELLO);
    assert!(zlib.is_complete());

    let gzip = Gzip::decode_bounded(&unhex(GZIP_HELLO), CodecLimits::new());
    assert_eq!(gzip.output, HELLO);
    assert!(gzip.is_complete());
}
