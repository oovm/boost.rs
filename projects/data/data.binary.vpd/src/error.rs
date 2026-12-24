//! Structured VPD errors: stable machine codes plus source line, record index
//! and the recovery disposition.
//!
//! A diagnostic always carries enough facts to attribute the failure to one
//! location in the source snapshot; the message alone is never the evidence.

use std::fmt;

use media_types::Error as MediaError;

/// Stable machine-readable failure codes for the VPD reader.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum VpdErrorCode {
    /// The leading line is not the `Vocaloid Pose Data file` signature.
    MagicMismatch,
    /// Input ended before a declared pose record completed.
    Truncated,
    /// A pose line or numeric field violates the VPD text layout.
    MalformedSegment,
    /// Two retained poses reuse the same bone name.
    DuplicateName,
    /// A parse budget was reached before the document finished.
    BudgetExceeded,
    /// The host asked the running import to stop; nothing is published.
    Cancelled,
    /// Strict mode rejects a soft-missing or incomplete input as a full document.
    StrictRejected,
    /// An invariant that cannot be reached from a valid source file.
    Internal,
}

impl VpdErrorCode {
    /// Stable dotted wire identifier.
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::MagicMismatch => "vpd.probe.magic-mismatch",
            Self::Truncated => "vpd.layout.truncated",
            Self::MalformedSegment => "vpd.layout.malformed-segment",
            Self::DuplicateName => "vpd.pose.duplicate-name",
            Self::BudgetExceeded => "vpd.budget.resource-limit",
            Self::Cancelled => "vpd.control.cancelled",
            Self::StrictRejected => "vpd.mode.strict-rejected",
            Self::Internal => "vpd.internal",
        }
    }
}

impl fmt::Display for VpdErrorCode {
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

/// One attributed VPD failure.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct VpdError {
    /// Stable failure code.
    pub code: VpdErrorCode,
    /// Human-readable detail.
    pub message: String,
    /// Source segment the failure lives in.
    pub segment: Option<String>,
    /// Source line number (1-based) where the structure starts.
    pub line: Option<u32>,
    /// Source record index the failure references.
    pub source_index: Option<i64>,
    /// Fatal versus recoverable disposition.
    pub disposition: ErrorDisposition,
    /// Additional structured facts, kept in insertion order.
    pub context: Vec<(&'static str, String)>,
}

impl VpdError {
    /// Build a fatal error with a message.
    #[must_use]
    pub fn fatal(code: VpdErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            segment: None,
            line: None,
            source_index: None,
            disposition: ErrorDisposition::Fatal,
            context: Vec::new(),
        }
    }

    /// Build a soft (recoverable) diagnostic.
    #[must_use]
    pub fn soft(code: VpdErrorCode, message: impl Into<String>) -> Self {
        Self { disposition: ErrorDisposition::Soft, ..Self::fatal(code, message) }
    }

    /// Attach the source segment.
    #[must_use]
    pub fn at_segment(mut self, segment: impl Into<String>) -> Self {
        self.segment = Some(segment.into());
        self
    }

    /// Attach the source line number.
    #[must_use]
    pub fn at_line(mut self, line: u32) -> Self {
        self.line = Some(line);
        self
    }

    /// Attach the source record index.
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
            VpdErrorCode::Cancelled => MediaError::cancelled(self.message),
            _ => MediaError::invalid_input(self.message),
        };
        for (key, value) in self.context {
            error = error.with_context(key, value);
        }
        if let Some(segment) = self.segment {
            error = error.with_context("vpd_segment", segment);
        }
        if let Some(line) = self.line {
            error = error.with_context("vpd_line", line.to_string());
        }
        if let Some(index) = self.source_index {
            error = error.with_context("vpd_source_index", index.to_string());
        }
        error
    }
}

impl fmt::Display for VpdError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        write!(f, "[{}] {}", self.code.as_str(), self.message)?;
        if let Some(segment) = &self.segment {
            write!(f, " (segment {segment})")?;
        }
        if let Some(line) = self.line {
            write!(f, " line {line}")?;
        }
        if let Some(index) = self.source_index {
            write!(f, " index {index}")?;
        }
        Ok(())
    }
}

impl std::error::Error for VpdError {}

impl From<VpdError> for MediaError {
    fn from(value: VpdError) -> Self {
        value.into_media_error()
    }
}

impl From<data_binary_pmx::PmxError> for VpdError {
    fn from(source: data_binary_pmx::PmxError) -> Self {
        let code = match source.code {
            data_binary_pmx::PmxErrorCode::BudgetExceeded => VpdErrorCode::BudgetExceeded,
            data_binary_pmx::PmxErrorCode::Cancelled => VpdErrorCode::Cancelled,
            data_binary_pmx::PmxErrorCode::Truncated => VpdErrorCode::Truncated,
            data_binary_pmx::PmxErrorCode::MalformedSegment => VpdErrorCode::MalformedSegment,
            _ => VpdErrorCode::Internal,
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
            line: None,
            source_index: source.source_index,
            disposition,
            context,
        }
    }
}
