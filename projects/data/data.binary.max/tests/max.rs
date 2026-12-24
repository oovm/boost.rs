//! `.max` diagnostic probe fixtures: compound-file signature and rejection paths.

use data_binary_max::{import_max, probe_max};

#[test]
fn compound_file_is_recognized_but_not_evaluable() {
    let cfb = [0xD0, 0xCF, 0x11, 0xE0, 0xA1, 0xB1, 0x1A, 0xE1, 0x00, 0x01];
    let probe = probe_max(&cfb).expect("probe");
    assert!(probe.compound_file);
    assert!(!probe.evaluable);

    let Err(error) = import_max(&cfb) else { panic!("compound .max must be rejected as unsupported") };
    assert!(error.wire_code().contains("unsupported-version"));
}

#[test]
fn random_bytes_are_not_a_max_file() {
    let result = import_max(b"random bytes that are not a compound file at all");
    let Err(error) = result else { panic!("must reject") };
    assert!(error.wire_code().contains("magic-mismatch"));
}

#[test]
fn truncated_input_is_rejected() {
    assert!(import_max(&[0xD0, 0xCF]).is_err());
}
