//! Generic SDNA directory parser for the `DNA1` block.
//!
//! The public `.blend` SDNA payload stores: a `SDNA` magic, a names table, a
//! type-name table with per-type byte lengths, and a struct table where each
//! struct lists its fields as (type index, name index) pairs. The parser keeps
//! these tables generically; field extraction in the pipeline looks up fields
//! by the declared name and reads them at the layout-derived offset.

use data_binary_asset::{AssetCode, AssetError};

use crate::model::Endian;

const PREFIX: &str = "blend";
const SDNA_MAGIC: &[u8; 4] = b"SDNA";

/// One SDNA field: reference to a type and a name by table index.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FieldDef {
    /// Type table index.
    pub type_idx: u16,
    /// Name table index.
    pub name_idx: u16,
}

/// One SDNA struct: the struct type and its ordered fields.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StructDef {
    /// Struct type table index.
    pub type_idx: u16,
    /// Ordered fields.
    pub fields: Vec<FieldDef>,
}

/// Parsed SDNA directory.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Sdna {
    names: Vec<String>,
    type_names: Vec<String>,
    type_len: Vec<u16>,
    structs: Vec<StructDef>,
}

impl Sdna {
    /// Parse a `DNA1` payload with the recorded endianness.
    ///
    /// Bounds violations, truncated tables and out-of-range counts return a
    /// deterministic error before any document is assembled.
    pub fn parse(payload: &[u8], endian: Endian) -> Result<Self, AssetError> {
        let mut cur = Cursor { bytes: payload, endian, offset: 0 };

        let magic = cur.bytes(4)?;
        if magic != SDNA_MAGIC {
            return Err(AssetError::fatal(PREFIX, AssetCode::MalformedSegment, "DNA1 payload does not start with the SDNA magic")
                .at_offset(0));
        }

        let names = cur.name_table()?;
        let (type_names, type_len) = cur.type_table()?;
        let structs = cur.struct_table(type_names.len(), names.len())?;

        Ok(Self { names, type_names, type_len, structs })
    }

    /// Resolve a struct by its SDNA struct number.
    pub fn struct_def(&self, sdna_nr: i32) -> Result<&StructDef, AssetError> {
        let idx = usize::try_from(sdna_nr).map_err(|_| {
            AssetError::fatal(PREFIX, AssetCode::IndexOutOfRange, format!("negative SDNA struct number {sdna_nr}"))
        })?;
        self.structs.get(idx).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::UnknownSegment, format!("SDNA struct number {sdna_nr} is not present in the directory"))
                .at_offset(0)
        })
    }

    /// Type byte size by type table index.
    pub fn type_size(&self, type_idx: u16) -> Result<usize, AssetError> {
        let idx = type_idx as usize;
        let len = self.type_len.get(idx).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::IndexOutOfRange, format!("type index {type_idx} is out of the SDNA type table"))
        })?;
        Ok(*len as usize)
    }

    /// Locate a field by name within a struct, returning `(field index, offset, field def)`.
    pub fn field_by_name(&self, def: &StructDef, name: &str) -> Result<Option<(usize, usize, FieldDef)>, AssetError> {
        let mut offset = 0usize;
        for (idx, field) in def.fields.iter().enumerate() {
            let size = self.type_size(field.type_idx)?;
            let field_name = self.names.get(field.name_idx as usize).cloned().unwrap_or_default();
            if field_name == name {
                return Ok(Some((idx, offset, field.clone())));
            }
            offset += size;
        }
        Ok(None)
    }
}

struct Cursor<'a> {
    bytes: &'a [u8],
    endian: Endian,
    offset: usize,
}

