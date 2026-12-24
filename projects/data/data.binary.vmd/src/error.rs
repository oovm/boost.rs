//! Structured VMD errors: stable machine codes plus segment, byte offset,
//! source index and the recovery disposition.
//!
//! A diagnostic always carries enough facts to attribute the failure to one
//! location in the source snapshot; the message alone is never the evidence.

use std::fmt;

use media_types::Error as MediaError;

/// Stable machine-readable failure codes for the VMD reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VmdErrorCode {
    /// The leading bytes are not a recognized VMD signature.
    MagicMismatch,
    /// The motion-data version tag is recognized but not evaluable in this stage.
    UnsupportedVersion,
    /// Input ended before a declared keyframe segment completed.
    Truncated,
    /// A keyframe frame number or track index is outside its valid range.
    IndexOutOfRange,
    /// A parse budget was reached before the document finished.
    BudgetExceeded,
    /// The segment violates the VMD layout for its version.
    MalformedSegment,
    /// Two retained tracks reuse the same bone or expression name.
    DuplicateName,
    /// The host asked the running import to stop; nothing is published.
    Cancelled,
    /// Strict mode rejects a soft-missing or incomplete input as a full document.
    StrictRejected,
    /// An invariant that cannot be reached from a valid source file.
    Internal,
}

impl VmdErrorCode {
    /// Stable dotted wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MagicMismatch => "vmd.probe.magic-mismatch",
            Self::UnsupportedVersion => "vmd.probe.unsupported-version",
            Self::Truncated => "vmd.layout.truncated",
            Self::IndexOutOfRange => "vmd.layout.index-out-of-range",
            Self::BudgetExceeded => "vmd.budget.resource-limit",
            Self::MalformedSegment => "vmd.layout.malformed-segment",
            Self::DuplicateName => "vmd.track.duplicate-name",
            Self::Cancelled => "vmd.control.cancelled",
            Self::StrictRejected => "vmd.mode.strict-rejected",
            Self::Internal => "vmd.internal",
        }
    }
}

impl fmt::Display for VmdErrorCode {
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

/// One attributed VMD failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VmdError {
    /// Stable failure code.
    pub code: VmdErrorCode,
    /// Human-readable detail.
    pub message: String,
    /// Source segment the failure lives in.
    pub segment: Option<String>,
    /// Byte offset inside the source snapshot where the structure starts.
    pub offset: Option<u64>,
    /// Source table index of the record the failure references.
    pub source_index: Option<i64>,
    /// Fatal versus recoverable disposition.
    pub disposition: ErrorDisposition,
    /// Additional structured facts, kept in insertion order.
    pub context: Vec<(&'static str, String)>,
}

impl VmdError {
    /// Build a fatal error with a message.
    #[must_use]
    pub fn fatal(code: VmdErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            segment: None,
            offset: None,
            source_index: None,
            disposition: ErrorDisposition::Fatal,
            context: Vec::new(),
        }
    }

    /// Build a soft (recoverable) diagnostic.
    #[must_use]
    pub fn soft(code: VmdErrorCode, message: impl Into<String>) -> Self {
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
            VmdErrorCode::Cancelled => MediaError::cancelled(self.message),
            _ => MediaError::invalid_input(self.message),
        };
        for (key, value) in self.context {
            error = error.with_context(key, value);
        }
        if let Some(segment) = self.segment {
            error = error.with_context("vmd_segment", segment);
        }
        if let Some(offset) = self.offset {
            error = error.with_context("vmd_offset", offset.to_string());
        }
        if let Some(index) = self.source_index {
            error = error.with_context("vmd_source_index", index.to_string());
        }
        error
    }
}

impl fmt::Display for VmdError {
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

impl std::error::Error for VmdError {}

impl From<VmdError> for MediaError {
    fn from(value: VmdError) -> Self {
        value.into_media_error()
    }
}

impl From<data_binary_pmx::PmxError> for VmdError {
    fn from(source: data_binary_pmx::PmxError) -> Self {
        let code = match source.code {
            data_binary_pmx::PmxErrorCode::BudgetExceeded => VmdErrorCode::BudgetExceeded,
            data_binary_pmx::PmxErrorCode::Cancelled => VmdErrorCode::Cancelled,
            data_binary_pmx::PmxErrorCode::Truncated => VmdErrorCode::Truncated,
            data_binary_pmx::PmxErrorCode::IndexOutOfRange => VmdErrorCode::IndexOutOfRange,
            data_binary_pmx::PmxErrorCode::MalformedSegment => VmdErrorCode::MalformedSegment,
            _ => VmdErrorCode::Internal,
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
            disposition,
            context,
        }
    }
}
