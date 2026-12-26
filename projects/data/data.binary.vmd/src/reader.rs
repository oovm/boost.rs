//! Bounded, cancellation-aware byte cursor over one immutable VMD snapshot.
//!
//! Every read checks the remaining length before touching the buffer, and every
//! allocation is accounted against the shared [`BudgetTracker`]. The cursor
//! never reaches into bytes that are not present, so a truncated source fails
//! with an attributed [`VmdError`] instead of panicking.

use data_binary_core::BudgetTracker;

use crate::error::{VmdError, VmdErrorCode};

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

    fn check_cancel(&self) -> Result<(), VmdError> {
        if self.cancel.is_cancelled() {
            return Err(VmdError::fatal(VmdErrorCode::Cancelled, "import cancelled by host"));
        }
        Ok(())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], VmdError> {
        self.check_cancel()?;
        if len > self.remaining() {
            return Err(VmdError::fatal(VmdErrorCode::Truncated, "source ended before the segment completed")
                .at_offset(self.position as u64)
                .with_context("need", len.to_string())
                .with_context("have", self.remaining().to_string()));
        }
        self.budget
            .reserve_read_bytes(len as u64)
            .map_err(|_| VmdError::fatal(VmdErrorCode::BudgetExceeded, "read byte budget exhausted"))?;
        self.budget
            .settle_read_bytes(len as u64)
            .map_err(|_| VmdError::fatal(VmdErrorCode::BudgetExceeded, "read byte budget exhausted"))?;
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..self.position])
    }

    /// Read one unsigned byte.
    pub fn u8(&mut self) -> Result<u8, VmdError> {
        Ok(self.take(1)?[0])
    }

    /// Read a signed 32-bit integer.
    pub fn i32(&mut self) -> Result<i32, VmdError> {
        let bytes = self.take(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Read a 32-bit float.
    pub fn f32(&mut self) -> Result<f32, VmdError> {
        let bytes = self.take(4)?;
        Ok(f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Read three floats.
    pub fn vec3(&mut self) -> Result<[f32; 3], VmdError> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    /// Read four floats.
    pub fn vec4(&mut self) -> Result<[f32; 4], VmdError> {
        Ok([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }

    /// Read a fixed-length NUL-padded Shift-JIS string.
    ///
    /// Reject malformed or truncated multibyte names: lossy replacement can
    /// make two distinct names bind to the same target.
    pub fn fixed_string(&mut self, len: usize) -> Result<String, VmdError> {
        let bytes = self.take(len)?;
        let trimmed = match bytes.iter().position(|&byte| byte == 0) {
            Some(end) => &bytes[..end],
            None => bytes,
        };
        encoding_rs::SHIFT_JIS.decode_without_bom_handling_and_without_replacement(trimmed)
            .map(std::borrow::Cow::into_owned)
            .ok_or_else(|| VmdError::fatal(VmdErrorCode::MalformedSegment, "invalid Shift-JIS name"))
    }

    /// Read a fixed-length raw byte array (retained interpolation curve).
    pub fn fixed_bytes<const N: usize>(&mut self) -> Result<[u8; N], VmdError> {
        let bytes = self.take(N)?;
        let mut array = [0u8; N];
        array.copy_from_slice(bytes);
        Ok(array)
    }

    /// Skip `len` bytes as an opaque retained segment.
    pub fn skip(&mut self, len: usize) -> Result<(), VmdError> {
        self.take(len)?;
        Ok(())
    }
}
