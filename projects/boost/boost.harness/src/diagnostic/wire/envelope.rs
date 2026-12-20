use alloc::vec::Vec;

use crate::diagnostic::{collect::DiagnosticSet, model::Diagnostic};

/// Current JSON schema version for diagnostic wire data.
pub const SCHEMA_VERSION: u32 = 1;

/// Diagnostic collection envelope for JSON transport.
#[derive(Clone, Debug, PartialEq, Eq)]
#[cfg_attr(feature = "serde", derive(serde::Serialize, serde::Deserialize))]
#[cfg_attr(feature = "data-model", derive(data_model::ToData, data_model::FromData))]
pub struct DiagnosticEnvelope {
    /// Wire schema version.
    pub schema_version: u32,
    /// Ordered diagnostics.
    pub diagnostics: Vec<Diagnostic>,
    /// Whether the producer truncated the collection.
    pub truncated: bool,
    /// Number of dropped diagnostics after truncation.
    pub dropped: u64,
}

impl DiagnosticEnvelope {
    /// Serialize a diagnostic set into the wire envelope.
    pub fn from_set(set: &DiagnosticSet) -> Self {
        Self { schema_version: SCHEMA_VERSION, diagnostics: set.diagnostics().to_vec(), truncated: set.truncated(), dropped: set.dropped() }
    }
}
