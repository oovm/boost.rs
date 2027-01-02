//! LZO1X 解码器契约测试。

use data_compression::lzo::{LzoError, lzo1x_decompress};

#[test]
fn literal_run_and_end_marker() {
    let input = [17 + 5, b'H', b'e', b'l', b'l', b'o', 0x11, 0x00, 0x00];
    let mut output = [0u8; 64];
    let written = lzo1x_decompress(&input, &mut output).expect("literal stream decodes");
    assert_eq!(written, 5);
    assert_eq!(&output[..5], b"Hello");
}

#[test]
fn empty_input_writes_nothing() {
    let mut output = [0u8; 16];
    assert_eq!(lzo1x_decompress(&[], &mut output).expect("empty input"), 0);
}

#[test]
fn overlapping_back_reference_expands_match() {
    // 1 literal 'A', then M2 match (distance 1, length 5) -> "AAAAAA".
    let input = [18, b'A', 0x80, 0x00, 0x11, 0x00, 0x00];
    let mut output = [0u8; 16];
    let written = lzo1x_decompress(&input, &mut output).expect("match stream decodes");
    assert_eq!(written, 6);
    assert_eq!(&output[..6], b"AAAAAA");
}

#[test]
fn truncated_input_is_reported() {
    let mut output = [0u8; 16];
    assert_eq!(lzo1x_decompress(&[19, b'a'], &mut output), Err(LzoError::InputTruncated));
}

#[test]
fn output_overflow_is_reported() {
    let input = [18, b'A', 0x80, 0x00, 0x11, 0x00, 0x00];
    let mut output = [0u8; 3];
    assert_eq!(lzo1x_decompress(&input, &mut output), Err(LzoError::OutputOverflow));
}

#[test]
fn invalid_back_reference_is_reported() {
    // 1 literal 'A', then M2 match claiming distance 2 with only 1 byte produced.
    let input = [18, b'A', 0x84, 0x00, 0x11, 0x00, 0x00];
    let mut output = [0u8; 16];
    assert_eq!(
        lzo1x_decompress(&input, &mut output),
        Err(LzoError::InvalidBackRef { distance: 2, output_pos: 1 })
    );
}
