//! `.c4d` diagnostic probe fixtures: binary candidate and rejection paths.

use data_binary_c4d::{import_c4d, probe_c4d};

#[test]
fn binary_candidate_is_recognized_but_not_evaluable() {
    let binary = *b"QC4DC4D6\x00\x00\x4a\x7c";
    let probe = probe_c4d(&binary).expect("probe");
    assert!(probe.binary);
    assert!(!probe.evaluable);
    assert_eq!(probe.signature_hex, "51433444");

    let Err(error) = import_c4d(&binary)
    else {
        panic!("binary .c4d must be rejected as unsupported")
    };
    assert!(error.wire_code().contains("unsupported-version"));
}

#[test]
fn text_input_is_not_a_c4d_file() {
    let result = import_c4d(b"plain text that is not a binary c4d file");
    let Err(error) = result
    else {
        panic!("must reject")
    };
    assert!(error.wire_code().contains("magic-mismatch"));
}

#[test]
fn truncated_input_is_rejected() {
    assert!(import_c4d(&[0x43, 0x34]).is_err());
}
