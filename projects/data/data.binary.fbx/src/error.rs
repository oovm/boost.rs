//! Structured FBX errors: stable machine codes plus segment, byte offset,
//! source index, resource URI and the recovery disposition.
//!
//! A diagnostic always carries enough facts to attribute the failure to one
//! location in the source file; the message alone is never the evidence.

use std::fmt;

use media_types::Error as MediaError;

/// Stable machine-readable failure codes for the FBX reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FbxErrorCode {
    /// The leading bytes are neither the FBX binary magic nor an FBX ASCII header.
    MagicMismatch,
    /// The version is recognized by name but not evaluable in this stage.
    UnsupportedVersion,
    /// Input ended before a declared structure completed.
    Truncated,
    /// Offset arithmetic or a field reaches past the available bytes.
    OffsetOutOfRange,
    /// A vertex/material/texture/object index points outside its declared table.
    IndexOutOfRange,
    /// A string or raw byte block does not decode under its declared encoding.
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
    /// A segment violates the FBX layout for its version.
    MalformedSegment,
    /// A node record or property type this reader does not know how to interpret was met.
    UnknownSegment,
    /// A compressed array fails to inflate, overflows its announced length or exceeds its limits.
    ArrayCompression,
    /// The node record stream ends without the expected sentinel.
    SentinelMissing,
    /// A referenced texture container the shared image stage cannot decode yet.
    UnsupportedFormat,
    /// Strict mode rejects a soft-missing or incomplete input as a full document.
    StrictRejected,
    /// An invariant that cannot be reached from a valid source file.
    Internal,
}

impl FbxErrorCode {
    /// Stable dotted wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MagicMismatch => "fbx.probe.magic-mismatch",
            Self::UnsupportedVersion => "fbx.probe.unsupported-version",
            Self::Truncated => "fbx.layout.truncated",
            Self::OffsetOutOfRange => "fbx.layout.offset-out-of-range",
            Self::IndexOutOfRange => "fbx.layout.index-out-of-range",
            Self::EncodingInvalid => "fbx.layout.encoding-invalid",
            Self::BudgetExceeded => "fbx.budget.resource-limit",
            Self::ReferenceCycle => "fbx.reference.cycle",
            Self::Cancelled => "fbx.control.cancelled",
            Self::ResourceUnavailable => "fbx.resource.unavailable",
            Self::AmbiguousResource => "fbx.resource.ambiguous",
            Self::MalformedSegment => "fbx.layout.malformed-segment",
            Self::UnknownSegment => "fbx.layout.unknown-segment",
            Self::ArrayCompression => "fbx.layout.array-compression",
            Self::SentinelMissing => "fbx.layout.sentinel-missing",
            Self::UnsupportedFormat => "fbx.resource.unsupported-format",
            Self::StrictRejected => "fbx.mode.strict-rejected",
            Self::Internal => "fbx.internal",
        }
    }
}

impl fmt::Display for FbxErrorCode {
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

/// One attributed FBX failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FbxError {
    /// Stable failure code.
    pub code: FbxErrorCode,
    /// Human-readable detail.
    pub message: String,
    /// Source segment the failure lives in (`header`, `geometry`, `model`, `material`, `texture`, `connections`, `global_settings`).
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

impl FbxError {
    /// Build a fatal error with a message.
    #[must_use]
    pub fn fatal(code: FbxErrorCode, message: impl Into<String>) -> Self {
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
    pub fn soft(code: FbxErrorCode, message: impl Into<String>) -> Self {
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

    /// Attach a diagnostic context pair.
    #[must_use]
    pub fn context(mut self, label: &'static str, value: String) -> Self {
        self.context.push((label, value));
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
            FbxErrorCode::Cancelled => MediaError::cancelled(self.message),
            _ => MediaError::invalid_input(self.message),
        };
        for (key, value) in self.context {
            error = error.with_context(key, value);
        }
        if let Some(segment) = self.segment {
            error = error.with_context("fbx_segment", segment);
        }
        if let Some(offset) = self.offset {
            error = error.with_context("fbx_offset", offset.to_string());
        }
        if let Some(index) = self.source_index {
            error = error.with_context("fbx_source_index", index.to_string());
        }
        if let Some(uri) = self.resource_uri {
            error = error.with_context("fbx_resource_uri", uri);
        }
        error
    }
}

impl fmt::Display for FbxError {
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

impl std::error::Error for FbxError {}

impl From<FbxError> for MediaError {
    fn from(value: FbxError) -> Self {
        value.into_media_error()
    }
}
