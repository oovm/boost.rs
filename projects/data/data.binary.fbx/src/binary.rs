//! Binary FBX 7.x node record and property decoder.
//!
//! The reader owns the container layout: the 23-byte `Kaydara` magic, the
//! little-endian version word, the node record header (32-bit words before
//! 7500, 64-bit words from 7500 on), typed scalar properties, typed arrays
//! and optional zlib-compressed arrays. It never evaluates skeletons, skins or
//! animation; those are listed as unevaluated in the pipeline.

use data_binary_core::BudgetTracker;
use data_compression::{CodecLimits, Zlib};

use crate::error::{FbxError, FbxErrorCode};

/// Binary FBX magic: `Kaydara FBX Binary  ` followed by `\x00\x1a\x00`.
pub const BINARY_MAGIC: &[u8] = b"Kaydara FBX Binary  \x00\x1a\x00";
/// Byte offset of the version word in a binary FBX.
pub const VERSION_OFFSET: usize = BINARY_MAGIC.len();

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

/// One decoded FBX property value.
#[derive(Debug, Clone, PartialEq)]
pub enum FbxValue {
    /// Boolean (`C`).
    Bool(bool),
    /// 16-bit integer (`Y`).
    I16(i16),
    /// 32-bit integer (`I`).
    I32(i32),
    /// 64-bit integer (`L`).
    I64(i64),
    /// 32-bit float (`F`).
    F32(f32),
    /// 64-bit float (`D`).
    F64(f64),
    /// UTF-8 string (`S`).
    Str(String),
    /// Raw byte block (`R`).
    Raw(Vec<u8>),
    /// Float array (`f`).
    ArrayF(Vec<f32>),
    /// 32-bit integer array (`i`).
    ArrayI(Vec<i32>),
    /// 64-bit float array (`d`).
    ArrayD(Vec<f64>),
    /// 64-bit integer array (`l`).
    ArrayL(Vec<i64>),
    /// Boolean array (`b`).
    ArrayB(Vec<bool>),
}

impl FbxValue {
    /// Best-effort boolean view, `None` when the value is not a boolean.
    #[must_use]
    pub fn as_bool(&self) -> Option<bool> {
        match self {
            Self::Bool(v) => Some(*v),
            _ => None,
        }
    }

    /// Best-effort raw byte block view, `None` when the value is not a raw block.
    #[must_use]
    pub fn raw_bytes(&self) -> Option<&[u8]> {
        match self {
            Self::Raw(v) => Some(v),
            _ => None,
        }
    }

    /// Best-effort 64-bit integer view, `None` when the value is not an integer.
    #[must_use]
    pub fn as_i64(&self) -> Option<i64> {
        match self {
            Self::I16(v) => Some(*v as i64),
            Self::I32(v) => Some(*v as i64),
            Self::I64(v) => Some(*v),
            _ => None,
        }
    }

    /// Best-effort string view, `None` when the value is not a string.
    #[must_use]
    pub fn as_str(&self) -> Option<&str> {
        match self {
            Self::Str(v) => Some(v),
            _ => None,
        }
    }

    /// Best-effort 64-bit float array view, `None` when the value is not a `d` array.
    #[must_use]
    pub fn as_array_d(&self) -> Option<&[f64]> {
        match self {
            Self::ArrayD(v) => Some(v),
            _ => None,
        }
    }

    /// Best-effort 32-bit integer array view, `None` when the value is not an `i` array.
    #[must_use]
    pub fn as_array_i(&self) -> Option<&[i32]> {
        match self {
            Self::ArrayI(v) => Some(v),
            _ => None,
        }
    }

    /// Numeric array view accepting float and integer arrays of either width.
    ///
    /// ASCII sources may spell a float matrix or weight array with integer
    /// literals; semantically these are numeric records, so the reader widens
    /// them to `f64` rather than dropping the record.
    #[must_use]
    pub fn as_array_num(&self) -> Option<Vec<f64>> {
        match self {
            Self::ArrayD(v) => Some(v.clone()),
            Self::ArrayF(v) => Some(v.iter().copied().map(f64::from).collect()),
            Self::ArrayI(v) => Some(v.iter().map(|x| *x as f64).collect()),
            Self::ArrayL(v) => Some(v.iter().map(|x| *x as f64).collect()),
            _ => None,
        }
    }
}

/// One decoded node record: name, properties, children and source offset.
#[derive(Debug, Clone, PartialEq)]
pub struct FbxNode {
    /// Node name (object class or property record name).
    pub name: String,
    /// Property values in source order.
    pub properties: Vec<FbxValue>,
    /// Child nodes in source order.
    pub children: Vec<FbxNode>,
    /// Byte offset where the record header starts.
    pub offset: u64,
}

impl FbxNode {
    /// Find the first child with the given name, if any.
    #[must_use]
    pub fn child(&self, name: &str) -> Option<&FbxNode> {
        self.children.iter().find(|child| child.name == name)
    }

