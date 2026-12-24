//! PMX 2.0 layout constants and the value-domain enums this stage evaluates.

/// The four magic bytes every PMX file starts with.
pub const MAGIC: [u8; 4] = *b"PMX ";

/// PMX 2.0 version number read from the header.
pub const VERSION_2_0: f32 = 2.0;
/// PMX 2.1 version number recognized but only partially evaluable in this stage.
pub const VERSION_2_1: f32 = 2.1;

/// Text encoding declared in the header.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TextEncoding {
    /// UTF-16 little-endian.
    Utf16Le,
    /// UTF-8.
    Utf8,
}

impl TextEncoding {
    /// Decode the header byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Utf16Le),
            1 => Some(Self::Utf8),
            _ => None,
        }
    }
}

/// How one vertex is bound to its skeleton.
///
/// The weights are retained as a raw record; skinning itself is unevaluated in
/// this static stage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DeformType {
    /// One bone, no weight.
    Bdef1,
    /// Two bones, one blend weight.
    Bdef2,
    /// Four bones, four blend weights.
    Bdef4,
    /// Spherical deformation: two bones, center and normal.
    Sdef,
    /// Dual quaternion deformation: four bones, four weights.
    Qdef,
}

impl DeformType {
    /// Decode the deform type byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Bdef1),
            1 => Some(Self::Bdef2),
            2 => Some(Self::Bdef4),
            3 => Some(Self::Sdef),
            4 => Some(Self::Qdef),
            _ => None,
        }
    }
}

/// Sphere (environmental reflection) texture blend mode.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SphereMode {
    /// No sphere texture.
    None,
    /// Multiplicative sphere map.
    Multiply,
    /// Additive sphere map.
    Additive,
    /// Combined sphere map.
    Combination,
}

impl SphereMode {
    /// Decode the sphere mode byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::None),
            1 => Some(Self::Multiply),
            2 => Some(Self::Additive),
            3 => Some(Self::Combination),
            _ => None,
        }
    }
}

/// Whether the toon reference is an independent texture or a shared toon table.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToonMode {
    /// Independent per-material toon texture.
    Independent,
    /// Shared toon table entry.
    Shared,
}

impl ToonMode {
    /// Decode the toon flag byte.
    pub fn from_byte(byte: u8) -> Option<Self> {
        match byte {
            0 => Some(Self::Independent),
            1 => Some(Self::Shared),
            _ => None,
        }
    }
}

/// Validate an index size byte: PMX index tables are 1, 2 or 4 bytes wide.
pub fn valid_index_size(size: u8) -> bool {
    matches!(size, 1 | 2 | 4)
}