impl Cursor<'_> {
    fn take(&mut self, len: usize) -> Result<&[u8], AssetError> {
        let start = self.offset;
        let end = start.checked_add(len).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "SDNA offset overflow").at_offset(start as u64)
        })?;
        let slice = self.bytes.get(start..end).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::Truncated, "SDNA table ends before a declared entry").at_offset(start as u64)
        })?;
        self.offset = end;
        Ok(slice)
    }

    fn bytes(&mut self, len: usize) -> Result<&[u8], AssetError> {
        self.take(len)
    }

    fn i32(&mut self) -> Result<i32, AssetError> {
        let raw: [u8; 4] = self.take(4)?.try_into().map_err(|_| {
            AssetError::fatal(PREFIX, AssetCode::Truncated, "SDNA i32 field is truncated").at_offset(self.offset as u64)
        })?;
        Ok(match self.endian {
            Endian::Little => i32::from_le_bytes(raw),
            Endian::Big => i32::from_be_bytes(raw),
        })
    }

    fn u16(&mut self) -> Result<u16, AssetError> {
        let raw: [u8; 2] = self.take(2)?.try_into().map_err(|_| {
            AssetError::fatal(PREFIX, AssetCode::Truncated, "SDNA u16 field is truncated").at_offset(self.offset as u64)
        })?;
        Ok(match self.endian {
            Endian::Little => u16::from_le_bytes(raw),
            Endian::Big => u16::from_be_bytes(raw),
        })
    }

    fn count(&mut self) -> Result<usize, AssetError> {
        let n = self.i32()?;
        usize::try_from(n).map_err(|_| {
            AssetError::fatal(PREFIX, AssetCode::MalformedSegment, format!("SDNA declares a negative entry count {n}"))
                .at_offset(self.offset as u64)
        })
    }

    fn padded_string(&mut self) -> Result<String, AssetError> {
        let start = self.offset;
        let relative = self.bytes.iter().skip(start).position(|&b| b == 0).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::Truncated, "SDNA name string lacks its terminating NUL").at_offset(start as u64)
        })?;
        let end = start + relative;
        let raw = self.bytes.get(start..end).ok_or_else(|| {
            AssetError::fatal(PREFIX, AssetCode::OffsetOutOfRange, "SDNA name slice is out of range").at_offset(start as u64)
        })?;
        let value = String::from_utf8_lossy(raw).into_owned();
        self.offset = end + 1;
        // Pad to a 4-byte boundary.
        let pad = (4 - self.offset % 4) % 4;
        self.take(pad)?;
        Ok(value)
    }

    fn name_table(&mut self) -> Result<Vec<String>, AssetError> {
        let n = self.count()?;
        (0..n).map(|_| self.padded_string()).collect()
    }

    fn type_table(&mut self) -> Result<(Vec<String>, Vec<u16>), AssetError> {
        let n = self.count()?;
        let names: Vec<String> = (0..n).map(|_| self.padded_string()).collect::<Result<_, _>>()?;
        let lens: Vec<u16> = (0..n).map(|_| self.u16()).collect::<Result<_, _>>()?;
        Ok((names, lens))
    }

    fn struct_table(&mut self, type_count: usize, name_count: usize) -> Result<Vec<StructDef>, AssetError> {
        let n = self.count()?;
        let mut structs = Vec::with_capacity(n);
        for _ in 0..n {
            let type_idx = self.u16()?;
            let field_count = self.u16()? as usize;
            if type_idx as usize >= type_count {
                return Err(AssetError::fatal(PREFIX, AssetCode::IndexOutOfRange, format!("struct references type index {type_idx} out of range"))
                    .at_offset(self.offset as u64));
            }
            let mut fields = Vec::with_capacity(field_count);
            for _ in 0..field_count {
                let ftype = self.u16()?;
                let fname = self.u16()?;
                if ftype as usize >= type_count {
                    return Err(AssetError::fatal(PREFIX, AssetCode::IndexOutOfRange, format!("field references type index {ftype} out of range"))
                        .at_offset(self.offset as u64));
                }
                if fname as usize >= name_count {
                    return Err(AssetError::fatal(PREFIX, AssetCode::IndexOutOfRange, format!("field references name index {fname} out of range"))
                        .at_offset(self.offset as u64));
                }
                fields.push(FieldDef { type_idx: ftype, name_idx: fname });
            }
            structs.push(StructDef { type_idx, fields });
        }
        Ok(structs)
    }
}