    /// Iterate every child with the given name.
    pub fn children_named(&self, name: &str) -> impl Iterator<Item = &FbxNode> {
        self.children.iter().filter(move |child| child.name == name)
    }
}

/// Cursor over one immutable binary FBX snapshot.
pub struct BinaryReader<'a> {
    bytes: &'a [u8],
    position: usize,
    word: usize,
    budget: BudgetTracker,
    cancel: &'a dyn Cancellation,
}

impl<'a> BinaryReader<'a> {
    /// Create a cursor over already-validated binary bytes.
    pub fn new(bytes: &'a [u8], version: u32, budget: BudgetTracker, cancel: &'a dyn Cancellation) -> Self {
        let word = if version >= 7500 { 8 } else { 4 };
        Self { bytes, position: VERSION_OFFSET + 4, word, budget, cancel }
    }

    /// Current byte offset.
    pub fn position(&self) -> u64 {
        self.position as u64
    }

    /// Remaining readable bytes.
    pub fn remaining(&self) -> usize {
        self.bytes.len().saturating_sub(self.position)
    }

    fn check_cancel(&self) -> Result<(), FbxError> {
        if self.cancel.is_cancelled() {
            Err(FbxError::fatal(FbxErrorCode::Cancelled, "import cancelled by host").at_offset(self.position()))
        } else {
            Ok(())
        }
    }

    fn need(&self, len: usize) -> Result<(), FbxError> {
        if self.remaining() < len {
            return Err(FbxError::fatal(FbxErrorCode::Truncated, "source ends before the declared structure completes")
                .at_offset(self.position()));
        }
        Ok(())
    }

