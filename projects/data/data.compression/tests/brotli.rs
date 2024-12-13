//! Brotli (RFC 7932) decoding: minimal in-memory smoke only.
//!
//! The detailed fixed-vector matrix (quality/window/text-mode variants, distant
//! matches, dictionary transforms, corrupt and truncated streams, bounded
//! prefix reporting and trailing input) lives with the product-side extractor
//! contract, where it is exercised through the consumer's own public path. This
//! file keeps one decode fact on fixed bytes and one rejection path so the codec
//! still has a self-contained check that never encodes and never touches disk.

use data_compression::{Brotli, CodecError, CodecLimits};

/// Fixed decoder input produced once outside this workspace; the tests never
/// encode it, so an encoder bug cannot hide a decoder bug. It decodes to
/// `Hello, Brotli! This is a short ASCII fixture.`
const SHORT_Q5: [u8; 48] = [
    0x1b, 0x2c, 0x00, 0x00, 0x44, 0x37, 0x97, 0xea, 0xec, 0x62, 0xe8, 0x6a, 0xb9, 0xf9, 0x21, 0xff, 0x20, 0x1c, 0x0e, 0xe2,
    0xe1, 0x5d, 0x88, 0x22, 0xbf, 0x28, 0x24, 0xbd, 0x0f, 0x74, 0xc4, 0x5a, 0x86, 0xd5, 0xed, 0x93, 0xc4, 0x80, 0x27, 0x1e,
    0x74, 0x7a, 0x04, 0x76, 0xfe, 0x7e, 0xb5, 0x04,
];

const SHORT_PLAINTEXT: &[u8] = b"Hello, Brotli! This is a short ASCII fixture.";

fn capped(limit: usize) -> CodecLimits {
    CodecLimits::new().with_max_output_bytes(limit as u64)
}

#[test]
fn short_ascii_stream_decodes() {
    let output = Brotli::decode(&SHORT_Q5, capped(1024)).expect("fixed stream");
    assert_eq!(output, SHORT_PLAINTEXT);
}

#[test]
fn missing_input_is_truncated() {
    assert_eq!(Brotli::decode(&[], capped(16)), Err(CodecError::InputExhausted { offset: 0, needed: 1 }));
}
