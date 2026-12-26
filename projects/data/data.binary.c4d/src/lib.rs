//! Maxon Cinema 4D `.c4d` diagnostic probe for the `data.binary` domain.
//!
//! The `.c4d` nested-chunk layout is a proprietary reverse-engineered format.
//! This stage records the leading-byte signature and distinguishes a binary
//! candidate from text, then returns a deterministic unsupported-version/
//! structure failure. It never fakes geometry, material or texture extraction.
//!
//! No external converter, Python, Cinema 4D or Node process is invoked.

#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

use data_binary_asset::{AssetCode, AssetError};

const PREFIX: &str = "c4d";

/// Detected signature facts for a `.c4d` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct C4dProbe {
    /// Leading four bytes as lowercase hex.
    pub signature_hex: String,
    /// Whether the input looks like a binary candidate.
    pub binary: bool,
    /// Whether this stage can evaluate the input structure.
    pub evaluable: bool,
    /// Provenance/diagnostic note.
    pub note: String,
}

fn hex_signature(bytes: &[u8]) -> String {
    bytes.iter().take(4).map(|byte| format!("{byte:02x}")).collect()
}

/// Probe the `.c4d` leading bytes without attempting chunk parsing.
pub fn probe_c4d(bytes: &[u8]) -> Result<C4dProbe, AssetError> {
    if bytes.len() < 8 {
        return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "input is shorter than the eight-byte signature").at_offset(0));
    }
    let binary = bytes.starts_with(b"QC4DC4D6");
    Ok(C4dProbe {
        signature_hex: hex_signature(bytes),
        binary,
        evaluable: false,
        note: "Cinema 4D `.c4d` chunk layout is proprietary; this stage records the leading signature and does not evaluate internal chunks"
            .to_string(),
    })
}

/// Deterministic import entry point.
///
/// A binary candidate fails with `UnsupportedVersion` (structure not evaluable in
/// this stage); a text/non-binary input fails with `MagicMismatch`. No partial
/// document is published.
pub fn import_c4d(bytes: &[u8]) -> Result<C4dProbe, AssetError> {
    let probe = probe_c4d(bytes)?;
    if probe.binary {
        return Err(AssetError::fatal(
            PREFIX,
            AssetCode::UnsupportedVersion,
            "`.c4d` internal chunk structure is not evaluable in this stage; diagnostic only",
        )
        .at_segment("container")
        .with_context("signature", probe.signature_hex));
    }
    Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "bytes are not a recognizable binary Cinema 4D `.c4d` file").at_offset(0))
}