    fn take(&mut self, len: usize) -> Result<&'a [u8], FbxError> {
        self.need(len)?;
        let slice = &self.bytes[self.position..self.position + len];
        self.position += len;
        Ok(slice)
    }

    fn u8(&mut self) -> Result<u8, FbxError> {
        let bytes = self.take(1)?;
        Ok(bytes[0])
    }

    fn u32(&mut self) -> Result<u32, FbxError> {
        let bytes = self.take(4)?;
        Ok(u32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    fn i32(&mut self) -> Result<i32, FbxError> {
        Ok(self.u32()? as i32)
    }

    fn i16(&mut self) -> Result<i16, FbxError> {
        let bytes = self.take(2)?;
        Ok(i16::from_le_bytes([bytes[0], bytes[1]]))
    }

    fn i64(&mut self) -> Result<i64, FbxError> {
        let bytes = self.take(8)?;
        Ok(i64::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3], bytes[4], bytes[5], bytes[6], bytes[7]]))
    }

    fn f32(&mut self) -> Result<f32, FbxError> {
        Ok(f32::from_le_bytes(self.take(4)?.try_into().unwrap()))
    }

    fn f64(&mut self) -> Result<f64, FbxError> {
        Ok(f64::from_le_bytes(self.take(8)?.try_into().unwrap()))
    }

    fn word(&mut self) -> Result<u64, FbxError> {
        if self.word == 8 {
            Ok(self.i64()? as u64)
        } else {
            Ok(self.u32()? as u64)
        }
    }

    /// Parse the node tree starting at the current cursor.
    pub fn parse_tree(&mut self) -> Result<Vec<FbxNode>, FbxError> {
        let mut root = Vec::new();
        while self.remaining() > 0 {
            self.check_cancel()?;
            match self.parse_node(0)? {
                Some(node) => root.push(node),
                None => break,
            }
        }
        Ok(root)
    }

    fn parse_node(&mut self, depth: u32) -> Result<Option<FbxNode>, FbxError> {
        self.check_cancel()?;
        if depth > 64 {
            return Err(FbxError::fatal(FbxErrorCode::BudgetExceeded, "node nesting exceeds the depth budget")
                .at_offset(self.position()));
        }
        let start = self.position();
        let end_offset = self.word()?;
        let num_properties = self.word()?;
        let property_list_len = self.word()?;
        let name_len = self.u8()?;

        // Sentinel record: all header words zero and an empty name.
        if end_offset == 0 && num_properties == 0 && property_list_len == 0 && name_len == 0 {
            return Ok(None);
        }
        if name_len > 63 {
            return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "node name length exceeds 63 bytes")
                .at_offset(start));
        }

        let name_bytes = self.take(name_len as usize)?;
        let name = String::from_utf8_lossy(name_bytes).into_owned();

        let properties_start = self.position();
        let mut properties = Vec::with_capacity(num_properties.min(1_000_000) as usize);
        for _ in 0..num_properties {
            self.budget.reserve_container_member().map_err(|_| {
                FbxError::fatal(FbxErrorCode::BudgetExceeded, "property budget exhausted").at_offset(self.position())
            })?;
            properties.push(self.read_property()?);
        }

        // EndOffset is absolute. Leaf nodes can end immediately after their
        // properties; only a child list needs a null record.
        if self.position() - properties_start != property_list_len || self.position() > end_offset {
            return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "invalid node or property list extent").at_offset(start));
        }
        let mut children = Vec::new();
        if self.position() < end_offset {
            loop {
                if self.position() >= end_offset || self.remaining() == 0 {
                    return Err(FbxError::fatal(FbxErrorCode::SentinelMissing, "child list lacks null record").at_offset(start));
                }
                match self.parse_node(depth + 1)? {
                    Some(node) => children.push(node),
                    None => break,
                }
            }
            if self.position() != end_offset {
                return Err(FbxError::fatal(FbxErrorCode::MalformedSegment, "null record does not match node end").at_offset(start));
            }
        }

        Ok(Some(FbxNode { name, properties, children, offset: start as u64 }))
    }

    fn read_property(&mut self) -> Result<FbxValue, FbxError> {
        let type_byte = self.u8()?;
        let offset = self.position();
        match type_byte {
            b'Y' => Ok(FbxValue::I16(self.i16()?)),
            b'C' => Ok(FbxValue::Bool(self.u8()? != 0)),
            b'I' => Ok(FbxValue::I32(self.i32()?)),
            b'F' => Ok(FbxValue::F32(self.f32()?)),
            b'D' => Ok(FbxValue::F64(self.f64()?)),
            b'L' => Ok(FbxValue::I64(self.i64()?)),
            b'S' => {
                let len = self.u32()? as usize;
                let bytes = self.take(len)?;
                Ok(FbxValue::Str(String::from_utf8_lossy(bytes).into_owned()))
            }
            b'R' => {
                let len = self.u32()? as usize;
                let bytes = self.take(len)?.to_vec();
                Ok(FbxValue::Raw(bytes))
            }
            b'f' => self.read_array::<f32>(4, offset, |b| f32::from_le_bytes(b.try_into().unwrap()), FbxValue::ArrayF),
            b'i' => self.read_array::<i32>(4, offset, |b| i32::from_le_bytes(b.try_into().unwrap()), FbxValue::ArrayI),
            b'd' => self.read_array::<f64>(8, offset, |b| f64::from_le_bytes(b.try_into().unwrap()), FbxValue::ArrayD),
            b'l' => self.read_array::<i64>(8, offset, |b| i64::from_le_bytes(b.try_into().unwrap()), FbxValue::ArrayL),
            b'b' => self.read_array::<bool>(1, offset, |b| b[0] != 0, FbxValue::ArrayB),
            other => Err(FbxError::fatal(FbxErrorCode::UnknownSegment, format!("unknown property type byte `{other}`"))
                .at_offset(offset)),
        }
    }

    fn read_array<T>(
        &mut self,
        elem_size: usize,
        offset: u64,
        decode: impl Fn(&[u8]) -> T,
        build: impl Fn(Vec<T>) -> FbxValue,
    ) -> Result<FbxValue, FbxError> {
        let count = self.u32()? as usize;
        let encoding = self.u32()?;
        let compressed_len = self.u32()? as usize;
        let expected = count
            .checked_mul(elem_size)
            .ok_or_else(|| FbxError::fatal(FbxErrorCode::OffsetOutOfRange, "array length overflows usize").at_offset(offset))?;

        let raw: Vec<u8> = match encoding {
            0 => {
                let bytes = self.take(compressed_len)?;
                bytes.to_vec()
            }
            1 => {
                let bytes = self.take(compressed_len)?;
                let facts = Zlib::decode(bytes, CodecLimits::default()).map_err(|error| {
                    FbxError::fatal(FbxErrorCode::ArrayCompression, format!("compressed array inflate failed: {error}"))
                        .at_offset(offset)
                })?;
                facts.value
            }
            other => {
                return Err(FbxError::fatal(FbxErrorCode::UnknownSegment, format!("unknown array encoding {other}"))
                    .at_offset(offset));
            }
        };

        if raw.len() != expected {
            return Err(FbxError::fatal(FbxErrorCode::ArrayCompression, format!("array declares {count} elements but decodes to {} bytes", raw.len()))
                .at_offset(offset)
                .with_context("expected_bytes", expected.to_string()));
        }

        let mut out: Vec<T> = Vec::with_capacity(count);
        for chunk in raw.chunks_exact(elem_size) {
            out.push(decode(chunk));
        }
        Ok(build(out))
    }
}

/// Probe a binary snapshot: verify the magic and read the version word.
pub fn probe_binary(bytes: &[u8]) -> Result<u32, FbxError> {
    if bytes.len() < VERSION_OFFSET + 4 {
        return Err(FbxError::fatal(FbxErrorCode::Truncated, "source is shorter than the FBX binary header").at_offset(0));
    }
    if &bytes[..BINARY_MAGIC.len()] != BINARY_MAGIC {
        return Err(FbxError::fatal(FbxErrorCode::MagicMismatch, "leading bytes are not the FBX binary magic").at_offset(0));
    }
    let version = u32::from_le_bytes([
        bytes[VERSION_OFFSET],
        bytes[VERSION_OFFSET + 1],
        bytes[VERSION_OFFSET + 2],
        bytes[VERSION_OFFSET + 3],
    ]);
    Ok(version)
}
