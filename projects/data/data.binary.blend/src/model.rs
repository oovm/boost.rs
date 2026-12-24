//! Neutral records for the `.blend` block directory.
//!
//! This reader walks the BHead block stream and classifies block codes. It does
//! not interpret SDNA field layouts, so mesh vertices, material factors, texture
//! paths and object transforms are retained as source-index references only and
//! listed as unevaluated.

use data_binary_asset::{AxisFrame, LossReport, SourceMapping};

/// Header endianness as recorded in the `.blend` header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Endian {
    /// Little-endian (`v`).
    Little,
    /// Big-endian (`V`).
    Big,
}

impl Endian {
    /// Header byte code.
    #[must_use]
    pub fn code(self) -> char {
        match self {
            Self::Little => 'v',
            Self::Big => 'V',
        }
    }
}

/// Detected signature and version header.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Probe {
    /// Pointer-size code: `1` = 32-bit, `2` = 64-bit.
    pub psize: u8,
    /// Recorded endianness.
    pub endian: Endian,
    /// Three-byte ASCII version (for example `280`).
    pub version: String,
    /// Whether this version is only partially evaluable in this stage.
    pub version_partial: bool,
    /// Human-readable header note.
    pub header_note: String,
}

/// One indexed BHead block.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BlockRecord {
    /// Zero-based block directory index.
    pub index: usize,
    /// Four-character block code (for example `ME`, `MA`, `OB`).
    pub code: String,
    /// Declared block data length in bytes.
    pub len: u32,
    /// SDNA type number recorded by the block.
    pub sdna_nr: i32,
    /// Element count recorded by the block.
    pub count: i32,
    /// Byte offset of the block data in the source snapshot.
    pub data_offset: u64,
}

/// The assembled blend directory, published only on a successful walk.
#[derive(Debug, Clone, PartialEq)]
pub struct BlendDocument {
    /// Header probe.
    pub probe: Probe,
    /// Indexed blocks in directory order.
    pub blocks: Vec<BlockRecord>,
    /// Whether the `DNA1` SDNA block was present.
    pub dna_present: bool,
    /// Stable source-index mapping by block-code class.
    pub mapping: SourceMapping,
    /// Axis/unit provenance (not field-level read this stage).
    pub axis: AxisFrame,
    /// Loss and unevaluated report.
    pub losses: LossReport,
}

/// Block-code class used for mapping.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub enum BlockClass {
    /// Mesh (`ME`).
    Mesh,
    /// Material (`MA`).
    Material,
    /// Texture or image (`TE`, `IM`).
    Texture,
    /// Object (`OB`).
    Object,
    /// Scene (`SC`).
    Scene,
    /// Any other retained block code.
    Other,
}

/// Classify a four-character block code.
#[must_use]
pub fn classify(code: &str) -> BlockClass {
    match code {
        "ME" => BlockClass::Mesh,
        "MA" => BlockClass::Material,
        "TE" | "IM" => BlockClass::Texture,
        "OB" => BlockClass::Object,
        "SC" => BlockClass::Scene,
        _ => BlockClass::Other,
    }
}
