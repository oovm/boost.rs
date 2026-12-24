//! Bounded, cancellation-aware byte cursor over one immutable PMX snapshot.
//!
//! Every read checks the remaining length before touching the buffer, and every
//! allocation is accounted against the shared [`BudgetTracker`]. The cursor
//! never reaches into bytes that are not present, so a truncated source fails
//! with an attributed [`PmxError`] instead of panicking.

use data_binary_core::BudgetTracker;

use crate::error::{PmxError, PmxErrorCode};
use crate::spec::TextEncoding;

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
    encoding: TextEncoding,
    budget: BudgetTracker,
    cancel: &'a dyn Cancellation,
}

impl<'a> Reader<'a> {
    /// Create a cursor.
    pub fn new(
        bytes: &'a [u8],
        encoding: TextEncoding,
        budget: BudgetTracker,
        cancel: &'a dyn Cancellation,
    ) -> Self {
        Self { bytes, position: 0, encoding, budget, cancel }
    }

    /// Current byte offset.
    pub fn position(&self) -> u64 {
        self.position as u64
    }

    /// Bytes still readable.
    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    /// Shared budget tracker.
    pub fn budget(&self) -> &BudgetTracker {
        &self.budget
    }

    /// Mutable budget tracker.
    pub fn budget_mut(&mut self) -> &mut BudgetTracker {
        &mut self.budget
    }

    fn check_cancel(&self) -> Result<(), PmxError> {
        if self.cancel.is_cancelled() {
            return Err(PmxError::fatal(PmxErrorCode::Cancelled, "import cancelled by host"));
        }
        Ok(())
    }

    fn reserve(&mut self, bytes: usize) -> Result<(), PmxError> {
        self.budget
            .reserve_read_bytes(bytes as u64)
            .map_err(|_| PmxError::fatal(PmxErrorCode::BudgetExceeded, "read byte budget exhausted"))?;
        self.budget
            .settle_read_bytes(bytes as u64)
            .map_err(|_| PmxError::fatal(PmxErrorCode::BudgetExceeded, "read byte budget exhausted"))?;
        Ok(())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], PmxError> {
        self.check_cancel()?;
        if len > self.remaining() {
            return Err(PmxError::fatal(PmxErrorCode::Truncated, "source ended before the segment completed")
                .at_offset(self.position as u64)
                .with_context("need", len.to_string())
                .with_context("have", self.remaining().to_string()));
        }
        self.reserve(len)?;
        let start = self.position;
        self.position += len;
        Ok(&self.bytes[start..self.position])
    }

    /// Read one unsigned byte.
    pub fn u8(&mut self) -> Result<u8, PmxError> {
        Ok(self.take(1)?[0])
    }

    /// Read a signed 32-bit integer (PMX count and length field).
    pub fn i32(&mut self) -> Result<i32, PmxError> {
        let bytes = self.take(4)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Read an unsigned 16-bit integer.
    pub fn u16(&mut self) -> Result<u16, PmxError> {
        let bytes = self.take(2)?;
        Ok(u16::from_le_bytes([bytes[0], bytes[1]]))
    }

    /// Read an unsigned 32-bit integer.
    pub fn u32(&mut self) -> Result<u32, PmxError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Read a 32-bit float.
    pub fn f32(&mut self) -> Result<f32, PmxError> {
        let bits = self.u32()?;
        Ok(f32::from_bits(bits))
    }

    /// Read three floats.
    pub fn vec3(&mut self) -> Result<[f32; 3], PmxError> {
        Ok([self.f32()?, self.f32()?, self.f32()?])
    }

    /// Read four floats.
    pub fn vec4(&mut self) -> Result<[f32; 4], PmxError> {
        Ok([self.f32()?, self.f32()?, self.f32()?, self.f32()?])
    }

    /// Read a variable-width index.
    ///
    /// Unsigned indices (vertex table) are never negative; signed indices
    /// (texture/material/bone/morph) use `-1` to mean "no reference".
    pub fn index(&mut self, size: u8, signed: bool) -> Result<i64, PmxError> {
        match (size, signed) {
            (1, false) => Ok(self.u8()? as i64),
            (1, true) => Ok(i8::from_le_bytes([self.u8()?]) as i64),
            (2, false) => Ok(self.u16()? as i64),
            (2, true) => {
                let raw = self.u16()?;
                Ok(i16::from_le_bytes([raw as u8, (raw >> 8) as u8]) as i64)
            }
            (4, false) => Ok(self.u32()? as i64),
            (4, true) => Ok(self.i32()? as i64),
            _ => Err(PmxError::fatal(PmxErrorCode::IndexSizeInvalid, "index size must be 1, 2 or 4")),
        }
    }

    /// Read a PMX length-prefixed string under the declared encoding.
    pub fn string(&mut self) -> Result<String, PmxError> {
        let length = self.i32()?;
        if length < 0 {
            return Err(PmxError::fatal(PmxErrorCode::MalformedSegment, "string length is negative")
                .at_offset(self.position as u64));
        }
        let bytes = self.take(length as usize)?;
        match self.encoding {
            TextEncoding::Utf8 => String::from_utf8(bytes.to_vec())
                .map_err(|_| PmxError::fatal(PmxErrorCode::EncodingInvalid, "string is not valid UTF-8").at_offset(self.position as u64)),
            TextEncoding::Utf16Le => decode_utf16le(bytes)
                .map_err(|_| PmxError::fatal(PmxErrorCode::EncodingInvalid, "string is not valid UTF-16LE").at_offset(self.position as u64)),
        }
    }

    /// Skip `len` bytes as an opaque retained segment, recording its extent.
    pub fn skip(&mut self, len: usize) -> Result<(), PmxError> {
        self.take(len)?;
        Ok(())
    }
}

/// Decode a UTF-16LE byte string.
fn decode_utf16le(bytes: &[u8]) -> Result<String, ()> {
    if bytes.len() % 2 != 0 {
        return Err(());
    }
    let (chunks, _) = bytes.as_chunks::<2>();
    let units: Vec<u16> = chunks.iter().map(|pair| u16::from_le_bytes(*pair)).collect();
    let mut decoded = String::with_capacity(units.len());
    for item in char::decode_utf16(units) {
        decoded.push(item.map_err(|_| ())?);
    }
    Ok(decoded)
}
