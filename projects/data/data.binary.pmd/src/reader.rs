//! Bounded, cancellation-aware byte cursor over one immutable PMD snapshot.
//!
//! Every read checks the remaining length before touching the buffer, and every
//! allocation is accounted against the shared [`BudgetTracker`]. The cursor
//! never reaches into bytes that are not present, so a truncated source fails
//! with an attributed [`PmdError`] instead of panicking.

use data_binary_core::BudgetTracker;

use crate::error::{PmdError, PmdErrorCode};

/// Cancellation check consulted at each parse step.
pub trait Cancellation {
    /// Whether the host asked the running import to stop.
    fn is_cancelled(&self) -> bool;
}

/// A handle that never cancels.
pub struct NeverCancel;

impl Cancellation for NeverCancel {
    fn is_cancelled(&self) -> bool {
        false
    }
}

/// A closure-backed cancellation handle.
pub struct FnCancel<F>(pub F)
where
    F: Fn() -> bool;

impl<F: Fn() -> bool> Cancellation for FnCancel<F> {
    fn is_cancelled(&self) -> bool {
        (self.0)()
    }
}

/// Cursor over the raw source bytes.
pub struct Reader<'a> {
    bytes: &'a [u8],
    position: usize,
    budget: BudgetTracker,
    cancel: &'a dyn Cancellation,
}

impl<'a> Reader<'a> {
    /// Create a cursor.
    pub fn new(bytes: &'a [u8], budget: BudgetTracker, cancel: &'a dyn Cancellation) -> Self {
        Self { bytes, position: 0, budget, cancel }
    }

    /// Current byte offset.
    pub fn position(&self) -> u64 {
        self.position as u64
    }

    /// Bytes still readable.
    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn check_cancel(&self) -> Result<(), PmdError> {
        if self.cancel.is_cancelled() {
            return Err(PmdError::fatal(PmdErrorCode::Cancelled, "import cancelled by host"));
        }
        Ok(())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], PmdError> {
        self.check_cancel()?;
        if len > self.remaining() {
            return Err(PmdError::fatal(PmdErrorCode::Truncated, "source ended before the segment completed")
                .at_offset(self.position as u64)
                .with_context("need", len.to_string())
                .with_context("have", self.remaining().to_string()));
        }
        self.budget
            .reserve_read_bytes(len as u64)
            .map_err(|_| PmdError::fatal(PmdErrorCode::BudgetExceeded, "read byte budget exhausted"))?;
        self.budget
            .settle_read_bytes(len as u64)
            .map_err(|_| PmdError::fatal(PmdErrorCode::BudgetExceeded, "read byte budget exhausted"))?;
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..self.position])
    }

    /// Read one unsigned byte.
    pub fn u8(&mut self) -> Result<u8, PmdError> {
        Ok(self.take(1)?[0])
    }

    /// Read a signed 16-bit integer.
    pub fn i16(&mut self) -> Result<i16, PmdError> {
        let bytes = self.take(2)?;
        Ok(i16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// Read an unsigned 16-bit integer.
    pub fn u16(&mut self) -> Result<u16, PmdError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// Read a signed 32-bit integer.
    pub fn i32(&mut self) -> Result<i32, PmdError> {
        let bytes = self.take(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Read a 32-bit float.
    pub fn f32(&mut self) -> Result<f32, PmdError> {
        let bytes = self.take(4)?;
        Ok(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Read three floats.
    pub fn vec3(&mut self) -> Result<[f32; 3], PmdError> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    /// Read four floats.
    pub fn vec4(&mut self) -> Result<[f32; 4], PmdError> {
        Ok([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }

    /// Read a fixed-length NUL-padded Shift-JIS string.
    ///
    /// Non-UTF-8 bytes are decoded lossily; a Shift-JIS code table is not
    /// bundled in this stage, so Japanese glyphs outside the ASCII range may
    /// be garbled and the raw record count is still retained.
    pub fn fixed_string(&mut self, len: usize) -> Result<String, PmdError> {
        let bytes = self.take(len)?;
        let trimmed = match bytes.iter().position(|&byte| byte == 0) {
            Some(end) => &bytes[..end],
            None => bytes,
        };
        Ok(String::from_utf8_lossy(trimmed).into_owned())
    }

    /// Skip `len` bytes as an opaque retained segment.
    pub fn skip(&mut self, len: usize) -> Result<(), PmdError> {
        self.take(len)?;
        Ok(())
    }
}
