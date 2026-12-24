//! Autodesk 3ds Max `.max` diagnostic probe for the `data.binary` domain.
//!
//! Modern `.max` files are OLE2 compound documents whose internal chunks are a
//! proprietary reverse-engineered layout. This stage detects the compound-file
//! signature and returns a deterministic unsupported-version/structure failure.
//! It never fakes geometry, material or texture extraction; those sections are
//! reported as unevaluated rather than silently dropped.
//!
//! No external converter, Python, 3ds Max or Node process is invoked.

#![warn(missing_docs)]
#![allow(clippy::result_large_err)]

use data_binary_asset::{AssetCode, AssetError};
use data_binary_cfb::is_compound_file;

const PREFIX: &str = "max";

/// Detected container facts for a `.max` input.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct MaxProbe {
    /// Whether the input carries the OLE2 compound-file signature.
    pub compound_file: bool,
    /// Whether this stage can evaluate the input structure.
    pub evaluable: bool,
    /// Provenance/diagnostic note.
    pub note: String,
}

/// Probe the `.max` signature without attempting internal parsing.
pub fn probe_max(bytes: &[u8]) -> Result<MaxProbe, AssetError> {
    if bytes.len() < 8 {
        return Err(AssetError::fatal(PREFIX, AssetCode::Truncated, "input is shorter than the compound-file signature").at_offset(0));
    }
    let compound = is_compound_file(bytes);
    Ok(MaxProbe {
        compound_file: compound,
        evaluable: false,
        note: if compound {
            "recognized OLE2 compound-file container; internal .max chunks are proprietary and not evaluated in this stage".to_string()
        } else {
            "input does not carry the compound-file signature".to_string()
        },
    })
}

/// Deterministic import entry point.
///
/// A recognized compound-file `.max` fails with `UnsupportedVersion` (structure
/// not evaluable in this stage); an unrecognized signature fails with
/// `MagicMismatch`. No partial document is published.
pub fn import_max(bytes: &[u8]) -> Result<MaxProbe, AssetError> {
    let probe = probe_max(bytes)?;
    if probe.compound_file {
        return Err(AssetError::fatal(PREFIX, AssetCode::UnsupportedVersion, "`.max` internal chunk structure is not evaluable in this stage; diagnostic only")
            .at_segment("container")
            .with_context("container", "compound-file"));
    }
    Err(AssetError::fatal(PREFIX, AssetCode::MagicMismatch, "bytes are not a recognizable 3ds Max `.max` compound file").at_offset(0))
}
