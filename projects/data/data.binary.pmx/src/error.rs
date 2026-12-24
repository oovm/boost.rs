//! Structured PMX errors: stable machine codes plus segment, byte offset,
//! source index, resource URI and the recovery disposition.
//!
//! A diagnostic always carries enough facts to attribute the failure to one
//! location in the source file; the message alone is never the evidence.

use std::fmt;

use media_types::Error as MediaError;

/// Stable machine-readable failure codes for the PMX reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmxErrorCode {
    /// The leading bytes are not the `PMX ` magic.
    MagicMismatch,
    /// The version is recognized by name but not evaluable in this stage.
    UnsupportedVersion,
    /// Input ended before a declared structure completed.
    Truncated,
    /// Offset arithmetic or a field reaches past the available bytes.
    OffsetOutOfRange,
    /// A vertex/material/bone/texture index points outside its declared table.
    IndexOutOfRange,
    /// An index size byte is not one of 1, 2, 4.
    IndexSizeInvalid,
    /// The text bytes do not decode under the declared encoding.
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
    /// A segment violates the PMX layout for its version.
    MalformedSegment,
    /// A segment this reader does not know how to interpret was met.
    UnknownSegment,
    /// A resolved texture container the shared image stage cannot decode yet.
    UnsupportedFormat,
    /// Resolved bytes belong to a decodable family but pixel decode failed.
    DecodeFailed,
    /// Strict mode rejects a soft-missing or incomplete input as a full document.
    StrictRejected,
    /// An invariant that cannot be reached from a valid source file.
    Internal,
}

impl PmxErrorCode {
    /// Stable dotted wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MagicMismatch => "pmx.probe.magic-mismatch",
            Self::UnsupportedVersion => "pmx.probe.unsupported-version",
            Self::Truncated => "pmx.layout.truncated",
            Self::OffsetOutOfRange => "pmx.layout.offset-out-of-range",
            Self::IndexOutOfRange => "pmx.layout.index-out-of-range",
            Self::IndexSizeInvalid => "pmx.layout.index-size-invalid",
            Self::EncodingInvalid => "pmx.layout.encoding-invalid",
            Self::BudgetExceeded => "pmx.budget.resource-limit",
            Self::ReferenceCycle => "pmx.reference.cycle",
            Self::Cancelled => "pmx.control.cancelled",
            Self::ResourceUnavailable => "pmx.resource.unavailable",
            Self::AmbiguousResource => "pmx.resource.ambiguous",
            Self::MalformedSegment => "pmx.layout.malformed-segment",
            Self::UnknownSegment => "pmx.layout.unknown-segment",
            Self::UnsupportedFormat => "pmx.resource.unsupported-format",
            Self::DecodeFailed => "pmx.resource.decode-failed",
            Self::StrictRejected => "pmx.mode.strict-rejected",
            Self::Internal => "pmx.internal",
        }
    }
}

impl fmt::Display for PmxErrorCode {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

/// Whether the failure blocks the new document or is only a recorded warning.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ErrorDisposition {
    /// The import cannot produce a document; no partial output is published.
    #[default]
    Fatal,
    /// A recoverable shortfall; allowed into a read-only preview in soft mode.
    Soft,
}

/// One attributed PMX failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PmxError {
    /// Stable failure code.
    pub code: PmxErrorCode,
    /// Human-readable detail.
    pub message: String,
    /// Source segment the failure lives in (`header`, `vertex`, `face`, `texture`,
    /// `material`, `bone`, `morph`, `rigid_body`, `comment`).
    pub segment: Option<String>,
    /// Byte offset inside the source snapshot where the structure starts.
    pub offset: Option<u64>,
    /// Source table index of the record the failure references.
    pub source_index: Option<i64>,
    /// Resource URI the failure is attached to, if any.
    pub resource_uri: Option<String>,
    /// Fatal versus recoverable disposition.
    pub disposition: ErrorDisposition,
    /// Additional structured facts, kept in insertion order.
    pub context: Vec<(&'static str, String)>,
}

impl PmxError {
    /// Build a fatal error with a message.
    #[must_use]
    pub fn fatal(code: PmxErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            segment: None,
            offset: None,
            source_index: None,
            resource_uri: None,
            disposition: ErrorDisposition::Fatal,
            context: Vec::new(),
        }
    }

    /// Build a soft (recoverable) diagnostic.
    #[must_use]
    pub fn soft(code: PmxErrorCode, message: impl Into<String>) -> Self {
        Self { disposition: ErrorDisposition::Soft, ..Self::fatal(code, message) }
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

    /// Convert to the shared media error type, preserving code and context.
    #[must_use]
    pub fn into_media_error(self) -> MediaError {
        let mut error = match self.code {
            PmxErrorCode::Cancelled => MediaError::cancelled(self.message),
            _ => MediaError::invalid_input(self.message),
        };
        for (key, value) in self.context {
            error = error.with_context(key, value);
        }
        if let Some(segment) = self.segment {
            error = error.with_context("pmx_segment", segment);
        }
        if let Some(offset) = self.offset {
            error = error.with_context("pmx_offset", offset.to_string());
        }
        if let Some(index) = self.source_index {
            error = error.with_context("pmx_source_index", index.to_string());
        }
        if let Some(uri) = self.resource_uri {
            error = error.with_context("pmx_resource_uri", uri);
        }
        error
    }
}

impl fmt::Display for PmxError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code.as_str(), self.message)?;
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

impl std::error::Error for PmxError {}

impl From<PmxError> for MediaError {
    fn from(value: PmxError) -> Self {
        value.into_media_error()
    }
}
