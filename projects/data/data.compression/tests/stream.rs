//! Streaming smoke: a chunked push and the post-finish rejection.
//!
//! The detailed success-vector matrix (input-buffer budget, repeated finish,
//! failure-state transitions) now lives with the consumer-side contract where
//! the streaming surface is exercised. This file keeps one chunked decode and
//! one state rejection so the stream API still has a self-contained check.

use data_compression::{CodecError, CodecLimits, Deflate, StreamState, Zlib, deflate::DeflateLevel};

#[test]
fn chunked_push_decodes_the_whole_bitstream() {
    let payload = b"data-compression chunked stream";
    let compressed = Zlib::encode(payload, DeflateLevel::Store);
    let limits = CodecLimits::new().with_max_input_bytes(compressed.len() as u64).with_max_output_bytes(1024);
    let mut decoder = Zlib::decoder(limits);
    let mut output = Vec::new();
    for chunk in compressed.chunks(3) {
        decoder.push(chunk).expect("chunk");
    }

    let facts = decoder.finish(&mut output).expect("finish");
    assert!(facts.complete);
    assert_eq!(output, payload.to_vec());
    assert_eq!(decoder.state(), StreamState::Complete);
}

#[test]
fn push_after_finish_is_rejected() {
    let payload = b"data-compression finished stream";
    let compressed = Deflate::encode(payload, DeflateLevel::Store);
    let limits = CodecLimits::new().with_max_output_bytes(1024);
    let mut decoder = Deflate::decoder(limits);
    let mut output = Vec::new();
    decoder.push(&compressed).expect("chunk");
    decoder.finish(&mut output).expect("finish");

    let error = decoder.push(b"late").expect_err("late chunk");
    assert_eq!(error, CodecError::InvalidStreamState { state: StreamState::Complete });
}
