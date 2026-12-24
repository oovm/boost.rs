//! Shared neutral diagnostic surface for the third-party 3D format readers.
//!
//! Every reader attributes a failure to a stable machine code plus a segment,
//! byte offset, source index and resource URI. The format prefix is supplied by
//! the reader (`"blend"`, `"maya"`, `"unitypackage"`, `"max"`, `"c4d"`); the
//! wire code is `<prefix>.<variant>`. The message alone is never the evidence.

use std::fmt;

/// Stable machine-readable failure codes, shared by the 46-I4 readers.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AssetCode {
    /// Leading bytes match none of the recognized signatures.
    MagicMismatch,
    /// The signature/version is recognized but this stage cannot evaluate it.
    UnsupportedVersion,
    /// Input ended before a declared structure completed.
    Truncated,
    /// Offset arithmetic or a field reaches past the available bytes.
    OffsetOutOfRange,
    /// A vertex/material/texture/object index points outside its declared table.
    IndexOutOfRange,
    /// A string or raw block does not decode under its declared encoding.
    EncodingInvalid,
    /// A parse budget was reached before the document finished.
    BudgetExceeded,
    /// The reference graph contains a cycle.
    ReferenceCycle,
    /// The host asked the running import to stop; nothing is published.
    Cancelled,
    /// A referenced resource could not be resolved.
    ResourceUnavailable,
    /// Two stored resources match the same requested URI by basename.
    AmbiguousResource,
    /// A segment violates the container layout for its version.
    MalformedSegment,
    /// A record kind this reader does not interpret was met.
    UnknownSegment,
    /// A referenced texture/container the shared image stage cannot decode yet.
    UnsupportedFormat,
    /// Strict mode rejects a soft-missing or incomplete input as a full document.
    StrictRejected,
    /// An invariant that cannot be reached from a valid source file.
    Internal,
}

impl AssetCode {
    /// Stable dotted tail identifier after the format prefix.
    #[must_use]
    pub const fn tail(self) -> &'static str {
        match self {
            Self::MagicMismatch => "magic-mismatch",
            Self::UnsupportedVersion => "unsupported-version",
            Self::Truncated => "truncated",
            Self::OffsetOutOfRange => "offset-out-of-range",
            Self::IndexOutOfRange => "index-out-of-range",
            Self::EncodingInvalid => "encoding-invalid",
            Self::BudgetExceeded => "budget-exhausted",
            Self::ReferenceCycle => "reference-cycle",
            Self::Cancelled => "cancelled",
            Self::ResourceUnavailable => "resource-unavailable",
            Self::AmbiguousResource => "ambiguous-resource",
            Self::MalformedSegment => "malformed-segment",
            Self::UnknownSegment => "unknown-segment",
            Self::UnsupportedFormat => "unsupported-format",
            Self::StrictRejected => "strict-rejected",
            Self::Internal => "internal",
        }
    }
}

/// Whether the failure blocks the new document or is only a recorded warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum Disposition {
    /// The import cannot produce a document; no partial output is published.
    #[default]
    Fatal,
    /// A recoverable shortfall; allowed into a read-only preview in soft mode.
    Soft,
}

/// One attributed asset-import failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AssetError {
    /// Format prefix used to build the wire code.
    pub prefix: &'static str,
    /// Stable failure code.
    pub code: AssetCode,
    /// Human-readable detail.
    pub message: String,
    /// Source segment the failure lives in.
    pub segment: Option<String>,
    /// Byte offset inside the source snapshot where the structure starts.
    pub offset: Option<u64>,
    /// Source table index of the record the failure references.
    pub source_index: Option<i64>,
    /// Resource URI the failure is attached to, if any.
    pub resource_uri: Option<String>,
    /// Fatal versus recoverable disposition.
    pub disposition: Disposition,
    /// Additional structured facts, kept in insertion order.
    pub context: Vec<(&'static str, String)>,
}

impl AssetError {
    /// Build a fatal error with a code and message.
    #[must_use]
    pub fn fatal(prefix: &'static str, code: AssetCode, message: impl Into<String>) -> Self {
        Self {
            prefix,
            code,
            message: message.into(),
            segment: None,
            offset: None,
            source_index: None,
            resource_uri: None,
            disposition: Disposition::Fatal,
            context: Vec::new(),
        }
    }

    /// Build a soft (recoverable) diagnostic.
    #[must_use]
    pub fn soft(prefix: &'static str, code: AssetCode, message: impl Into<String>) -> Self {
        Self { disposition: Disposition::Soft, ..Self::fatal(prefix, code, message) }
    }

    /// Stable dotted wire identifier.
    #[must_use]
    pub fn wire_code(&self) -> String {
        format!("{}.{}", self.prefix, self.code.tail())
    }

    /// Attach the source segment.
    #[must_use]
    pub fn at_segment(mut self, segment: impl Into<String>) -> Self {
        self.segment = Some(segment.into());
        self
    }

    /// Attach the byte offset.
    #[must_use]
    pub fn at_offset(mut self, offset: u64) -> Self {
        self.offset = Some(offset);
        self
    }

    /// Attach the source table index.
    #[must_use]
    pub fn at_index(mut self, source_index: i64) -> Self {
        self.source_index = Some(source_index);
        self
    }

    /// Attach the resource URI.
    #[must_use]
    pub fn with_uri(mut self, resource_uri: impl Into<String>) -> Self {
        self.resource_uri = Some(resource_uri.into());
        self
    }

    /// Attach one structured fact.
    #[must_use]
    pub fn with_context(mut self, key: &'static str, value: impl Into<String>) -> Self {
        self.context.push((key, value.into()));
        self
    }
}

impl fmt::Display for AssetError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.wire_code(), self.message)?;
        if let Some(segment) = &self.segment {
            write!(f, " (segment {segment})")?;
        }
        if let Some(offset) = self.offset {
            write!(f, " @ {offset}")?;
        }
        if let Some(index) = self.source_index {
            write!(f, " index {index}")?;
        }
        Ok(())
    }
}

impl std::error::Error for AssetError {}
