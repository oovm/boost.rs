use data_binary_cfb::CompoundFile;

/// 固定字节夹具：由原第三方 `cfb` 0.7.3 生成一次后固化，避免测试继续依赖外部实现。
const FIXTURE: &[u8] = include_bytes!("fixtures/oracle.cfb");

#[test]
fn fixture_streams_match_known_contents() {
    let reader = CompoundFile::open(FIXTURE).expect("open cfb");
    for (path, expected) in [
        ("/WordDocument", "Hello WordDocument"),
        ("/0Table", "table-bytes"),
        ("/MiniOnly", "tiny"),
    ] {
        let actual = reader.read_stream(path).unwrap_or_else(|error| panic!("cfb read {path}: {error}"));
        assert_eq!(actual, expected.as_bytes(), "stream bytes differ for {path}");
    }
}

#[test]
fn rejects_non_compound_input() {
    let error = CompoundFile::open([0u8; 512]).expect_err("expected error");
    assert!(
        matches!(
            error,
            data_binary_cfb::CfbError::InvalidSignature
                | data_binary_cfb::CfbError::InvalidSectorShift { .. }
                | data_binary_cfb::CfbError::InvalidMiniSectorShift { .. }
        ),
        "unexpected error: {error}"
    );
}
