//! Structured PMD errors: stable machine codes plus segment, byte offset,
//! source index, resource URI and the recovery disposition.
//!
//! A diagnostic always carries enough facts to attribute the failure to one
//! location in the source snapshot; the message alone is never the evidence.

use std::fmt;

use media_types::Error as MediaError;

/// Stable machine-readable failure codes for the PMD reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmdErrorCode {
    /// The leading bytes are not the `Pmd` magic.
    MagicMismatch,
    /// The version is recognized by name but not evaluable in this stage.
    UnsupportedVersion,
    /// Input ended before a declared structure completed.
    Truncated,
    /// A vertex/material/texture index points outside its declared table.
    IndexOutOfRange,
    /// A parse budget was reached before the document finished.
    BudgetExceeded,
    /// A referenced resource could not be resolved.
    ResourceUnavailable,
    /// Two stored resources match the same requested URI by basename.
    AmbiguousResource,
    /// A segment violates the PMD layout for its version.
    MalformedSegment,
    /// A resolved texture container the shared image stage cannot decode yet.
    UnsupportedFormat,
    /// Resolved bytes belong to a decodable family but pixel decode failed.
    DecodeFailed,
    /// The host asked the running import to stop; nothing is published.
    Cancelled,
    /// Strict mode rejects a soft-missing or incomplete input as a full document.
    StrictRejected,
    /// An invariant that cannot be reached from a valid source file.
    Internal,
}

impl PmdErrorCode {
    /// Stable dotted wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MagicMismatch => "pmd.probe.magic-mismatch",
            Self::UnsupportedVersion => "pmd.probe.unsupported-version",
            Self::Truncated => "pmd.layout.truncated",
            Self::IndexOutOfRange => "pmd.layout.index-out-of-range",
            Self::BudgetExceeded => "pmd.budget.resource-limit",
            Self::ResourceUnavailable => "pmd.resource.unavailable",
            Self::AmbiguousResource => "pmd.resource.ambiguous",
            Self::MalformedSegment => "pmd.layout.malformed-segment",
            Self::UnsupportedFormat => "pmd.resource.unsupported-format",
            Self::DecodeFailed => "pmd.resource.decode-failed",
            Self::Cancelled => "pmd.control.cancelled",
            Self::StrictRejected => "pmd.mode.strict-rejected",
            Self::Internal => "pmd.internal",
        }
    }
}

impl fmt::Display for PmdErrorCode {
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

/// One attributed PMD failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PmdError {
    /// Stable failure code.
    pub code: PmdErrorCode,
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
    pub disposition: ErrorDisposition,
    /// Additional structured facts, kept in insertion order.
    pub context: Vec<(&'static str, String)>,
}

impl PmdError {
    /// Build a fatal error with a message.
    #[must_use]
    pub fn fatal(code: PmdErrorCode, message: impl Into<String>) -> Self {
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
    pub fn soft(code: PmdErrorCode, message: impl Into<String>) -> Self {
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
            PmdErrorCode::Cancelled => MediaError::cancelled(self.message),
            _ => MediaError::invalid_input(self.message),
        };
        for (key, value) in self.context {
            error = error.with_context(key, value);
        }
        if let Some(segment) = self.segment {
            error = error.with_context("pmd_segment", segment);
        }
        if let Some(offset) = self.offset {
            error = error.with_context("pmd_offset", offset.to_string());
        }
        if let Some(index) = self.source_index {
            error = error.with_context("pmd_source_index", index.to_string());
        }
        if let Some(uri) = self.resource_uri {
            error = error.with_context("pmd_resource_uri", uri);
        }
        error
    }
}

impl fmt::Display for PmdError {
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

impl std::error::Error for PmdError {}

impl From<PmdError> for MediaError {
    fn from(value: PmdError) -> Self {
        value.into_media_error()
    }
}

impl From<data_binary_pmx::PmxError> for PmdError {
    fn from(source: data_binary_pmx::PmxError) -> Self {
        let code = match source.code {
            data_binary_pmx::PmxErrorCode::ResourceUnavailable => PmdErrorCode::ResourceUnavailable,
            data_binary_pmx::PmxErrorCode::AmbiguousResource => PmdErrorCode::AmbiguousResource,
            data_binary_pmx::PmxErrorCode::IndexOutOfRange => PmdErrorCode::IndexOutOfRange,
            data_binary_pmx::PmxErrorCode::BudgetExceeded => PmdErrorCode::BudgetExceeded,
            data_binary_pmx::PmxErrorCode::Cancelled => PmdErrorCode::Cancelled,
            data_binary_pmx::PmxErrorCode::UnsupportedFormat => PmdErrorCode::UnsupportedFormat,
            data_binary_pmx::PmxErrorCode::Truncated => PmdErrorCode::Truncated,
            data_binary_pmx::PmxErrorCode::MalformedSegment => PmdErrorCode::MalformedSegment,
            _ => PmdErrorCode::Internal,
        };
        let disposition = if source.disposition == data_binary_pmx::ErrorDisposition::Soft {
            ErrorDisposition::Soft
        } else {
            ErrorDisposition::Fatal
        };
        let mut context = source.context;
        context.push(("pmx_code", source.code.as_str().to_string()));
        Self {
            code,
            message: source.message,
            segment: source.segment,
            offset: source.offset,
            source_index: source.source_index,
            resource_uri: source.resource_uri,
            disposition,
            context,
        }
    }
}
